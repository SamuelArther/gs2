//! The window: see the game, hear it, and play it with the keyboard or a controller.
//! (Part of the gs2 command, not the library: it only looks at the emulated PS2 from the
//! outside, the same way --screenshot, --wav and --press do, so what the PS2 does is exactly
//! the same with or without it.)
//!
//! Based on PSXP's frontend. This file doesn't know anything about Windows: it runs the PS2
//! a few milliseconds at a time, and between those it
//!   - handles the window (close button, Esc, F11) and reads the keyboard and controllers
//!     into the DualShock 2 in port 1,
//!   - shows the picture the GS puts out (the same one --screenshot saves) at each new TV
//!     field, at most 120 times a second,
//!   - sends the sound the SPU2 made (what --wav saves) to the speakers, never waiting for
//!     them: when GS2 is slower than a real PS2 the sound comes out in bits with gaps
//!     between them (at its real pitch),
//!   - and never lets the PS2 run faster than a real one (by the clock and by how much sound
//!     is still waiting to be played).
//! Everything that needs the operating system goes through the small `Platform` trait;
//! win32.rs is the Windows one.

#[cfg(windows)]
mod win32;

use gs2::iop::pad;
use gs2::ps2::{Outcome, Press, Ps2};
use std::time::{Duration, Instant};

/// The EE's clock: 294.912 MHz (GS2 runs one instruction a cycle).
const EE_HZ: f64 = 294_912_000.0;
/// A real NTSC PS2 shows this many TV fields a second.
const NTSC_FIELDS: f64 = 60.0 / 1.001;
/// The SPU2's sound: 48000 sample pairs a second.
pub const AUDIO_RATE: u32 = gs2::iop::spu2::SAMPLE_RATE;
/// Sound is sent to the speakers in pieces of at least this many sample pairs (21 ms).
const AUDIO_CHUNK: usize = 1024;
/// Never more sound than this waiting to be played (when GS2 is that far ahead, it waits).
const AUDIO_MAX_QUEUED: usize = AUDIO_RATE as usize / 10;
/// How long each piece of running the PS2 should take, so the window always answers quickly.
const SLICE_SECS: f64 = 0.004;
/// Never draw more often than this.
const MIN_PRESENT_GAP: Duration = Duration::from_micros(8_333);

/// One picture, ready to show: `width * height` pixels, each 0x00RRGGBB, and how wide it
/// should LOOK compared to its height (4:3 on a TV, whatever its pixel count).
pub struct Frame {
    pub pixels: Vec<u32>,
    pub width: usize,
    pub height: usize,
    pub aspect: f32,
}

impl Frame {
    /// The GS's picture (`gs.picture()`: red in the low byte) as window pixels, or black
    /// when the display is off.
    pub fn from_picture(&mut self, picture: Option<(u32, u32, Vec<u32>)>) {
        match picture {
            Some((w, h, px)) => {
                self.width = w as usize;
                self.height = h as usize;
                self.pixels.clear();
                self.pixels.extend(px.iter().map(|&p| (p & 0xFF) << 16 | (p & 0xFF00) | (p >> 16 & 0xFF)));
            }
            None => {
                if self.width == 0 { (self.width, self.height) = (640, 448); }
                self.pixels.clear();
                self.pixels.resize(self.width * self.height, 0);
            }
        }
    }

    /// Back to the GS's own pixel format (what `gs.picture()` gives), for a PNG.
    pub fn to_picture(&self) -> Vec<u32> {
        self.pixels.iter().map(|&p| 0xFF00_0000 | (p & 0xFF) << 16 | (p & 0xFF00) | (p >> 16 & 0xFF)).collect()
    }
}

/// Keys the window cares about, named the same on every OS.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up, Down, Left, Right,
    Enter, Escape, Backspace, RShift,
    /// F1..F12
    F(u8),
    /// letters A-Z and digits 0-9 (always uppercase)
    Char(char),
}

/// Things that happened since we last asked.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    /// the window's close button (or Alt+F4)
    Quit,
    /// a key went down (auto-repeat already filtered out). `alt` = Alt was held.
    KeyDown { key: Key, alt: bool },
}

/// A controller, in positions rather than brand names (SOUTH is the bottom face button:
/// Xbox A, PlayStation Cross). The bits are XInput's.
#[derive(Clone, Copy, Default, Debug)]
pub struct Gamepad {
    pub buttons: u32,
    pub lx: i16, pub ly: i16, pub rx: i16, pub ry: i16, // sticks, up = positive
    pub lt: u8, pub rt: u8,                             // triggers, 0-255
}

pub mod gp {
    pub const UP: u32 = 0x0001;
    pub const DOWN: u32 = 0x0002;
    pub const LEFT: u32 = 0x0004;
    pub const RIGHT: u32 = 0x0008;
    pub const START: u32 = 0x0010;
    pub const BACK: u32 = 0x0020;
    pub const L_STICK: u32 = 0x0040;
    pub const R_STICK: u32 = 0x0080;
    pub const L_BUMPER: u32 = 0x0100;
    pub const R_BUMPER: u32 = 0x0200;
    pub const SOUTH: u32 = 0x1000;
    pub const EAST: u32 = 0x2000;
    pub const WEST: u32 = 0x4000;
    pub const NORTH: u32 = 0x8000;
}

/// Everything the window needs from the operating system.
pub trait Platform {
    /// Handle whatever the OS sent (close button, key presses...).
    fn poll(&mut self, events: &mut Vec<Event>);
    /// Show a picture.
    fn present(&mut self, frame: &Frame);
    fn toggle_fullscreen(&mut self);
    fn set_title(&mut self, title: &str);
    /// Is the window the one being used? (Input is ignored when it isn't.)
    fn focused(&self) -> bool;
    /// Is this key held down right now?
    fn key_held(&self, key: Key) -> bool;
    /// Connected controllers.
    fn gamepads(&mut self, out: &mut Vec<Gamepad>);
    /// Stereo sample PAIRS still waiting to be played, or None if there's no sound device.
    fn audio_queued(&mut self) -> Option<usize>;
    /// Queue interleaved stereo samples (L, R, L, R...) at AUDIO_RATE. Never waits.
    fn audio_write(&mut self, samples: &[i16]);
}

#[cfg(windows)]
fn new_platform(title: &str, hidden: bool) -> Result<Box<dyn Platform>, String> {
    Ok(Box::new(win32::Win32::new(title, hidden)?))
}

#[cfg(not(windows))]
fn new_platform(_title: &str, _hidden: bool) -> Result<Box<dyn Platform>, String> {
    Err("the window only works on Windows so far (--screenshot, --wav and --video work everywhere)".into())
}

// ======================================================================================
// Input
// ======================================================================================

/// The keyboard, laid out like a PlayStation pad's face buttons under the left hand:
/// S = Triangle, Z = Square, X = Cross, C = Circle. Q/E = L1/R1, 1/3 = L2/R2,
/// A/D = L3/R3, Enter = Start, Right Shift or Backspace = Select, arrows = the d-pad.
pub const KEYMAP: &[(Key, u16)] = &[
    (Key::Up, pad::UP), (Key::Down, pad::DOWN), (Key::Left, pad::LEFT), (Key::Right, pad::RIGHT),
    (Key::Char('X'), pad::CROSS), (Key::Char('C'), pad::CIRCLE), (Key::Char('Z'), pad::SQUARE), (Key::Char('S'), pad::TRIANGLE),
    (Key::Char('Q'), pad::L1), (Key::Char('E'), pad::R1), (Key::Char('1'), pad::L2), (Key::Char('3'), pad::R2),
    (Key::Char('A'), pad::L3), (Key::Char('D'), pad::R3),
    (Key::Enter, pad::START), (Key::RShift, pad::SELECT), (Key::Backspace, pad::SELECT),
];

/// A controller: the same spots as a DualShock (Xbox A is where Cross is, and so on).
/// The triggers are L2/R2, the sticks are the sticks.
const PADMAP: &[(u32, u16)] = &[
    (gp::SOUTH, pad::CROSS), (gp::EAST, pad::CIRCLE), (gp::WEST, pad::SQUARE), (gp::NORTH, pad::TRIANGLE),
    (gp::L_BUMPER, pad::L1), (gp::R_BUMPER, pad::R1), (gp::START, pad::START), (gp::BACK, pad::SELECT),
    (gp::L_STICK, pad::L3), (gp::R_STICK, pad::R3),
    (gp::UP, pad::UP), (gp::DOWN, pad::DOWN), (gp::LEFT, pad::LEFT), (gp::RIGHT, pad::RIGHT),
];

/// What the DualShock in port 1 is holding: its buttons and its sticks (right X, right Y,
/// left X, left Y as `pad::Pad::sticks` has them: 0 = left/up, 0x80 = the middle, 0xFF =
/// right/down), from the keys held and the first controller.
pub fn pad_state(key_held: impl Fn(Key) -> bool, pads: &[Gamepad]) -> (u16, [u8; 4]) {
    let mut buttons = 0;
    let mut sticks = [0x80u8; 4];
    for &(k, b) in KEYMAP { if key_held(k) { buttons |= b; } }
    if let Some(g) = pads.first() {
        for &(m, b) in PADMAP { if g.buttons & m != 0 { buttons |= b; } }
        if g.lt > 64 { buttons |= pad::L2; }
        if g.rt > 64 { buttons |= pad::R2; }
        // (flipped: -32768 has no opposite, so it's 32767)
        let axis = |v: i16, flip: bool| { let v = if flip { (-(v as i32)).min(32767) } else { v as i32 }; ((v + 32768) >> 8) as u8 };
        sticks = [axis(g.rx, false), axis(g.ry, true), axis(g.lx, false), axis(g.ly, true)];
    }
    // a real d-pad can't press opposite directions at once; some games break if you do
    if buttons & (pad::LEFT | pad::RIGHT) == pad::LEFT | pad::RIGHT { buttons &= !(pad::LEFT | pad::RIGHT); }
    if buttons & (pad::UP | pad::DOWN) == pad::UP | pad::DOWN { buttons &= !(pad::UP | pad::DOWN); }
    (buttons, sticks)
}

/// The buttons `--press` holds at EE cycle `now` (the same rule as `Ps2::presses`).
fn pressed_at(presses: &[Press], now: u64) -> u16 {
    presses.iter().filter(|p| p.at <= now && now < p.at + p.len).fold(0, |b, p| b | p.buttons)
}

// ======================================================================================
// Running it
// ======================================================================================

pub struct Options {
    /// what's playing (the game's file name), for the title bar
    pub name: String,
    /// never show the window and open no sound device (for tests)
    pub hidden: bool,
    /// stop after this many TV fields (vsyncs)
    pub frames: Option<u64>,
    /// stop after this many EE instructions
    pub steps: Option<u64>,
    /// save the window's last picture here at the end (a PNG)
    pub screenshot: Option<String>,
    /// keep all the sound (for --wav)
    pub record_audio: bool,
}

/// How a window run ended.
pub struct Ended {
    pub outcome: Outcome,
    /// all the sound, if `record_audio`
    pub audio: Vec<i16>,
}

/// Run the PS2 in a window until it's closed (or Esc), the PS2 stops, or `--frames` /
/// `--steps` run out. `run` runs N instructions (main.rs's, so its panic tests work here too).
/// A panic in here unwinds through `p`, which closes the window and the sound on the way out.
pub fn play(ps2: &mut Ps2, o: &Options, run: &mut dyn FnMut(&mut Ps2, u64) -> Outcome) -> Result<Ended, String> {
    let title = format!("GS2 - {}", o.name);
    let mut p = new_platform(&title, o.hidden)?;
    // --press is done here (the window owns the controller), by the same rule as headless
    let presses = std::mem::take(&mut ps2.presses);
    ps2.bus.iop_io.spu2.capture = true;
    let has_audio = p.audio_queued().is_some();

    let mut frame = Frame { pixels: Vec::new(), width: 0, height: 0, aspect: 4.0 / 3.0 };
    let mut events = Vec::new();
    let mut pads = Vec::new();
    let mut pending: Vec<i16> = Vec::new();
    let mut recorded: Vec<i16> = Vec::new();
    let (start, start_cycles, start_fields) = (Instant::now(), ps2.cycles, ps2.bus.gif.gs.vsyncs);
    // the speed governor's clock: emulated time since `base_cycles` mustn't get ahead of real time since `base_t`
    let (mut base_t, mut base_cycles) = (start, ps2.cycles);
    let mut slice: u64 = 20_000;
    let mut last_field = start_fields;
    let mut last_present = start - Duration::from_secs(1);
    let mut shown = 0u64;
    let (mut title_t, mut title_cycles, mut title_fields) = (start, ps2.cycles, start_fields);
    let mut emulating = Duration::ZERO;
    let mut quit = false;
    let mut outcome = Outcome::Finished;

    'main: loop {
        events.clear();
        p.poll(&mut events);
        for e in &events {
            match *e {
                Event::Quit | Event::KeyDown { key: Key::Escape, .. } => { quit = true; break 'main; }
                Event::KeyDown { key: Key::F(11), .. } | Event::KeyDown { key: Key::Enter, alt: true } => p.toggle_fullscreen(),
                _ => {}
            }
        }

        // the speed governor: never faster than a real PS2, and never too much sound queued
        let now = Instant::now();
        let ahead = (ps2.cycles - base_cycles) as f64 / EE_HZ - (now - base_t).as_secs_f64();
        let queued = if has_audio { p.audio_queued().unwrap_or(0) } else { 0 };
        if ahead > 0.0 || queued > AUDIO_MAX_QUEUED {
            std::thread::sleep(Duration::from_secs_f64(ahead.clamp(0.001, 0.004)));
            continue;
        }
        // behind real time (as GS2 is for now): don't try to catch up later
        if ahead < -0.1 { (base_t, base_cycles) = (now, ps2.cycles); }

        // the controller
        pads.clear();
        if p.focused() { p.gamepads(&mut pads); }
        let (mut buttons, sticks) = pad_state(|k| p.key_held(k), &pads);
        buttons |= pressed_at(&presses, ps2.cycles);
        if let Some(pad) = ps2.bus.iop_io.sio2.pads[0].as_mut() {
            pad.buttons = buttons;
            pad.sticks = sticks;
        }

        // run the PS2 for a few milliseconds
        let n = match o.steps { Some(s) => slice.min(s.saturating_sub(ps2.cycles - start_cycles)), None => slice };
        let t = Instant::now();
        let out = run(ps2, n);
        let took = t.elapsed();
        emulating += took;
        slice = ((n as f64 * SLICE_SECS / took.as_secs_f64().max(1e-6)) as u64).clamp(2_000, 4_000_000);

        // the sound
        let audio = ps2.bus.iop_io.spu2.take_audio();
        if o.record_audio { recorded.extend_from_slice(&audio); }
        if has_audio {
            pending.extend_from_slice(&audio);
            if pending.len() >= AUDIO_CHUNK * 2 {
                p.audio_write(&pending);
                pending.clear();
            }
        }

        // the picture, at each new TV field
        let field = ps2.bus.gif.gs.vsyncs;
        let fields = field - start_fields;
        let last = out != Outcome::Finished || o.frames.is_some_and(|f| fields >= f) || o.steps.is_some_and(|s| ps2.cycles - start_cycles >= s);
        if (field != last_field && last_present.elapsed() >= MIN_PRESENT_GAP) || last {
            last_field = field;
            last_present = Instant::now();
            frame.from_picture(ps2.bus.gif.gs.picture());
            p.present(&frame);
            shown += 1;
        }

        if title_t.elapsed() >= Duration::from_secs(1) {
            let secs = title_t.elapsed().as_secs_f64();
            let fps = (field - title_fields) as f64 / secs;
            let speed = (ps2.cycles - title_cycles) as f64 / EE_HZ / secs * 100.0;
            p.set_title(&format!("{title}  ({fps:.1} fps, {} of real speed)", percent(speed)));
            (title_t, title_cycles, title_fields) = (Instant::now(), ps2.cycles, field);
        }

        if out != Outcome::Finished { outcome = out; break; }
        if last { break; }
    }
    if !pending.is_empty() { p.audio_write(&pending); }

    let secs = start.elapsed().as_secs_f64();
    let fields = ps2.bus.gif.gs.vsyncs - start_fields;
    let speed = (ps2.cycles - start_cycles) as f64 / EE_HZ / secs * 100.0;
    println!("[gs2] window: {fields} TV fields in {secs:.1}s = {:.1} fps (a real PS2: {NTSC_FIELDS:.2}), {} of real speed, {shown} pictures shown, emulating {:.0}% of the time{}",
        fields as f64 / secs, percent(speed), emulating.as_secs_f64() / secs * 100.0,
        if has_audio { "" } else if o.hidden { ", no sound device (hidden)" } else { ", no sound device" });
    if quit { println!("[gs2] window closed"); }

    if let Some(f) = &o.screenshot {
        if frame.width == 0 { frame.from_picture(ps2.bus.gif.gs.picture()); }
        match std::fs::write(f, gs2::png::encode(frame.width as u32, frame.height as u32, &frame.to_picture())) {
            Ok(()) => println!("[gs2] saved the window's picture ({}x{}) to {f}", frame.width, frame.height),
            Err(e) => println!("[gs2] couldn't save {f}: {e}"),
        }
    }

    // stopped by something GS2 can't do yet: leave the last picture up until it's closed
    if let (Outcome::Stopped(stop), false) = (&outcome, o.hidden) {
        p.set_title(&format!("{title}  - stopped: {stop} (Esc closes)"));
        'wait: loop {
            events.clear();
            p.poll(&mut events);
            for e in &events {
                if matches!(e, Event::Quit | Event::KeyDown { key: Key::Escape, .. }) { break 'wait; }
                if matches!(e, Event::KeyDown { key: Key::F(11), .. } | Event::KeyDown { key: Key::Enter, alt: true }) { p.toggle_fullscreen(); }
            }
            p.present(&frame);
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    Ok(Ended { outcome, audio: recorded })
}

/// 5.6% or 100%.
fn percent(p: f64) -> String {
    if p < 10.0 { format!("{p:.1}%") } else { format!("{p:.0}%") }
}

/// The keys, for the terminal and --help.
pub const KEYS_HELP: &str = "  keyboard: arrows = d-pad, X = Cross, C = Circle, Z = Square, S = Triangle,
            Q/E = L1/R1, 1/3 = L2/R2, A/D = L3/R3, Enter = Start, Backspace or Right Shift = Select
  controller (Xbox-style): A/B/X/Y = Cross/Circle/Square/Triangle, LB/RB = L1/R1,
            LT/RT = L2/R2, the sticks (click = L3/R3), d-pad, Start, Back = Select
  F11 or Alt+Enter = fullscreen, Esc or closing the window = quit (the memory card is saved)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_controller_make_dualshock_buttons() {
        let held = |keys: &'static [Key]| move |k: Key| keys.contains(&k);
        assert_eq!(pad_state(held(&[Key::Char('X')]), &[]), (pad::CROSS, [0x80; 4]));
        assert_eq!(pad_state(held(&[Key::Enter, Key::Char('S'), Key::Char('3')]), &[]).0, pad::START | pad::TRIANGLE | pad::R2);
        assert_eq!(pad_state(held(&[Key::Backspace]), &[]).0, pad::SELECT);
        // opposite directions cancel out
        assert_eq!(pad_state(held(&[Key::Left, Key::Right, Key::Up]), &[]).0, pad::UP);
        let g = Gamepad { buttons: gp::SOUTH | gp::NORTH | gp::R_STICK, lt: 200, ..Default::default() };
        assert_eq!(pad_state(held(&[]), &[g]).0, pad::CROSS | pad::TRIANGLE | pad::R3 | pad::L2);
        // a light touch on a trigger isn't a press
        assert_eq!(pad_state(held(&[]), &[Gamepad { rt: 30, ..Default::default() }]).0, 0);
    }

    #[test]
    fn controller_sticks_go_where_the_dualshock_has_them() {
        let none = |_: Key| false;
        // [right X, right Y, left X, left Y]; up on a controller is positive, on a PS2 it's 0
        let g = Gamepad { lx: i16::MIN, ly: i16::MAX, rx: i16::MAX, ry: 0, ..Default::default() };
        assert_eq!(pad_state(none, &[g]).1, [0xFF, 0x80, 0x00, 0x00]);
        assert_eq!(pad_state(none, &[Gamepad { ly: i16::MIN, ..Default::default() }]).1, [0x80, 0x80, 0x80, 0xFF]);
        assert_eq!(pad_state(none, &[Gamepad::default()]).1, [0x80; 4]);
    }

    #[test]
    fn press_holds_from_its_start_for_its_length() {
        let p = [Press { at: 100, len: 50, buttons: pad::START }, Press { at: 120, len: 10, buttons: pad::CROSS }];
        assert_eq!(pressed_at(&p, 99), 0);
        assert_eq!(pressed_at(&p, 100), pad::START);
        assert_eq!(pressed_at(&p, 125), pad::START | pad::CROSS);
        assert_eq!(pressed_at(&p, 150), 0);
    }

    #[test]
    fn the_window_shows_exactly_the_screenshot_picture() {
        let gs = vec![0xFF11_2233, 0xFF00_00FF, 0xFFFF_0000, 0xFF80_8080];
        let mut f = Frame { pixels: vec![], width: 0, height: 0, aspect: 4.0 / 3.0 };
        f.from_picture(Some((2, 2, gs.clone())));
        // GDI wants 0x00RRGGBB; the GS's picture has red in the low byte
        assert_eq!(f.pixels, [0x0033_2211, 0x00FF_0000, 0x0000_00FF, 0x0080_8080]);
        assert_eq!(f.to_picture(), gs);
        // display off: black, the same size as before
        f.from_picture(None);
        assert_eq!((f.width, f.height, f.pixels.iter().all(|&p| p == 0)), (2, 2, true));
    }
}
