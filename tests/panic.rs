//! When GS2 panics (a bug in itself) mid-run, `gs2` must save the memory card to a separate
//! rescue file, leave the card file exactly as it was, and stop with exit code 3 (see
//! rescue.rs). `GS2_TEST_PANIC_AT` makes the panic happen: after N instructions it writes a
//! marker into the card in memory (as a game saving would), then panics, on the main thread
//! or (gs@N) on the GS's drawing thread.
//! Skips (and says so) when there's no BIOS, because GS2 can't come with one.

use gs2::iop::memcard::IMAGE_SIZE;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What GS2_TEST_PANIC_AT writes into the card, and where (main.rs).
const MARK: &[u8] = b"GS2_TEST_PANIC_AT saved this";
const MARK_AT: usize = 0x1_0000;

fn have_bios() -> bool {
    match gs2::bios::load(None) {
        Ok(_) => true,
        Err(e) => { eprintln!("skipping the panic test: {e}"); false }
    }
}

fn scratch(what: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gs2-panic-test-{what}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A card with "saves" on it (anything not blank), as a file.
fn good_card(dir: &Path) -> (PathBuf, Vec<u8>) {
    let mut data = vec![0xFF; IMAGE_SIZE];
    for (i, b) in data.iter_mut().enumerate().take(0x40_000) { *b = (i * 7 % 251) as u8; }
    let f = dir.join("slot1.ps2");
    std::fs::write(&f, &data).unwrap();
    (f, data)
}

fn rescues(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("slot1.ps2.rescue")).collect();
    v.sort();
    v
}

fn gs2(card: &Path, panic_at: Option<&str>) -> std::process::Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_gs2"));
    c.args(["--memcard"]).arg(card).args(["--steps", "3M"]).env_remove("GS2_TEST_PANIC_AT").env_remove("GS2_GS_THREAD");
    if let Some(at) = panic_at { c.env("GS2_TEST_PANIC_AT", at); }
    c.output().unwrap()
}

/// Panic at `at`: exit code 3, the card file untouched, the rescue file = the card in memory.
fn panics_safely(at: &str, thread: &str) {
    let dir = scratch(&at.replace('@', "-"));
    let (card, before) = good_card(&dir);
    let out = gs2(&card, Some(at));
    let said = String::from_utf8_lossy(&out.stderr);
    println!("{said}");
    assert_eq!(out.status.code(), Some(3), "exit code 3 after a panic\n{said}");
    assert!(said.contains("GS2_TEST_PANIC_AT: a test panic after 1000000 instructions"), "says what the panic said");
    assert!(said.contains(thread), "says where: {thread}");
    assert!(said.contains("left exactly as it was"), "says the card file wasn't touched");
    assert!(std::fs::read(&card).unwrap() == before, "the card file is byte for byte what it was");
    let found = rescues(&dir);
    assert_eq!(found.len(), 1, "one rescue file, and no .partial left over: {found:?}");
    let name = found[0].file_name().unwrap().to_string_lossy().into_owned();
    let stamp = name.strip_prefix("slot1.ps2.rescue-").and_then(|s| s.strip_suffix(".ps2")).expect(&name);
    assert!(stamp.len() >= 15 && stamp.as_bytes()[8] == b'-', "slot1.ps2.rescue-YYYYMMDD-HHMMSS.ps2, not {name}");
    assert!(said.contains(&*found[0].to_string_lossy()), "says where the rescue file is");
    let mut in_memory = before.clone();
    in_memory[MARK_AT..][..MARK.len()].copy_from_slice(MARK);
    assert!(std::fs::read(&found[0]).unwrap() == in_memory, "the rescue file is the card as it was in memory");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_panic_on_the_main_thread_saves_the_card_to_a_rescue_file_and_exits_with_3() {
    if !have_bios() { return; }
    panics_safely("1M", "main.rs:");
}

#[test]
fn a_panic_on_the_gs_drawing_thread_does_the_same() {
    if !have_bios() { return; }
    panics_safely("gs@1M", "on the \"gs2 GS drawing\" thread");
}

#[test]
fn without_a_panic_nothing_is_rescued_and_the_card_is_left_alone() {
    if !have_bios() { return; }
    let dir = scratch("none");
    let (card, before) = good_card(&dir);
    let out = gs2(&card, None);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(rescues(&dir).is_empty());
    assert!(std::fs::read(&card).unwrap() == before);
    let _ = std::fs::remove_dir_all(&dir);
}
