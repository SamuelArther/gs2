//! The sound chip with the real BIOS: OSDSYS's boot sounds, saved with `gs2 --wav`. Runs the
//! gs2 program twice at once and checks both runs saved exactly the same sound (GS2 is
//! deterministic), that the PS2 is silent until the boot animation starts (about 0.78 seconds
//! in) and that the boot sound then comes out.
//!
//! The sound's MD5 is printed rather than checked against a fixed value: the CPUs' timing is
//! still being made more exact, and every such change rightly moves the sound a little.
//!
//! And GTA III's intro movie (if there's an image of it in ~/Games/PS2, or one named by
//! GS2_DISC): its sound comes through core 0's AutoDMA input, and is heard.
//! Skips (and says so) when there's no BIOS or disc.

use std::process::Command;

/// 400 million EE instructions: 1.36 seconds of PS2 time.
const STEPS: &str = "400000000";

fn wav_samples(bytes: &[u8]) -> Vec<i16> {
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[36..40], b"data");
    bytes[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

/// The MD5 of some bytes (RFC 1321), to print a short fingerprint of the sound.
fn md5(data: &[u8]) -> String {
    let s: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend(bits.to_le_bytes());
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk.chunks(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(s[i]));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d]) { *x = x.wrapping_add(y); }
    }
    h.iter().flat_map(|x| x.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

#[test]
fn md5_known_answers() {
    assert_eq!(md5(b""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(md5(b"The quick brown fox jumps over the lazy dog"), "9e107d9d372bb6826bd81d3542a419d6");
}

#[test]
fn osdsys_boot_sound_is_deterministic_and_not_silent() {
    if let Err(e) = gs2::bios::load(None) {
        eprintln!("skipping the boot sound test: {e}");
        return;
    }
    let dir = std::env::temp_dir();
    let files: Vec<_> = ["a", "b"].iter().map(|n| dir.join(format!("gs2-sound-test-{}-{n}.wav", std::process::id()))).collect();
    let children: Vec<_> = files
        .iter()
        .map(|f| {
            Command::new(env!("CARGO_BIN_EXE_gs2"))
                .args(["--no-memcard", "--steps", STEPS, "--wav"])
                .arg(f)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("run gs2")
        })
        .collect();
    for c in children {
        let r = c.wait_with_output().expect("gs2 ran");
        assert!(r.status.success(), "gs2 failed:\n{}", String::from_utf8_lossy(&r.stdout));
    }
    let bytes: Vec<Vec<u8>> = files.iter().map(|f| std::fs::read(f).expect("the WAV was saved")).collect();
    for f in &files { let _ = std::fs::remove_file(f); }
    let sums: Vec<String> = bytes.iter().map(|b| md5(b)).collect();
    println!("boot sound MD5 {} ({} bytes)", sums[0], bytes[0].len());
    assert_eq!(sums[0], sums[1], "two runs, the same sound");

    let s = wav_samples(&bytes[0]);
    // 48,000 stereo samples a second: 1.36 seconds is about 65,000 of each
    let seconds = s.len() as f64 / 2.0 / 48_000.0;
    assert!((1.3..1.4).contains(&seconds), "{seconds} s");
    let at = |t: f64| (t * 48_000.0) as usize * 2;
    let peak = |from: f64, to: f64| s[at(from)..at(to).min(s.len())].iter().map(|x| (*x as i32).abs()).max().unwrap_or(0);
    assert_eq!(peak(0.0, 0.7), 0, "silent before the boot animation");
    let loud = peak(1.2, 1.36);
    assert!(loud > 1000, "the boot sound is playing: peak {loud}");
    let rms = (s[at(1.2)..].iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / (s.len() - at(1.2)) as f64).sqrt();
    assert!(rms > 300.0, "rms {rms}");
}

fn disc() -> Option<std::path::PathBuf> {
    if let Ok(d) = std::env::var("GS2_DISC") { return Some(d.into()); }
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).ok()?;
    std::fs::read_dir(std::path::PathBuf::from(home).join("Games").join("PS2")).ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("Grand Theft Auto III")))
}

#[test]
fn gta3_intro_movie_sound_comes_through_autodma() {
    let Ok(bios) = gs2::bios::load(None) else { return eprintln!("skipping: no BIOS") };
    let Some(iso) = disc() else { return eprintln!("skipping: no GTA III disc image") };
    let mut ps2 = gs2::ps2::Ps2::new(bios.rom);
    ps2.quiet();
    ps2.insert_disc(&iso).unwrap();
    ps2.fast_boot = true;
    ps2.bus.iop_io.spu2.capture = true;
    // 700 million instructions: 2.37 seconds; the movie starts at about 1.45
    let mut adma = 0;
    for i in 1..=700_000_000u64 {
        ps2.step().unwrap();
        if i % 1_000_000 == 0 { adma |= ps2.bus.iop_io.spu2.read16(0x1B0); }
    }
    assert_eq!(adma & 1, 1, "core 0's AutoDMA never went on");
    let audio = ps2.bus.iop_io.spu2.take_audio();
    let secs = audio.len() as f64 / 2.0 / 48_000.0;
    assert!(secs > 2.3, "only {secs:.2} seconds of sound");
    let from = |s: f64| (s * 48_000.0) as usize * 2;
    let movie = &audio[from(1.5)..];
    let peak = movie.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0);
    let rms = (movie.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / movie.len() as f64).sqrt();
    println!("GTA III movie sound: peak {peak}, rms {rms:.0}, md5 {}", md5(&audio.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>()));
    assert!(peak > 3000 && rms > 300.0, "the movie is too quiet: peak {peak}, rms {rms:.0}");
}
