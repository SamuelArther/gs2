//! The part of the GS that works on its memory: drawing primitives, loading the CLUT, and
//! image transfers into and inside local memory.
//!
//! Nothing outside the GS ever has to wait for any of that: the EE and the GIF only see the
//! GS's registers and events (SIGNAL, FINISH, VSYNC), which are worked out as the packets
//! arrive. So the GS hands this work over as a list of commands, in order, and it can be done
//! on a second thread while the rest of the PS2 carries on. Anything that looks at the
//! memory (the picture, a test, a state fingerprint) goes through `RasterHandle::raster`,
//! which waits for every command handed over so far to be done first. Done in the same order
//! on the same memory, the result is exactly what doing each one straight away gives.
//!
//! `GS2_GS_THREAD=0` does every command straight away on the calling thread instead.

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use super::draw::{self, State};
use super::mem::{self, *};
use super::Vertex;

/// An image transfer in progress (host to local memory).
#[derive(Default)]
struct Transfer {
    active: bool,
    x: u32,
    y: u32,
    /// bits waiting to become pixels
    acc: u128,
    nbits: u32,
}

/// The GS's memory, and what's drawn into it.
pub struct Raster {
    pub vram: Vec<u32>,
    /// the colour table buffer (CLUT): 512 16-bit entries, as the GS keeps it (a 32-bit
    /// colour's low half at n, its high half at n + 256)
    pub clut: [u16; 512],
    /// pixels drawn (for reports and tests)
    pub pixels: u64,
    transfer: Transfer,
    /// BITBLTBUF, TRXPOS and TRXREG as image data last found them
    trx: [u64; 3],
    /// the drawing settings the next primitives use
    state: Option<Box<State>>,
}

/// One piece of work on the GS's memory. (BITBLTBUF, TRXPOS and TRXREG are as they were
/// when the command was handed over: `Trx` whenever they've changed before image data.)
pub(super) enum Cmd {
    /// the drawing settings from now on
    State(Box<State>),
    /// draw a primitive (PRIM 0-6) from its first `n` vertices
    Prim { prim: u32, v: [Vertex; 3], n: u8 },
    /// load the CLUT, as TEX0 `t` says (TEXCLUT `texclut`)
    Clut { t: u64, texclut: u64 },
    /// TRXDIR written
    StartTransfer { dir: u64, b: u64, pos: u64, r: u64 },
    /// BITBLTBUF, TRXPOS and TRXREG, for the image data after this
    Trx([u64; 3]),
    /// image data for a host-to-local transfer: 64 bits (from HWREG) or 128 (from IMAGE)
    /// from each of `data`, in order
    Image { bits: u32, data: Vec<u128> },
    /// the GS was reset: no transfer
    ResetTransfer,
    /// a test's stand-in for a bug in the drawing: panics with this, wherever the drawing is
    /// done (see `Gs::test_panic_drawing`)
    Panic(String),
}

impl Raster {
    fn new() -> Raster {
        Raster { vram: vec![0; WORDS], clut: [0; 512], pixels: 0, transfer: Transfer::default(), trx: [0; 3], state: None }
    }

    fn run(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::State(st) => self.state = Some(st),
            Cmd::Prim { prim, v, n } => {
                let st = self.state.take().expect("a primitive before its drawing settings");
                draw::primitive(self, &st, prim, &v[..n as usize]);
                self.state = Some(st);
            }
            Cmd::Clut { t, texclut } => self.load_clut(t, texclut),
            Cmd::StartTransfer { dir, b, pos, r } => self.start_transfer(dir, b, pos, r),
            Cmd::Trx(t) => self.trx = t,
            Cmd::Image { bits, data } => {
                for d in data { self.image_data(d, bits); }
            }
            Cmd::ResetTransfer => self.transfer = Transfer::default(),
            Cmd::Panic(why) => panic!("{why}"),
        }
    }

    fn load_clut(&mut self, t: u64, texclut: u64) {
        let psm = (t >> 20) as u32 & 0x3F;
        let cbp = (t >> 37) as u32 & 0x3FFF;
        let cpsm = (t >> 51) as u32 & 0xF;
        let csm2 = (t >> 55) & 1 != 0;
        let csa = (t >> 56) as usize & 0x1F;
        let eight = matches!(psm, PSMT8 | PSMT8H);
        let entries = if eight { 256 } else { 16 };
        let cpsm = if cpsm == 0 { PSMCT32 } else if cpsm == 0xA { PSMCT16S } else { PSMCT16 };
        for i in 0..entries {
            let (x, y, bw) = if csm2 {
                // CSM2: a line of 16-bit colours at (COU*16, COV) in a CBW-wide buffer
                ((texclut >> 6 & 0x3F) as u32 * 16 + i, (texclut >> 12 & 0x3FF) as u32, (texclut & 0x3F) as u32)
            } else if eight {
                // CSM1: a 16x16 image, with entries 8-15 and 16-23 of every 32 swapped
                let j = (i & 0xE7) | ((i & 0x08) << 1) | ((i & 0x10) >> 1);
                (j % 16, j / 16, 1)
            } else {
                (i % 8, i / 8, 1)
            };
            let c = mem::read(&self.vram, if csm2 { PSMCT16 } else { cpsm }, cbp, bw, x, y);
            if cpsm == PSMCT32 && !csm2 {
                let at = if eight { i as usize } else { (csa & 15) * 16 + i as usize };
                self.clut[at] = c as u16;
                self.clut[at + 256] = (c >> 16) as u16;
            } else {
                let at = if eight { i as usize } else { csa * 16 + i as usize };
                self.clut[at & 511] = c as u16;
            }
        }
    }

    fn start_transfer(&mut self, dir: u64, b: u64, pos: u64, r: u64) {
        match dir {
            0 => {
                self.transfer = Transfer { active: true, x: 0, y: 0, acc: 0, nbits: 0 };
            }
            // local to local: copy the rectangle now
            2 => {
                let (sbp, sbw, spsm) = ((b & 0x3FFF) as u32, (b >> 16 & 0x3F) as u32, (b >> 24 & 0x3F) as u32);
                let (dbp, dbw, dpsm) = ((b >> 32 & 0x3FFF) as u32, (b >> 48 & 0x3F) as u32, (b >> 56 & 0x3F) as u32);
                let (sx, sy) = ((pos & 0x7FF) as u32, (pos >> 16 & 0x7FF) as u32);
                let (dx, dy) = ((pos >> 32 & 0x7FF) as u32, (pos >> 48 & 0x7FF) as u32);
                let (w, h) = ((r & 0xFFF) as u32, (r >> 32 & 0xFFF) as u32);
                for y in 0..h {
                    for x in 0..w {
                        let p = mem::read(&self.vram, spsm, sbp, sbw, sx + x, sy + y);
                        mem::write(&mut self.vram, dpsm, dbp, dbw, dx + x, dy + y, p);
                    }
                }
            }
            // local to host (VIF1 reading back) isn't there yet; 3 = off
            _ => self.transfer.active = false,
        }
    }

    fn image_data(&mut self, data: u128, bits: u32) {
        if !self.transfer.active { return; }
        let [b, pos, r] = self.trx;
        let (dbp, dbw, dpsm) = ((b >> 32 & 0x3FFF) as u32, (b >> 48 & 0x3F) as u32, (b >> 56 & 0x3F) as u32);
        let (dx, dy) = ((pos >> 32 & 0x7FF) as u32, (pos >> 48 & 0x7FF) as u32);
        let (w, h) = ((r & 0xFFF) as u32, (r >> 32 & 0xFFF) as u32);
        let bpp = mem::bits(dpsm);
        // feed 64 bits at a time so the accumulator never overflows
        for half in 0..bits / 64 {
            let t = &mut self.transfer;
            t.acc |= ((data >> (64 * half)) as u64 as u128) << t.nbits;
            t.nbits += 64;
            while self.transfer.nbits >= bpp {
                let t = &mut self.transfer;
                if t.y >= h || w == 0 { t.active = false; return; }
                let p = (t.acc & ((1u128 << bpp) - 1)) as u32;
                t.acc >>= bpp;
                t.nbits -= bpp;
                let (x, y) = (t.x, t.y);
                t.x += 1;
                if t.x >= w { t.x = 0; t.y += 1; }
                mem::write(&mut self.vram, dpsm, dbp, dbw, dx + x, dy + y, p);
            }
        }
        if self.transfer.y >= h { self.transfer.active = false; }
    }
}

/// How many commands go to the drawing thread at a time, and how many lots can be waiting.
/// Drawing comes in bursts: GTA III's movie and menus have up to about 150 lots waiting at
/// once, and with fewer allowed the EE would stop and wait for the drawing. (A lot of
/// primitives is about 70 KB, so this is at most about 70 MB.)
const BATCH: usize = 512;
const LOTS: usize = 1024;

/// The drawing thread: lots of commands go in; `done` counts the lots finished. If the
/// drawing panics (a bug in GS2), the thread stops and `failed` says what the panic said.
struct Worker {
    tx: Option<SyncSender<Vec<Cmd>>>,
    done: Arc<(Mutex<u64>, Condvar)>,
    failed: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

/// The GS's way to its memory: commands go in, in order; `raster` waits for them all and
/// hands the memory over.
pub struct RasterHandle {
    shared: Arc<Mutex<Raster>>,
    threaded: bool,
    pending: RefCell<Vec<Cmd>>,
    /// how much is waiting (a command, or a quadword of image data, counts 1)
    weight: Cell<usize>,
    worker: RefCell<Option<Worker>>,
    /// lots handed to the drawing thread so far
    sent: Cell<u64>,
}

impl RasterHandle {
    /// On a second thread unless `GS2_GS_THREAD=0`.
    pub fn new() -> RasterHandle {
        RasterHandle::with_thread(std::env::var("GS2_GS_THREAD").map_or(true, |v| v != "0"))
    }

    pub fn with_thread(threaded: bool) -> RasterHandle {
        RasterHandle {
            shared: Arc::new(Mutex::new(Raster::new())),
            threaded,
            pending: RefCell::new(Vec::new()),
            weight: Cell::new(0),
            worker: RefCell::new(None),
            sent: Cell::new(0),
        }
    }

    /// The memory, when there's no drawing thread (nothing else holds it, so no locking).
    fn inline(&mut self) -> &mut Raster {
        Arc::get_mut(&mut self.shared).expect("no drawing thread").get_mut().unwrap()
    }

    /// Hand a command over.
    pub(super) fn push(&mut self, cmd: Cmd) {
        if !self.threaded {
            self.inline().run(cmd);
            return;
        }
        self.pending.get_mut().push(cmd);
        self.weigh();
    }

    /// Hand image data over (`bits` of `data`), joining the image data before it when it can.
    pub(super) fn push_image(&mut self, data: u128, bits: u32) {
        if !self.threaded {
            self.inline().image_data(data, bits);
            return;
        }
        let p = self.pending.get_mut();
        match p.last_mut() {
            Some(Cmd::Image { bits: b, data: d }) if *b == bits => d.push(data),
            _ => p.push(Cmd::Image { bits, data: vec![data] }),
        }
        self.weigh();
    }

    fn weigh(&mut self) {
        self.weight.set(self.weight.get() + 1);
        if self.weight.get() >= BATCH { self.flush(); }
    }

    /// Send what's waiting to the drawing thread (starting it the first time).
    fn flush(&self) {
        let lot = std::mem::replace(&mut *self.pending.borrow_mut(), Vec::with_capacity(64));
        self.weight.set(0);
        if lot.is_empty() { return; }
        let mut w = self.worker.borrow_mut();
        let w = w.get_or_insert_with(|| {
            let (tx, rx) = sync_channel::<Vec<Cmd>>(LOTS);
            let done = Arc::new((Mutex::new(0u64), Condvar::new()));
            let failed = Arc::new(Mutex::new(None));
            let (shared, done2, failed2) = (self.shared.clone(), done.clone(), failed.clone());
            let thread = std::thread::Builder::new()
                .name("gs2 GS drawing".into())
                .spawn(move || {
                    // (around the whole loop, not each lot: nothing is added to the drawing)
                    let drew = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        while let Ok(lot) = rx.recv() {
                            {
                                let mut r = shared.lock().unwrap();
                                for cmd in lot { r.run(cmd); }
                            }
                            let (n, cv) = &*done2;
                            *n.lock().unwrap() += 1;
                            cv.notify_all();
                        }
                    }));
                    if let Err(p) = drew {
                        *failed2.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::rescue::panic_message(&*p));
                    }
                })
                .expect("couldn't start the GS drawing thread");
            Worker { tx: Some(tx), done, failed, thread: Some(thread) }
        });
        if w.tx.as_ref().unwrap().send(lot).is_err() { Self::stopped(w) }
        self.sent.set(self.sent.get() + 1);
    }

    /// The drawing thread has stopped (it panicked): panic here too, with what it said, so the
    /// bug shows up on the thread running the PS2 (where `gs2` catches it, saves the memory
    /// card and stops cleanly).
    fn stopped(w: &Worker) -> ! {
        let why = w.failed.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| "it didn't say why".into());
        panic!("the GS drawing thread stopped: {why}");
    }

    /// Wait until every command handed over so far is done, then look at (or change) the memory.
    pub fn raster(&self) -> MutexGuard<'_, Raster> {
        if self.threaded {
            self.flush();
            if let Some(w) = self.worker.borrow().as_ref() {
                let (n, cv) = &*w.done;
                let mut done = n.lock().unwrap();
                while *done < self.sent.get() {
                    done = cv.wait_timeout(done, Duration::from_millis(100)).unwrap().0;
                    if *done < self.sent.get() && w.thread.as_ref().is_some_and(|t| t.is_finished()) {
                        drop(done);
                        Self::stopped(w);
                    }
                }
            }
        }
        self.shared.lock().unwrap()
    }
}

impl Default for RasterHandle {
    fn default() -> Self { RasterHandle::new() }
}

impl Drop for RasterHandle {
    fn drop(&mut self) {
        if let Some(mut w) = self.worker.get_mut().take() {
            // no more lots: the thread finishes what it has and stops
            drop(w.tx.take());
            if let Some(t) = w.thread.take() { let _ = t.join(); }
        }
    }
}
