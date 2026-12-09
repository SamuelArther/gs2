//! A DualShock 2 controller, as the SIO2 talks to it. Every exchange starts with the host
//! sending 0x01 (it's for a controller) and a command byte; the pad answers each byte as it
//! goes: 0xFF, then its mode (the high nibble the kind, the low nibble how many halfwords of
//! data follow), then 0x5A, then the data.
//!
//! | Mode | ID | Data |
//! |---|---|---|
//! | digital | 0x41 | the buttons (2 bytes, a 0 bit = pressed) |
//! | analog | 0x73 | the buttons, then the right stick X/Y and the left stick X/Y (0x80 = centred) |
//! | DualShock 2 | 0x79 | all that, then 12 pressure bytes (right, left, up, down, triangle, circle, cross, square, L1, R1, L2, R2) |
//! | config | 0xF3 | the answer to a configuration command (6 bytes) |
//!
//! Commands: 0x42 read the buttons (and set the motors), 0x43 enter or leave config mode
//! (outside config mode it reads the buttons too), and in config mode 0x40 (set VREF), 0x41
//! (which buttons are reported), 0x44 (set digital/analog and lock), 0x45 (what pad is this),
//! 0x46, 0x47 and 0x4C (its motor and mode tables), 0x4D (map the motors) and 0x4F (turn on
//! pressure-sensitive buttons). (From the publicly documented DualShock protocol.)

/// Button bits for `Pad::buttons` (1 = held), in the order the pad sends them.
pub const SELECT: u16 = 1 << 0;
pub const L3: u16 = 1 << 1;
pub const R3: u16 = 1 << 2;
pub const START: u16 = 1 << 3;
pub const UP: u16 = 1 << 4;
pub const RIGHT: u16 = 1 << 5;
pub const DOWN: u16 = 1 << 6;
pub const LEFT: u16 = 1 << 7;
pub const L2: u16 = 1 << 8;
pub const R2: u16 = 1 << 9;
pub const L1: u16 = 1 << 10;
pub const R1: u16 = 1 << 11;
pub const TRIANGLE: u16 = 1 << 12;
pub const CIRCLE: u16 = 1 << 13;
pub const CROSS: u16 = 1 << 14;
pub const SQUARE: u16 = 1 << 15;

/// A button's name (as in `--press`), and its bit.
pub fn button(name: &str) -> Option<u16> {
    let names = [
        ("select", SELECT), ("l3", L3), ("r3", R3), ("start", START), ("up", UP), ("right", RIGHT), ("down", DOWN),
        ("left", LEFT), ("l2", L2), ("r2", R2), ("l1", L1), ("r1", R1), ("triangle", TRIANGLE), ("circle", CIRCLE),
        ("cross", CROSS), ("x", CROSS), ("square", SQUARE),
    ];
    names.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|&(_, b)| b)
}

/// The order of the pressure bytes, by button.
const PRESSURE: [u16; 12] = [RIGHT, LEFT, UP, DOWN, TRIANGLE, CIRCLE, CROSS, SQUARE, L1, R1, L2, R2];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Digital,
    Analog,
    Pressure,
}

#[derive(Clone)]
pub struct Pad {
    /// the buttons held (see the constants above)
    pub buttons: u16,
    /// right stick X, Y, left stick X, Y (0x80 = centred)
    pub sticks: [u8; 4],
    mode: Mode,
    config: bool,
    /// 0x4F asked for the pressure bytes: they come with the next analog mode
    pressure_wanted: bool,
    /// the motor mapping (0x4D)
    motors: [u8; 6],
    /// how many exchanges it's answered
    pub polls: u64,
}

impl Default for Pad {
    fn default() -> Self { Pad::new() }
}

impl Pad {
    pub fn new() -> Pad {
        Pad {
            buttons: 0,
            sticks: [0x80; 4],
            mode: Mode::Digital,
            config: false,
            pressure_wanted: false,
            motors: [0xFF; 6],
            polls: 0,
        }
    }

    fn id(&self) -> u8 {
        if self.config { return 0xF3; }
        match self.mode {
            Mode::Digital => 0x41,
            Mode::Analog => 0x73,
            Mode::Pressure => 0x79,
        }
    }

    fn report(&self) -> Vec<u8> {
        let b = !self.buttons;
        let mut d = vec![b as u8, (b >> 8) as u8];
        if self.mode != Mode::Digital { d.extend(self.sticks); }
        if self.mode == Mode::Pressure {
            d.extend(PRESSURE.iter().map(|&p| if self.buttons & p != 0 { 0xFF } else { 0 }));
        }
        d
    }

    /// One exchange: the bytes the host sends (starting with 0x01) in, the pad's answer out
    /// (as long as what was sent). None if it isn't for a controller.
    pub fn exchange(&mut self, cmd: &[u8]) -> Option<Vec<u8>> {
        if cmd.first() != Some(&0x01) || cmd.len() < 2 { return None; }
        self.polls += 1;
        let arg = |i: usize| cmd.get(i).copied().unwrap_or(0);
        let id = self.id();
        let data: Vec<u8> = match (cmd[1], self.config) {
            (0x42, _) | (0x43, false) => {
                let d = if self.config { vec![0; 6] } else { self.report() };
                if cmd[1] == 0x43 && arg(3) == 1 { self.config = true; }
                d
            }
            (0x43, true) => {
                if arg(3) == 0 {
                    self.config = false;
                    if self.pressure_wanted && self.mode == Mode::Analog { self.mode = Mode::Pressure; }
                }
                vec![0; 6]
            }
            (0x40, true) => vec![0, 0, 2, 0, 0, 0x5A],
            (0x41, true) => {
                if self.pressure_wanted { vec![0xFF, 0xFF, 0x03, 0, 0, 0x5A] } else { vec![0; 6] }
            }
            (0x44, true) => {
                self.mode = if arg(3) == 1 { Mode::Analog } else { Mode::Digital };
                if self.mode == Mode::Digital { self.pressure_wanted = false; }
                vec![0; 6]
            }
            (0x45, true) => vec![0x03, 0x02, (self.mode != Mode::Digital) as u8, 0x02, 0x01, 0x00],
            (0x46, true) => if arg(3) == 0 { vec![0, 0, 1, 2, 0, 0x0A] } else { vec![0, 0, 1, 1, 1, 0x14] },
            (0x47, true) => vec![0, 0, 2, 0, 1, 0],
            (0x4C, true) => if arg(3) == 0 { vec![0, 0, 0, 4, 0, 0] } else { vec![0, 0, 0, 7, 0, 0] },
            (0x4D, true) => {
                let old = self.motors.to_vec();
                for i in 0..6 { self.motors[i] = arg(3 + i); }
                old
            }
            (0x4F, true) => {
                self.pressure_wanted = true;
                self.mode = Mode::Analog;
                vec![0, 0, 0, 0, 0, 0x5A]
            }
            _ => vec![0; 6],
        };
        let mut out = vec![0xFF, id, 0x5A];
        out.extend(data);
        out.resize(cmd.len(), 0);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digital_pad_reports_its_buttons_active_low() {
        let mut p = Pad::new();
        p.buttons = START | CROSS;
        let r = p.exchange(&[0x01, 0x42, 0, 0, 0]).unwrap();
        assert_eq!(r, [0xFF, 0x41, 0x5A, !0x08u8, !0x40u8]);
        assert_eq!(p.exchange(&[0x81, 0x42, 0, 0, 0]), None, "a memory card command isn't for the pad");
    }

    #[test]
    fn config_mode_switches_to_analog_and_dualshock_2() {
        let mut p = Pad::new();
        let x = |p: &mut Pad, c: &[u8]| p.exchange(&[c, &[0u8; 9][..9 - c.len()]].concat()).unwrap();
        assert_eq!(x(&mut p, &[0x01, 0x43, 0x00, 0x01])[1], 0x41, "entering config answers in the old mode");
        assert_eq!(x(&mut p, &[0x01, 0x45])[..9], [0xFF, 0xF3, 0x5A, 3, 2, 0, 2, 1, 0]);
        x(&mut p, &[0x01, 0x44, 0x00, 0x01, 0x03]);
        assert_eq!(x(&mut p, &[0x01, 0x45])[5], 1, "now analog");
        x(&mut p, &[0x01, 0x4F, 0x00, 0xFF, 0xFF, 0x03]);
        x(&mut p, &[0x01, 0x43, 0x00, 0x00]);
        p.buttons = CROSS;
        let r = p.exchange(&[0x01, 0x42, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(r[1], 0x79);
        assert_eq!(&r[5..9], &[0x80; 4], "sticks centred");
        assert_eq!(r[9 + 6], 0xFF, "cross pressed all the way");
        assert_eq!(r[9], 0);
    }
}
