//! VU1's EFU against a real PS2, point by point.
//!
//! tools/hw/efu-sweep/ is a PS2 program that runs every EFU instruction (ESIN, EATAN, EEXP,
//! ERSQRT, ...) on a real console's VU1 with 4096 inputs each and saves the answers to a USB
//! stick; its parse.py turns that into `tests/data/efu_hw.txt`. This test runs every one of
//! those inputs through GS2's VU1 the same way (the EFU instruction on vf1, WAITP, MFP) and
//! checks GS2 gives exactly the same bits.
//!
//! Until the real measurements exist the file isn't there, and this test says MISSING. That
//! is not a pass: under the strict run (`FROM0_STRICT=1`, tools/verify.py) a missing file
//! fails. `GS2_EFU_FIXTURE=path` checks a different file.

use gs2::vu::Vu;
use std::collections::BTreeMap;
use std::path::PathBuf;

const NOPU: u32 = 0x0000_02FF;
const NOPL: u32 = 0x8000_033C;
const EBIT: u32 = 1 << 30;

/// The 0x40 group's "special" lower instructions, numbered as GS2 numbers them.
fn lox(e: u32, dest: u32, ft: u32, fs: u32) -> u32 {
    0x8000_0000 | (dest << 21) | (ft << 16) | (fs << 11) | ((e >> 2) << 6) | 0x3C | (e & 3)
}
fn mfp(dest: u32, ft: u32) -> u32 { lox(0x64, dest, ft, 0) }
fn waitp() -> u32 { lox(0x7B, 0, 0, 0) }
fn iaddiu(it: u32, is: u32, imm: u32) -> u32 { (0x08 << 25) | (((imm >> 11) & 0xF) << 21) | (it << 16) | (is << 11) | (imm & 0x7FF) }
fn isubiu(it: u32, is: u32, imm: u32) -> u32 { iaddiu(it, is, imm) | (1 << 25) }
fn lq(dest: u32, ft: u32, is: u32, imm: u32) -> u32 { (dest << 21) | (ft << 16) | (is << 11) | (imm & 0x7FF) }
fn sq(dest: u32, fs: u32, it: u32, imm: u32) -> u32 { (0x01 << 25) | (dest << 21) | (it << 16) | (fs << 11) | (imm & 0x7FF) }
fn ibne(it: u32, is: u32, off: i32) -> u32 { (0x29 << 25) | (it << 16) | (is << 11) | (off as u32 & 0x7FF) }

/// Each EFU instruction: name, GS2's number for it, the lanes it reads (0 = x .. 3 = w), and
/// the dest bits Sony's assembler gives it (the one-lane ones use fsf = x instead).
const OPS: [(&str, u32, &[usize], u32); 13] = [
    ("ESADD", 0x70, &[0, 1, 2], 0xE),
    ("ERSADD", 0x71, &[0, 1, 2], 0xE),
    ("ELENG", 0x72, &[0, 1, 2], 0xE),
    ("ERLENG", 0x73, &[0, 1, 2], 0xE),
    ("EATANxy", 0x74, &[0, 1], 0xC),
    ("EATANxz", 0x75, &[0, 2], 0xA),
    ("ESUM", 0x76, &[0, 1, 2, 3], 0xF),
    ("ESQRT", 0x78, &[0], 0),
    ("ERSQRT", 0x79, &[0], 0),
    ("ERCPR", 0x7A, &[0], 0),
    ("ESIN", 0x7C, &[0], 0),
    ("EATAN", 0x7D, &[0], 0),
    ("EEXP", 0x7E, &[0], 0),
];

fn op_named(name: &str) -> Option<usize> { OPS.iter().position(|o| o.0 == name) }

/// The EFU instruction `op` reading vf`fs`.
fn efu(op: usize, fs: u32) -> u32 { lox(OPS[op].1, OPS[op].3, 0, fs) }

fn load(vu: &mut Vu, pairs: &[(u32, u32)]) {
    for (n, (u, l)) in pairs.iter().enumerate() {
        vu.code[8 * n..8 * n + 4].copy_from_slice(&l.to_le_bytes());
        vu.code[8 * n + 4..8 * n + 8].copy_from_slice(&u.to_le_bytes());
    }
}

fn run(vu: &mut Vu) {
    vu.start(0);
    vu.run(1_000_000, &mut None);
    assert!(vu.error.is_none(), "{:?}", vu.error);
    assert!(!vu.running, "the program should have ended");
}

/// A VU1 set up to run instruction `op` once on vf1 (as the sweep and ps2autotests do).
fn one_op_vu(op: usize) -> Vu {
    let mut vu = Vu::new(1);
    load(&mut vu, &[(NOPU, efu(op, 1)), (NOPU, waitp()), (NOPU, mfp(0xF, 2)), (NOPU | EBIT, NOPL), (NOPU, NOPL)]);
    vu
}

/// GS2's answer for `op` on `lanes`, run on `vu` (from `one_op_vu(op)`).
fn gs2_answer(vu: &mut Vu, lanes: [u32; 4]) -> u32 {
    vu.vf[1] = lanes;
    vu.vf[2] = [0xCCCC_CCCC; 4];
    run(vu);
    vu.vf[2][0]
}

fn fixture() -> PathBuf {
    match std::env::var("GS2_EFU_FIXTURE") {
        Ok(p) => PathBuf::from(p),
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("efu_hw.txt"),
    }
}

/// How far apart two floats are, in steps of the last bit (sign + size order).
fn ulps(a: u32, b: u32) -> i64 {
    let ord = |x: u32| if x & 0x8000_0000 != 0 { -((x & 0x7FFF_FFFF) as i64) } else { x as i64 };
    ord(a) - ord(b)
}

#[test]
fn efu_matches_a_real_ps2_at_every_measured_point() {
    let path = fixture();
    let Ok(text) = std::fs::read_to_string(&path) else {
        let msg = format!(
            "MISSING: {} (real-PS2 EFU measurements: run tools/hw/efu-sweep on a PS2, see its HOW-TO.md, then parse.py)",
            path.display()
        );
        if std::env::var("FROM0_STRICT").is_ok_and(|v| v == "1") {
            panic!("{msg}\nA missing input is never a pass.");
        }
        eprintln!("{msg}\nNot checked (and NOT a pass).");
        return;
    };
    let mut vus: Vec<Vu> = (0..OPS.len()).map(one_op_vu).collect();
    // per instruction: points, wrong, worst ulps, first few wrong ones
    let mut tally: BTreeMap<usize, (u32, u32, i64, Vec<String>)> = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        let bad_line = || -> ! { panic!("{}:{}: can't read {line:?}", path.display(), n + 1) };
        let hex = |w: &str| u32::from_str_radix(w.trim(), 16).unwrap_or_else(|_| bad_line());
        let Some((lhs, want)) = line.split_once(" = ") else { bad_line() };
        let mut words = lhs.split_whitespace();
        let Some(op) = op_named(words.next().unwrap_or_default()) else { bad_line() };
        let ins: Vec<u32> = words.map(hex).collect();
        let want = hex(want);
        if ins.len() != OPS[op].2.len() { bad_line(); }
        let mut lanes = [0u32; 4];
        for (&lane, &v) in OPS[op].2.iter().zip(&ins) { lanes[lane] = v; }
        let got = gs2_answer(&mut vus[op], lanes);
        let t = tally.entry(op).or_default();
        t.0 += 1;
        if got != want {
            t.1 += 1;
            let d = ulps(got, want);
            if d.abs() > t.2.abs() { t.2 = d; }
            if t.3.len() < 8 {
                let shown: Vec<String> = ins.iter().map(|v| format!("{v:08x}")).collect();
                t.3.push(format!("{} {} -> GS2 {got:08x}, PS2 {want:08x} ({d:+} ulp)", OPS[op].0, shown.join(" ")));
            }
        }
    }
    let (mut points, mut wrong) = (0, 0);
    for (op, (n, bad, worst, examples)) in &tally {
        eprintln!("{:8} {bad:5} of {n:5} differ{}", OPS[*op].0, if *bad > 0 { format!(" (worst {worst:+} ulp)") } else { String::new() });
        for e in examples { eprintln!("           {e}"); }
        points += n;
        wrong += bad;
    }
    assert!(points > 0, "{} has no points in it", path.display());
    assert_eq!(wrong, 0, "GS2's EFU differs from the real PS2 at {wrong} of {points} points (listed above)");
}

/// The sweep program's VU1 loop (efu_sweep.c write_program, the same instructions) gives the
/// same answers in GS2 as running the instruction once per input: a check that the loop and
/// its encodings are right, so a real PS2 running it measures what this test compares.
#[test]
fn the_sweep_loop_measures_the_same_as_one_instruction_at_a_time() {
    const BATCH: u32 = 512;
    let inputs: Vec<[u32; 4]> = (0..40u32)
        .map(|i| {
            let f = |k: u32| (0.1f32 + (i * 4 + k) as f32 * 0.137).to_bits() ^ if (i + k) % 5 == 0 { 0x8000_0000 } else { 0 };
            [f(0), f(1), f(2), f(3)]
        })
        .collect();
    for op in 0..OPS.len() {
        let mut vu = Vu::new(1);
        let mut prog = vec![(NOPU, iaddiu(1, 0, 0)), (NOPU, iaddiu(2, 0, inputs.len() as u32)), (NOPU, iaddiu(3, 0, BATCH))];
        let top = prog.len() as i32;
        prog.push((NOPU, lq(0xF, 1, 1, 0)));
        prog.extend([(NOPU, NOPL); 4]);
        prog.extend([(NOPU, efu(op, 1)), (NOPU, waitp()), (NOPU, mfp(0xF, 2)), (NOPU, isubiu(2, 2, 1)), (NOPU, iaddiu(1, 1, 1))]);
        prog.extend([(NOPU, NOPL), (NOPU, NOPL), (NOPU, sq(0xF, 2, 3, 0))]);
        let here = prog.len() as i32;
        prog.push((NOPU, ibne(2, 0, top - (here + 1))));
        prog.extend([(NOPU, iaddiu(3, 3, 1)), (NOPU | EBIT, NOPL), (NOPU, NOPL)]);
        load(&mut vu, &prog);
        for (i, v) in inputs.iter().enumerate() {
            for lane in 0..4 {
                let at = i * 16 + lane * 4;
                vu.data[at..at + 4].copy_from_slice(&v[lane].to_le_bytes());
            }
        }
        run(&mut vu);
        let mut single = one_op_vu(op);
        for (i, v) in inputs.iter().enumerate() {
            let at = (BATCH as usize + i) * 16;
            let looped = u32::from_le_bytes(vu.data[at..at + 4].try_into().unwrap());
            let mut lanes = [0u32; 4];
            for &lane in OPS[op].2 { lanes[lane] = v[lane]; }
            assert_eq!(looped, gs2_answer(&mut single, lanes), "{} input {i}", OPS[op].0);
        }
    }
}
