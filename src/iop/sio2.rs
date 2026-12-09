//! SIO2: the IOP's serial port for controllers, memory cards, the multitap and the IR remote.
//!
//! Each of the two ports has a controller and a memory card on it, side by side; the first byte
//! of a command says which it's for (0x01 controller, 0x81 memory card, 0x21 multitap, 0x61
//! infrared). A DualShock 2 is plugged into the first controller port (see `pad.rs`); memory
//! cards go in `memcards` (see `memcard.rs`).
//! A transfer runs each command in SEND3 in turn: its bytes go from FIFOIN to the device on
//! its port, and the device's answer goes into FIFOOUT. Where nothing answers, the bytes are
//! all 0xFF (nothing drives the line); RECV1 says "not connected" when nothing answered at
//! all. Transfers finish at once.
//!
//! Registers (ps2tek):
//!
//! | Address | Name | What it is |
//! | --- | --- | --- |
//! | 0x1F808200 | SEND3 | up to 16 commands. Bit 0 = port, bits 18-24 = length in bytes |
//! | 0x1F808240 | SEND1/SEND2 | per-port settings |
//! | 0x1F808260 | FIFOIN | bytes going out (the SIO2in DMA channel, 11, writes here) |
//! | 0x1F808264 | FIFOOUT | bytes that came back (the SIO2out DMA channel, 12, reads here) |
//! | 0x1F808268 | CTRL | bit 0 = start the transfer (it runs once its bytes are all in), bits 2-3 = reset the FIFOs (when not starting) |
//! | 0x1F80826C | RECV1 | after a transfer: 0x1D100 = nothing there, 0x1100 = something there |
//! | 0x1F808270 | RECV2 | always 0xF |
//! | 0x1F808274 | RECV3 | unknown |
//! | 0x1F808280 | ISTAT | interrupt flags: the driver reads them and writes them back |
//!
//! A finished transfer raises IRQ 17.

use super::memcard::Memcard;
use super::pad::Pad;
use std::collections::VecDeque;

/// RECV1 when there's nothing plugged into the port.
pub const RECV1_NOTHING: u32 = 0x1_D100;
/// RECV1 when the device answered.
pub const RECV1_CONNECTED: u32 = 0x1100;

pub struct Sio2 {
    pub send3: [u32; 16],
    pub send12: [u32; 8],
    pub ctrl: u32,
    pub recv1: u32,
    pub recv2: u32,
    pub recv3: u32,
    pub istat: u32,
    pub fifo_in: VecDeque<u8>,
    pub fifo_out: VecDeque<u8>,
    /// a transfer was started and has finished: the IRQ needs raising and SIO2out DMA can run
    pub finished: bool,
    /// how many transfers ran
    pub transfers: u64,
    /// the controllers in ports 0 and 1
    pub pads: [Option<Pad>; 2],
    /// the memory cards in slots 1 and 2
    pub memcards: [Option<Memcard>; 2],
    /// the last few commands (SEND3, the bytes sent), for looking at
    pub recent: VecDeque<(u32, Vec<u8>)>,
    /// started, and waiting for the bytes to send (SIO2in DMA brings them after the start)
    pending: bool,
    /// when SIO2in DMA brings the bytes, each command gets a whole DMA block of them (its
    /// bytes, then padding), and its answer is padded to a block too: the block size in
    /// bytes (0 = the bytes were written one at a time)
    pub dma_block: usize,
}

impl Default for Sio2 {
    fn default() -> Self {
        Sio2 {
            send3: [0; 16],
            send12: [0; 8],
            ctrl: 0,
            recv1: 0,
            recv2: 0,
            recv3: 0,
            istat: 0,
            fifo_in: VecDeque::new(),
            fifo_out: VecDeque::new(),
            finished: false,
            transfers: 0,
            pads: [Some(Pad::new()), None],
            memcards: [None, None],
            recent: VecDeque::new(),
            pending: false,
            dma_block: 0,
        }
    }
}

impl Sio2 {
    pub fn owns(addr: u32) -> bool { (0x1F80_8200..=0x1F80_8283).contains(&addr) }

    pub fn read(&mut self, addr: u32) -> u32 {
        match addr {
            0x1F80_8200..=0x1F80_823F => self.send3[((addr - 0x1F80_8200) >> 2) as usize],
            0x1F80_8240..=0x1F80_825F => self.send12[((addr - 0x1F80_8240) >> 2) as usize],
            0x1F80_8264 => self.fifo_out.pop_front().unwrap_or(0xFF) as u32,
            0x1F80_8268 => self.ctrl,
            0x1F80_826C => self.recv1,
            0x1F80_8270 => self.recv2,
            0x1F80_8274 => self.recv3,
            0x1F80_8280 => self.istat,
            _ => 0,
        }
    }

    pub fn write(&mut self, addr: u32, value: u32) {
        match addr {
            0x1F80_8200..=0x1F80_823F => self.send3[((addr - 0x1F80_8200) >> 2) as usize] = value,
            0x1F80_8240..=0x1F80_825F => self.send12[((addr - 0x1F80_8240) >> 2) as usize] = value,
            0x1F80_8260 => {
                self.fifo_in.push_back(value as u8);
                self.try_transfer();
            }
            0x1F80_8268 => {
                // the driver resets the FIFOs (bits 2-3) before it fills them; the write that
                // starts the transfer (bit 0) has those bits too, but they don't empty
                // what's already been sent in by then
                if value & 1 == 0 && value & 0xC != 0 {
                    self.fifo_in.clear();
                    self.fifo_out.clear();
                    self.dma_block = 0;
                }
                self.ctrl = value & !1;
                if value & 1 != 0 {
                    self.pending = true;
                    self.try_transfer();
                }
            }
            // writing the flags back clears them
            0x1F80_8280 => self.istat &= !value,
            _ => {}
        }
    }

    /// If a transfer was started and all its bytes are here, run it.
    pub fn try_transfer(&mut self) {
        if !self.pending { return; }
        let need: usize = self.send3.iter().take_while(|&&c| c != 0).map(|&c| self.dma_block.max(((c >> 18) & 0x1FF) as usize)).sum();
        if self.fifo_in.len() < need { return; }
        self.pending = false;
        self.transfer();
    }

    /// Run the commands in SEND3.
    fn transfer(&mut self) {
        self.transfers += 1;
        // RECV1 says whether anything answered: the pad driver polls both ports in one
        // transfer, and a PS2 with one controller (in port 1) and nothing in port 2 works, so an
        // empty port's command doesn't make the whole transfer "not connected"
        let mut connected = false;
        for cmd in self.send3 {
            if cmd == 0 { break; }
            let port = (cmd & 1) as usize;
            let len = (cmd >> 18) & 0x1FF;
            let out: Vec<u8> = (0..len).map(|_| self.fifo_in.pop_front().unwrap_or(0)).collect();
            // (a DMA block's padding)
            for _ in len as usize..self.dma_block { self.fifo_in.pop_front(); }
            if self.recent.len() == 16 { self.recent.pop_front(); }
            self.recent.push_back((cmd, out.clone()));
            let answer = match out.first() {
                Some(0x01) => self.pads[port].as_mut().and_then(|p| p.exchange(&out)),
                Some(0x81) => self.memcards[port].as_mut().and_then(|c| c.exchange(&out)),
                _ => None,
            };
            match answer {
                Some(a) => {
                    connected = true;
                    self.fifo_out.extend(a);
                }
                None => {
                    // nothing there: the line stays high
                    self.fifo_out.extend(std::iter::repeat_n(0xFF, len as usize));
                }
            }
            for _ in len as usize..self.dma_block { self.fifo_out.push_back(0); }
        }
        self.recv1 = if connected { RECV1_CONNECTED } else { RECV1_NOTHING };
        self.recv2 = 0xF;
        self.recv3 = 0;
        self.istat |= 1;
        self.finished = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transfer_with_nothing_plugged_in() {
        let mut s = Sio2::default();
        s.write(0x1F80_8268, 0x3BC | 0xC);
        s.pads[0] = None;
        // one 5-byte command to the controller in port 0
        s.write(0x1F80_8200, (5 << 18) | (5 << 8));
        for b in [0x01, 0x42, 0, 0, 0] { s.write(0x1F80_8260, b); }
        s.write(0x1F80_8268, 0x3BD);
        assert!(s.finished);
        assert_eq!(s.read(0x1F80_8268) & 1, 0, "the start bit doesn't stay on");
        assert_eq!(s.read(0x1F80_826C), RECV1_NOTHING);
        assert_ne!(s.read(0x1F80_826C) & 0xF000, 0x1000, "a memory card driver sees no card");
        let reply: Vec<u32> = (0..5).map(|_| s.read(0x1F80_8264)).collect();
        assert_eq!(reply, [0xFF; 5]);
        assert!(s.fifo_in.is_empty());
    }

    #[test]
    fn the_pad_in_port_0_answers_and_a_memory_card_slot_doesnt() {
        let mut s = Sio2::default();
        s.pads[0].as_mut().unwrap().buttons = super::super::pad::START;
        s.write(0x1F80_8200, (5 << 18) | (5 << 8));
        for b in [0x01, 0x42, 0, 0, 0] { s.write(0x1F80_8260, b); }
        s.write(0x1F80_8268, 1);
        assert_eq!(s.read(0x1F80_826C), RECV1_CONNECTED);
        let reply: Vec<u32> = (0..5).map(|_| s.read(0x1F80_8264)).collect();
        assert_eq!(reply, [0xFF, 0x41, 0x5A, 0xF7, 0xFF]);
        // a multitap check on port 0 gets nothing back, nor does the empty card slot
        for (port, first) in [(0, 0x21), (2, 0x81)] {
            s.write(0x1F80_8200, (3 << 18) | port);
            for b in [first, 0x12, 0] { s.write(0x1F80_8260, b); }
            s.write(0x1F80_8268, 1);
            assert_eq!(s.read(0x1F80_826C), RECV1_NOTHING);
            assert_eq!((0..3).map(|_| s.read(0x1F80_8264)).collect::<Vec<_>>(), [0xFF; 3]);
        }
    }

    #[test]
    fn with_dma_each_command_takes_and_answers_a_whole_block() {
        let mut s = Sio2::default();
        s.dma_block = 8;
        s.write(0x1F80_8200, (5 << 18) | (5 << 8));
        s.write(0x1F80_8204, (5 << 18) | (5 << 8) | 1);
        s.write(0x1F80_8268, 1);
        for b in [0x01, 0x42, 0, 0, 0, 0xEE, 0xEE, 0xEE, 0x01, 0x42, 0, 0, 0, 0xEE, 0xEE] { s.write(0x1F80_8260, b); }
        assert!(!s.finished, "waits for the second block's last byte");
        s.write(0x1F80_8260, 0xEE);
        assert!(s.finished);
        let out: Vec<u32> = (0..16).map(|_| s.read(0x1F80_8264)).collect();
        assert_eq!(&out[..8], &[0xFF, 0x41, 0x5A, 0xFF, 0xFF, 0, 0, 0]);
        assert_eq!(&out[8..13], &[0xFF; 5], "nothing in port 1");
    }

    #[test]
    fn one_pad_answering_in_a_two_port_transfer_counts_as_connected() {
        // OSDSYS's pad driver polls port 1 and port 2 in one transfer; with only port 1's pad
        // there, it must still see it (or it never configures the pad)
        let mut s = Sio2::default();
        s.write(0x1F80_8200, (5 << 18) | (5 << 8));
        s.write(0x1F80_8204, (5 << 18) | (5 << 8) | 1);
        for _ in 0..2 { for b in [0x01, 0x42, 0, 0, 0] { s.write(0x1F80_8260, b); } }
        s.write(0x1F80_8268, 1);
        assert_eq!(s.read(0x1F80_826C), RECV1_CONNECTED);
        let reply: Vec<u32> = (0..10).map(|_| s.read(0x1F80_8264)).collect();
        assert_eq!(&reply[..3], [0xFF, 0x41, 0x5A]);
        assert_eq!(&reply[5..], [0xFF; 5], "the empty port");
    }
}
