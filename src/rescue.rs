//! When GS2 itself goes wrong (a Rust panic: a bug in GS2, on the main thread or the GS's
//! drawing thread), `gs2` saves what it can and stops cleanly instead of just crashing:
//! the memory card goes to a separate rescue file next to the card (never over it), and the
//! normal card file isn't touched. See `main.rs` for the rest (the message, the exit code,
//! finishing a --video or --wav).
//!
//! Why never the normal card file: a panic can come at any moment, including in the middle of
//! the game saving (a save is many card commands), so the card in memory may hold a
//! half-written save. The card file from before the run is known to be good; the rescue copy
//! has everything from this run, including that half-written save, and the user picks.

use std::any::Any;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The exit code when GS2 stopped because of a bug in itself (a panic) after saving what it could.
pub const PANIC_EXIT: i32 = 3;

/// What a panic said (its message, when it's a string).
pub fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() { s.to_string() }
    else if let Some(s) = payload.downcast_ref::<String>() { s.clone() }
    else { "(no message)".into() }
}

/// Where the rescue copy of the card at `card` goes: next to it, as
/// `<card file name>.rescue-YYYYMMDD-HHMMSS.ps2` (`stamp`), or with -2, -3... before the
/// .ps2 if that's taken. Never the card file itself, and never a file that's already there.
pub fn rescue_path(card: &Path, stamp: &str) -> PathBuf {
    let name = card.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "memcard".into());
    let dir = card.parent().unwrap_or(Path::new(""));
    let mut n = 1;
    loop {
        let more = if n == 1 { String::new() } else { format!("-{n}") };
        let p = dir.join(format!("{name}.rescue-{stamp}{more}.ps2"));
        if !p.exists() && p != card { return p; }
        n += 1;
    }
}

/// Write `data` as a new file at `path` and check it reads back the same. It's written to
/// `path` + ".partial" first and only renamed to `path` once it's all on the disk, so `path`
/// is either the whole thing or not there. Fails rather than replace a file already there.
pub fn write_new_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if path.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} is already there", path.display())));
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&partial)?;
    let written = f.write_all(data).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    std::fs::rename(&partial, path)?;
    if std::fs::read(path)? != data {
        return Err(std::io::Error::other(format!("{} doesn't read back the same as what was written", path.display())));
    }
    Ok(())
}

/// Save a rescue copy of a memory card (`data`, the card at `card`) next to it; says where.
/// The card file itself is never touched.
pub fn save_card(card: &Path, data: &[u8]) -> std::io::Result<PathBuf> {
    let to = rescue_path(card, &now_stamp());
    write_new_file(&to, data)?;
    Ok(to)
}

/// The emergency save state (a separate file, like the rescue card), for when GS2 has save
/// states. It doesn't yet, so there's nothing to write: None.
///
/// TODO(save states): when they land, write one here from the machine as the panic left it,
/// to its own new file next to where save states go (`<name>.rescue-YYYYMMDD-HHMMSS.<ext>`,
/// with `write_new_file`, never over an existing state), and return its path. `main.rs`
/// already calls this on the panic path and prints the path it returns.
pub fn save_state(_ps2: &crate::ps2::Ps2) -> Option<std::io::Result<PathBuf>> {
    None
}

/// The time now as YYYYMMDD-HHMMSS: local time on Windows; elsewhere UTC, with a Z after it.
pub fn now_stamp() -> String {
    #[cfg(windows)]
    {
        let t = windows_local_time();
        format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t[0], t[1], t[3], t[4], t[5], t[6])
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let (y, m, d) = civil_from_days((secs / 86_400) as i64);
        let s = secs % 86_400;
        format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}Z", s / 3600, s / 60 % 60, s % 60)
    }
}

/// GetLocalTime's SYSTEMTIME: year, month, day of the week, day, hour, minute, second, ms.
#[cfg(windows)]
fn windows_local_time() -> [u16; 8] {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(st: *mut [u16; 8]);
    }
    let mut t = [0u16; 8];
    // SAFETY: GetLocalTime fills in exactly one SYSTEMTIME (eight u16s) and keeps no pointer.
    unsafe { GetLocalTime(&mut t) };
    t
}

/// Days since 1970-01-01 to (year, month, day) in the Gregorian calendar.
#[cfg_attr(windows, allow(dead_code))]
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(what: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gs2-rescue-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_rescue_card_goes_beside_the_card_and_never_over_anything() {
        let d = scratch("path");
        let card = d.join("slot1.ps2");
        std::fs::write(&card, b"the good card").unwrap();
        let p = rescue_path(&card, "20261209-153012");
        assert_eq!(p, d.join("slot1.ps2.rescue-20261209-153012.ps2"));
        let saved = save_card(&card, b"what was in memory").unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"what was in memory");
        assert_eq!(std::fs::read(&card).unwrap(), b"the good card", "the card itself is never touched");
        // a second rescue in the same second gets its own name
        std::fs::write(&p, b"taken").unwrap();
        assert_eq!(rescue_path(&card, "20261209-153012"), d.join("slot1.ps2.rescue-20261209-153012-2.ps2"));
        assert!(write_new_file(&p, b"again").is_err(), "never over a file that's there");
        assert_eq!(std::fs::read(&p).unwrap(), b"taken");
        assert!(!d.join("slot1.ps2.rescue-20261209-153012.ps2.partial").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stamps_look_like_dates() {
        let s = now_stamp();
        assert!(s.len() >= 15 && s.as_bytes()[8] == b'-', "{s}");
        assert!(s[..8].bytes().chain(s[9..15].bytes()).all(|b| b.is_ascii_digit()), "{s}");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_796), (2026, 12, 9));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn panic_messages_come_out_as_text() {
        let p = std::panic::catch_unwind(|| panic!("oops {}", 7)).unwrap_err();
        assert_eq!(panic_message(&*p), "oops 7");
        let p = std::panic::catch_unwind(|| std::panic::panic_any(5u8)).unwrap_err();
        assert_eq!(panic_message(&*p), "(no message)");
    }
}
