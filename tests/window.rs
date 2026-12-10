//! The window (src/window/), tested the only way a test can: `--hidden` makes the real window
//! but never shows it and opens no sound device. It must show exactly the picture --screenshot
//! saves (it's only a frontend: the PS2 runs the same), stop when told, and when GS2 panics
//! in it, close and save the memory card to a rescue file like the windowless run does.
//! Skips (and says so) when there's no BIOS, because GS2 can't come with one.

use gs2::iop::memcard::IMAGE_SIZE;
use std::path::PathBuf;
use std::process::Command;

fn have_bios() -> bool {
    match gs2::bios::load(None) {
        Ok(_) => true,
        Err(e) => { eprintln!("skipping the window test: {e}"); false }
    }
}

fn scratch(what: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gs2-window-test-{what}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn gs2(args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_gs2"));
    c.args(args).env_remove("GS2_TEST_PANIC_AT").env_remove("GS2_GS_THREAD");
    c
}

fn said(out: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn the_hidden_window_shows_exactly_what_screenshot_saves() {
    if !have_bios() { return; }
    let dir = scratch("picture");
    let (a, b) = (dir.join("headless.png"), dir.join("window.png"));
    // OSDSYS's boot animation is on the screen by then (see tests/boot.rs)
    let steps = "600M";
    let headless = gs2(&["--no-memcard", "--steps", steps, "--screenshot", a.to_str().unwrap()]).output().unwrap();
    assert_eq!(headless.status.code(), Some(0), "{}", said(&headless));
    assert!(!said(&headless).contains("[gs2] window:"), "--screenshot on its own stays windowless");
    let window = gs2(&["--hidden", "--no-memcard", "--steps", steps, "--screenshot", b.to_str().unwrap()]).output().unwrap();
    let text = said(&window);
    println!("{text}");
    assert_eq!(window.status.code(), Some(0), "{text}");
    assert!(text.contains("no sound device (hidden)"), "a hidden window opens no sound device");
    assert!(text.contains("saved the window's picture (640x448)"), "the window was showing the PS2's picture");
    let (a, b) = (std::fs::read(&a).expect("the headless picture"), std::fs::read(&b).expect("the window's picture"));
    assert!(a == b, "the window's picture is byte for byte the --screenshot one");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_hidden_window_closes_after_frames() {
    if !have_bios() { return; }
    let out = gs2(&["--hidden", "--no-memcard", "--frames", "3"]).output().unwrap();
    let text = said(&out);
    println!("{text}");
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("window: 3 TV fields"), "ran exactly 3 fields");
}

/// Panic at `at` in the window: exit code 3, the card file untouched, a rescue file.
fn panics_safely_in_the_window(at: &str, thread: &str) {
    let dir = scratch(&at.replace('@', "-"));
    let mut data = vec![0xFF; IMAGE_SIZE];
    for (i, b) in data.iter_mut().enumerate().take(0x40_000) { *b = (i * 7 % 251) as u8; }
    let card = dir.join("slot1.ps2");
    std::fs::write(&card, &data).unwrap();
    let out = gs2(&["--hidden", "--memcard", card.to_str().unwrap(), "--steps", "3M"]).env("GS2_TEST_PANIC_AT", at).output().unwrap();
    let text = said(&out);
    println!("{text}");
    assert_eq!(out.status.code(), Some(3), "exit code 3 after a panic\n{text}");
    assert!(text.contains("GS2_TEST_PANIC_AT: a test panic after 1000000 instructions"), "says what the panic said");
    assert!(text.contains(thread), "says where: {thread}");
    assert!(std::fs::read(&card).unwrap() == data, "the card file is byte for byte what it was");
    let rescued = std::fs::read_dir(&dir).unwrap().flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("slot1.ps2.rescue")).count();
    assert_eq!(rescued, 1, "one rescue file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_panic_in_the_window_saves_the_card_to_a_rescue_file_and_exits_with_3() {
    if !have_bios() { return; }
    panics_safely_in_the_window("1M", "main.rs:");
    panics_safely_in_the_window("gs@1M", "on the \"gs2 GS drawing\" thread");
}
