//! The CDVD drive: the disc drive, and the "mechacon" chip that runs it (and keeps the clock,
//! the settings memory and the region checks). The IOP talks to it through byte-wide registers
//! at 0x1F40_2000 (ps2tek's "CDVD Drive" section):
//!
//! | Offset | Read | Write |
//! | --- | --- | --- |
//! | 0x04 | the current N command | start an N command |
//! | 0x05 | N status: bit 6 ready, bit 7 busy | an N command parameter (sent before the command) |
//! | 0x06 | error (0 = none) | |
//! | 0x07 | | BREAK: stop the N command |
//! | 0x08 | I_STAT: bit 0 data ready, bit 1 command done, 2 power button, 3 disc ejected | write 1s to clear |
//! | 0x0A | drive status: bit 0 tray open, 1 spinning, 2 reading, 3 paused, 4 seeking, 5 error | |
//! | 0x0B | the same, "sticky" (bits stay set until S command 0x05) | |
//! | 0x0F | disc type: 0x00 none, 0x12 PS2 CD, 0x14 PS2 DVD, ... | |
//! | 0x16 | the current S command | run an S command |
//! | 0x17 | S status: bit 6 = no answer waiting, bit 7 = busy | an S command parameter |
//! | 0x18 | the next byte of the S command's answer | |
//!
//! **N commands** take time and end with IOP interrupt 2: 0x00/0x01 NOP, 0x02 Standby, 0x03
//! Stop, 0x04 Pause, 0x05 Seek, 0x06 ReadCd, 0x07 ReadCdDa, 0x08 ReadDvd, 0x09 GetToc.
//! A read seeks (spinning up first if the disc is stopped), then reads one sector after
//! another at the disc's speed into the drive's buffer, where IOP DMA channel 3 collects them.
//! Timing (ps2tek): a sector takes IOP_CLOCK x block size / read speed (DVD at 4x: 4 x
//! 1,382,400 bytes a second; CD at 24x: 24 x 153,600); spinning up takes 333 ms; a short hop
//! is as long as reading the sectors in between, a medium one 30 ms, a long one 100 ms.
//!
//! **S commands** answer at once, a byte at a time from 0x18. Each takes a known number of
//! parameter bytes and gives a known number of answer bytes (the first is usually a status,
//! 0 = fine). Settings live in the mechacon's 1 KB EEPROM ("NVM"), which GS2 starts with US
//! English defaults and the console's model name, as a real console leaves the factory.
//!
//! The disc is an ISO image: 2048-byte sectors, sector N at N x 2048 in the file.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// The IOP's clock, for disc timing.
const IOP_CLOCK: u64 = 36_864_000;

/// How long things take, in IOP clocks.
const SPIN_UP: u64 = IOP_CLOCK / 3; // 333 ms
const FAST_SEEK: u64 = IOP_CLOCK * 30 / 1000; // 30 ms
const FULL_SEEK: u64 = IOP_CLOCK / 10; // 100 ms
const COMMAND: u64 = 2000; // a command that doesn't move anything

/// Sectors the drive can hold that DMA hasn't collected yet.
const BUFFER_SECTORS: usize = 16;

/// I_STAT bits
const DATA_READY: u8 = 1 << 0;
const COMMAND_DONE: u8 = 1 << 1;

/// Drive status bits
const TRAY_OPEN: u8 = 1 << 0;
const SPINNING: u8 = 1 << 1;
const READING: u8 = 1 << 2;
const PAUSED: u8 = 1 << 3;
const SEEKING: u8 = 1 << 4;

/// Where the settings are in the EEPROM (BIOSes before v1.70): three blocks of 16-byte
/// records, the console's model name and its i.LINK ID.
const NVM_CONFIG: [usize; 3] = [0x280, 0x300, 0x200];
const NVM_CONFIG_BLOCKS: [usize; 3] = [4, 2, 7];
const NVM_MODEL: usize = 0x1A0;
const NVM_ILINK_ID: usize = 0x1C0;

/// A disc image.
pub struct Disc {
    file: File,
    /// how many 2048-byte sectors
    pub sectors: u32,
    /// a DVD (more than a CD holds) or a CD
    pub dvd: bool,
}

impl Disc {
    pub fn open(path: &std::path::Path) -> std::io::Result<Disc> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let sectors = (len / 2048) as u32;
        // a CD holds at most about 800 MB
        Ok(Disc { file, sectors, dvd: len > 900 * 1024 * 1024 })
    }

    /// The 2048 bytes of sector `lsn` (zeros past the end).
    pub fn read(&mut self, lsn: u32) -> [u8; 2048] {
        let mut b = [0u8; 2048];
        if lsn < self.sectors && self.file.seek(SeekFrom::Start(lsn as u64 * 2048)).is_ok() {
            let _ = self.file.read_exact(&mut b);
        }
        b
    }
}

/// What the N command is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    /// waiting, then finishing the command
    Finish,
    /// seeking (and maybe spinning up), then reading
    Seek,
    /// reading sectors
    Read,
}

pub struct Cdvd {
    pub disc: Option<Disc>,
    ncmd: u8,
    nparams: Vec<u8>,
    phase: Phase,
    /// IOP clocks until the current phase's next step
    wait: u64,
    pub istat: u8,
    status: u8,
    sticky: u8,
    error: u8,
    scmd: u8,
    sparams: Vec<u8>,
    sresult: VecDeque<u8>,
    /// where the head is, and what's left of the current read
    pub sector: u32,
    read_left: u32,
    block: usize,
    /// sector data waiting for DMA channel 3
    pub buffer: VecDeque<u8>,
    /// the settings EEPROM, and what OpenConfig set up
    pub nvm: Vec<u8>,
    config: (bool, usize, usize, usize),
    /// the clock: seconds since 2000-01-01 00:00 (Japan time), plus a fraction in IOP clocks
    rtc_seconds: u64,
    rtc_clocks: u64,
    /// the interrupt line to the IOP (IRQ 2)
    pub irq: bool,
    /// sectors read, for reports and tests
    pub sectors_read: u64,
    /// S commands GS2 doesn't know (logged once each)
    pub unknown: Vec<u8>,
}

impl Default for Cdvd {
    fn default() -> Self { Cdvd::new() }
}

impl Cdvd {
    pub fn new() -> Cdvd {
        let mut nvm = vec![0u8; 1024];
        // US English, as a new US console would have (config block 1, second record)
        nvm[NVM_CONFIG[1] + 0x10..NVM_CONFIG[1] + 0x20]
            .copy_from_slice(&[0x30, 0x21, 0, 0, 0, 0x70, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x41]);
        nvm[NVM_MODEL..NVM_MODEL + 10].copy_from_slice(b"SCPH-30001");
        nvm[NVM_ILINK_ID..NVM_ILINK_ID + 8].copy_from_slice(&[0x00, 0xAC, 0xFF, 0xFF, 0xFF, 0xFF, 0xB9, 0x86]);
        Cdvd {
            disc: None,
            ncmd: 0,
            nparams: Vec::new(),
            phase: Phase::Idle,
            wait: 0,
            istat: 0,
            status: PAUSED,
            sticky: PAUSED,
            error: 0,
            scmd: 0,
            sparams: Vec::new(),
            sresult: VecDeque::new(),
            sector: 0,
            read_left: 0,
            block: 2048,
            buffer: VecDeque::new(),
            nvm,
            config: (false, 0, 0, 0),
            // 2026-12-01 12:00:00
            rtc_seconds: days_from_2000(2026, 12, 1) * 86400 + 12 * 3600,
            rtc_clocks: 0,
            irq: false,
            sectors_read: 0,
            unknown: Vec::new(),
        }
    }

    pub fn insert(&mut self, disc: Disc) {
        self.disc = Some(disc);
        self.status = PAUSED;
        self.sticky |= self.status;
    }

    /// 0x0F: what kind of disc is in.
    fn disc_type(&self) -> u8 {
        match &self.disc {
            None => 0x00,
            Some(d) if d.dvd => 0x14,
            Some(_) => 0x12,
        }
    }

    fn set_status(&mut self, s: u8) {
        self.status = s;
        self.sticky |= s;
    }

    // ---- registers ---------------------------------------------------------------------

    pub fn read8(&mut self, offset: u32) -> u8 {
        match offset & 0xFF {
            0x04 => self.ncmd,
            0x05 => {
                let busy = self.phase != Phase::Idle;
                ((!busy as u8) << 6) | ((busy as u8) << 7)
            }
            0x06 => self.error,
            0x08 => self.istat,
            0x0A => self.status,
            0x0B => self.sticky,
            0x0F => self.disc_type(),
            0x16 => self.scmd,
            0x17 => (self.sresult.is_empty() as u8) << 6,
            0x18 => self.sresult.pop_front().unwrap_or(0),
            _ => 0,
        }
    }

    pub fn write8(&mut self, offset: u32, v: u8) {
        match offset & 0xFF {
            0x04 => self.n_command(v),
            0x05 => if self.nparams.len() < 16 { self.nparams.push(v) },
            0x07 => {
                // BREAK: stop what the N command is doing, and say it's done
                if self.phase != Phase::Idle {
                    self.read_left = 0;
                    self.phase = Phase::Finish;
                    self.wait = COMMAND;
                }
            }
            0x08 => self.istat &= !v,
            0x16 => self.s_command(v),
            0x17 => if self.sparams.len() < 16 { self.sparams.push(v) },
            _ => {}
        }
    }

    // ---- N commands --------------------------------------------------------------------

    fn param32(&self, at: usize) -> u32 {
        (0..4).fold(0, |v, i| v | (*self.nparams.get(at + i).unwrap_or(&0) as u32) << (8 * i))
    }

    /// IOP clocks per sector at this block size.
    fn sector_time(&self) -> u64 {
        let dvd = self.disc.as_ref().is_some_and(|d| d.dvd);
        let speed = if dvd { 4 * 1_382_400 } else { 24 * 153_600 };
        IOP_CLOCK * self.block as u64 / speed
    }

    /// How long getting the head to `target` takes.
    fn seek_time(&self, target: u32) -> u64 {
        if self.status & SPINNING == 0 { return SPIN_UP; }
        let delta = target.abs_diff(self.sector) as u64;
        let dvd = self.disc.as_ref().is_some_and(|d| d.dvd);
        let (contiguous, fast) = if dvd { (16, 14764) } else { (8, 4371) };
        if delta <= contiguous { (self.sector_time() * delta).max(COMMAND) } else if delta < fast { FAST_SEEK } else { FULL_SEEK }
    }

    fn n_command(&mut self, cmd: u8) {
        self.ncmd = cmd;
        self.error = 0;
        match cmd {
            // Standby: spin up (if needed) and go to sector 0
            0x02 => {
                self.wait = self.seek_time(0);
                self.sector = 0;
                self.phase = Phase::Finish;
                self.set_status(SPINNING | PAUSED);
            }
            // Stop: the disc stops spinning
            0x03 => {
                self.wait = IOP_CLOCK / 6;
                self.sector = 0;
                self.phase = Phase::Finish;
                self.set_status(0);
            }
            0x04 => {
                self.wait = COMMAND;
                self.phase = Phase::Finish;
                self.set_status((self.status & SPINNING) | PAUSED);
            }
            // Seek
            0x05 => {
                let target = self.param32(0);
                self.wait = self.seek_time(target);
                self.sector = target;
                self.phase = Phase::Finish;
                self.set_status(SPINNING | SEEKING);
            }
            // ReadCd / ReadCdDa / ReadDvd: params 0-3 = first sector, 4-7 = how many,
            // (ReadCd) 10 = block size: 1 = 2328, 2 = 2340, else 2048
            0x06..=0x08 => {
                let first = self.param32(0);
                self.read_left = self.param32(4);
                self.block = match cmd {
                    0x08 => 2064,
                    0x07 => 2352,
                    _ => match self.nparams.get(10) { Some(1) => 2328, Some(2) => 2340, _ => 2048 },
                };
                self.wait = self.seek_time(first);
                self.sector = first;
                self.buffer.clear();
                self.phase = if self.disc.is_some() { Phase::Seek } else { Phase::Finish };
                if self.disc.is_none() { self.error = 0x01; }
                self.set_status(SPINNING | SEEKING);
            }
            // GetToc: one 2064-byte block about the disc's layout
            0x09 => {
                self.toc();
                self.wait = COMMAND;
                self.phase = Phase::Finish;
            }
            // NOP, NopSync and anything else: just finish
            _ => {
                self.wait = COMMAND;
                self.phase = Phase::Finish;
            }
        }
        self.nparams.clear();
    }

    /// GetToc for a single-layer DVD: the DVD's "physical format" information (layer type,
    /// where the data area starts and ends), padded to a 2064-byte block.
    fn toc(&mut self) {
        let mut t = vec![0u8; 2064];
        let sectors = self.disc.as_ref().map_or(0, |d| d.sectors);
        // book type DVD-ROM, 120 mm disc, one layer, data from PSN 0x30000
        t[0] = 0x04;
        t[1] = 0x02;
        t[2] = 0xF2;
        t[4] = 0x86;
        t[5] = 0x72;
        let start = 0x30000u32;
        let end = start + sectors.saturating_sub(1);
        t[17] = 0x03;
        t[21..24].copy_from_slice(&start.to_be_bytes()[1..]);
        t[25..28].copy_from_slice(&end.to_be_bytes()[1..]);
        self.buffer.extend(t);
    }

    /// Let `clocks` IOP clocks pass.
    pub fn tick(&mut self, clocks: u64) {
        self.rtc_clocks += clocks;
        if self.rtc_clocks >= IOP_CLOCK {
            self.rtc_seconds += self.rtc_clocks / IOP_CLOCK;
            self.rtc_clocks %= IOP_CLOCK;
        }
        let mut left = clocks;
        while self.phase != Phase::Idle {
            if self.wait > left {
                self.wait -= left;
                return;
            }
            left -= self.wait;
            self.wait = 0;
            match self.phase {
                Phase::Finish => self.finish(),
                Phase::Seek => {
                    self.set_status(SPINNING | READING);
                    self.phase = Phase::Read;
                    self.wait = self.sector_time();
                }
                Phase::Read => {
                    if self.read_left == 0 {
                        // done once DMA has collected everything
                        if self.buffer.is_empty() { self.finish(); }
                        return;
                    }
                    // a full buffer waits for DMA
                    if self.buffer.len() >= BUFFER_SECTORS * self.block { return; }
                    self.read_sector();
                    self.read_left -= 1;
                    // the next sector (or, after the last, done as soon as DMA has it all)
                    self.wait = if self.read_left > 0 { self.sector_time() } else { 0 };
                }
                Phase::Idle => {}
            }
        }
    }

    fn read_sector(&mut self) {
        let lsn = self.sector;
        let Some(disc) = self.disc.as_mut() else { return };
        let data = disc.read(lsn);
        match self.block {
            2064 => {
                // ReadDvd: a 12-byte header (layer + 0x20, the physical sector number
                // big-endian), the data, 4 more bytes
                let psn = lsn + 0x30000;
                self.buffer.extend([0x20, (psn >> 16) as u8, (psn >> 8) as u8, psn as u8, 0, 0, 0, 0, 0, 0, 0, 0]);
                self.buffer.extend(data);
                self.buffer.extend([0; 4]);
            }
            n => {
                self.buffer.extend(data);
                self.buffer.extend(std::iter::repeat_n(0, n.saturating_sub(2048)));
            }
        }
        self.sector += 1;
        self.sectors_read += 1;
    }

    fn finish(&mut self) {
        self.phase = Phase::Idle;
        let reading = matches!(self.ncmd, 0x06..=0x08);
        self.istat |= COMMAND_DONE | if reading { DATA_READY } else { 0 };
        if self.status & (SEEKING | READING) != 0 { self.set_status(SPINNING | PAUSED); }
        self.irq = true;
    }

    // ---- S commands --------------------------------------------------------------------

    fn s_command(&mut self, cmd: u8) {
        self.scmd = cmd;
        let p = std::mem::take(&mut self.sparams);
        let p = |i: usize| *p.get(i).unwrap_or(&0);
        let mut r: Vec<u8> = match cmd {
            // ReadSubQ: the CD's subchannel position (nothing useful on a DVD)
            0x02 => vec![0; 11],
            0x03 => match p(0) {
                // the mechacon's version
                0x00 => vec![0x03, 0x06, 0x02, 0x00],
                // tray check
                0x30 => vec![self.status, if self.status & TRAY_OPEN != 0 { 8 } else { 0 }],
                0x44 => vec![0],
                // console ID
                0x45 => { let mut v = vec![0]; v.extend_from_slice(&self.nvm[0x1C8..0x1D0]); v }
                // the date the mechacon's firmware was made (BCD: year, month, day, hour, min)
                0xFD => vec![0, 0x00, 0x07, 0x27, 0x00, 0x00],
                // temperature
                0xEF => vec![0, 0x0F, 0x05],
                _ => { self.note_unknown(cmd); vec![0] }
            },
            // UpdateStickyFlags: start watching for changes again
            0x05 => { self.sticky = self.status; vec![0] }
            // TrayCtrl: GS2's tray stays shut
            0x06 => vec![0],
            // ReadRTC: status, seconds, minutes, hours, 0, day, month, year (BCD)
            0x08 => {
                let (y, mo, d, h, mi, s) = self.rtc();
                vec![0, bcd(s), bcd(mi), bcd(h), 0, bcd(d), bcd(mo), bcd(y % 100)]
            }
            // WriteRTC
            0x09 => {
                let (s, mi, h, d, mo, y) = (unbcd(p(1)), unbcd(p(2)), unbcd(p(3)), unbcd(p(5)), unbcd(p(6)), unbcd(p(7)));
                self.rtc_seconds = days_from_2000(2000 + y as u64, mo as u64, d as u64) * 86400 + h as u64 * 3600 + mi as u64 * 60 + s as u64;
                vec![0]
            }
            // ReadNVM: params = word address (big-endian); answer = status, high byte, low byte
            0x0A => {
                let a = ((p(0) as usize) << 8 | p(1) as usize) * 2;
                if a < 1024 { vec![0, self.nvm[a + 1], self.nvm[a]] } else { vec![0xFF] }
            }
            // WriteNVM: address, then the word (high byte first)
            0x0B => {
                let a = ((p(0) as usize) << 8 | p(1) as usize) * 2;
                if a < 1024 { self.nvm[a + 1] = p(2); self.nvm[a] = p(3); vec![0] } else { vec![0xFF] }
            }
            // PowerOff
            0x0F => vec![0],
            // ReadILinkID
            0x12 => { let mut v = vec![0]; v.extend_from_slice(&self.nvm[NVM_ILINK_ID..NVM_ILINK_ID + 8]); v }
            0x13 | 0x14 | 0x16 | 0x18 | 0x1B | 0x1C | 0x24 | 0x29 | 0x31 | 0x38 | 0x3E => vec![0],
            // ForbidDVDP
            0x15 => vec![5],
            // ReadModelNumber
            0x17 => { let mut v = vec![0]; v.extend_from_slice(&self.nvm[NVM_MODEL..NVM_MODEL + 8]); v }
            // BootCertify: the BIOS shows the mechacon its ROM version; 1 = fine
            0x1A => vec![1],
            // Remote2Read: no remote control
            0x1E => vec![0; 5],
            0x20 => vec![0, 1, 0],
            // ReadWakeUpTime
            0x22 => vec![0; 10],
            0x32 => vec![0, 0],
            // ReadMAC
            0x37 => vec![0; 9],
            // OpenConfig: read (0) or write (1), which block, how many records
            0x40 => {
                let area = (p(1) as usize).min(2);
                self.config = (p(0) == 1, area, (p(2) as usize).min(NVM_CONFIG_BLOCKS[area]), 0);
                vec![0]
            }
            // ReadConfig: the next 16-byte record
            0x41 => {
                let (write, area, count, at) = self.config;
                if write || at >= count { vec![0; 16] } else {
                    self.config.3 += 1;
                    let a = NVM_CONFIG[area] + at * 16;
                    self.nvm[a..a + 16].to_vec()
                }
            }
            // WriteConfig
            0x42 => {
                let (write, area, count, at) = self.config;
                if write && at < count {
                    let a = NVM_CONFIG[area] + at * 16;
                    for i in 0..16 { self.nvm[a + i] = p(i); }
                    self.config.3 += 1;
                }
                vec![0]
            }
            // CloseConfig
            0x43 => { self.config = (false, 0, 0, 0); vec![0] }
            _ => { self.note_unknown(cmd); vec![0] }
        };
        self.sresult = r.drain(..).collect();
    }

    fn note_unknown(&mut self, cmd: u8) {
        if !self.unknown.contains(&cmd) { self.unknown.push(cmd); }
    }

    /// The clock as (year, month, day, hours, minutes, seconds).
    fn rtc(&self) -> (u64, u64, u64, u64, u64, u64) {
        let (days, secs) = (self.rtc_seconds / 86400, self.rtc_seconds % 86400);
        let (y, m, d) = date_from_days(days);
        (y, m, d, secs / 3600, secs / 60 % 60, secs % 60)
    }
}

fn bcd(v: u64) -> u8 { ((v / 10) << 4 | v % 10) as u8 }
fn unbcd(v: u8) -> u8 { (v >> 4) * 10 + (v & 0xF) }

fn leap(y: u64) -> bool { y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400)) }

fn month_days(y: u64, m: u64) -> u64 {
    match m { 2 => if leap(y) { 29 } else { 28 }, 4 | 6 | 9 | 11 => 30, _ => 31 }
}

/// Days from 2000-01-01 to the date.
fn days_from_2000(y: u64, m: u64, d: u64) -> u64 {
    let years: u64 = (2000..y).map(|y| if leap(y) { 366 } else { 365 }).sum();
    let months: u64 = (1..m.clamp(1, 12)).map(|m| month_days(y, m)).sum();
    years + months + d.max(1) - 1
}

fn date_from_days(mut days: u64) -> (u64, u64, u64) {
    let mut y = 2000;
    while days >= if leap(y) { 366 } else { 365 } {
        days -= if leap(y) { 366 } else { 365 };
        y += 1;
    }
    let mut m = 1;
    while days >= month_days(y, m) {
        days -= month_days(y, m);
        m += 1;
    }
    (y, m, days + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(c: &mut Cdvd, cmd: u8, params: &[u8]) -> Vec<u8> {
        for &p in params { c.write8(0x17, p); }
        c.write8(0x16, cmd);
        let mut out = vec![];
        while c.read8(0x17) & 0x40 == 0 { out.push(c.read8(0x18)); }
        out
    }

    /// A little "disc": sector n is filled with n's low byte.
    fn disc(sectors: u32, dvd: bool) -> Disc {
        let dir = std::env::temp_dir().join(format!("gs2-cdvd-test-{}-{sectors}", std::process::id()));
        let data: Vec<u8> = (0..sectors).flat_map(|n| [n as u8; 2048]).collect();
        std::fs::write(&dir, data).unwrap();
        let mut d = Disc::open(&dir).unwrap();
        d.dvd = dvd;
        d
    }

    #[test]
    fn s_commands_answer_a_byte_at_a_time() {
        let mut c = Cdvd::new();
        assert_eq!(c.read8(0x17) & 0xC0, 0x40, "nothing waiting, not busy");
        assert_eq!(s(&mut c, 0x03, &[0x00]), [0x03, 0x06, 0x02, 0x00], "mechacon version");
        assert_eq!(s(&mut c, 0x1A, &[1, 0x10, b'A', b'C']), [1], "boot certify");
        assert_eq!(s(&mut c, 0x15, &[]), [5]);
        assert_eq!(c.read8(0x16), 0x15);
    }

    #[test]
    fn the_rtc_counts_in_bcd() {
        let mut c = Cdvd::new();
        s(&mut c, 0x09, &[0, 0x58, 0x59, 0x23, 0, 0x31, 0x12, 0x26]);
        assert_eq!(s(&mut c, 0x08, &[]), [0, 0x58, 0x59, 0x23, 0, 0x31, 0x12, 0x26]);
        c.tick(IOP_CLOCK * 2);
        assert_eq!(s(&mut c, 0x08, &[]), [0, 0x00, 0x00, 0x00, 0, 0x01, 0x01, 0x27], "new year");
    }

    #[test]
    fn nvm_words_and_config_records() {
        let mut c = Cdvd::new();
        s(&mut c, 0x0B, &[0x00, 0x10, 0xAB, 0xCD]);
        assert_eq!(s(&mut c, 0x0A, &[0x00, 0x10]), [0, 0xAB, 0xCD]);
        assert_eq!(&c.nvm[0x20..0x22], &[0xCD, 0xAB]);
        // read config block 1 (the language record is the second one)
        assert_eq!(s(&mut c, 0x40, &[0, 1, 2]), [0]);
        let first = s(&mut c, 0x41, &[]);
        let second = s(&mut c, 0x41, &[]);
        assert_eq!(first.len(), 16);
        assert_eq!(second[0], 0x30);
        assert_eq!(second[15], 0x41);
        assert_eq!(s(&mut c, 0x41, &[]), [0; 16], "only 2 records were opened");
        assert_eq!(s(&mut c, 0x43, &[]), [0]);
        assert_eq!(s(&mut c, 0x17, &[0]), b"\0SCPH-300");
    }

    #[test]
    fn reading_spins_up_then_takes_a_sector_time_each() {
        let mut c = Cdvd::new();
        c.insert(disc(40, true));
        assert_eq!(c.read8(0x0F), 0x14, "a PS2 DVD");
        // ReadDvd sector 5, 3 sectors
        for p in [5, 0, 0, 0, 3, 0, 0, 0] { c.write8(0x05, p); }
        c.write8(0x04, 0x08);
        assert_eq!(c.read8(0x05) & 0xC0, 0x80, "busy");
        c.tick(SPIN_UP - 1);
        assert!(c.buffer.is_empty());
        c.tick(1);
        let per = IOP_CLOCK * 2064 / (4 * 1_382_400);
        c.tick(per);
        assert_eq!(c.buffer.len(), 2064, "one sector after spinning up and reading it");
        assert_eq!(&c.buffer.iter().take(4).copied().collect::<Vec<_>>(), &[0x20, 0x03, 0x00, 0x05], "ReadDvd's header");
        assert_eq!(c.buffer[12], 5);
        c.tick(per * 2);
        assert_eq!(c.buffer.len(), 3 * 2064);
        c.tick(per);
        assert!(!c.irq, "not done until the data's collected");
        c.buffer.clear();
        c.tick(1);
        assert!(c.irq);
        assert_eq!(c.istat, 3);
        assert_eq!(c.read8(0x05) & 0xC0, 0x40, "ready");
        assert_eq!(c.read8(0x0A), SPINNING | PAUSED);
        c.write8(0x08, 3);
        assert_eq!(c.istat, 0);
        // now it's spinning, a read nearby is quick
        for p in [8, 0, 0, 0, 1, 0, 0, 0] { c.write8(0x05, p); }
        c.write8(0x04, 0x06);
        c.tick(COMMAND + IOP_CLOCK * 2048 / (4 * 1_382_400));
        assert_eq!(c.buffer.len(), 2048);
        assert_eq!(c.buffer[0], 8);
    }

    #[test]
    fn s_command_0x05_resets_the_sticky_status() {
        let mut c = Cdvd::new();
        c.insert(disc(4, true));
        c.write8(0x04, 0x02); // standby: spins up
        c.tick(SPIN_UP + 1);
        c.write8(0x04, 0x03); // stop
        c.tick(IOP_CLOCK);
        assert_eq!(c.read8(0x0A), 0);
        assert_ne!(c.read8(0x0B) & SPINNING, 0, "sticky remembers it spun");
        s(&mut c, 0x05, &[]);
        assert_eq!(c.read8(0x0B), 0);
    }

    #[test]
    fn dma_channel_3_carries_sectors_into_iop_ram_and_irq_2_says_done() {
        let mut p = crate::ps2::Ps2::new(vec![0; 4 << 20]);
        p.bus.iop_io.cdvd.insert(disc(8, false));
        let io = &mut p.bus.iop_io;
        io.dma.dmacen = 1;
        io.dma.dpcr |= 1 << 15;
        io.write32(0x1F80_1074, 1 << 2); // I_MASK: let the CDVD interrupt through
        // DMA: 2 blocks of 512 words (one 2048-byte sector each) to 0x10000
        io.write32(0x1F80_10B0, 0x10000);
        io.write32(0x1F80_10B4, 2 << 16 | 512);
        io.write32(0x1F80_10B8, 0x0100_0000 | 0x0400_0000);
        // ReadCd sectors 3 and 4
        for b in [3, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0] { io.write(0x1F40_2005, b, 1); }
        io.write(0x1F40_2004, 0x06, 1);
        // a CD spins up in a third of a second, then reads a sector in 1/24 / 75th of one
        let mut clocks = 0u64;
        while p.bus.iop_io.dma.chcr[3] & crate::iop::io::CHCR_START != 0 && clocks < IOP_CLOCK {
            p.bus.iop_io.tick(64);
            p.bus.cdvd_dma();
            clocks += 64;
        }
        let per = IOP_CLOCK * 2048 / (24 * 153_600);
        assert!(clocks >= SPIN_UP + 2 * per && clocks < SPIN_UP + 2 * per + 128, "took {clocks} IOP clocks");
        assert_eq!(&p.bus.iop_ram[0x10000..0x10004], &[3, 3, 3, 3]);
        assert_eq!(&p.bus.iop_ram[0x10800..0x10804], &[4, 4, 4, 4]);
        p.bus.iop_io.tick(64);
        assert_eq!(p.bus.iop_io.read(0x1F40_2008, 1), 3, "data ready + command done");
        assert_ne!(p.bus.iop_io.read32(0x1F80_1070) & (1 << 2), 0, "IRQ 2");
    }
}
