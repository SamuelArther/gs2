//! SIO2: the IOP's serial port for controllers, memory cards, the multitap and the IR remote.
//!
//! GS2 doesn't have controllers or memory cards yet, so this is SIO2 with nothing plugged in:
//! every transfer finishes straight away, the answer bytes are all 0xFF (nothing drives the
//! line), and RECV1 says "not connected". That's enough for the drivers to carry on instead of
//! waiting forever for a transfer that never ends.
//!
//! Registers (ps2tek):
//!
//! | Address | Name | What it is |
//! | --- | --- | --- |
//! | 0x1F808200 | SEND3 | up to 16 commands. Bits 0-1 = port, bits 18-24 = length in bytes |
//! | 0x1F808240 | SEND1/SEND2 | per-port settings |
//! | 0x1F808260 | FIFOIN | bytes going out (the SIO2in DMA channel, 11, writes here) |
//! | 0x1F808264 | FIFOOUT | bytes that came back (the SIO2out DMA channel, 12, reads here) |
//! | 0x1F808268 | CTRL | bit 0 = start the transfer, bits 2-3 = reset |
//! | 0x1F80826C | RECV1 | after a transfer: 0x1D100 = nothing there, 0x1100 = something there |
//! | 0x1F808270 | RECV2 | always 0xF |
//! | 0x1F808274 | RECV3 | unknown |
//! | 0x1F808280 | ISTAT | interrupt flags: the driver reads them and writes them back |
//!
//! A finished transfer raises IRQ 17.

use std::collections::VecDeque;

/// RECV1 when there's nothing plugged into the port.
pub const RECV1_NOTHING: u32 = 0x1_D100;

#[derive(Default)]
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
            0x1F80_8260 => self.fifo_in.push_back(value as u8),
            0x1F80_8268 => {
                if value & 0xC != 0 {
                    self.fifo_in.clear();
                    self.fifo_out.clear();
                }
                self.ctrl = value & !1;
                if value & 1 != 0 { self.transfer(); }
            }
            // writing the flags back clears them
            0x1F80_8280 => self.istat &= !value,
            _ => {}
        }
    }

    /// Run the commands in SEND3 with nothing plugged in.
    fn transfer(&mut self) {
        self.transfers += 1;
        for cmd in self.send3 {
            if cmd == 0 { break; }
            let len = (cmd >> 18) & 0x7F;
            // what went out is gone, and what comes back is all 1s
            for _ in 0..len {
                self.fifo_in.pop_front();
                self.fifo_out.push_back(0xFF);
            }
        }
        self.recv1 = RECV1_NOTHING;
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
}
