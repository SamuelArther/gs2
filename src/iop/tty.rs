//! Listening in on the IOP's printing.
//!
//! A real PS2 has no screen for the IOP's messages (they go out over a debug connection on
//! development kits, and nowhere on a normal console). So GS2 listens for the calls instead.
//!
//! The IOP's software is made of modules ("IRX" files). When a module uses a function from
//! another module (like `printf` from the STDIO module) it has an "import table" for it: a header
//! (the number 0x41E00000, a zero, a version number, and the library's 8-character name)
//! followed by one 2-instruction stub per function. When the module is loaded, the IOP kernel's
//! linker (LOADCORE) turns each stub into `j <the real function>` followed by
//! `addiu $zero, $zero, N`, which does nothing: it's only there to say "this is function N".
//! (That format is documented in the open-source PS2 SDK, ps2sdk's `irx.h`/`loadcore.h`.)
//!
//! So as the IOP runs a stub, GS2 can tell which library function is being called and grab the
//! text it was asked to print. Nothing is changed: the real function still runs.
//!
//! The functions GS2 listens for (numbers from ps2sdk's export lists):
//! - IOMAN #7 `write(fd, buffer, length)` with fd 1 or 2 (stdout/stderr): everything the
//!   modules print with STDIO's printf/puts/putchar ends up here, and some modules write their
//!   text here directly. It's exactly what a real PS2 sends to its TTY.
//! - SYSMEM #14 `Kprintf(format, ...)`: the kernel's own printf, which has its own path.

use super::Iop;
use crate::bus::{Bus, IOP_RAM_SIZE};

const IMPORT_MAGIC: u32 = 0x41E0_0000;

fn word(ram: &[u8], at: usize) -> u32 {
    let at = at & (IOP_RAM_SIZE - 4);
    u32::from_le_bytes([ram[at], ram[at + 1], ram[at + 2], ram[at + 3]])
}

/// Called before each IOP instruction runs: is it a linked import stub for a printing function?
pub(super) fn listen(iop: &Iop, ins: u32, bus: &mut Bus) {
    // a stub starts with J (primary opcode 2)...
    if ins >> 26 != 2 { return; }
    let phys = iop.cur_pc & 0x1FFF_FFFF;
    if phys as usize >= 4 * IOP_RAM_SIZE { return; }
    let at = phys as usize & (IOP_RAM_SIZE - 1);
    // ...followed by "addiu $zero, $zero, N"
    let tag = word(&bus.iop_ram, at + 4);
    if tag >> 16 != 0x2400 { return; }
    let n = tag & 0xFFFF;
    let Some(lib) = library_name(&bus.iop_ram, at) else { return };
    let text = match (lib.as_str(), n) {
        ("sysmem", 14) => format(bus, iop, 0),
        ("ioman", 7) if iop.regs[4] == 1 || iop.regs[4] == 2 => bytes(bus, iop.regs[5], iop.regs[6].min(4096)),
        _ => return,
    };
    bus.iop_io.print(&text);
}

/// Walk back from a stub, over the stubs before it, to the import table's header, and read the
/// library's name.
fn library_name(ram: &[u8], stub: usize) -> Option<String> {
    let mut at = stub;
    for _ in 0..1024 {
        // the first stub comes 5 words after the header's magic number
        if at >= 20 && word(ram, at - 20) == IMPORT_MAGIC {
            let name: Vec<u8> = (0..8).map(|i| ram[at - 8 + i]).take_while(|&c| c != 0).collect();
            return Some(String::from_utf8_lossy(&name).into_owned());
        }
        // otherwise there should be another stub right before this one
        if at < 8 || word(ram, at - 4) >> 16 != 0x2400 { return None; }
        at -= 8;
    }
    None
}

/// A byte of IOP memory: RAM or the BIOS ROM.
fn read8(bus: &Bus, addr: u32) -> u8 {
    let a = addr & 0x1FFF_FFFF;
    match a {
        0x1FC0_0000..=0x1FFF_FFFF => bus.bios[(a - 0x1FC0_0000) as usize],
        _ => bus.iop_ram[(a as usize) & (IOP_RAM_SIZE - 1)],
    }
}

/// A 0-terminated string in IOP memory: RAM or the BIOS ROM (at most 1000 characters, in case
/// it isn't one). Read straight from memory, so it can't disturb any hardware register.
fn string(bus: &Bus, addr: u32) -> String {
    let mut s = String::new();
    for i in 0..1000 {
        let c = read8(bus, addr.wrapping_add(i));
        if c == 0 { break; }
        s.push(c as char);
    }
    s
}

/// `len` bytes of IOP memory as text.
fn bytes(bus: &Bus, addr: u32, len: u32) -> String {
    (0..len).map(|i| read8(bus, addr.wrapping_add(i)) as char).collect()
}

/// printf: format string in argument `first`, the numbers after it. Arguments 0-3 are in
/// registers a0-a3, the rest on the stack (the MIPS "o32" way: argument n at sp + 4n).
pub(super) fn format(bus: &Bus, iop: &Iop, first: usize) -> String {
    let ram = &bus.iop_ram;
    let arg = |n: usize| -> u32 { if n < 4 { iop.regs[4 + n] } else { word(ram, (iop.regs[29] as usize).wrapping_add(4 * n)) } };
    let fmt = string(bus, arg(first)).into_bytes();
    let mut next = first + 1;
    let mut out = String::new();
    let mut i = 0;
    while i < fmt.len() {
        let c = fmt[i];
        i += 1;
        if c != b'%' {
            out.push(c as char);
            continue;
        }
        // %[flags][width][.precision][length]conversion
        let (mut left, mut zero, mut plus, mut space, mut alt) = (false, false, false, false, false);
        while i < fmt.len() {
            match fmt[i] {
                b'-' => left = true,
                b'0' => zero = true,
                b'+' => plus = true,
                b' ' => space = true,
                b'#' => alt = true,
                _ => break,
            }
            i += 1;
        }
        let mut width = 0usize;
        if i < fmt.len() && fmt[i] == b'*' {
            width = arg(next) as usize;
            next += 1;
            i += 1;
        }
        while i < fmt.len() && fmt[i].is_ascii_digit() {
            width = width * 10 + (fmt[i] - b'0') as usize;
            i += 1;
        }
        let mut precision = None;
        if i < fmt.len() && fmt[i] == b'.' {
            i += 1;
            let mut p = 0usize;
            while i < fmt.len() && fmt[i].is_ascii_digit() {
                p = p * 10 + (fmt[i] - b'0') as usize;
                i += 1;
            }
            precision = Some(p);
        }
        while i < fmt.len() && matches!(fmt[i], b'l' | b'h' | b'q' | b'L' | b'z') { i += 1; }
        let Some(&conv) = fmt.get(i) else { break };
        i += 1;
        let body = match conv {
            b'%' => { out.push('%'); continue; }
            b'd' | b'i' => {
                let v = arg(next) as i32;
                next += 1;
                let sign = if v < 0 { "-" } else if plus { "+" } else if space { " " } else { "" };
                format!("{sign}{}", (v as i64).unsigned_abs())
            }
            b'u' => { next += 1; arg(next - 1).to_string() }
            b'x' => { next += 1; format!("{}{:x}", if alt { "0x" } else { "" }, arg(next - 1)) }
            b'X' => { next += 1; format!("{}{:X}", if alt { "0X" } else { "" }, arg(next - 1)) }
            b'o' => { next += 1; format!("{:o}", arg(next - 1)) }
            b'p' => { next += 1; format!("{:x}", arg(next - 1)) }
            b'c' => { next += 1; ((arg(next - 1) as u8) as char).to_string() }
            b's' => {
                next += 1;
                let s = string(bus, arg(next - 1));
                match precision { Some(p) => s.chars().take(p).collect(), None => s }
            }
            other => format!("%{}", other as char),
        };
        // numbers with a precision get zeros in front up to that many digits
        let body = match (conv, precision) {
            (b'd' | b'i' | b'u' | b'x' | b'X' | b'o', Some(p)) if body.len() < p => format!("{}{body}", "0".repeat(p - body.len())),
            _ => body,
        };
        if body.len() >= width {
            out.push_str(&body);
        } else if left {
            out.push_str(&format!("{body:<width$}"));
        } else if zero && conv != b's' && conv != b'c' {
            let (sign, digits) = if body.starts_with(['-', '+', ' ']) { body.split_at(1) } else { ("", body.as_str()) };
            out.push_str(&format!("{sign}{}{digits}", "0".repeat(width - body.len())));
        } else {
            out.push_str(&format!("{body:>width$}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(bus: &mut Bus, addr: u32, s: &[u8]) {
        for (i, c) in s.iter().enumerate() { bus.iop_ram[addr as usize + i] = *c; }
    }

    #[test]
    fn printf_formats_like_c() {
        let mut bus = Bus::new(vec![]);
        let mut iop = Iop::new();
        put(&mut bus, 0x100, b"%04x-%04x %s|%-4d|%5s|%c %u%%\0");
        put(&mut bus, 0x200, b"rom0\0");
        put(&mut bus, 0x210, b"ab\0");
        iop.regs[4] = 0x100;
        iop.regs[5] = 0x2000;
        iop.regs[6] = 0x727;
        iop.regs[7] = 0x200;
        // arguments 4 and up are on the stack, at sp + 16, sp + 20, ...
        iop.regs[29] = 0x1000;
        for (i, v) in [(-5i32) as u32, 0x210, b'Z' as u32, 42].iter().enumerate() {
            let at = 0x1010 + 4 * i;
            bus.iop_ram[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(format(&bus, &iop, 0), "2000-0727 rom0|-5  |   ab|Z 42%");
    }

    #[test]
    fn hears_a_module_writing_to_stdout_through_its_import_stub() {
        let mut bus = Bus::new(vec![]);
        bus.iop_io.verbose = false;
        // an import table for "ioman", already linked by LOADCORE: function #4, then #7
        let table: [u32; 9] = [IMPORT_MAGIC, 0, 0x0101, u32::from_le_bytes(*b"ioma"), u32::from_le_bytes(*b"n\0\0\0"),
            0x0800_4000, 0x2400_0004, 0x0800_4100, 0x2400_0007];
        for (i, w) in table.iter().enumerate() { bus.iop_write32(0x500 + 4 * i as u32, *w); }
        put(&mut bus, 0x800, b"hello\n");
        let mut iop = Iop::new();
        iop.cur_pc = 0x8000_051C; // the "write" stub
        iop.regs[4] = 1; // stdout
        iop.regs[5] = 0x800;
        iop.regs[6] = 6;
        listen(&iop, 0x0800_4100, &mut bus);
        assert_eq!(bus.iop_io.console, "hello\n");
        // writing to a file (fd 3) isn't printing
        iop.regs[4] = 3;
        listen(&iop, 0x0800_4100, &mut bus);
        assert_eq!(bus.iop_io.console, "hello\n");
        // and #4 isn't a function GS2 listens to
        iop.cur_pc = 0x8000_0514;
        iop.regs[4] = 1;
        listen(&iop, 0x0800_4000, &mut bus);
        assert_eq!(bus.iop_io.console, "hello\n");
        assert_eq!(library_name(&bus.iop_ram, 0x51C).as_deref(), Some("ioman"));
    }
}
