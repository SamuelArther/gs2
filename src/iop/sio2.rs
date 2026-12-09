//! SIO2: the PS2's serial port for the controllers and memory cards (two ports, each with a
//! controller and a memory card slot behind it).
//!
//! The IOP queues up to 16 commands in SEND3 (each: which port, and how many bytes it is),
//! puts the bytes to send in the FIFO (byte writes to 0x1F808260, or DMA channel 11), and sets
//! CTRL bit 0. SIO2 then sends each command to its port and keeps what came back in the out
//! FIFO (byte reads from 0x1F808264, or DMA channel 12), says in RECV1 whether anything
//! answered, and interrupts (IOP IRQ 17).
//!
//! | Address | Register |
//! | --- | --- |
//! | 0x1F808200-23F | SEND3: per command, bits 0-1 the port, bits 18-24 its length in bytes |
//! | 0x1F808240-25F | SEND1/SEND2 (port settings: kept, not used) |
//! | 0x1F808260 | FIFO in (bytes to send) |
//! | 0x1F808264 | FIFO out (bytes that came back) |
//! | 0x1F808268 | CTRL: bit 0 start, bits 2-3 reset |
//! | 0x1F80826C | RECV1: 0x1100 = it answered, 0x1D100 = nothing there |
//! | 0x1F808270 | RECV2 (always 0xF) |
//! | 0x1F808274 | RECV3 |
//! | 0x1F808280 | interrupt status: read it and write the value back to clear it |
//!
//! The first byte of a command says who it's for: 0x01 a controller, 0x81 a memory card (0x21
//! a multitap, 0x61 infrared: nothing of those in GS2). Sources: ps2tek's SIO2 chapter and
//! ps2sdk's register layout; the rest (marked "GS2's choice") was checked against the real
//! BIOS's drivers running on it.

use super::memcard::Memcard;
use super::pad::Pad;
use std::collections::VecDeque;

const BASE: u32 = 0x1F80_8200;
/// RECV1 after a transfer something answered, and after one nothing did (ps2tek).
pub const RECV1_CONNECTED: u32 = 0x1100;
pub const RECV1_NOTHING: u32 = 0x1_D100;

pub struct Sio2 {
    pub send3: [u32; 16],
    pub send12: [u32; 8],
    pub ctrl: u32,
    pub recv1: u32,
    pub recv3: u32,
    pub istat: u32,
    other: [u32; 2],
    /// bytes waiting to be sent, and bytes that came back
    pub fifo_in: VecDeque<u8>,
    pub fifo_out: VecDeque<u8>,
    /// SIO2in's DMA block size in bytes, when its DMA brought the bytes (0 = they came one at a
    /// time): each command's bytes then start on a block of their own, and so do its answer's
    pub dma_block: usize,
    /// CTRL bit 0 was set and the transfer is waiting for its bytes
    started: bool,
    /// a transfer just finished (the IOP side raises IRQ 17 and clears this)
    pub finished: bool,
    /// how many transfers there have been
    pub transfers: u64,
    /// what's plugged into ports 1 and 2
    pub pads: [Option<Pad>; 2],
    pub memcards: [Option<Memcard>; 2],
    /// print each transfer (for finding out what software does)
    pub trace: bool,
}

impl Default for Sio2 {
    fn default() -> Self { Sio2::new() }
}

impl Sio2 {
    /// A DualShock 2 in port 1, nothing else.
    pub fn new() -> Sio2 {
        Sio2 {
            send3: [0; 16],
            send12: [0; 8],
            ctrl: 0,
            recv1: RECV1_NOTHING,
            recv3: 0,
            istat: 0,
            other: [0; 2],
            fifo_in: VecDeque::new(),
            fifo_out: VecDeque::new(),
            dma_block: 0,
            started: false,
            finished: false,
            transfers: 0,
            pads: [Some(Pad::new()), None],
            memcards: [None, None],
            trace: false,
        }
    }

    /// Is this one of SIO2's registers?
    pub fn owns(addr: u32) -> bool { (BASE..BASE + 0x100).contains(&addr) }

    pub fn read(&mut self, addr: u32) -> u32 {
        match addr - BASE {
            o @ 0x00..=0x3F => self.send3[(o / 4) as usize],
            o @ 0x40..=0x5F => self.send12[((o - 0x40) / 4) as usize],
            0x64 => self.fifo_out.pop_front().unwrap_or(0) as u32,
            0x68 => self.ctrl,
            0x6C => self.recv1,
            0x70 => 0xF,
            0x74 => self.recv3,
            0x78 => self.other[0],
            0x7C => self.other[1],
            0x80 => self.istat,
            _ => 0,
        }
    }

    pub fn write(&mut self, addr: u32, v: u32) {
        match addr - BASE {
            o @ 0x00..=0x3F => self.send3[(o / 4) as usize] = v,
            o @ 0x40..=0x5F => self.send12[((o - 0x40) / 4) as usize] = v,
            0x60 => {
                self.fifo_in.push_back(v as u8);
                self.dma_block = 0;
                self.try_transfer();
            }
            0x68 => {
                // bits 2-3: reset, ready for a new transfer. The drivers keep those bits set in
                // CTRL and start a transfer with CTRL | 1 (ps2tek: "Write CTRL | 0Ch", later
                // "Write CTRL | 01h"), so with bit 0 set they don't reset
                if v & 0xC != 0 && v & 1 == 0 {
                    self.fifo_in.clear();
                    self.fifo_out.clear();
                    self.started = false;
                    self.dma_block = 0;
                }
                self.ctrl = v & !1;
                if v & 1 != 0 {
                    self.started = true;
                    self.try_transfer();
                }
            }
            0x78 => self.other[0] = v,
            0x7C => self.other[1] = v,
            0x80 => self.istat &= !v,
            _ => {}
        }
    }

    /// The commands queued in SEND3, as (port, length).
    fn commands(&self) -> Vec<(usize, usize)> {
        self.send3.iter().take_while(|&&s| s != 0).map(|&s| ((s & 3) as usize, ((s >> 18) & 0x7F) as usize)).collect()
    }

    /// How many FIFO bytes a command of `len` bytes takes up (a whole number of DMA blocks when
    /// DMA brought them).
    fn padded(&self, len: usize) -> usize {
        if self.dma_block == 0 { len } else { len.div_ceil(self.dma_block).max(1) * self.dma_block }
    }

    /// Run the transfer if it was started and all its bytes are here.
    pub fn try_transfer(&mut self) {
        if !self.started { return; }
        let cmds = self.commands();
        let need: usize = cmds.iter().map(|&(_, n)| self.padded(n)).sum();
        if self.fifo_in.len() < need { return; }
        self.started = false;
        let mut answered = false;
        let mut silent = false;
        for &(port, len) in &cmds {
            let mut bytes: Vec<u8> = self.fifo_in.drain(..len.min(self.fifo_in.len())).collect();
            let pad = self.padded(len) - len;
            self.fifo_in.drain(..pad.min(self.fifo_in.len()));
            bytes.resize(len, 0);
            let reply = self.exchange(port, &bytes);
            if self.trace {
                println!("[sio2] port {port} sent {bytes:02x?}\n[sio2]        got  {:02x?}", reply.as_deref().unwrap_or(&[]));
            }
            match &reply {
                Some(_) => answered = true,
                None => silent = true,
            }
            let mut out = reply.unwrap_or_else(|| vec![0xFF; len]);
            out.resize(self.padded(len), 0);
            self.fifo_out.extend(out);
        }
        // (GS2's choice, from watching the BIOS: its pad driver polls both ports in one
        // transfer, and takes "nothing there" as meaning neither has a pad; so the transfer
        // says "connected" when anything answered)
        let _ = silent;
        self.recv1 = if answered { RECV1_CONNECTED } else { RECV1_NOTHING };
        self.istat |= 1;
        self.transfers += 1;
        self.finished = true;
    }

    /// One command to whatever is plugged into `port`; None if nothing answers.
    fn exchange(&mut self, port: usize, bytes: &[u8]) -> Option<Vec<u8>> {
        // (GS2's choice, from watching the BIOS: its drivers send controller commands on
        // ports 0 and 1 and memory card commands on ports 2 and 3, so bit 0 is the slot, and
        // the peripheral byte says which device in it)
        let port = port & 1;
        match bytes.first() {
            Some(0x01) => self.pads[port].as_mut()?.exchange(bytes),
            Some(0x81) => self.memcards[port].as_mut()?.exchange(bytes),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(s: &mut Sio2, cmds: &[(u32, &[u8])]) -> Vec<u8> {
        s.write(0x1F80_8268, 0xC);
        for (i, (port, b)) in cmds.iter().enumerate() {
            s.write(0x1F80_8200 + 4 * i as u32, port | (b.len() as u32) << 18 | (b.len() as u32) << 8);
            for &x in b.iter() { s.write(0x1F80_8260, x as u32); }
        }
        s.write(0x1F80_8200 + 4 * cmds.len() as u32, 0);
        s.write(0x1F80_8268, 1);
        assert!(std::mem::take(&mut s.finished));
        let mut out = vec![];
        while !s.fifo_out.is_empty() { out.push(s.read(0x1F80_8264) as u8); }
        out
    }

    #[test]
    fn the_pad_in_port_1_answers() {
        let mut s = Sio2::new();
        s.pads[0].as_mut().unwrap().buttons = crate::iop::pad::START;
        let r = send(&mut s, &[(0, &[0x01, 0x42, 0, 0, 0])]);
        assert_eq!(r, [0xFF, 0x41, 0x5A, 0xF7, 0xFF]);
        assert_eq!(s.read(0x1F80_826C), RECV1_CONNECTED);
        assert_eq!(s.transfers, 1);
        // reading the interrupt status and writing it back clears it
        let st = s.read(0x1F80_8280);
        assert_ne!(st, 0);
        s.write(0x1F80_8280, st);
        assert_eq!(s.read(0x1F80_8280), 0);
    }

    #[test]
    fn nothing_in_port_2_or_on_a_multitap() {
        let mut s = Sio2::new();
        let r = send(&mut s, &[(1, &[0x01, 0x42, 0, 0, 0])]);
        assert_eq!(r, [0xFF; 5]);
        assert_eq!(s.read(0x1F80_826C), RECV1_NOTHING);
        send(&mut s, &[(0, &[0x21, 0x12, 0, 0])]);
        assert_eq!(s.recv1, RECV1_NOTHING, "no multitap");
        send(&mut s, &[(0, &[0x81, 0x11, 0, 0])]);
        assert_eq!(s.recv1, RECV1_NOTHING, "no memory card");
    }

    #[test]
    fn a_transfer_waits_for_its_bytes() {
        let mut s = Sio2::new();
        s.write(0x1F80_8200, 3 << 18);
        s.write(0x1F80_8268, 1);
        assert!(!s.finished);
        s.write(0x1F80_8260, 0x01);
        s.write(0x1F80_8260, 0x42);
        assert!(!s.finished);
        s.write(0x1F80_8260, 0x00);
        assert!(s.finished);
        assert_eq!(s.fifo_out.len(), 3);
    }

    #[test]
    fn with_dma_blocks_each_command_starts_a_block() {
        let mut s = Sio2::new();
        s.write(0x1F80_8268, 0xC);
        s.write(0x1F80_8200, 5 << 18);
        s.write(0x1F80_8204, 1 | 5 << 18);
        s.dma_block = 8;
        s.fifo_in.extend([0x01, 0x42, 0, 0, 0, 9, 9, 9, 0x01, 0x42, 0, 0, 0, 9, 9, 9]);
        s.write(0x1F80_8268, 1);
        assert!(s.finished);
        let out: Vec<u8> = s.fifo_out.iter().copied().collect();
        assert_eq!(out.len(), 16);
        assert_eq!(&out[0..3], &[0xFF, 0x41, 0x5A]);
        assert_eq!(&out[8..13], &[0xFF; 5]);
        assert!(s.fifo_in.is_empty());
    }
}
