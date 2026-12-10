//! The CDVD drive: the disc drive and the "mechacon", the little controller that runs it (it
//! also keeps the clock and the console's settings).
//!
//! The IOP talks to it through byte registers at 0x1F402000:
//!
//! | Offset | Read | Write |
//! | --- | --- | --- |
//! | 0x04 | the last N command | start an N command |
//! | 0x05 | N command status (bit 6 ready, bit 7 busy) | an N command parameter byte |
//! | 0x06 | error (0 = none) | |
//! | 0x07 | | BREAK: stop the N command |
//! | 0x08 | I_STAT: why the drive interrupted (bit 0 data ready, bit 1 command done) | write 1s to clear |
//! | 0x0A | drive status (stop 0x00, spinning 0x02, reading 0x06, paused 0x0A, seeking 0x12) | |
//! | 0x0B | the same, "sticky": every state since S command 0x05 ORed together | |
//! | 0x0F | disc type (0 none, 0x12 PS2 CD, 0x14 PS2 DVD, ...) | |
//! | 0x20-0x24, 0x28-0x2C, 0x30-0x34 | the disc's key, in three blocks of 5 bytes | |
//! | 0x38 | which key blocks are there (bit n = block n) | |
//! | 0x3A | | DEC: unscramble the sectors read (bit 0 XOR with key byte 4, bit 1 rotate right by bits 4-6) |
//! | 0x16 | the last S command | start an S command |
//! | 0x17 | S command status (bit 6 = no result bytes left, bit 7 busy) | an S command parameter byte |
//! | 0x18 | the next result byte | |
//!
//! N commands ("normal": seek, read, ...) take time and interrupt (IOP IRQ 2) when they're done;
//! a read hands its sectors over one at a time to IOP DMA channel 3 (see `Bus::cdvd_dma`).
//! S commands ("system": the clock, the settings config areas, versions, ...) answer straight away.
//!
//! The EE can reach these registers too, at the same address (see `bus.rs`).
//!
//! The disc's key: before the BIOS's menu program (OSDSYS) starts a game it has the drive read
//! the disc's key (N command 0x0C), and it only starts the program SYSTEM.CNF names if the
//! name matches the one the key gives (see `disc_key`). The "PlayStation 2" logo program
//! (PS2LOGO) then reads the logo, which is stored scrambled in the disc's first 12 sectors, with
//! register 0x3A set to have the drive unscramble it (see `unscramble`).
//!
//! Sources: ps2tek's CDVD chapter (registers, N commands, the read/seek timing formula, the S
//! commands it lists), ps2sdk's public headers (the drive state values, disc types, interrupt
//! reasons) and the behaviour of the real BIOS and games running against this code. Where none
//! of those say, the choice is ours and is marked "(GS2's choice)".

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// IOP clocks per second.
const IOP_HZ: u64 = 36_864_000;
/// Bytes per second at the drive's top speeds (ps2tek): 24x CD and 4x DVD.
const CD_SPEED: u64 = 24 * 153_600;
const DVD_SPEED: u64 = 4 * 1_382_400;
/// A sector, as stored in an ISO image.
pub const SECTOR: usize = 2048;
/// Sectors cached per disc-image read (64 KB).
const CACHE_SECTORS: u32 = 32;

/// Drive status values (register 0x0A; ps2sdk's SCECdStat* values).
const STAT_STOP: u8 = 0x00;
const STAT_READ: u8 = 0x06;
const STAT_PAUSE: u8 = 0x0A;
const STAT_SEEK: u8 = 0x12;

/// Disc types (register 0x0F).
const TYPE_NONE: u8 = 0x00;
const TYPE_PS2_CD: u8 = 0x12;
const TYPE_PS2_DVD: u8 = 0x14;

/// I_STAT bits.
const INT_DATA_READY: u8 = 1 << 0;
const INT_COMPLETE: u8 = 1 << 1;

/// Register 0x38 once the key has been read: all three key blocks there (bit n = block n;
/// seen on the BIOS: its CDVDMAN reads 0x38 and then the blocks whose bits are set, bit 0 =
/// 0x20-0x24, bit 1 = 0x28-0x2C, bit 2 = 0x30-0x34).
const KEY_ALL_BLOCKS: u8 = 0b111;

/// The biggest a CD can be (80 minutes of 75 sectors a second); anything bigger is a DVD.
const CD_MAX_SECTORS: u64 = 80 * 60 * 75;

/// A disc image: a plain ISO file of 2048-byte sectors.
pub struct Disc {
    file: File,
    sectors: u32,
    /// the first sector in `cache`, and the sectors themselves
    cache_at: u32,
    cache: Vec<u8>,
}

impl Disc {
    pub fn open(path: &Path) -> std::io::Result<Disc> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        if len < 17 * SECTOR as u64 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "too small to be a disc image"));
        }
        Ok(Disc { file, sectors: (len / SECTOR as u64) as u32, cache_at: u32::MAX, cache: vec![] })
    }

    /// How many sectors the image has.
    pub fn sectors(&self) -> u32 { self.sectors }

    /// Is it a DVD (bigger than any CD)?
    pub fn is_dvd(&self) -> bool { self.sectors as u64 > CD_MAX_SECTORS }

    /// One sector's 2048 bytes (zeros past the end of the image).
    pub fn read(&mut self, lsn: u32) -> Vec<u8> {
        if lsn >= self.sectors { return vec![0; SECTOR]; }
        if !(self.cache_at..self.cache_at.saturating_add(CACHE_SECTORS)).contains(&lsn) {
            let first = lsn - lsn % CACHE_SECTORS;
            let count = CACHE_SECTORS.min(self.sectors - first);
            let mut buf = vec![0; count as usize * SECTOR];
            let ok = self.file.seek(SeekFrom::Start(first as u64 * SECTOR as u64)).is_ok() && self.file.read_exact(&mut buf).is_ok();
            if !ok { buf.fill(0); }
            self.cache_at = first;
            self.cache = buf;
        }
        let at = (lsn - self.cache_at) as usize * SECTOR;
        let mut out = self.cache[at..at + SECTOR].to_vec();
        out.resize(SECTOR, 0);
        out
    }
}

/// A read in progress.
struct Reading {
    lsn: u32,
    left: u32,
    /// bytes per sector handed to DMA
    block: usize,
    /// what each sector looks like: 2048 bytes, DVD (2064, with a header), CD raw (2328/2340)
    kind: BlockKind,
    /// clocks per sector
    per_sector: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BlockKind {
    Plain,
    Dvd,
    /// a CD sector with this many bytes before the user data (CD-ROM XA mode 2 layouts)
    Cd { before: usize, after: usize },
}

/// What happens when the current N command's timer runs out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pending {
    /// the command is done: interrupt with these I_STAT bits, and the drive goes to this state
    Done { int: u8, status: u8 },
    /// a read's seek has finished: start handing over sectors
    ReadSeekDone,
    /// the next sector of a read is ready
    Sector,
}

pub struct Cdvd {
    pub disc: Option<Disc>,
    /// sectors read and waiting for DMA channel 3
    pub buffer: VecDeque<u8>,
    /// how many sectors have been read
    pub sectors_read: u64,
    /// the drive wants to interrupt (IOP IRQ 2); the IOP side clears it
    pub irq: bool,

    clock: u64,
    ncmd: u8,
    nparams: Vec<u8>,
    nbusy: bool,
    pending: Option<(u64, Pending)>,
    reading: Option<Reading>,
    istat: u8,
    status: u8,
    sticky: u8,
    spinning: bool,
    /// where the head is
    pos: u32,

    scmd: u8,
    sparams: Vec<u8>,
    sresult: VecDeque<u8>,

    /// the clock: seconds since 2000-01-01 00:00:00, and the clocks since the last second
    rtc_secs: u64,
    rtc_clocks: u64,
    /// the settings EEPROM (its config areas: S commands 0x40-0x43)
    pub nvm: Vec<u16>,
    /// an open config area (S command 0x40): (writing, area, blocks left, next block)
    config: Option<(bool, u8, u8, usize)>,

    /// the disc's key (0x20-0x24, 0x28-0x2C, 0x30-0x34, see `disc_key`), and register 0x38:
    /// which of its blocks have been read (none until N command 0x0C)
    key: [u8; 15],
    key_state: u8,
    /// register 0x3A (see `unscramble`)
    dec: u8,

    /// other registers: written values read back
    other: [u8; 0x100],
    /// things GS2 doesn't know that the software did (the first few of each kind)
    pub notes: Vec<String>,
}

impl Default for Cdvd {
    fn default() -> Self { Cdvd::new() }
}

/// Days in each month.
fn month_days(year: u64, month: u64) -> u64 {
    match month {
        2 if year.is_multiple_of(4) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn bcd(v: u64) -> u8 { ((v / 10) << 4 | v % 10) as u8 }
fn from_bcd(b: u8) -> u64 { (b >> 4) as u64 * 10 + (b & 0xF) as u64 }

/// What S command 03:00 answers. ps2tek doesn't know what the bytes mean (it only quotes an
/// emulator's value, not used here). (GS2's choice: all zeros; the BIOS's OSDSYS and a game's
/// CDVDMAN read it and carry on.)
const MECHACON_VERSION: [u8; 4] = [0, 0, 0, 0];

/// The NVM's size in 16-bit words. (GS2's choice: room for the config areas below.)
const NVM_WORDS: usize = 512;
/// Where each config area (S command 0x40's area number) starts in the NVM, in words, and how
/// many 15-byte records (8 words each) it holds. (GS2's choice: the areas just have to be
/// separate and survive being written and read back.)
const CONFIG_AREAS: [(usize, usize); 3] = [(0x100, 4), (0x120, 2), (0x130, 2)];

/// What's in the NVM at power on: the words the BIOS's OSDSYS saved (in config area 1) after its
/// first-start setup with every choice left as it was (English, the time zone, time and date
/// formats it offers first). (Seen on the BIOS: with a blank NVM it starts with that setup
/// every time; with these words it goes straight to its menu, like a PS2 that's been set up.)
const SET_UP: [(usize, u16); 3] = [(0x128, 0x2130), (0x129, 0x0E81), (0x12F, 0xE000)];

impl Cdvd {
    pub fn new() -> Cdvd {
        Cdvd {
            disc: None,
            buffer: VecDeque::new(),
            sectors_read: 0,
            irq: false,
            clock: 0,
            ncmd: 0,
            nparams: vec![],
            nbusy: false,
            pending: None,
            reading: None,
            istat: 0,
            status: STAT_STOP,
            sticky: STAT_STOP,
            spinning: false,
            pos: 0,
            scmd: 0,
            sparams: vec![],
            sresult: VecDeque::new(),
            // GS2's choice: the clock starts at 2026-01-01 12:00:00, the same every run, so
            // runs are repeatable
            rtc_secs: Cdvd::seconds(2026, 1, 1, 12, 0, 0),
            rtc_clocks: 0,
            nvm: {
                let mut nvm = vec![0; NVM_WORDS];
                for (at, w) in SET_UP { nvm[at] = w; }
                nvm
            },
            config: None,
            key: [0; 15],
            key_state: 0,
            dec: 0,
            other: [0; 0x100],
            notes: vec![],
        }
    }

    /// Put a disc in the drive (the tray is always closed).
    pub fn insert(&mut self, mut disc: Disc) {
        self.key = crate::iso::boot_path(&mut disc).as_deref().and_then(disc_key).unwrap_or([0; 15]);
        self.key_state = 0;
        self.disc = Some(disc);
    }

    fn note(&mut self, what: String) {
        if self.notes.len() < 64 && !self.notes.contains(&what) { self.notes.push(what); }
    }

    // ---- the clock ---------------------------------------------------------------------------

    fn seconds(year: u64, month: u64, day: u64, hour: u64, min: u64, sec: u64) -> u64 {
        let mut days = 0;
        for y in 2000..year { days += if y.is_multiple_of(4) { 366 } else { 365 }; }
        for m in 1..month { days += month_days(year, m); }
        days += day - 1;
        ((days * 24 + hour) * 60 + min) * 60 + sec
    }

    /// The clock as (year since 2000, month, day, hour, minute, second).
    fn date(&self) -> (u64, u64, u64, u64, u64, u64) {
        let mut s = self.rtc_secs;
        let (sec, min, hour) = (s % 60, s / 60 % 60, s / 3600 % 24);
        s /= 86_400;
        let mut year = 2000;
        loop {
            let len = if year % 4 == 0 { 366 } else { 365 };
            if s < len { break; }
            s -= len;
            year += 1;
        }
        let mut month = 1;
        while s >= month_days(year, month) {
            s -= month_days(year, month);
            month += 1;
        }
        (year - 2000, month, s + 1, hour, min, sec)
    }

    // ---- registers ---------------------------------------------------------------------------

    pub fn read8(&mut self, addr: u32) -> u8 {
        match addr & 0xFF {
            0x04 => self.ncmd,
            0x05 => if self.nbusy { 0x80 } else { 0x40 },
            0x06 => 0,
            0x08 => self.istat,
            0x0A => self.status,
            0x0B => self.sticky,
            0x0F => self.disc_type(),
            0x20..=0x24 => self.key[(addr & 0xFF) as usize - 0x20],
            0x28..=0x2C => self.key[(addr & 0xFF) as usize - 0x28 + 5],
            0x30..=0x34 => self.key[(addr & 0xFF) as usize - 0x30 + 10],
            0x38 => self.key_state,
            0x3A => self.dec,
            0x16 => self.scmd,
            // bit 6: no result bytes waiting; never busy (S commands answer at once)
            0x17 => if self.sresult.is_empty() { 0x40 } else { 0x00 },
            0x18 => self.sresult.pop_front().unwrap_or(0),
            r => {
                self.note(format!("read register {r:#04x}"));
                self.other[r as usize]
            }
        }
    }

    pub fn write8(&mut self, addr: u32, v: u8) {
        match addr & 0xFF {
            0x04 => self.n_command(v),
            0x05 => if self.nparams.len() < 16 { self.nparams.push(v) },
            0x07 => self.break_command(),
            0x08 => {
                self.istat &= !v;
            }
            0x16 => self.s_command(v),
            0x3A => self.dec = v,
            0x17 => if self.sparams.len() < 16 { self.sparams.push(v) },
            r => {
                self.note(format!("wrote register {r:#04x} = {v:#04x}"));
                self.other[r as usize] = v;
            }
        }
    }

    fn disc_type(&self) -> u8 {
        match &self.disc {
            None => TYPE_NONE,
            Some(d) if d.is_dvd() => TYPE_PS2_DVD,
            Some(_) => TYPE_PS2_CD,
        }
    }

    fn set_status(&mut self, s: u8) {
        self.status = s;
        self.sticky |= s;
    }

    // ---- timing ------------------------------------------------------------------------------

    fn is_dvd(&self) -> bool { self.disc.as_ref().is_some_and(|d| d.is_dvd()) }

    /// Clocks to read one block of `bytes` (ps2tek: IOP clock x block size / read speed).
    fn sector_time(&self, bytes: usize) -> u64 {
        let speed = if self.is_dvd() { DVD_SPEED } else { CD_SPEED };
        (IOP_HZ * bytes as u64).div_ceil(speed)
    }

    /// Clocks to move the head to `lsn`, spinning up first if it isn't spinning (ps2tek: 333 ms
    /// to spin up; a short hop costs a sector's time per sector, a long one about 100 ms).
    /// (GS2's choice: up to 16 sectors is a short hop, up to 1/16 of the disc (or 4096 sectors
    /// on a CD) a "fast seek" of 30 ms.)
    fn seek_time(&mut self, lsn: u32, block: usize) -> u64 {
        let ms = |n: u64| IOP_HZ * n / 1000;
        let t = if !self.spinning {
            ms(333)
        } else {
            let delta = (lsn as i64 - self.pos as i64).unsigned_abs();
            let near = if self.is_dvd() { 16 } else { 8 };
            let fast = if self.is_dvd() { 0x2_0000 } else { 4096 };
            if delta <= near {
                self.sector_time(block) * delta.max(1)
            } else if delta <= fast {
                ms(30)
            } else {
                ms(100)
            }
        };
        self.spinning = true;
        self.pos = lsn;
        t
    }

    // ---- N commands --------------------------------------------------------------------------

    fn param32(&self, at: usize) -> u32 {
        let b = |i: usize| self.nparams.get(at + i).copied().unwrap_or(0) as u32;
        b(0) | b(1) << 8 | b(2) << 16 | b(3) << 24
    }

    fn finish_in(&mut self, clocks: u64, int: u8, status: u8) {
        self.pending = Some((self.clock + clocks.max(1), Pending::Done { int, status }));
    }

    fn n_command(&mut self, cmd: u8) {
        self.ncmd = cmd;
        self.nbusy = true;
        self.reading = None;
        let ms = |n: u64| IOP_HZ * n / 1000;
        // GS2's choice: a command that does nothing still takes a moment (0.1 ms)
        let quick = ms(1) / 10;
        let no_disc = self.disc.is_none();
        match cmd {
            // NOP, NOPsync
            0x00 | 0x01 => self.finish_in(quick, INT_COMPLETE, self.status),
            // Standby: spin up, go back to sector 0 and wait there
            0x02 => {
                if no_disc { self.finish_in(quick, INT_COMPLETE, STAT_STOP); } else {
                    let t = self.seek_time(0, SECTOR);
                    self.set_status(STAT_SEEK);
                    self.finish_in(t, INT_COMPLETE, STAT_PAUSE);
                }
            }
            // Stop: back to sector 0, spin down (ps2tek: about 166 ms)
            0x03 => {
                self.spinning = false;
                self.pos = 0;
                self.finish_in(ms(166), INT_COMPLETE, STAT_STOP);
            }
            // Pause
            0x04 => {
                let s = if self.spinning { STAT_PAUSE } else { STAT_STOP };
                self.finish_in(quick, INT_COMPLETE, s);
            }
            // Seek
            0x05 => {
                if no_disc { self.finish_in(quick, INT_COMPLETE, STAT_STOP); } else {
                    let lsn = self.param32(0);
                    let t = self.seek_time(lsn, SECTOR);
                    self.set_status(STAT_SEEK);
                    self.finish_in(t, INT_COMPLETE, STAT_PAUSE);
                }
            }
            // ReadCd (byte 10: 1 = 2328-byte sectors, 2 = 2340, else 2048), ReadCdDa (2352),
            // ReadDvd (2064-byte blocks)
            0x06 | 0x07 | 0x08 => {
                let (lsn, count) = (self.param32(0), self.param32(4));
                let kind = match cmd {
                    0x08 => BlockKind::Dvd,
                    0x07 => BlockKind::Cd { before: 0, after: 304 },
                    _ => match self.nparams.get(10).copied().unwrap_or(0) {
                        1 => BlockKind::Cd { before: 8, after: 272 },
                        2 => BlockKind::Cd { before: 20, after: 272 },
                        _ => BlockKind::Plain,
                    },
                };
                let block = match kind {
                    BlockKind::Plain => SECTOR,
                    BlockKind::Dvd => SECTOR + 16,
                    BlockKind::Cd { before, after } => before + SECTOR + after,
                };
                if no_disc || count == 0 {
                    self.finish_in(quick, INT_COMPLETE | INT_DATA_READY, self.status);
                    return;
                }
                let t = self.seek_time(lsn, block);
                self.set_status(STAT_SEEK);
                let per_sector = self.sector_time(block);
                self.reading = Some(Reading { lsn, left: count, block, kind, per_sector });
                self.pending = Some((self.clock + t, Pending::ReadSeekDone));
            }
            // Read the disc's key. Not in ps2tek; OSDSYS sends it (with the 7 parameter bytes
            // 00 00 00 4B 00 00 00) before it opens SYSTEM.CNF to start a game, then reads
            // register 0x38 and the key blocks it says are there. (GS2's choice: the key is
            // there once the command is done, for any disc whose SYSTEM.CNF names a program;
            // it takes as long as a NOP)
            0x0C => {
                if !no_disc && self.key != [0; 15] { self.key_state = KEY_ALL_BLOCKS; }
                self.finish_in(quick, INT_COMPLETE, self.status);
            }
            // GetToc: one 2064-byte block
            0x09 => {
                self.buffer.extend(self.toc());
                self.finish_in(ms(1), INT_COMPLETE | INT_DATA_READY, if self.spinning { STAT_PAUSE } else { STAT_STOP });
            }
            _ => {
                self.note(format!("N command {cmd:#04x} params {:02x?}", self.nparams));
                self.finish_in(quick, INT_COMPLETE, self.status);
            }
        }
        self.nparams.clear();
    }

    /// The table of contents, as GetToc gives it. No public document GS2 has describes its
    /// layout, so it's all zeros (a 2064-byte block) until software is seen to need more.
    fn toc(&self) -> Vec<u8> { vec![0u8; SECTOR + 16] }

    fn break_command(&mut self) {
        if self.nbusy {
            self.reading = None;
            self.finish_in(1, INT_COMPLETE, if self.spinning { STAT_PAUSE } else { STAT_STOP });
        }
    }

    /// One sector of the current read, as it goes to DMA.
    fn read_block(&mut self) -> Vec<u8> {
        let r = self.reading.as_ref().unwrap();
        let (lsn, kind) = (r.lsn, r.kind);
        let data = self.disc.as_mut().map_or(vec![0; SECTOR], |d| d.read(lsn));
        match kind {
            BlockKind::Plain => data,
            BlockKind::Dvd => {
                // ps2tek: volume number + 0x20, then the sector number + 0x30000 (big-endian,
                // 3 bytes), 8 zero bytes, the data, 4 zero bytes
                let n = lsn + 0x3_0000;
                let mut b = vec![0x20, (n >> 16) as u8, (n >> 8) as u8, n as u8];
                b.extend([0; 8]);
                b.extend(data);
                b.extend([0; 4]);
                b
            }
            BlockKind::Cd { before, after } => {
                let mut b = vec![0; before];
                if before >= 4 {
                    // the sector's address in minutes/seconds/frames (BCD), as on a raw CD
                    let a = lsn as u64 + 150;
                    let at = before - 4;
                    b[at] = bcd(a / 75 / 60);
                    b[at + 1] = bcd(a / 75 % 60);
                    b[at + 2] = bcd(a % 75);
                    b[at + 3] = 2;
                }
                b.extend(data);
                b.extend(vec![0; after]);
                b
            }
        }
    }

    /// Register 0x3A's unscrambling of a sector on its way to DMA. Watched on the BIOS: PS2LOGO
    /// sets 0x3A to 0x53, reads sectors 0-11 (the logo), then sets it back to 0. The disc's
    /// copy of the logo is mostly 0xF5 bytes (its black background) and 0x0A (its white
    /// letters); 0xF5 is exactly key byte 4 (which `disc_key` gives for GTA III's name, set by
    /// what OSDSYS checks, nothing else), and after XOR with it and a rotate right by 5 (bits
    /// 4-6 of 0x53) the logo's edges become smooth ramps of grey (the first non-black bytes,
    /// B6 11 90 50 B3 93 F2 D2 ..., turn into 1A 27 2B 2D 32 33 38 39 ...), which no other
    /// rotation gives. (GS2's choice, from that one value: bit 0 turns the XOR on, bit 1 the
    /// rotation by bits 4-6, the XOR first; ps2sdk's dev5_mmio_hwport.h names 0x3A "DEC" and
    /// says key byte 4 is "used as the XOR key when enabled in CDVDreg_DEC".)
    fn unscramble(&self, block: &mut [u8]) {
        if self.dec & 3 == 0 { return; }
        let (key, rot) = (if self.dec & 1 != 0 { self.key[4] } else { 0 }, if self.dec & 2 != 0 { (self.dec >> 4 & 7) as u32 } else { 0 });
        for b in block.iter_mut() { *b = (*b ^ key).rotate_right(rot); }
    }

    /// Let `clocks` IOP clocks pass.
    pub fn tick(&mut self, clocks: u64) {
        self.clock += clocks;
        self.rtc_clocks += clocks;
        while self.rtc_clocks >= IOP_HZ {
            self.rtc_clocks -= IOP_HZ;
            self.rtc_secs += 1;
        }
        while let Some((at, what)) = self.pending {
            if self.clock < at { break; }
            self.pending = None;
            match what {
                Pending::Done { int, status } => {
                    self.nbusy = false;
                    self.set_status(status);
                    self.istat |= int;
                    self.irq = true;
                }
                Pending::ReadSeekDone => {
                    self.set_status(STAT_READ);
                    let t = self.reading.as_ref().unwrap().per_sector;
                    self.pending = Some((at + t, Pending::Sector));
                }
                Pending::Sector => {
                    let mut block = self.read_block();
                    self.unscramble(&mut block);
                    debug_assert_eq!(block.len(), self.reading.as_ref().unwrap().block);
                    self.buffer.extend(block);
                    self.sectors_read += 1;
                    let r = self.reading.as_mut().unwrap();
                    r.lsn += 1;
                    r.left -= 1;
                    self.pos = r.lsn;
                    if r.left == 0 {
                        self.reading = None;
                        self.pending = Some((at, Pending::Done { int: INT_COMPLETE | INT_DATA_READY, status: STAT_PAUSE }));
                    } else {
                        self.pending = Some((at + r.per_sector, Pending::Sector));
                    }
                }
            }
        }
    }

    // ---- S commands --------------------------------------------------------------------------

    fn s_command(&mut self, cmd: u8) {
        self.scmd = cmd;
        self.sresult.clear();
        let p = std::mem::take(&mut self.sparams);
        let arg = |i: usize| p.get(i).copied().unwrap_or(0);
        let result: Vec<u8> = match cmd {
            // subcommands
            0x03 => match arg(0) {
                // the mechacon's version (4 bytes; ps2tek: what they mean is unknown)
                0x00 => MECHACON_VERSION.to_vec(),
                sub => {
                    self.note(format!("S command 03:{sub:02x} params {p:02x?}"));
                    vec![0]
                }
            },
            // UpdateStickyFlags
            0x05 => {
                self.sticky = self.status;
                vec![0]
            }
            // ReadRTC: 0, second, minute, hour, 0, day, month, year (BCD)
            0x08 => {
                let (y, mo, d, h, mi, s) = self.date();
                vec![0, bcd(s), bcd(mi), bcd(h), 0, bcd(d), bcd(mo), bcd(y)]
            }
            // WriteRTC: the same layout, in the parameters
            0x09 => {
                let year = 2000 + from_bcd(arg(7)).min(99);
                let month = from_bcd(arg(6)).clamp(1, 12);
                let day = from_bcd(arg(5)).clamp(1, month_days(year, month));
                self.rtc_secs = Cdvd::seconds(year, month, day, from_bcd(arg(3)) % 24, from_bcd(arg(2)) % 60, from_bcd(arg(1)) % 60);
                self.rtc_clocks = 0;
                vec![0]
            }
            // ForbidDVD (ps2tek names it, but gives no result of its own). (GS2's choice: 0; the
            // BIOS's OSDSYS asks for it once and carries on)
            0x15 => vec![0],
            // Not in ps2tek. OSDSYS sends it once with 4 parameters (01 0A 41 43). (GS2's
            // choice: 0, and OSDSYS carries on)
            0x1A => vec![0],
            // OpenConfig: read (0) or write (1), which area, how many records
            0x40 => {
                let area = arg(1);
                if (area as usize) < CONFIG_AREAS.len() {
                    self.config = Some((arg(0) != 0, area, arg(2), 0));
                    vec![0]
                } else {
                    self.config = None;
                    vec![1]
                }
            }
            // ReadConfig: the next record (15 bytes + 1)
            0x41 => self.config_block(None),
            // WriteConfig: the next record from the parameters
            0x42 => self.config_block(Some(&p)),
            // CloseConfig
            0x43 => {
                self.config = None;
                vec![0]
            }
            _ => {
                self.note(format!("S command {cmd:#04x} params {p:02x?}"));
                vec![0]
            }
        };
        self.sresult.extend(result);
    }

    /// Read or write the next 16-byte record of the open config area.
    fn config_block(&mut self, write: Option<&[u8]>) -> Vec<u8> {
        let Some((writing, area, left, next)) = self.config else { return vec![0x80; 16] };
        let (start, records) = CONFIG_AREAS[area as usize];
        if left == 0 || next >= records || writing != write.is_some() {
            return vec![0x80; 16];
        }
        let at = start + next * 8;
        let out = match write {
            Some(p) => {
                for i in 0..8 {
                    let lo = p.get(2 * i).copied().unwrap_or(0) as u16;
                    let hi = p.get(2 * i + 1).copied().unwrap_or(0) as u16;
                    self.nvm[at + i] = lo | hi << 8;
                }
                vec![0]
            }
            None => (0..8).flat_map(|i| self.nvm[at + i].to_le_bytes()).collect(),
        };
        self.config = Some((writing, area, left - 1, next + 1));
        out
    }
}

/// The key that names the program `boot` (SYSTEM.CNF's BOOT2, like "cdrom0:\SLUS_200.62;1").
///
/// A real disc's key comes from the disc itself, worked out by the drive, and nothing GS2 has
/// says how. What matters is what the BIOS does with it, and that was watched happening: OSDSYS
/// (SCPH-30001) gets the 15 key bytes k0-k14 (registers 0x20-0x24, 0x28-0x2C, 0x30-0x34, in that
/// order) and makes a name of 11 characters from them, "XXXX_NNN.NN":
///
/// - the four letters are 7 bits each, packed from k0 bit 7 up to k4 bit 2: letter 3 = k0 bit 7
///   + k1 bits 0-5, letter 2 = k1 bits 6-7 + k2 bits 0-4, letter 1 = k2 bits 5-7 + k3 bits
///   0-3, letter 0 = k3 bits 4-7 + k4 bits 0-2
/// - the five digits are the decimal digits of a 17-bit number: bits 0-4 from k4 bits 3-7,
///   bits 5-9 from k14 bits 3-7, bits 10-16 from k0 bits 0-6
///
/// and it starts the game only if that matches the name in BOOT2 after "cdrom0:\" (otherwise
/// it prints " !!! !!! !!! !!!" and starts itself again, which lands in its menu). This builds
/// the key the other way round, with every other bit 0. `None` if the name isn't of that form.
pub fn disc_key(boot: &str) -> Option<[u8; 15]> {
    let name = boot.rsplit(['\\', ':']).next()?.as_bytes();
    if name.len() < 11 || name[4] != b'_' || name[8] != b'.' { return None; }
    let letters = &name[..4];
    let digits = [name[5], name[6], name[7], name[9], name[10]];
    if !letters.iter().all(|&c| c < 0x80 && c != 0) || !digits.iter().all(u8::is_ascii_digit) { return None; }
    let n = digits.iter().fold(0u32, |n, &d| n * 10 + (d - b'0') as u32);
    let c = |i: usize| letters[i] as u32;
    let mut k = [0u8; 15];
    k[0] = ((c(3) & 1) << 7 | (n >> 10 & 0x7F)) as u8;
    k[1] = (c(3) >> 1 | (c(2) & 3) << 6) as u8;
    k[2] = (c(2) >> 2 | (c(1) & 7) << 5) as u8;
    k[3] = (c(1) >> 3 | (c(0) & 0xF) << 4) as u8;
    k[4] = (c(0) >> 4 | (n & 0x1F) << 3) as u8;
    k[14] = ((n >> 5 & 0x1F) << 3) as u8;
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u32 = 0x1F40_2000;

    fn image(sectors: u32) -> Disc {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("gs2-cdvd-test-{}-{n}", std::process::id()));
        let mut img = vec![0u8; sectors as usize * SECTOR];
        for s in 0..sectors as usize { img[s * SECTOR] = s as u8; img[s * SECTOR + 1] = 0xAB; }
        std::fs::write(&path, img).unwrap();
        let d = Disc::open(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        d
    }

    fn scmd(c: &mut Cdvd, cmd: u8, params: &[u8]) -> Vec<u8> {
        for &p in params { c.write8(BASE + 0x17, p); }
        c.write8(BASE + 0x16, cmd);
        let mut out = vec![];
        while c.read8(BASE + 0x17) & 0x40 == 0 { out.push(c.read8(BASE + 0x18)); }
        out
    }

    fn ncmd(c: &mut Cdvd, cmd: u8, params: &[u8]) {
        assert_eq!(c.read8(BASE + 5) & 0xC0, 0x40, "ready for a command");
        for &p in params { c.write8(BASE + 5, p); }
        c.write8(BASE + 4, cmd);
    }

    /// Run until the drive interrupts; how many clocks it took.
    fn wait(c: &mut Cdvd) -> u64 {
        let mut t = 0;
        while !c.irq {
            c.tick(1000);
            t += 1000;
            assert!(t < 100 * IOP_HZ, "never finished");
        }
        c.irq = false;
        t
    }

    /// What OSDSYS does with the key (watched on the BIOS, see `disc_key`), to check against.
    fn name_from_key(k: &[u8; 15]) -> String {
        let n = (k[4] as u32 >> 3) | (k[14] as u32 >> 3) << 5 | (k[0] as u32 & 0x7F) << 10;
        let letters = [
            k[3] >> 4 | (k[4] & 7) << 4,
            k[2] >> 5 | (k[3] & 0xF) << 3,
            k[1] >> 6 | (k[2] & 0x1F) << 2,
            k[0] >> 7 | (k[1] & 0x3F) << 1,
        ];
        let d: Vec<char> = (0..5).rev().map(|i| char::from(b'0' + (n / 10u32.pow(i) % 10) as u8)).collect();
        format!("{}_{}{}{}.{}{}", String::from_utf8_lossy(&letters), d[0], d[1], d[2], d[3], d[4])
    }

    #[test]
    fn the_key_names_the_boot_program() {
        // the bytes OSDSYS turned into "T\"\r\x04_668.88" in an experiment
        let k = [0x41, 0x42, 0x43, 0x44, 0x45, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x51, 0x52, 0x53, 0x54, 0x55];
        assert_eq!(name_from_key(&k), "T\"\r\u{4}_668.88");
        for name in ["SLUS_200.62", "SCES_500.51", "SLPM_999.99", "ABCD_000.00"] {
            let k = disc_key(&format!("cdrom0:\\{name};1")).unwrap();
            assert_eq!(name_from_key(&k), name);
        }
        assert_eq!(disc_key("cdrom0:\\GAME.ELF;1"), None);
    }

    #[test]
    fn the_key_is_there_after_n_command_0c() {
        let mut c = Cdvd::new();
        c.insert(image(20));
        c.key = disc_key("cdrom0:\\SLUS_200.62;1").unwrap();
        assert_eq!(c.read8(BASE + 0x38), 0, "not read yet");
        ncmd(&mut c, 0x0C, &[0, 0, 0, 0x4B, 0, 0, 0]);
        wait(&mut c);
        assert_eq!(c.read8(BASE + 0x38), 0b111);
        let regs = [0x20, 0x21, 0x22, 0x23, 0x24, 0x28, 0x29, 0x2A, 0x2B, 0x2C, 0x30, 0x31, 0x32, 0x33, 0x34];
        let got: Vec<u8> = regs.iter().map(|&r| c.read8(BASE + r)).collect();
        assert_eq!(got, c.key);
    }

    #[test]
    fn dec_unscrambles_the_logo_sectors() {
        let mut c = Cdvd::new();
        c.insert(image(20));
        c.key = disc_key("cdrom0:\\SLUS_200.62;1").unwrap();
        assert_eq!(c.key[4], 0xF5, "GTA III's key byte 4 is the logo's background byte");
        // bytes from GTA III's logo (sector 0, from byte 1071), as PS2LOGO gets them with 0x53
        let mut b = vec![0xF5, 0x0A, 0xB6, 0x11, 0x90, 0x50, 0xB3, 0x93, 0xF2, 0xD2];
        c.write8(BASE + 0x3A, 0x53);
        assert_eq!(c.read8(BASE + 0x3A), 0x53);
        c.unscramble(&mut b);
        assert_eq!(b, [0x00, 0xFF, 0x1A, 0x27, 0x2B, 0x2D, 0x32, 0x33, 0x38, 0x39]);
        // and with 0x3A at 0 a read hands over the sectors as they are
        c.write8(BASE + 0x3A, 0);
        ncmd(&mut c, 0x06, &[4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        wait(&mut c);
        assert_eq!((c.buffer[0], c.buffer[1]), (4, 0xAB));
        c.buffer.clear();
        c.write8(BASE + 0x3A, 0x53);
        ncmd(&mut c, 0x06, &[4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        wait(&mut c);
        assert_eq!((c.buffer[0], c.buffer[1]), ((4u8 ^ 0xF5).rotate_right(5), (0xABu8 ^ 0xF5).rotate_right(5)));
    }

    #[test]
    fn disc_type_by_size() {
        let mut c = Cdvd::new();
        assert_eq!(c.read8(BASE + 0x0F), 0);
        c.insert(image(20));
        assert_eq!(c.read8(BASE + 0x0F), TYPE_PS2_CD);
    }

    #[test]
    fn s_commands_answer_at_once() {
        let mut c = Cdvd::new();
        assert_eq!(c.read8(BASE + 0x17), 0x40, "nothing to read");
        assert_eq!(scmd(&mut c, 0x03, &[0]).len(), 4, "mechacon version");
        // the clock, in BCD: 2026-01-01 12:00:00, then a second later
        assert_eq!(scmd(&mut c, 0x08, &[]), [0, 0x00, 0x00, 0x12, 0, 0x01, 0x01, 0x26]);
        c.tick(IOP_HZ);
        assert_eq!(scmd(&mut c, 0x08, &[])[1], 0x01);
        // set it to New Year's Eve 2099, 23:59:59 and let it roll over into 2100 (no leap year
        // rule beyond 2099 matters: the year is two BCD digits)
        scmd(&mut c, 0x09, &[0, 0x59, 0x59, 0x23, 0, 0x28, 0x02, 0x24]);
        c.tick(IOP_HZ);
        assert_eq!(scmd(&mut c, 0x08, &[]), [0, 0x00, 0x00, 0x00, 0, 0x29, 0x02, 0x24], "2024 is a leap year");
    }

    #[test]
    fn config_records_are_written_and_read_back() {
        let mut c = Cdvd::new();
        assert_eq!(scmd(&mut c, 0x40, &[1, 1, 2]), [0]);
        let rec: Vec<u8> = (1..=16).collect();
        assert_eq!(scmd(&mut c, 0x42, &rec), [0]);
        assert_eq!(scmd(&mut c, 0x43, &[]), [0]);
        assert_eq!(scmd(&mut c, 0x40, &[0, 1, 1]), [0]);
        assert_eq!(scmd(&mut c, 0x41, &[]), rec);
        assert_eq!(scmd(&mut c, 0x41, &[]), vec![0x80; 16], "only one record asked for");
    }

    #[test]
    fn a_read_spins_up_then_takes_a_sectors_time_each() {
        let mut c = Cdvd::new();
        c.insert(image(64));
        ncmd(&mut c, 0x06, &[4, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0]);
        assert_eq!(c.read8(BASE + 5) & 0xC0, 0x80, "busy");
        let t = wait(&mut c);
        let spin = IOP_HZ * 333 / 1000;
        let sector = (IOP_HZ * 2048).div_ceil(CD_SPEED);
        assert!(t >= spin + 3 * sector && t < spin + 3 * sector + 2000, "{t}");
        assert_eq!(c.read8(BASE + 8), INT_COMPLETE | INT_DATA_READY);
        assert_eq!(c.read8(BASE + 0x0A), STAT_PAUSE);
        assert_eq!(c.buffer.len(), 3 * 2048);
        assert_eq!((c.buffer[0], c.buffer[2048], c.buffer[4096]), (4, 5, 6));
        assert_eq!(c.sectors_read, 3);
        c.write8(BASE + 8, INT_DATA_READY | INT_COMPLETE);
        assert_eq!(c.read8(BASE + 8), 0);
        // the sticky status saw the seek and the read; S command 0x05 brings it back in line
        assert_eq!(c.read8(BASE + 0x0B), STAT_SEEK | STAT_READ | STAT_PAUSE);
        scmd(&mut c, 0x05, &[]);
        assert_eq!(c.read8(BASE + 0x0B), STAT_PAUSE);
        // the next sector is right there: no spin-up this time
        c.buffer.clear();
        ncmd(&mut c, 0x06, &[7, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert!(wait(&mut c) < 3 * sector);
    }

    #[test]
    fn dvd_blocks_have_a_header() {
        let mut c = Cdvd::new();
        c.insert(image(64));
        ncmd(&mut c, 0x08, &[0x10, 0, 0, 0, 1, 0, 0, 0]);
        wait(&mut c);
        let b: Vec<u8> = c.buffer.iter().copied().collect();
        assert_eq!(b.len(), 2064);
        assert_eq!(&b[0..4], &[0x20, 0x03, 0x00, 0x10]);
        assert_eq!(&b[12..14], &[0x10, 0xAB]);
    }
}
