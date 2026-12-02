//! Generated tests of single VALU instructions against RDNA2 semantics.
//!
//! Each case is one instruction (in one of the encodings and with the
//! modifiers the title's programs use: `victory shader-info --ops` counts
//! them) inside a compute program of 256 lanes: every lane loads its own
//! operands (v1-v3) and the destination's old value (v4) from a buffer,
//! runs the instruction into v0 and stores v0. The operands are edge cases
//! (NaN, ±0, denormals, ±inf, the integer extremes, 16-bit halves); the
//! expected results are written here from AMD's RDNA2 ISA reference
//! (`Want`), not from the translator. Every case is lowered twice, as for
//! another host and as for an AMD RDNA host (`lower::TEST_RDNA`), and once
//! more with a third of the lanes outside EXEC (they must keep v4).
//!
//! Where the hardware itself is free, a case takes either result:
//! f32 denormals (the console's MODE flushes them, a host may keep them;
//! inputs and outputs separately), the payload of a NaN, a fused or
//! unfused multiply-add where the translation documents FMad, the sign of
//! a zero after `clamp` or `omod`, and a last-place difference of the
//! approximate operations (`v_rcp_f32`...).
//!
//! Scalar operations read their operands with `v_readfirstlane_b32` in
//! groups of 1024 whose operands are alike in each run of 64 lanes: a
//! compute program without the console's cross-lane instructions declares
//! no wave size, so a host wave of 64 reads its first lane for both of the
//! console's waves of 32 it holds (exact only for values alike in the
//! group, which the title's uses read: divisions by a constant).
//!
//! On the hardware adapter (WARP when there is none); without a device
//! nothing runs. A failing run lists every case that differs, with a few
//! of its lanes; `VICTORY_ISA_ALL=1` lists every lane.

use super::host::{Dispatch, Host, Root, Stride, View};
use super::lower;
use crate::gfx10::{self, Encoding};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};

/// Lanes of the program (one group, waves of 32).
const LANES: usize = 256;

// ---- encodings ----

const fn v(n: u8) -> u16 {
    256 + n as u16
}
/// Inline constant codes.
const K0: u16 = 128;
const K1: u16 = 129;
const KF_HALF: u16 = 240;
const KF_ONE: u16 = 242;
const KF_MINUS_ONE: u16 = 243;
const VCC: u16 = 106;
/// The literal operand code, and the literal the cases give it.
const LITERAL: u16 = 255;
const LIT: u32 = 0x3E2A_AAAB;
const S_ENDPGM: u32 = 0xBF81_0000;

#[derive(Clone, Copy, Default, Debug)]
struct Mods {
    abs: u8,
    neg: u8,
    neg_hi: u8,
    opsel: u8,
    opsel_hi: u8,
    clamp: bool,
    omod: u8,
}

fn opcode(name: &str) -> (Encoding, u32) {
    let (e, o) = gfx10::valu_opcode(name).unwrap_or_else(|| panic!("no opcode for {name}"));
    (e, u32::from(o))
}

/// The VOP1/VOP2/VOPC form; `lit` follows (madak/madmk, or a source 255).
fn e32(name: &str, dst: u8, src: &[u16], lit: Option<u32>) -> Vec<u32> {
    let (e, o) = opcode(name);
    let s0 = u32::from(src[0]);
    let vsrc1 = || u32::from(src[1] - 256);
    let mut w = vec![match e {
        Encoding::Vop1 => 0x7E00_0000 | u32::from(dst) << 17 | o << 9 | s0,
        Encoding::Vop2 => o << 25 | u32::from(dst) << 17 | vsrc1() << 9 | s0,
        Encoding::Vopc => 0x7C00_0000 | o << 17 | vsrc1() << 9 | s0,
        _ => panic!("{name} has no 32-bit form"),
    }];
    w.extend(lit.or(src.contains(&LITERAL).then_some(LIT)));
    w
}

/// The VOP3 opcode of `name`.
fn vop3_opcode(name: &str) -> u32 {
    match opcode(name) {
        (Encoding::Vop1, o) => 0x180 + o,
        (Encoding::Vop2, o) => 0x100 + o,
        (Encoding::Vopc | Encoding::Vop3, o) => o,
        _ => panic!("{name} has no VOP3 form"),
    }
}

/// The VOP3 form (a compare's `dst` is its SGPR).
fn e64(name: &str, dst: u8, src: &[u16], m: Mods) -> Vec<u32> {
    let o = vop3_opcode(name);
    let s = |i: usize| u32::from(src.get(i).copied().unwrap_or(K0));
    vec![
        0xD400_0000
            | o << 16
            | u32::from(m.clamp) << 15
            | u32::from(m.opsel & 15) << 11
            | u32::from(m.abs & 7) << 8
            | u32::from(dst),
        u32::from(m.neg & 7) << 29 | u32::from(m.omod & 3) << 27 | s(2) << 18 | s(1) << 9 | s(0),
    ]
    .into_iter()
    .chain(src.contains(&LITERAL).then_some(LIT))
    .collect()
}

/// The VOP3P form.
fn vop3p(name: &str, dst: u8, src: &[u16], m: Mods) -> Vec<u32> {
    let (e, o) = opcode(name);
    assert_eq!(e, Encoding::Vop3p, "{name}");
    let s = |i: usize| u32::from(src.get(i).copied().unwrap_or(K0));
    vec![
        0xCC00_0000
            | o << 16
            | u32::from(m.clamp) << 15
            | u32::from(m.opsel_hi >> 2 & 1) << 14
            | u32::from(m.opsel & 7) << 11
            | u32::from(m.neg_hi & 7) << 8
            | u32::from(dst),
        u32::from(m.neg & 7) << 29
            | u32::from(m.opsel_hi & 3) << 27
            | s(2) << 18
            | s(1) << 9
            | s(0),
    ]
}

#[derive(Clone, Copy, Debug)]
struct Sd {
    dst_sel: u8,
    dst_unused: u8,
    sel: [u8; 2],
    sext: u8,
}

const DWORD: u8 = 6;
const WORD0: u8 = 4;
const WORD1: u8 = 5;
const PAD: u8 = 0;
const PRESERVE: u8 = 2;

/// The SDWA form (src0 a VGPR).
fn sdwa(name: &str, dst: u8, src: &[u16], sd: Sd) -> Vec<u32> {
    let (e, o) = opcode(name);
    let first = match e {
        Encoding::Vop1 => 0x7E00_0000 | u32::from(dst) << 17 | o << 9 | 0xF9,
        Encoding::Vop2 => o << 25 | u32::from(dst) << 17 | u32::from(src[1] - 256) << 9 | 0xF9,
        Encoding::Vopc => 0x7C00_0000 | o << 17 | u32::from(src[1] - 256) << 9 | 0xF9,
        _ => panic!("{name} has no SDWA form"),
    };
    let (dst_sel, dst_unused) = if e == Encoding::Vopc {
        (0, 0)
    } else {
        (sd.dst_sel, sd.dst_unused)
    };
    let ext = u32::from(src[0] - 256)
        | u32::from(dst_sel) << 8
        | u32::from(dst_unused) << 11
        | u32::from(sd.sel[0]) << 16
        | u32::from(sd.sext & 1) << 19
        | u32::from(sd.sel[1]) << 24
        | u32::from(sd.sext >> 1 & 1) << 27;
    vec![first, ext]
}

/// The DPP16 form (all rows and banks).
fn dpp16(name: &str, dst: u8, src: &[u16], ctrl: u16, bound_ctrl: bool, fi: bool) -> Vec<u32> {
    let (e, o) = opcode(name);
    let first = match e {
        Encoding::Vop1 => 0x7E00_0000 | u32::from(dst) << 17 | o << 9 | 0xFA,
        Encoding::Vop2 => o << 25 | u32::from(dst) << 17 | u32::from(src[1] - 256) << 9 | 0xFA,
        _ => panic!("{name}: no DPP form here"),
    };
    let ext = u32::from(src[0] - 256)
        | u32::from(ctrl) << 8
        | u32::from(fi) << 18
        | u32::from(bound_ctrl) << 19
        | 0xFF << 24;
    vec![first, ext]
}

/// The DPP8 form.
fn dpp8(name: &str, dst: u8, src: &[u16], sel: u32) -> Vec<u32> {
    let (e, o) = opcode(name);
    let first = match e {
        Encoding::Vop1 => 0x7E00_0000 | u32::from(dst) << 17 | o << 9 | 0xE9,
        Encoding::Vop2 => o << 25 | u32::from(dst) << 17 | u32::from(src[1] - 256) << 9 | 0xE9,
        _ => panic!("{name}: no DPP form here"),
    };
    vec![first, u32::from(src[0] - 256) | sel << 8]
}

/// SOP1 `name sdst, src0`.
fn sop1(name: &str, sdst: u8, src0: u8) -> u32 {
    let (e, o) = opcode(name);
    assert_eq!(e, Encoding::Sop1, "{name}");
    0xBE80_0000 | u32::from(sdst) << 16 | o << 8 | u32::from(src0)
}

/// The program around `body`: v1-v5 loaded (32 bytes a lane), v0 = v4,
/// v7 = 1; with `masked`, the lanes whose v5 is 0 leave EXEC for `body`.
/// v0 is stored (4 bytes a lane).
fn program(body: &[u32], masked: bool) -> Vec<u32> {
    let mut w = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0 (the operands)
        0xF408_0302,
        0xFA00_0020, // s_load_dwordx4 s[12:15], s[4:5], 0x20 (the results)
        0x3428_0085, // v_lshlrev_b32 v20, 5, v0
        0x342A_0082, // v_lshlrev_b32 v21, 2, v0
        0xBF8C_0000, // s_waitcnt 0
        0xE038_1000,
        0x8002_0114, // buffer_load_dwordx4 v[1:4], v20, s[8:11], 0 offen
        0xE038_1010,
        0x8002_0514, // buffer_load_dwordx4 v[5:8], v20, s[8:11], 0 offen offset:16
        0xBF8C_0000, // s_waitcnt 0
        0x7E00_0304, // v_mov_b32 v0, v4
        0x7E0E_0281, // v_mov_b32 v7, 1
    ];
    if masked {
        w.extend(e32("v_cmp_ne_u32", 0, &[K0, v(5)], None));
        w.push(sop1("s_and_saveexec_b32", 20, VCC as u8));
    }
    w.extend_from_slice(body);
    if masked {
        w.push(sop1("s_mov_b32", 126, 20)); // exec_lo = s20
    }
    w.extend([0xE070_1000, 0x8003_0015]); // buffer_store_dword v0, v21, s[12:15], 0 offen
    w.push(S_ENDPGM);
    w
}

fn native(words: &[u32], group: usize) -> NativeProgram {
    let table = |kind, at| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: at,
        lower_bound: 0,
        stride: 4,
        dwords: 4,
        user_data: 4,
        slot: 1,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 24,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![table(ResourceType::Srv, 0), table(ResourceType::Uav, 8)],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [group as u32, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

// ---- what the hardware gives ----

/// An acceptable result.
#[derive(Clone, Copy, Debug)]
enum Want {
    Bits(u32),
    /// An f32 within `ulp` units in the last place (any NaN for a NaN;
    /// `zs`: a zero of either sign).
    F32 {
        bits: u32,
        ulp: u32,
        zs: bool,
    },
    /// A zero of either sign on an AMD RDNA host ([`RDNA_LEGACY`]).
    RdnaZero,
    /// Two f16 halves.
    Halves(Half, Half),
}

/// An f16 result: within `ulp` of `bits` (the rounding to nearest even);
/// `rtz`, the rounding toward zero, too while [`RTZ_OK`]; `zs`: a zero of
/// either sign.
#[derive(Clone, Copy, Debug)]
enum Half {
    Bits(u16),
    F16 {
        bits: u16,
        ulp: u16,
        rtz: u16,
        zs: bool,
    },
}

/// Whether f16 results may be rounded toward zero: the host's f32-to-f16
/// conversion does so (D3D allows it; measured on an RX 9070 XT and an RTX
/// 4070), and the translation uses it as it is unless
/// `VICTORY_F16_NEAREST=1` (`lower::f16_nearest_on`). Overflow then gives
/// the largest half, not infinity.
static RTZ_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether the translation is for an AMD RDNA host with `rdna::LEGACY`: a
/// `v_mul_legacy_f32` by a nonzero constant is a plain product there, whose
/// zero takes the sign of the other factor (documented at `rdna::LEGACY`).
static RDNA_LEGACY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Want {
    fn f32(bits: u32) -> Self {
        Want::F32 {
            bits,
            ulp: 0,
            zs: false,
        }
    }

    fn matches(self, got: u32) -> bool {
        match self {
            Want::Bits(b) => got == b,
            Want::F32 { bits, ulp, zs } => {
                if is_nan32(bits) {
                    return is_nan32(got);
                }
                if is_nan32(got) {
                    return false;
                }
                if zs && bits & 0x7FFF_FFFF == 0 && got & 0x7FFF_FFFF == 0 {
                    return true;
                }
                if ulp == 0 {
                    return got == bits;
                }
                (ord32(got) - ord32(bits)).unsigned_abs() <= u64::from(ulp)
            }
            Want::Halves(lo, hi) => lo.matches(got as u16) && hi.matches((got >> 16) as u16),
            Want::RdnaZero => {
                RDNA_LEGACY.load(std::sync::atomic::Ordering::Relaxed) && got & 0x7FFF_FFFF == 0
            }
        }
    }
}

impl Half {
    fn matches(self, got: u16) -> bool {
        match self {
            Half::Bits(b) => got == b,
            Half::F16 { bits, ulp, rtz, zs } => {
                if is_nan16(bits) {
                    return is_nan16(got);
                }
                if is_nan16(got) {
                    return false;
                }
                if zs && bits & 0x7FFF == 0 && got & 0x7FFF == 0 {
                    return true;
                }
                if RTZ_OK.load(std::sync::atomic::Ordering::Relaxed) && got == rtz {
                    return true;
                }
                let ord = |h: u16| {
                    let m = i64::from(h & 0x7FFF);
                    if h & 0x8000 != 0 { -m } else { m }
                };
                if ulp == 0 {
                    got == bits
                } else {
                    (ord(got) - ord(bits)).unsigned_abs() <= u64::from(ulp)
                }
            }
        }
    }
}

fn ord32(b: u32) -> i64 {
    let m = i64::from(b & 0x7FFF_FFFF);
    if b & 0x8000_0000 != 0 { -m } else { m }
}

fn is_nan32(b: u32) -> bool {
    b & 0x7FFF_FFFF > 0x7F80_0000
}

fn is_nan16(h: u16) -> bool {
    h & 0x7FFF > 0x7C00
}

fn fl(b: u32) -> f32 {
    f32::from_bits(b)
}

/// The f32 MODE: denormal inputs and results flushed to zero, each or not.
#[derive(Clone, Copy, Debug)]
struct Ftz {
    inputs: bool,
    results: bool,
}

const FTZ_MODES: [Ftz; 4] = [
    Ftz {
        inputs: false,
        results: false,
    },
    Ftz {
        inputs: true,
        results: true,
    },
    Ftz {
        inputs: true,
        results: false,
    },
    Ftz {
        inputs: false,
        results: true,
    },
];

fn flush(b: u32, on: bool) -> u32 {
    if on && b & 0x7F80_0000 == 0 {
        b & 0x8000_0000
    } else {
        b
    }
}

/// Source `k` of an f32 operation: flushed, then abs and neg (sign bits).
fn fin(x: u32, k: usize, m: &Mods, z: Ftz) -> f32 {
    let mut b = flush(x, z.inputs);
    if m.abs >> k & 1 != 0 {
        b &= 0x7FFF_FFFF;
    }
    if m.neg >> k & 1 != 0 {
        b ^= 0x8000_0000;
    }
    fl(b)
}

/// An f32 result with its output modifiers and the MODE's flush. With
/// `omod` the flush may come before or after the scaling; with `clamp`
/// or `omod` a zero may have either sign (LLVM: omod does not keep the
/// sign of zero).
fn fout(r: f32, m: &Mods, z: Ftz, ulp: u32) -> Vec<Want> {
    let scale = [1.0f32, 2.0, 4.0, 0.5][usize::from(m.omod & 3)];
    let zs = m.clamp || m.omod != 0;
    let clamp = |x: f32| {
        if !m.clamp {
            x
        } else if x.is_nan() || x < 0.0 {
            0.0
        } else if x > 1.0 {
            1.0
        } else {
            x
        }
    };
    // Flushing by the exact result: one that rounded up to the smallest
    // normal number was below it (tininess before rounding).
    let tiny = |x: f32| z.results && x.to_bits() & 0x7FFF_FFFF == 0x0080_0000;
    let mut out = Vec::new();
    for early in [false, true] {
        if early && m.omod == 0 {
            continue;
        }
        let mut firsts = vec![if early {
            fl(flush(r.to_bits(), z.results))
        } else {
            r
        }];
        if early && tiny(r) {
            firsts.push(fl(r.to_bits() & 0x8000_0000));
        }
        for x in firsts {
            let x = clamp(x * scale);
            out.push(Want::F32 {
                bits: flush(x.to_bits(), z.results),
                ulp,
                zs,
            });
            if tiny(x) {
                out.push(Want::F32 {
                    bits: x.to_bits() & 0x8000_0000,
                    ulp,
                    zs,
                });
            }
        }
    }
    out
}

/// `h`, a zero of either sign accepted where `on` (a clamp: the ISA does
/// not say which zero a clamp of -0 gives).
fn zero_either(h: Half, on: bool) -> Half {
    match h {
        Half::F16 { bits, ulp, rtz, zs } => Half::F16 {
            bits,
            ulp,
            rtz,
            zs: zs || on,
        },
        h => h,
    }
}

/// RDNA2 `v_max_f32`: a NaN loses to a number; -0 below +0.
fn rmax(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return b;
    }
    if b.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_positive() { a } else { b };
    }
    if a > b { a } else { b }
}

fn rmin(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        return b;
    }
    if b.is_nan() {
        return a;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { a } else { b };
    }
    if a < b { a } else { b }
}

/// RDNA2 `v_med3_f32`: the minimum of three with a NaN among them, else
/// the ISA's pick by the maximum.
fn rmed3(a: f32, b: f32, c: f32) -> f32 {
    if a.is_nan() || b.is_nan() || c.is_nan() {
        return rmin(rmin(a, b), c);
    }
    let m = rmax(rmax(a, b), c);
    if m == a {
        rmax(b, c)
    } else if m == b {
        rmax(a, c)
    } else {
        rmax(a, b)
    }
}

fn legacy_mul(a: f32, b: f32) -> f32 {
    if a == 0.0 || b == 0.0 { 0.0 } else { a * b }
}

/// `v_fma_legacy_f32`, as RDNA 2 runs `v_mad_legacy_f32` and
/// `v_mac_legacy_f32`: sources flushed, `+0 + c` where a factor is a zero,
/// else one rounding.
fn legacy_fma(a: f32, b: f32, c: f32) -> f32 {
    let flush = |x: f32| if x.is_subnormal() { x * 0.0 } else { x };
    let (a, b, c) = (flush(a), flush(b), flush(c));
    if a == 0.0 || b == 0.0 { 0.0 + c } else { a.mul_add(b, c) }
}

// ---- f16 ----

fn h2f(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = i32::from(h >> 10 & 0x1F);
    let m = f64::from(h & 0x3FF);
    sign * match e {
        0 => m * 2f64.powi(-24),
        31 if m == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        _ => (1.0 + m / 1024.0) * 2f64.powi(e - 15),
    }
}

/// `x` as an f16, rounded to nearest even or toward zero.
fn f2h(x: f64, rtz: bool) -> u16 {
    let sign: u16 = if x.is_sign_negative() { 0x8000 } else { 0 };
    if x.is_nan() {
        return 0x7E00 | sign;
    }
    let a = x.abs();
    if a == f64::INFINITY {
        return 0x7C00 | sign;
    }
    if a == 0.0 {
        return sign;
    }
    let mut e = (a.log2().floor() as i32).max(-14);
    // (`log2` of a value just below a power of two may round up to it.)
    while e > -14 && a / 2f64.powi(e - 10) < 1024.0 {
        e -= 1;
    }
    while a / 2f64.powi(e - 10) >= 2048.0 {
        e += 1;
    }
    // Units of the result's last place (exact: a power-of-two scale).
    let q = a / 2f64.powi(e - 10);
    let q = if rtz { q.trunc() } else { q.round_ties_even() };
    let m = q as u32;
    let bits = if e == -14 && m < 1024 {
        m
    } else {
        (((e + 15) as u32) << 10) + (m - 1024)
    };
    if bits >= 0x7C00 {
        return sign | if rtz { 0x7BFF } else { 0x7C00 };
    }
    sign | bits as u16
}

fn f16_want(x: f64, ulp: u16) -> Half {
    Half::F16 {
        bits: f2h(x, false),
        ulp,
        rtz: f2h(x, true),
        zs: false,
    }
}

// ---- operands ----

const F32S: &[u32] = &[
    0x0000_0000,
    0x8000_0000,
    0x0000_0001,
    0x807F_FFFF,
    0x0080_0000,
    0x3F80_0000,
    0xBF80_0000,
    0x3F00_0000,
    0xBF00_0000,
    0x3FC0_0000,
    0x4020_0000,
    0xC020_0000,
    0x4040_0000,
    0x3F7F_FFFF,
    0xB380_0000,
    0x7F7F_FFFF,
    0xFF7F_FFFF,
    0x7F80_0000,
    0xFF80_0000,
    0x7FC0_0000,
    0x7F80_0001,
    0xFFC0_0001,
    0x477F_E000,
    0x477F_F000,
    0x4780_0000,
    0x4F00_0000,
    0x4F80_0000,
    0xCF00_0000,
    0xCF00_0001,
    0x4B80_0001,
    0x437F_8000,
    0x437E_8000,
    0x3E9A_209B,
    0x4049_0FDB,
    0x4E6E_6B28,
    0x2EDB_E6FF,
    0x3380_0000,
    0x387F_C000,
    0xC2C8_0000,
    0x5F80_0000,
];

const INTS: &[u32] = &[
    0,
    1,
    2,
    3,
    0x1F,
    0x20,
    0x21,
    0x3F,
    0xFF,
    0x100,
    0x7FFF,
    0x8000,
    0xFFFF,
    0x1_0000,
    0x00FF_00FF,
    0x1234_5678,
    0x7FFF_FFFF,
    0x8000_0000,
    0x8000_0001,
    0xFFFF_FFFE,
    0xFFFF_FFFF,
    0xDEAD_BEEF,
    0x0080_0000,
    0x00FF_FFFF,
    0xFF80_0000,
    0x3F80_0000,
    0x0C0D_0E0F,
    0x0B0A_0908,
    0x0000_0004,
    0x0000_0108,
];

const F16S: &[u16] = &[
    0x0000, 0x8000, 0x0001, 0x83FF, 0x0400, 0x3C00, 0xBC00, 0x3800, 0x3E00, 0x4100, 0xC100, 0x3BFF,
    0x7BFF, 0xFBFF, 0x7C00, 0xFC00, 0x7E00, 0x7C01, 0xFE01, 0x5640, 0x1400, 0x2E66, 0x4248, 0x0200,
    0xB000, 0x7800,
];

/// The destination's old value in lane `i`.
fn old(i: usize) -> u32 {
    0xA5C3_0000 ^ (i as u32).wrapping_mul(0x9E37_79B9)
}

fn dwords_f16(i: usize) -> u32 {
    let n = F16S.len();
    u32::from(F16S[i % n]) | u32::from(F16S[(i * 7 + 3) % n]) << 16
}

/// Every pair of `xs` (as src0, src1), src2 from them in turn.
fn pairs(xs: &[u32]) -> Vec<[u32; 4]> {
    let n = xs.len();
    let mut out = Vec::new();
    for i in 0..n {
        for j in 0..n {
            out.push([xs[i], xs[j], xs[(i * 7 + j * 3 + 1) % n], old(out.len())]);
        }
    }
    out
}

fn singles(xs: &[u32]) -> Vec<[u32; 4]> {
    xs.iter()
        .enumerate()
        .map(|(i, &x)| [x, xs[(i + 1) % xs.len()], 0, old(i)])
        .collect()
}

/// f16 dwords: every pair of halves in turn, both ways round in the dwords.
fn half_pairs() -> Vec<[u32; 4]> {
    let n = F16S.len();
    let mut out = Vec::new();
    for i in 0..n {
        for j in 0..n {
            let a = u32::from(F16S[i]) | u32::from(F16S[j]) << 16;
            let b = u32::from(F16S[j]) | u32::from(F16S[(i + j) % n]) << 16;
            let c = dwords_f16(i * n + j);
            out.push([a, b, c, old(out.len())]);
        }
    }
    out
}

// ---- cases ----

type Lanes = [[u32; 4]];
type Reference = Box<dyn Fn(&Lanes, usize, Ftz) -> Vec<Want>>;

struct Case {
    label: String,
    body: Vec<u32>,
    inputs: Vec<[u32; 4]>,
    want: Reference,
    /// Reads other lanes (DPP): not run with lanes outside EXEC.
    lanes: bool,
    /// Writes lanes outside EXEC too (`v_writelane_b32`): those are held to
    /// `want` as well, not to their old value.
    exec_free: bool,
    /// Threads of the group.
    group: usize,
}

fn case(
    label: impl Into<String>,
    body: Vec<u32>,
    inputs: Vec<[u32; 4]>,
    f: impl Fn([u32; 4], Ftz) -> Vec<Want> + 'static,
) -> Case {
    Case {
        label: label.into(),
        body,
        inputs,
        want: Box::new(move |all, i, z| f(all[i], z)),
        lanes: false,
        exec_free: false,
        group: LANES,
    }
}

/// Exact integer cases.
fn int_case(
    label: impl Into<String>,
    body: Vec<u32>,
    inputs: Vec<[u32; 4]>,
    f: impl Fn([u32; 4]) -> u32 + 'static,
) -> Case {
    case(label, body, inputs, move |x, _| vec![Want::Bits(f(x))])
}

#[derive(Clone, Copy)]
enum F2 {
    Add,
    Sub,
    Subrev,
    Mul,
    MulLegacy,
    Max,
    Min,
}

fn f2(op: F2, a: f32, b: f32) -> f32 {
    match op {
        F2::Add => a + b,
        F2::Sub => a - b,
        F2::Subrev => b - a,
        F2::Mul => a * b,
        F2::MulLegacy => legacy_mul(a, b),
        F2::Max => rmax(a, b),
        F2::Min => rmin(a, b),
    }
}

/// An f32 operation of two sources in the VOP3 form with `m`, or (`m`
/// None) the 32-bit form.
fn binary_f32(name: &'static str, op: F2, m: Option<Mods>) -> Case {
    let mods = m.unwrap_or_default();
    let body = match m {
        Some(m) => e64(name, 0, &[v(1), v(2)], m),
        None => e32(name, 0, &[v(1), v(2)], None),
    };
    let label = format!("{name} {}", m.map_or("e32".into(), |m| format!("{m:?}")));
    case(label, body, pairs(F32S), move |x, z| {
        let r = f2(op, fin(x[0], 0, &mods, z), fin(x[1], 1, &mods, z));
        fout(r, &mods, z, 0)
    })
}

#[derive(Clone, Copy)]
enum F3 {
    /// Fused or not (FMad: the driver's choice).
    Fma,
    /// Unfused on the console; the host may fuse.
    Mad,
    MadLegacy,
    Max3,
    Min3,
    Med3,
}

fn f3(op: F3, a: f32, b: f32, c: f32, z: Ftz) -> Vec<f32> {
    let unfused = |p: f32| fl(flush(p.to_bits(), z.results)) + c;
    match op {
        F3::Fma | F3::Mad => vec![a.mul_add(b, c), unfused(a * b)],
        F3::MadLegacy => vec![legacy_fma(a, b, c)],
        F3::Max3 => vec![rmax(rmax(a, b), c)],
        F3::Min3 => vec![rmin(rmin(a, b), c)],
        F3::Med3 => vec![rmed3(a, b, c)],
    }
}

/// An f32 operation of three sources in the VOP3 form (`src` overrides
/// the operands: constants).
fn ternary_f32(name: &'static str, op: F3, src: [u16; 3], m: Mods) -> Case {
    let body = e64(name, 0, &src, m);
    let label = format!("{name} {src:?} {m:?}");
    case(label, body, pairs(F32S), move |x, z| {
        let s: Vec<u32> = (0..3).map(|k| operand_bits(src[k], &x, false)).collect();
        let (a, b, c) = (
            fin(s[0], 0, &m, z),
            fin(s[1], 1, &m, z),
            fin(s[2], 2, &m, z),
        );
        let zs = matches!(op, F3::Med3);
        f3(op, a, b, c, z)
            .into_iter()
            .flat_map(|r| fout(r, &m, z, 0))
            .map(|w| match w {
                Want::F32 { bits, ulp, zs: z0 } => Want::F32 {
                    bits,
                    ulp,
                    zs: z0 || zs,
                },
                w => w,
            })
            .collect()
    })
}

/// The bits an operand code reads (v1-v4 from the lane, inline constants;
/// `f16`: an inline float constant as a half in the low bits).
fn operand_bits(code: u16, x: &[u32; 4], f16: bool) -> u32 {
    match code {
        257..=260 => x[usize::from(code - 257)],
        128..=192 => u32::from(code - 128),
        193..=208 => (-(i32::from(code) - 192)) as u32,
        240..=248 => {
            let (f, h): (f32, u16) = match code {
                240 => (0.5, 0x3800),
                241 => (-0.5, 0xB800),
                242 => (1.0, 0x3C00),
                243 => (-1.0, 0xBC00),
                244 => (2.0, 0x4000),
                245 => (-2.0, 0xC000),
                246 => (4.0, 0x4400),
                247 => (-4.0, 0xC400),
                _ => (0.159_154_94, 0x3118),
            };
            if f16 { u32::from(h) } else { f.to_bits() }
        }
        LITERAL => LIT,
        _ => panic!("operand {code}"),
    }
}

/// A unary f32 operation on `inputs`; `f` gives the result (`None`: a
/// last-place tolerance `ulp`).
fn unary_f32(name: &'static str, xs: &[u32], ulp: u32, f: impl Fn(f32) -> f32 + 'static) -> Case {
    let body = e32(name, 0, &[v(1)], None);
    case(name, body, singles(xs), move |x, z| {
        let r = f(fin(x[0], 0, &Mods::default(), z));
        fout(r, &Mods::default(), z, ulp)
    })
}

const SPECIALS: &[u32] = &[
    0x0000_0000,
    0x8000_0000,
    0x0000_0001,
    0x8000_0001,
    0x3F80_0000,
    0xBF80_0000,
    0x4000_0000,
    0x4080_0000,
    0x3E80_0000,
    0x3F00_0000,
    0x4180_0000,
    0x4280_0000,
    0x4480_0000,
    0x7F80_0000,
    0xFF80_0000,
    0x7FC0_0000,
    0x4300_0000,
    0xC316_0000,
    0x4120_0000,
    0xC120_0000,
    0x3FB5_04F3,
    0x4049_0FDB,
    0x3DCC_CCCD,
    0x7F7F_FFFF,
    0x0080_0000,
];

const TURNS: &[u32] = &[
    0x0000_0000,
    0x8000_0000,
    0x3E80_0000,
    0x3F00_0000,
    0x3F40_0000,
    0x3F80_0000,
    0xBE80_0000,
    0x3E00_0000,
    0x3FA0_0000,
    0x42C8_8000,
    0x7F80_0000,
    0xFF80_0000,
    0x7FC0_0000,
    0xBF40_0000,
    0x4000_0000,
    0x4040_0000,
    0xC2C8_8000,
];

fn turns(x: f32, cosine: bool) -> f32 {
    if x.is_infinite() || x.is_nan() {
        return f32::NAN;
    }
    if x == 0.0 && !cosine {
        return x;
    }
    let part = f64::from(x) - f64::from(x).round_ties_even();
    let a = part * std::f64::consts::TAU;
    let r = if cosine { a.cos() } else { a.sin() };
    // Exact where the angle is a quarter turn's multiple.
    if (part.abs() == 0.5 && !cosine) || (part.abs() == 0.25 && cosine) {
        return 0.0;
    }
    if part == 0.0 && !cosine {
        return 0.0;
    }
    r as f32
}

/// The f16 result of `x` into the half `high` of `old`.
fn into_half(old: u32, h: Half, high: bool) -> Want {
    let keep = |o: u32| Half::Bits(o as u16);
    if high {
        Want::Halves(keep(old), h)
    } else {
        Want::Halves(h, keep(old >> 16))
    }
}

fn half_of(x: u32, high: bool) -> u16 {
    if high { (x >> 16) as u16 } else { x as u16 }
}

/// A 16-bit float operand: half `high` of `x`, abs and neg on its sign.
fn hin(x: u32, k: usize, high: bool, m: &Mods) -> f64 {
    let mut h = half_of(x, high);
    if m.abs >> k & 1 != 0 {
        h &= 0x7FFF;
    }
    if m.neg >> k & 1 != 0 {
        h ^= 0x8000;
    }
    h2f(h)
}

fn rmax64(a: f64, b: f64) -> f64 {
    f64::from(rmax(a as f32, b as f32))
}

fn rmin64(a: f64, b: f64) -> f64 {
    f64::from(rmin(a as f32, b as f32))
}

fn cases() -> Vec<Case> {
    let mut c: Vec<Case> = Vec::new();
    let none = Mods::default();
    let m = move |abs: u8, neg: u8, clamp: bool, omod: u8| Mods {
        abs,
        neg,
        clamp,
        omod,
        ..none
    };

    // f32 operations of two sources: the forms the title uses most.
    for (name, op) in [
        ("v_mul_legacy_f32", F2::MulLegacy),
        ("v_add_f32", F2::Add),
        ("v_sub_f32", F2::Sub),
        ("v_subrev_f32", F2::Subrev),
        ("v_mul_f32", F2::Mul),
        ("v_max_f32", F2::Max),
        ("v_min_f32", F2::Min),
    ] {
        c.push(binary_f32(name, op, None));
        for mods in [
            m(0, 0, true, 0),
            m(2, 1, false, 0),
            m(3, 0, false, 1),
            m(0, 3, true, 3),
        ] {
            c.push(binary_f32(name, op, Some(mods)));
        }
    }
    // f32 operations of three sources.
    let (a, b, cc) = (v(1), v(2), v(3));
    for (name, op) in [
        ("v_fma_f32", F3::Fma),
        ("v_mad_f32", F3::Mad),
        ("v_mad_legacy_f32", F3::MadLegacy),
        ("v_max3_f32", F3::Max3),
        ("v_min3_f32", F3::Min3),
        ("v_med3_f32", F3::Med3),
    ] {
        c.push(ternary_f32(name, op, [a, b, cc], none));
        c.push(ternary_f32(name, op, [a, b, cc], m(0, 4, false, 0)));
        c.push(ternary_f32(name, op, [a, b, cc], m(2, 1, true, 0)));
    }
    c.push(ternary_f32("v_fma_f32", F3::Fma, [a, b, KF_HALF], none));
    c.push(ternary_f32(
        "v_fma_f32",
        F3::Fma,
        [a, KF_HALF, KF_HALF],
        m(0, 0, true, 0),
    ));
    c.push(ternary_f32(
        "v_fma_f32",
        F3::Fma,
        [a, b, cc],
        m(0, 5, false, 0),
    ));
    c.push(ternary_f32("v_med3_f32", F3::Med3, [a, K0, KF_ONE], none));
    c.push(ternary_f32(
        "v_med3_f32",
        F3::Med3,
        [KF_MINUS_ONE, a, KF_ONE],
        none,
    ));
    // Accumulating forms: the destination (v0 = v4) is the addend.
    for (name, fused, legacy, vop3) in [
        ("v_fmac_f32", true, false, None),
        ("v_fmac_f32", true, false, Some(m(0, 1, false, 0))),
        ("v_fmac_f32", true, false, Some(m(0, 0, true, 0))),
        ("v_mac_f32", false, false, None),
        ("v_mac_legacy_f32", false, true, None),
    ] {
        let body = match vop3 {
            Some(mm) => e64(name, 0, &[v(1), v(2)], mm),
            None => e32(name, 0, &[v(1), v(2)], None),
        };
        let mods = vop3.unwrap_or_default();
        let mut inputs = pairs(F32S);
        for (i, x) in inputs.iter_mut().enumerate() {
            x[3] = F32S[(i * 5 + 2) % F32S.len()];
        }
        c.push(case(
            format!("{name} {vop3:?}"),
            body,
            inputs,
            move |x, z| {
                let (p, q, acc) = (
                    fin(x[0], 0, &mods, z),
                    fin(x[1], 1, &mods, z),
                    fin(x[3], 2, &none, z),
                );
                let mut rs = if legacy {
                    vec![legacy_fma(p, q, acc)]
                } else {
                    vec![fl(flush((p * q).to_bits(), z.results)) + acc]
                };
                if fused || !legacy {
                    rs.push(p.mul_add(q, acc));
                }
                rs.into_iter().flat_map(|r| fout(r, &mods, z, 0)).collect()
            },
        ));
    }
    // Literal forms.
    let k = 0x3FC0_0000u32; // 1.5
    for (name, fused, ak) in [
        ("v_fmaak_f32", true, true),
        ("v_fmamk_f32", true, false),
        ("v_madak_f32", false, true),
        ("v_madmk_f32", false, false),
    ] {
        let body = e32(name, 0, &[v(1), v(2)], Some(k));
        c.push(case(name, body, pairs(F32S), move |x, z| {
            let (p, q, l) = (fin(x[0], 0, &none, z), fin(x[1], 1, &none, z), fl(k));
            let (a, b, cc) = if ak { (p, q, l) } else { (p, l, q) };
            let _ = fused;
            [
                a.mul_add(b, cc),
                fl(flush((a * b).to_bits(), z.results)) + cc,
            ]
            .into_iter()
            .flat_map(|r| fout(r, &none, z, 0))
            .collect()
        }));
    }

    // Unary f32 operations.
    c.push(unary_f32("v_trunc_f32", F32S, 0, f32::trunc));
    c.push(unary_f32("v_floor_f32", F32S, 0, f32::floor));
    c.push(unary_f32("v_ceil_f32", F32S, 0, f32::ceil));
    c.push(unary_f32("v_rndne_f32", F32S, 0, f32::round_ties_even));
    c.push(unary_f32("v_fract_f32", F32S, 0, |x| {
        let r = x - x.floor();
        if r >= 1.0 { fl(0x3F7F_FFFF) } else { r }
    }));
    c.push(unary_f32("v_rcp_f32", SPECIALS, 1, |x| 1.0 / x));
    c.push(unary_f32("v_rcp_iflag_f32", SPECIALS, 1, |x| 1.0 / x));
    c.push(unary_f32("v_sqrt_f32", SPECIALS, 1, f32::sqrt));
    c.push(unary_f32("v_rsq_f32", SPECIALS, 1, |x| {
        (1.0 / f64::from(x).sqrt()) as f32
    }));
    c.push(unary_f32("v_exp_f32", SPECIALS, 1, |x| {
        f64::from(x).exp2() as f32
    }));
    c.push(unary_f32("v_log_f32", SPECIALS, 1, |x| {
        f64::from(x).log2() as f32
    }));
    c.push(unary_f32("v_sin_f32", TURNS, 2, |x| turns(x, false)));
    c.push(unary_f32("v_cos_f32", TURNS, 2, |x| turns(x, true)));

    // Conversions.
    let cvt_u32 = |x: f32| -> u32 {
        if x.is_nan() || x <= 0.0 {
            0
        } else if x >= 4_294_967_296.0 {
            u32::MAX
        } else {
            x as u32
        }
    };
    let cvt_i32 = |x: f32| -> u32 {
        if x.is_nan() {
            0
        } else if x >= 2_147_483_648.0 {
            i32::MAX as u32
        } else if x <= -2_147_483_648.0 {
            i32::MIN as u32
        } else {
            x as i32 as u32
        }
    };
    c.push(case(
        "v_cvt_u32_f32",
        e32("v_cvt_u32_f32", 0, &[v(1)], None),
        singles(F32S),
        move |x, z| vec![Want::Bits(cvt_u32(fin(x[0], 0, &none, z)))],
    ));
    c.push(case(
        "v_cvt_i32_f32",
        e32("v_cvt_i32_f32", 0, &[v(1)], None),
        singles(F32S),
        move |x, z| vec![Want::Bits(cvt_i32(fin(x[0], 0, &none, z)))],
    ));
    c.push(case(
        "v_cvt_flr_i32_f32",
        e32("v_cvt_flr_i32_f32", 0, &[v(1)], None),
        singles(F32S),
        move |x, z| vec![Want::Bits(cvt_i32(fin(x[0], 0, &none, z).floor()))],
    ));
    c.push(case(
        "v_cvt_u32_f32 sdwa dst:w1 pad",
        sdwa(
            "v_cvt_u32_f32",
            0,
            &[v(1)],
            Sd {
                dst_sel: WORD1,
                dst_unused: PAD,
                sel: [DWORD, 0],
                sext: 0,
            },
        ),
        singles(F32S),
        move |x, z| vec![Want::Bits(cvt_u32(fin(x[0], 0, &none, z)) << 16)],
    ));
    c.push(int_case(
        "v_cvt_f32_u32",
        e32("v_cvt_f32_u32", 0, &[v(1)], None),
        singles(INTS),
        |x| (x[0] as f32).to_bits(),
    ));
    c.push(int_case(
        "v_cvt_f32_i32",
        e32("v_cvt_f32_i32", 0, &[v(1)], None),
        singles(INTS),
        |x| (x[0] as i32 as f32).to_bits(),
    ));
    for sel in [WORD0, WORD1] {
        c.push(int_case(
            format!("v_cvt_f32_u32 sdwa src:{sel}"),
            sdwa(
                "v_cvt_f32_u32",
                0,
                &[v(1)],
                Sd {
                    dst_sel: DWORD,
                    dst_unused: PAD,
                    sel: [sel, 0],
                    sext: 0,
                },
            ),
            singles(INTS),
            move |x| (f32::from(half_of(x[0], sel == WORD1))).to_bits(),
        ));
    }
    for n in 0..4u32 {
        let name = [
            "v_cvt_f32_ubyte0",
            "v_cvt_f32_ubyte1",
            "v_cvt_f32_ubyte2",
            "v_cvt_f32_ubyte3",
        ][n as usize];
        c.push(int_case(
            name,
            e32(name, 0, &[v(1)], None),
            singles(INTS),
            move |x| ((x[0] >> (8 * n) & 0xFF) as f32).to_bits(),
        ));
    }
    for sel in 0..4u8 {
        c.push(int_case(
            format!("v_cvt_f32_ubyte0 sdwa src:b{sel}"),
            sdwa(
                "v_cvt_f32_ubyte0",
                0,
                &[v(1)],
                Sd {
                    dst_sel: DWORD,
                    dst_unused: PAD,
                    sel: [sel, 0],
                    sext: 0,
                },
            ),
            singles(INTS),
            move |x| ((x[0] >> (8 * u32::from(sel)) & 0xFF) as f32).to_bits(),
        ));
    }
    let f16_inputs: Vec<[u32; 4]> = (0..F16S.len() * 3)
        .map(|i| [dwords_f16(i), 0, 0, old(i)])
        .collect();
    c.push(case(
        "v_cvt_f32_f16",
        e32("v_cvt_f32_f16", 0, &[v(1)], None),
        f16_inputs.clone(),
        |x, z| {
            vec![Want::f32(flush(
                (h2f(x[0] as u16) as f32).to_bits(),
                z.results,
            ))]
        },
    ));
    c.push(case(
        "v_cvt_f32_f16 sdwa src:w1",
        sdwa(
            "v_cvt_f32_f16",
            0,
            &[v(1)],
            Sd {
                dst_sel: DWORD,
                dst_unused: PAD,
                sel: [WORD1, 0],
                sext: 0,
            },
        ),
        f16_inputs.clone(),
        |x, z| {
            vec![Want::f32(flush(
                (h2f((x[0] >> 16) as u16) as f32).to_bits(),
                z.results,
            ))]
        },
    ));
    // f32 -> f16, rounded to nearest even (the MODE default), into the low
    // half (the high half kept: GFX10's 16-bit results).
    c.push(case(
        "v_cvt_f16_f32",
        e32("v_cvt_f16_f32", 0, &[v(1)], None),
        singles(F32S),
        move |x, z| {
            vec![into_half(
                x[3],
                f16_want(f64::from(fin(x[0], 0, &none, z)), 0),
                false,
            )]
        },
    ));
    for unused in [PAD, PRESERVE] {
        c.push(case(
            format!("v_cvt_f16_f32 sdwa dst:w1 unused:{unused}"),
            sdwa(
                "v_cvt_f16_f32",
                0,
                &[v(1)],
                Sd {
                    dst_sel: WORD1,
                    dst_unused: unused,
                    sel: [DWORD, 0],
                    sext: 0,
                },
            ),
            singles(F32S),
            move |x, z| {
                let lo = if unused == PRESERVE {
                    Half::Bits(x[3] as u16)
                } else {
                    Half::Bits(0)
                };
                vec![Want::Halves(
                    lo,
                    f16_want(f64::from(fin(x[0], 0, &none, z)), 0),
                )]
            },
        ));
    }
    c.push(case(
        "v_cvt_pkrtz_f16_f32",
        e32("v_cvt_pkrtz_f16_f32", 0, &[v(1), v(2)], None),
        pairs(F32S),
        move |x, z| {
            let lo = f2h(f64::from(fin(x[0], 0, &none, z)), true);
            let hi = f2h(f64::from(fin(x[1], 1, &none, z)), true);
            vec![Want::Halves(
                Half::F16 {
                    bits: lo,
                    ulp: 0,
                    rtz: lo,
                    zs: false,
                },
                Half::F16 {
                    bits: hi,
                    ulp: 0,
                    rtz: hi,
                    zs: false,
                },
            )]
        },
    ));
    {
        let mut inputs = pairs(F32S);
        for (i, x) in inputs.iter_mut().enumerate() {
            x[1] = i as u32 % 5;
            x[2] = old(i * 3);
        }
        c.push(case(
            "v_cvt_pk_u8_f32",
            e64("v_cvt_pk_u8_f32", 0, &[v(1), v(2), v(3)], none),
            inputs,
            move |x, z| {
                let f = fin(x[0], 0, &none, z);
                let at = 8 * (x[1] & 3);
                let keep = x[2] & !(0xFF << at);
                // Rounded to nearest; either neighbour at a tie (the ISA does not say).
                let bytes: Vec<u32> = if f.is_nan() {
                    vec![0]
                } else {
                    let f = f.clamp(0.0, 255.0);
                    if f.fract() == 0.5 {
                        vec![f.floor() as u32, f.ceil() as u32]
                    } else {
                        vec![f.round() as u32]
                    }
                };
                bytes
                    .into_iter()
                    .map(|b| Want::Bits(keep | b << at))
                    .collect()
            },
        ));
    }
    for opsel in [0u8, 1, 2, 3] {
        for (abs, neg) in [(0u8, 0u8), (1, 2)] {
            let mm = Mods {
                opsel,
                abs,
                neg,
                ..none
            };
            c.push(case(
                format!("v_pack_b32_f16 {mm:?}"),
                e64("v_pack_b32_f16", 0, &[v(1), v(2)], mm),
                half_pairs(),
                move |x, _| {
                    let h = |k: usize| {
                        let mut h = half_of(x[k], mm.opsel >> k & 1 != 0);
                        if mm.abs >> k & 1 != 0 {
                            h &= 0x7FFF;
                        }
                        if mm.neg >> k & 1 != 0 {
                            h ^= 0x8000;
                        }
                        Half::F16 {
                            bits: h,
                            ulp: 0,
                            rtz: h,
                            zs: false,
                        }
                    };
                    vec![Want::Halves(h(0), h(1))]
                },
            ));
        }
    }

    // Mixed precision: each source f32, or (op_sel_hi) the half op_sel picks.
    let mix = |name: &'static str, src: [u16; 3], mm: Mods| {
        let body = vop3p(name, 0, &src, mm);
        let mut inputs = half_pairs();
        for (i, x) in inputs.iter_mut().enumerate() {
            // f32 sources from the f32 operands where op_sel_hi leaves them f32.
            for k in 0..3 {
                if mm.opsel_hi >> k & 1 == 0 {
                    x[k] = F32S[(i * (k + 3) + k) % F32S.len()];
                }
            }
        }
        case(
            format!("{name} {src:?} {mm:?}"),
            body,
            inputs,
            move |x, z| {
                let s: Vec<f32> = (0..3)
                    .map(|k| {
                        let half = mm.opsel_hi >> k & 1 != 0;
                        let bits = operand_bits(src[k], &x, half);
                        let mut f = if half {
                            h2f(half_of(bits, mm.opsel >> k & 1 != 0)) as f32
                        } else {
                            fl(flush(bits, z.inputs))
                        };
                        if mm.neg_hi >> k & 1 != 0 {
                            f = f.abs();
                        }
                        if mm.neg >> k & 1 != 0 {
                            f = -f;
                        }
                        f
                    })
                    .collect();
                let fused = s[0].mul_add(s[1], s[2]);
                let unfused = fl(flush((s[0] * s[1]).to_bits(), z.results)) + s[2];
                match name {
                    "v_fma_mix_f32" => [fused, unfused]
                        .into_iter()
                        .flat_map(|r| fout(r, &mm, z, 0))
                        .collect(),
                    _ => {
                        let high = name == "v_fma_mixhi_f16";
                        // Rounded once from the exact result on the console; the
                        // translation rounds the f32 sum again (a last place).
                        let r = f64::from(s[0]) * f64::from(s[1]) + f64::from(s[2]);
                        let r = if mm.clamp {
                            if r.is_nan() { 0.0 } else { r.clamp(0.0, 1.0) }
                        } else {
                            r
                        };
                        vec![into_half(x[3], zero_either(f16_want(r, 1), mm.clamp), high)]
                    }
                }
            },
        )
    };
    let (vv, ss) = (v(1), v(2));
    for (src, opsel, opsel_hi, neg, clamp) in [
        ([vv, ss, K0], 0u8, 2u8, 0u8, false),
        ([vv, ss, v(3)], 0, 1, 0, false),
        ([vv, ss, v(3)], 1, 1, 0, false),
        ([vv, ss, v(3)], 0, 2, 0, false),
        ([vv, ss, K0], 0, 3, 0, false),
        ([vv, ss, v(3)], 0, 3, 4, false),
        ([vv, KF_ONE, v(3)], 0, 4, 4, false),
        ([vv, ss, K0], 0, 2, 0, true),
        ([vv, ss, v(3)], 4, 6, 0, true),
        ([vv, ss, K0], 2, 2, 0, false),
        ([vv, ss, v(3)], 6, 6, 0, false),
        ([vv, KF_ONE, KF_MINUS_ONE], 1, 1, 0, false),
        ([vv, KF_HALF, K0], 1, 1, 0, false),
        ([vv, KF_ONE, v(3)], 5, 5, 0, false),
        ([vv, ss, v(3)], 0, 7, 0, false),
        ([vv, ss, v(3)], 0, 7, 3, false),
    ] {
        c.push(mix(
            "v_fma_mix_f32",
            src,
            Mods {
                opsel,
                opsel_hi,
                neg,
                clamp,
                ..none
            },
        ));
    }
    c.push(mix(
        "v_fma_mix_f32",
        [vv, ss, v(3)],
        Mods {
            opsel_hi: 7,
            neg_hi: 5,
            ..none
        },
    ));
    for name in ["v_fma_mixlo_f16", "v_fma_mixhi_f16"] {
        c.push(mix(name, [vv, ss, v(3)], none));
        c.push(mix(name, [vv, ss, K0], none));
        c.push(mix(
            name,
            [vv, ss, v(3)],
            Mods {
                opsel_hi: 7,
                opsel: 2,
                ..none
            },
        ));
        c.push(mix(
            name,
            [vv, ss, v(3)],
            Mods {
                clamp: true,
                ..none
            },
        ));
    }

    // Cube-map coordinates.
    {
        let xs: &[u32] = &[
            0x3F80_0000,
            0xBF80_0000,
            0x4000_0000,
            0xC000_0000,
            0x0000_0000,
            0x8000_0000,
            0x3F00_0000,
            0xC040_0000,
            0x4040_0000,
        ];
        let mut inputs = Vec::new();
        for &x in xs {
            for &y in xs {
                for &zz in xs {
                    inputs.push([x, y, zz, old(inputs.len())]);
                }
            }
        }
        for name in [
            "v_cubeid_f32",
            "v_cubesc_f32",
            "v_cubetc_f32",
            "v_cubema_f32",
        ] {
            c.push(case(
                name,
                e64(name, 0, &[v(1), v(2), v(3)], none),
                inputs.clone(),
                move |x, _| {
                    let (a, b, cc) = (fl(x[0]), fl(x[1]), fl(x[2]));
                    let zmaj = cc.abs() >= a.abs() && cc.abs() >= b.abs();
                    let ymaj = !zmaj && b.abs() >= a.abs();
                    let r = match name {
                        "v_cubeid_f32" => {
                            if zmaj {
                                if cc < 0.0 { 5.0 } else { 4.0 }
                            } else if ymaj {
                                if b < 0.0 { 3.0 } else { 2.0 }
                            } else if a < 0.0 {
                                1.0
                            } else {
                                0.0
                            }
                        }
                        "v_cubesc_f32" => {
                            if zmaj {
                                if cc < 0.0 { -a } else { a }
                            } else if ymaj {
                                a
                            } else if a < 0.0 {
                                cc
                            } else {
                                -cc
                            }
                        }
                        "v_cubetc_f32" => {
                            if zmaj {
                                -b
                            } else if ymaj {
                                if b < 0.0 { -cc } else { cc }
                            } else {
                                -b
                            }
                        }
                        _ => {
                            2.0 * if zmaj {
                                cc
                            } else if ymaj {
                                b
                            } else {
                                a
                            }
                        }
                    };
                    vec![Want::f32(r.to_bits())]
                },
            ));
        }
    }

    // Compares: the lane's bit as 0 or 1 (v_cndmask_b32 v0, 0, 1, vcc).
    let cnd = || e64("v_cndmask_b32", 0, &[K0, K1, VCC], none);
    // (spelled as the ISA does: ordered and unordered differ for NaN)
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    let fcmp: &[(&str, fn(f32, f32) -> bool)] = &[
        ("lt", |a, b| a < b),
        ("gt", |a, b| a > b),
        ("le", |a, b| a <= b),
        ("ge", |a, b| a >= b),
        ("eq", |a, b| a == b),
        ("lg", |a, b| !a.is_nan() && !b.is_nan() && a != b),
        ("neq", |a, b| a != b),
        ("nlt", |a, b| !(a < b)),
        ("nle", |a, b| !(a <= b)),
        ("ngt", |a, b| !(a > b)),
        ("nge", |a, b| !(a >= b)),
        ("o", |a, b| !a.is_nan() && !b.is_nan()),
        ("u", |a, b| a.is_nan() || b.is_nan()),
    ];
    for &(op, f) in fcmp {
        let name: &'static str = Box::leak(format!("v_cmp_{op}_f32").into_boxed_str());
        let mut body = e32(name, 0, &[v(1), v(2)], None);
        body.extend(cnd());
        c.push(case(name, body, pairs(F32S), move |x, z| {
            vec![Want::Bits(u32::from(f(
                fin(x[0], 0, &none, z),
                fin(x[1], 1, &none, z),
            )))]
        }));
        // VOP3 with abs and neg on the sources.
        let mut body = e64(name, VCC as u8, &[v(1), v(2)], m(1, 2, false, 0));
        body.extend(cnd());
        c.push(case(
            format!("{name} e64 abs neg"),
            body,
            pairs(F32S),
            move |x, z| {
                let mm = m(1, 2, false, 0);
                vec![Want::Bits(u32::from(f(
                    fin(x[0], 0, &mm, z),
                    fin(x[1], 1, &mm, z),
                )))]
            },
        ));
        // f16, on the low halves (and the high with SDWA below).
        let name16: &'static str = Box::leak(format!("v_cmp_{op}_f16").into_boxed_str());
        let mut body = e32(name16, 0, &[v(1), v(2)], None);
        body.extend(cnd());
        c.push(case(name16, body, half_pairs(), move |x, _| {
            vec![Want::Bits(u32::from(f(
                h2f(x[0] as u16) as f32,
                h2f(x[1] as u16) as f32,
            )))]
        }));
    }
    // v_cmpx: EXEC is the result; the lanes left write 1, then EXEC returns.
    for &(op, f) in &fcmp[..7] {
        let name: &'static str = Box::leak(format!("v_cmpx_{op}_f32").into_boxed_str());
        let mut body = vec![0x7E00_0280]; // v_mov_b32 v0, 0
        body.push(sop1("s_mov_b32", 21, 126));
        body.extend(e32(name, 0, &[v(1), v(2)], None));
        body.push(0x7E00_0281); // v_mov_b32 v0, 1
        body.push(sop1("s_mov_b32", 126, 21));
        c.push(case(name, body, pairs(F32S), move |x, z| {
            vec![Want::Bits(u32::from(f(
                fin(x[0], 0, &none, z),
                fin(x[1], 1, &none, z),
            )))]
        }));
    }
    {
        // Class: bit k of src1 tests class k.
        let mut inputs = Vec::new();
        for (i, &x) in F32S.iter().enumerate() {
            for k in 0..10u32 {
                inputs.push([
                    x,
                    1 << k | if i % 3 == 0 { 1 << ((k + 3) % 10) } else { 0 },
                    0,
                    old(inputs.len()),
                ]);
            }
        }
        let class = |b: u32, z: Ftz| -> u32 {
            let b = flush(b, z.inputs);
            let neg = b >> 31 != 0;
            let e = b >> 23 & 0xFF;
            let mant = b & 0x7F_FFFF;
            match (e, mant) {
                (0xFF, m) if m != 0 => {
                    if m & 0x40_0000 != 0 {
                        1
                    } else {
                        0
                    }
                }
                (0xFF, _) => {
                    if neg {
                        2
                    } else {
                        9
                    }
                }
                (0, 0) => {
                    if neg {
                        5
                    } else {
                        6
                    }
                }
                (0, _) => {
                    if neg {
                        4
                    } else {
                        7
                    }
                }
                _ => {
                    if neg {
                        3
                    } else {
                        8
                    }
                }
            }
        };
        let mut body = e32("v_cmp_class_f32", 0, &[v(1), v(2)], None);
        body.extend(cnd());
        c.push(case("v_cmp_class_f32", body, inputs, move |x, z| {
            vec![Want::Bits(x[1] >> class(x[0], z) & 1)]
        }));
    }
    let icmp: &[(&str, fn(u32, u32) -> bool)] = &[
        ("eq_u32", |a, b| a == b),
        ("ne_u32", |a, b| a != b),
        ("lt_u32", |a, b| a < b),
        ("gt_u32", |a, b| a > b),
        ("le_u32", |a, b| a <= b),
        ("ge_u32", |a, b| a >= b),
        ("lt_i32", |a, b| (a as i32) < (b as i32)),
        ("gt_i32", |a, b| (a as i32) > (b as i32)),
        ("le_i32", |a, b| (a as i32) <= (b as i32)),
        ("ge_i32", |a, b| (a as i32) >= (b as i32)),
        ("eq_i32", |a, b| a == b),
    ];
    for &(op, f) in icmp {
        let name: &'static str = Box::leak(format!("v_cmp_{op}").into_boxed_str());
        let mut body = e32(name, 0, &[v(1), v(2)], None);
        body.extend(cnd());
        c.push(int_case(name, body, pairs(INTS), move |x| {
            u32::from(f(x[0], x[1]))
        }));
    }
    // SDWA compares on a byte or word of src0.
    for (op, sel) in [
        ("eq_u32", 0u8),
        ("gt_u32", 0),
        ("gt_u32", 1),
        ("lt_u32", 2),
        ("ne_u32", 1),
        ("lt_u32", WORD0),
    ] {
        let f = icmp.iter().find(|e| e.0 == op).expect("compare").1;
        let name: &'static str = Box::leak(format!("v_cmp_{op}").into_boxed_str());
        let mut body = sdwa(
            name,
            0,
            &[v(1), v(2)],
            Sd {
                dst_sel: 0,
                dst_unused: 0,
                sel: [sel, DWORD],
                sext: 0,
            },
        );
        body.extend(cnd());
        c.push(int_case(
            format!("{name} sdwa src0:{sel}"),
            body,
            pairs(INTS),
            move |x| {
                let a = if sel < 4 {
                    x[0] >> (8 * u32::from(sel)) & 0xFF
                } else {
                    u32::from(half_of(x[0], sel == WORD1))
                };
                u32::from(f(a, x[1]))
            },
        ));
    }
    // v_cndmask_b32 by a compare of v3 (v3 != 0 picks src1).
    {
        let sel = |x: &[u32; 4]| x[2] != 0;
        let mut inputs = pairs(F32S);
        for (i, x) in inputs.iter_mut().enumerate() {
            x[2] = u32::from(i % 3 != 0);
        }
        let pre = e32("v_cmp_ne_u32", 0, &[K0, v(3)], None);
        let mut body = pre.clone();
        body.extend(e32("v_cndmask_b32", 0, &[v(1), v(2)], None));
        c.push(case(
            "v_cndmask_b32 e32",
            body,
            inputs.clone(),
            move |x, _| vec![Want::Bits(if sel(&x) { x[1] } else { x[0] })],
        ));
        for (abs, neg) in [(0u8, 0u8), (0, 2), (1, 0), (3, 3)] {
            let mm = m(abs, neg, false, 0);
            let mut body = pre.clone();
            body.extend(e64("v_cndmask_b32", 0, &[v(1), v(2), VCC], mm));
            c.push(case(
                format!("v_cndmask_b32 {mm:?}"),
                body,
                inputs.clone(),
                move |x, _| {
                    let k = usize::from(sel(&x));
                    let mut b = x[k];
                    if mm.abs >> k & 1 != 0 {
                        b &= 0x7FFF_FFFF;
                    }
                    if mm.neg >> k & 1 != 0 {
                        b ^= 0x8000_0000;
                    }
                    // A move: the sign bit changed, nothing flushed or quieted
                    // (a NaN's payload is free here).
                    vec![if is_nan32(b) {
                        Want::f32(b)
                    } else {
                        Want::Bits(b)
                    }]
                },
            ));
        }
        let mut body = pre;
        body.extend(e64("v_cndmask_b32", 0, &[K0, KF_ONE, VCC], none));
        c.push(case("v_cndmask_b32 0 1.0", body, inputs, move |x, _| {
            vec![Want::Bits(if sel(&x) { 0x3F80_0000 } else { 0 })]
        }));
    }

    // Integer operations.
    let int2: &[(&str, fn(u32, u32) -> u32)] = &[
        ("v_and_b32", |a, b| a & b),
        ("v_or_b32", |a, b| a | b),
        ("v_xor_b32", |a, b| a ^ b),
        ("v_xnor_b32", |a, b| !(a ^ b)),
        ("v_add_nc_u32", |a, b| a.wrapping_add(b)),
        ("v_sub_nc_u32", |a, b| a.wrapping_sub(b)),
        ("v_subrev_nc_u32", |a, b| b.wrapping_sub(a)),
        ("v_lshlrev_b32", |a, b| b << (a & 31)),
        ("v_lshrrev_b32", |a, b| b >> (a & 31)),
        ("v_ashrrev_i32", |a, b| ((b as i32) >> (a & 31)) as u32),
        ("v_max_u32", |a, b| a.max(b)),
        ("v_min_u32", |a, b| a.min(b)),
        ("v_max_i32", |a, b| (a as i32).max(b as i32) as u32),
        ("v_min_i32", |a, b| (a as i32).min(b as i32) as u32),
        ("v_mul_u32_u24", |a, b| {
            (a & 0xFF_FFFF).wrapping_mul(b & 0xFF_FFFF)
        }),
        ("v_mul_i32_i24", |a, b| {
            (((a << 8) as i32 >> 8).wrapping_mul((b << 8) as i32 >> 8)) as u32
        }),
        ("v_mul_hi_u32_u24", |a, b| {
            ((u64::from(a & 0xFF_FFFF) * u64::from(b & 0xFF_FFFF)) >> 32) as u32
        }),
        ("v_mul_hi_i32_i24", |a, b| {
            ((i64::from((a << 8) as i32 >> 8) * i64::from((b << 8) as i32 >> 8)) >> 32) as u32
        }),
        ("v_bcnt_u32_b32", |a, b| a.count_ones().wrapping_add(b)),
        ("v_bfm_b32", |a, b| {
            ((1u32 << (a & 31)).wrapping_sub(1)) << (b & 31)
        }),
        ("v_mul_lo_u32", |a, b| a.wrapping_mul(b)),
        ("v_mul_hi_u32", |a, b| {
            ((u64::from(a) * u64::from(b)) >> 32) as u32
        }),
        ("v_mul_hi_i32", |a, b| {
            ((i64::from(a as i32) * i64::from(b as i32)) >> 32) as u32
        }),
    ];
    for &(name, f) in int2 {
        let body = match gfx10::valu_opcode(name) {
            Some((Encoding::Vop2, _)) => e32(name, 0, &[v(1), v(2)], None),
            _ => e64(name, 0, &[v(1), v(2)], none),
        };
        c.push(int_case(name, body, pairs(INTS), move |x| f(x[0], x[1])));
    }
    // SDWA integer forms the title uses.
    for (name, sel, sext) in [
        ("v_and_b32", [WORD0, DWORD], 0u8),
        ("v_and_b32", [DWORD, 3], 0),
        ("v_and_b32", [DWORD, WORD1], 0),
        ("v_and_b32", [WORD1, DWORD], 0),
        ("v_add_nc_u32", [DWORD, WORD0], 0),
        ("v_add_nc_u32", [DWORD, WORD1], 0),
        ("v_add_nc_u32", [DWORD, 3], 0),
        ("v_or_b32", [DWORD, WORD0], 0),
        ("v_xor_b32", [WORD1, DWORD], 0),
        ("v_lshrrev_b32", [DWORD, 0], 0),
        ("v_lshlrev_b32", [DWORD, 0], 0),
        ("v_mul_i32_i24", [WORD1, DWORD], 1),
        ("v_mul_u32_u24", [DWORD, WORD0], 0),
    ] {
        let f = int2.iter().find(|e| e.0 == name).expect("operation").1;
        let pick = move |x: u32, k: usize| -> u32 {
            let s = sel[k];
            let signed = sext >> k & 1 != 0;
            match s {
                0..=3 => {
                    let b = x >> (8 * u32::from(s)) & 0xFF;
                    if signed {
                        b as u8 as i8 as i32 as u32
                    } else {
                        b
                    }
                }
                4 | 5 => {
                    let h = half_of(x, s == WORD1);
                    if signed {
                        h as i16 as i32 as u32
                    } else {
                        u32::from(h)
                    }
                }
                _ => x,
            }
        };
        c.push(int_case(
            format!("{name} sdwa {sel:?} sext {sext}"),
            sdwa(
                name,
                0,
                &[v(1), v(2)],
                Sd {
                    dst_sel: DWORD,
                    dst_unused: PAD,
                    sel,
                    sext,
                },
            ),
            pairs(INTS),
            move |x| f(pick(x[0], 0), pick(x[1], 1)),
        ));
    }
    // SDWA destinations of a 32-bit result.
    for (dst_sel, unused) in [
        (WORD1, PAD),
        (WORD0, PRESERVE),
        (1u8, PRESERVE),
        (2u8, 1u8),
        (WORD1, 1u8),
    ] {
        c.push(int_case(
            format!("v_add_nc_u32 sdwa dst:{dst_sel} unused:{unused}"),
            sdwa(
                "v_add_nc_u32",
                0,
                &[v(1), v(2)],
                Sd {
                    dst_sel,
                    dst_unused: unused,
                    sel: [DWORD, DWORD],
                    sext: 0,
                },
            ),
            pairs(INTS),
            move |x| {
                let r = x[0].wrapping_add(x[1]);
                let (width, at) = if dst_sel < 4 {
                    (8, 8 * u32::from(dst_sel))
                } else {
                    (16, 16 * u32::from(dst_sel - 4))
                };
                let mask = ((1u64 << width) - 1) as u32;
                let field = (r & mask) << at;
                match unused {
                    0 => field,
                    1 => {
                        // Sign-extended above the field.
                        let top = (r >> (width - 1)) & 1;
                        let above = if top != 0 {
                            !(((1u64 << (width + at)) - 1) as u32)
                        } else {
                            0
                        };
                        field | above
                    }
                    _ => (x[3] & !(mask << at)) | field,
                }
            },
        ));
    }
    let int3: &[(&str, fn(u32, u32, u32) -> u32)] = &[
        ("v_mad_u32_u24", |a, b, c| {
            (a & 0xFF_FFFF).wrapping_mul(b & 0xFF_FFFF).wrapping_add(c)
        }),
        ("v_mad_i32_i24", |a, b, c| {
            (((a << 8) as i32 >> 8).wrapping_mul((b << 8) as i32 >> 8) as u32).wrapping_add(c)
        }),
        ("v_bfe_u32", |a, b, c| {
            let (off, w) = (b & 31, c & 31);
            if w == 0 {
                0
            } else {
                (a >> off) & ((1u64 << w) - 1) as u32
            }
        }),
        ("v_bfe_i32", |a, b, c| {
            let (off, w) = (b & 31, c & 31);
            if w == 0 {
                0
            } else {
                let x = (a as i32 >> off) as u32 & ((1u64 << w) - 1) as u32;
                ((x << (32 - w)) as i32 >> (32 - w)) as u32
            }
        }),
        ("v_bfi_b32", |a, b, c| (a & b) | (!a & c)),
        ("v_alignbit_b32", |a, b, c| {
            ((u64::from(a) << 32 | u64::from(b)) >> (c & 31)) as u32
        }),
        ("v_alignbyte_b32", |a, b, c| {
            ((u64::from(a) << 32 | u64::from(b)) >> (8 * (c & 3))) as u32
        }),
        ("v_lshl_add_u32", |a, b, c| (a << (b & 31)).wrapping_add(c)),
        ("v_lshl_or_b32", |a, b, c| (a << (b & 31)) | c),
        ("v_add_lshl_u32", |a, b, c| a.wrapping_add(b) << (c & 31)),
        ("v_and_or_b32", |a, b, c| (a & b) | c),
        ("v_or3_b32", |a, b, c| a | b | c),
        ("v_xor3_b32", |a, b, c| a ^ b ^ c),
        ("v_xad_u32", |a, b, c| (a ^ b).wrapping_add(c)),
        ("v_add3_u32", |a, b, c| a.wrapping_add(b).wrapping_add(c)),
        ("v_min3_u32", |a, b, c| a.min(b).min(c)),
        ("v_max3_u32", |a, b, c| a.max(b).max(c)),
        ("v_med3_u32", |a, b, c| {
            a.max(b).min(a.min(b).max(c)).max(a.min(b))
        }),
        ("v_min3_i32", |a, b, c| {
            (a as i32).min(b as i32).min(c as i32) as u32
        }),
        ("v_max3_i32", |a, b, c| {
            (a as i32).max(b as i32).max(c as i32) as u32
        }),
        ("v_med3_i32", |a, b, c| {
            let (a, b, c) = (a as i32, b as i32, c as i32);
            a.max(b).min(c).max(a.min(b)) as u32
        }),
        ("v_perm_b32", |a, b, s| {
            let mut r = 0u32;
            for i in 0..4 {
                let sel = s >> (8 * i) & 0xFF;
                let byte = match sel {
                    0..=3 => b >> (8 * sel) & 0xFF,
                    4..=7 => a >> (8 * (sel - 4)) & 0xFF,
                    8 => {
                        if b & 0x8000 != 0 {
                            0xFF
                        } else {
                            0
                        }
                    }
                    9 => {
                        if b & 0x8000_0000 != 0 {
                            0xFF
                        } else {
                            0
                        }
                    }
                    10 => {
                        if a & 0x8000 != 0 {
                            0xFF
                        } else {
                            0
                        }
                    }
                    11 => {
                        if a & 0x8000_0000 != 0 {
                            0xFF
                        } else {
                            0
                        }
                    }
                    12 => 0,
                    _ => 0xFF,
                };
                r |= byte << (8 * i);
            }
            r
        }),
        ("v_sad_u32", |a, b, c| a.abs_diff(b).wrapping_add(c)),
    ];
    for &(name, f) in int3 {
        let mut inputs = pairs(INTS);
        if name == "v_perm_b32" {
            for (i, x) in inputs.iter_mut().enumerate() {
                let s = |k: usize| ((i * 7 + k * 5) % 16) as u32;
                x[2] = s(0) | s(1) << 8 | s(2) << 16 | s(3) << 24;
            }
        }
        c.push(int_case(
            name,
            e64(name, 0, &[v(1), v(2), v(3)], none),
            inputs,
            move |x| f(x[0], x[1], x[2]),
        ));
    }
    // v_med3_u32 written plainly (the expression above, checked).
    debug_assert_eq!(
        int3.iter()
            .find(|e| e.0 == "v_med3_u32")
            .map(|e| (e.1)(5, 1, 3)),
        Some(3)
    );
    {
        // Constant selectors of v_perm_b32 (the translation picks bytes at
        // translation time).
        for sel in [
            0x0706_0504u32,
            0x0C0C_0100,
            0x0302_0100,
            0x0908_0B0A,
            0x0D0C_0400,
            0x0501_0400,
        ] {
            let f = int3.iter().find(|e| e.0 == "v_perm_b32").expect("perm").1;
            c.push(int_case(
                format!("v_perm_b32 {sel:#x}"),
                {
                    let mut w = e64("v_perm_b32", 0, &[v(1), v(2), LITERAL], none);
                    w[2] = sel;
                    w
                },
                pairs(INTS),
                move |x| f(x[0], x[1], sel),
            ));
        }
    }
    let int1: &[(&str, fn(u32) -> u32)] = &[
        ("v_not_b32", |a| !a),
        ("v_bfrev_b32", u32::reverse_bits),
        ("v_ffbl_b32", |a| {
            if a == 0 { u32::MAX } else { a.trailing_zeros() }
        }),
        ("v_ffbh_u32", |a| {
            if a == 0 { u32::MAX } else { a.leading_zeros() }
        }),
        ("v_ffbh_i32", |a| {
            let n = if a >> 31 != 0 {
                (!a).leading_zeros()
            } else {
                a.leading_zeros()
            };
            if n == 32 { u32::MAX } else { n }
        }),
        ("v_mov_b32", |a| a),
    ];
    for &(name, f) in int1 {
        c.push(int_case(
            name,
            e32(name, 0, &[v(1)], None),
            singles(INTS),
            move |x| f(x[0]),
        ));
    }
    // Carries: the sum, then the carry (VCC) as 0 or 1.
    for (name, carry_in) in [
        ("v_add_co_u32", false),
        ("v_sub_co_u32", false),
        ("v_subrev_co_u32", false),
        ("v_add_co_ci_u32", true),
        ("v_sub_co_ci_u32", true),
        ("v_subrev_co_ci_u32", true),
    ] {
        let mut inputs = pairs(INTS);
        for (i, x) in inputs.iter_mut().enumerate() {
            x[2] = u32::from(i % 2 == 1);
        }
        let compute = move |x: [u32; 4]| -> (u32, u32) {
            let cin = u64::from(carry_in && x[2] != 0);
            let (a, b) = if name.contains("subrev") {
                (x[1], x[0])
            } else {
                (x[0], x[1])
            };
            if name.starts_with("v_add") {
                let s = u64::from(a) + u64::from(b) + cin;
                (s as u32, (s >> 32) as u32)
            } else {
                let d = i64::from(a) - i64::from(b) - cin as i64;
                (d as u32, u32::from(d < 0))
            }
        };
        let pre = if carry_in {
            e32("v_cmp_ne_u32", 0, &[K0, v(3)], None)
        } else {
            Vec::new()
        };
        // GFX10: the forms without a carry-in are VOP3B only (carry to VCC here).
        let op = |dst: u8| {
            if carry_in {
                e32(name, dst, &[v(1), v(2)], None)
            } else {
                let w = e64(name, dst, &[v(1), v(2)], none);
                vec![w[0] | (VCC as u32) << 8, w[1]]
            }
        };
        let mut sum = pre.clone();
        sum.extend(op(0));
        c.push(int_case(
            format!("{name} result"),
            sum,
            inputs.clone(),
            move |x| compute(x).0,
        ));
        let mut carry = pre;
        carry.extend(op(8));
        carry.extend(cnd());
        c.push(int_case(format!("{name} carry"), carry, inputs, move |x| {
            compute(x).1
        }));
    }

    // 16-bit operations: the low halves (op_sel picks), the result into a
    // half of v0 (the other kept).
    let h2: &[(&str, fn(f64, f64) -> f64)] = &[
        ("v_add_f16", |a, b| a + b),
        ("v_sub_f16", |a, b| a - b),
        ("v_subrev_f16", |a, b| b - a),
        ("v_mul_f16", |a, b| a * b),
        ("v_max_f16", rmax64),
        ("v_min_f16", rmin64),
    ];
    for &(name, f) in h2 {
        for (vop3, opsel) in [(false, 0u8), (true, 0), (true, 3), (true, 8 | 2)] {
            let mm = Mods { opsel, ..none };
            let body = if vop3 {
                e64(name, 0, &[v(1), v(2)], mm)
            } else {
                e32(name, 0, &[v(1), v(2)], None)
            };
            c.push(case(
                format!("{name} vop3 {vop3} op_sel {opsel}"),
                body,
                half_pairs(),
                move |x, _| {
                    let r = f(
                        hin(x[0], 0, opsel & 1 != 0, &mm),
                        hin(x[1], 1, opsel & 2 != 0, &mm),
                    );
                    vec![into_half(x[3], f16_want(r, 0), opsel & 8 != 0)]
                },
            ));
        }
        c.push(case(
            format!("{name} sdwa src1:w1"),
            sdwa(
                name,
                0,
                &[v(1), v(2)],
                Sd {
                    dst_sel: DWORD,
                    dst_unused: PAD,
                    sel: [DWORD, WORD1],
                    sext: 0,
                },
            ),
            half_pairs(),
            move |x, _| {
                let r = f(h2f(x[0] as u16), h2f((x[1] >> 16) as u16));
                vec![Want::Halves(f16_want(r, 0), Half::Bits(0))]
            },
        ));
    }
    for (name, src, opsel) in [
        ("v_fma_f16", [v(1), v(2), v(3)], 0u8),
        ("v_fma_f16", [v(1), v(2), K0], 2),
        ("v_fma_f16", [v(1), v(2), v(3)], 8 | 5),
        ("v_med3_f16", [v(1), v(2), v(3)], 0),
        ("v_max3_f16", [v(1), v(2), v(3)], 0),
        ("v_min3_f16", [v(1), v(2), v(3)], 0),
    ] {
        let mm = Mods { opsel, ..none };
        c.push(case(
            format!("{name} {src:?} op_sel {opsel}"),
            e64(name, 0, &src, mm),
            half_pairs(),
            move |x, _| {
                let s: Vec<f64> = (0..3)
                    .map(|k| h2f(half_of(operand_bits(src[k], &x, true), opsel >> k & 1 != 0)))
                    .collect();
                let r = match name {
                    // Fused on the console; f32 FMad then f16 here (the sum may round twice).
                    "v_fma_f16" => s[0].mul_add(s[1], s[2]),
                    "v_max3_f16" => rmax64(rmax64(s[0], s[1]), s[2]),
                    "v_min3_f16" => rmin64(rmin64(s[0], s[1]), s[2]),
                    _ => f64::from(rmed3(s[0] as f32, s[1] as f32, s[2] as f32)),
                };
                vec![into_half(
                    x[3],
                    f16_want(r, u16::from(name == "v_fma_f16")),
                    opsel & 8 != 0,
                )]
            },
        ));
    }
    c.push(case(
        "v_fmac_f16",
        e32("v_fmac_f16", 0, &[v(1), v(2)], None),
        half_pairs(),
        |x, _| {
            let r = h2f(x[0] as u16).mul_add(h2f(x[1] as u16), h2f(x[3] as u16));
            vec![into_half(x[3], f16_want(r, 1), false)]
        },
    ));
    let half_specials: Vec<[u32; 4]> = F16S
        .iter()
        .enumerate()
        .map(|(i, &h)| [u32::from(h) | 0x5555 << 16, 0, 0, old(i)])
        .collect();
    for (name, ulp, f) in [
        ("v_rcp_f16", 1u16, (|x: f64| 1.0 / x) as fn(f64) -> f64),
        ("v_sqrt_f16", 1, f64::sqrt),
        ("v_rsq_f16", 1, |x| 1.0 / x.sqrt()),
        ("v_exp_f16", 1, f64::exp2),
        ("v_log_f16", 1, f64::log2),
        ("v_trunc_f16", 0, f64::trunc),
        ("v_floor_f16", 0, f64::floor),
        ("v_ceil_f16", 0, f64::ceil),
        ("v_rndne_f16", 0, f64::round_ties_even),
    ] {
        c.push(case(
            name,
            e32(name, 0, &[v(1)], None),
            half_specials.clone(),
            move |x, _| vec![into_half(x[3], f16_want(f(h2f(x[0] as u16)), ulp), false)],
        ));
    }
    for (name, f) in [
        (
            "v_add_nc_u16",
            (|a: u16, b: u16| a.wrapping_add(b)) as fn(u16, u16) -> u16,
        ),
        ("v_sub_nc_u16", |a, b| a.wrapping_sub(b)),
        ("v_mul_lo_u16", |a, b| a.wrapping_mul(b)),
        ("v_lshrrev_b16", |a, b| b >> (a & 15)),
        ("v_lshlrev_b16", |a, b| b << (a & 15)),
        ("v_ashrrev_i16", |a, b| ((b as i16) >> (a & 15)) as u16),
        ("v_max_u16", |a, b| a.max(b)),
        ("v_min_i16", |a, b| (a as i16).min(b as i16) as u16),
    ] {
        let body = match gfx10::valu_opcode(name) {
            Some((Encoding::Vop2, _)) => e32(name, 0, &[v(1), v(2)], None),
            _ => e64(name, 0, &[v(1), v(2)], none),
        };
        c.push(case(name, body, pairs(INTS), move |x, _| {
            vec![into_half(
                x[3],
                Half::Bits(f(x[0] as u16, x[1] as u16)),
                false,
            )]
        }));
    }
    // Packed: each half by op_sel (low result) and op_sel_hi (high result).
    for (name, n, f) in [
        (
            "v_pk_fma_f16",
            3usize,
            (|s: &[f64]| s[0].mul_add(s[1], s[2])) as fn(&[f64]) -> f64,
        ),
        ("v_pk_mul_f16", 2, |s| s[0] * s[1]),
        ("v_pk_add_f16", 2, |s| s[0] + s[1]),
        ("v_pk_max_f16", 2, |s| rmax64(s[0], s[1])),
        ("v_pk_min_f16", 2, |s| rmin64(s[0], s[1])),
    ] {
        for (opsel, opsel_hi, neg, neg_hi, clamp) in [
            (0u8, 7u8, 0u8, 0u8, false),
            (7, 0, 0, 0, false),
            (1, 6, 2, 1, false),
            (0, 7, 0, 0, true),
        ] {
            let mm = Mods {
                opsel,
                opsel_hi,
                neg,
                neg_hi,
                clamp,
                ..none
            };
            let src = [v(1), v(2), v(3)];
            c.push(case(
                format!("{name} {mm:?}"),
                vop3p(name, 0, &src[..n], mm),
                half_pairs(),
                move |x, _| {
                    let half = |high: bool| {
                        let (sel, ng) = if high {
                            (mm.opsel_hi, mm.neg_hi)
                        } else {
                            (mm.opsel, mm.neg)
                        };
                        let s: Vec<f64> = (0..n)
                            .map(|k| {
                                let h = h2f(half_of(x[k], sel >> k & 1 != 0));
                                if ng >> k & 1 != 0 { -h } else { h }
                            })
                            .collect();
                        let r = f(&s);
                        let r = if mm.clamp {
                            if r.is_nan() { 0.0 } else { r.clamp(0.0, 1.0) }
                        } else {
                            r
                        };
                        zero_either(f16_want(r, u16::from(n == 3)), mm.clamp)
                    };
                    vec![Want::Halves(half(false), half(true))]
                },
            ));
        }
    }
    for (name, f) in [
        (
            "v_pk_lshrrev_b16",
            (|a: u16, b: u16| b >> (a & 15)) as fn(u16, u16) -> u16,
        ),
        ("v_pk_lshlrev_b16", |a, b| b << (a & 15)),
        ("v_pk_add_u16", |a, b| a.wrapping_add(b)),
    ] {
        let mm = Mods {
            opsel_hi: 3,
            ..none
        };
        c.push(int_case(
            name,
            vop3p(name, 0, &[v(1), v(2)], mm),
            pairs(INTS),
            move |x| {
                let lo = f(x[0] as u16, x[1] as u16);
                let hi = f((x[0] >> 16) as u16, (x[1] >> 16) as u16);
                u32::from(lo) | u32::from(hi) << 16
            },
        ));
    }

    // DPP: src0 from another lane of the row (16 lanes) or of 8.
    let dpp_case = |label: String,
                    body: Vec<u32>,
                    src_lane: Box<dyn Fn(usize) -> Option<usize>>,
                    bound: bool,
                    f: fn(u32, u32) -> u32| {
        let inputs: Vec<[u32; 4]> = (0..LANES)
            .map(|i| {
                [
                    INTS[i % INTS.len()] ^ (i as u32) << 20,
                    INTS[(i * 3 + 1) % INTS.len()],
                    0,
                    old(i),
                ]
            })
            .collect();
        Case {
            label,
            body,
            inputs,
            want: Box::new(move |all, i, _| {
                let r = match src_lane(i % 32) {
                    Some(l) => f(all[i - i % 32 + l][0], all[i][1]),
                    None if bound => f(0, all[i][1]),
                    None => all[i][3],
                };
                vec![Want::Bits(r)]
            }),
            lanes: true,
            exec_free: false,
            group: LANES,
        }
    };
    let mov: fn(u32, u32) -> u32 = |a, _| a;
    let or: fn(u32, u32) -> u32 = |a, b| a | b;
    let add: fn(u32, u32) -> u32 = |a, b| a.wrapping_add(b);
    for perm in [[1usize, 0, 3, 2], [2, 3, 0, 1], [3, 2, 1, 0]] {
        let ctrl = (perm[0] | perm[1] << 2 | perm[2] << 4 | perm[3] << 6) as u16;
        c.push(dpp_case(
            format!("v_mov_b32 dpp quad_perm {perm:?}"),
            dpp16("v_mov_b32", 0, &[v(1)], ctrl, true, true),
            Box::new(move |l| Some(l & !3 | perm[l & 3])),
            true,
            mov,
        ));
    }
    for (name, f) in [("v_or_b32", or), ("v_add_nc_u32", add)] {
        c.push(dpp_case(
            format!("{name} dpp row_mirror"),
            dpp16(name, 0, &[v(1), v(2)], 0x140, true, false),
            Box::new(|l| Some(l & !15 | (15 - (l & 15)))),
            true,
            f,
        ));
        for sel in [0x00_0924u32, 0x93_6012, 0xDE_54C1] {
            c.push(dpp_case(
                format!("{name} dpp8 {sel:#x}"),
                dpp8(name, 0, &[v(1), v(2)], sel),
                Box::new(move |l| Some(l & !7 | (sel >> (3 * (l & 7)) & 7) as usize)),
                false,
                f,
            ));
        }
    }
    for (n, bound) in [(1usize, true), (2, false), (4, false), (8, false)] {
        c.push(dpp_case(
            format!("v_add_nc_u32 dpp row_shr:{n} bound_ctrl {bound}"),
            dpp16(
                "v_add_nc_u32",
                0,
                &[v(1), v(2)],
                0x110 | n as u16,
                bound,
                false,
            ),
            Box::new(move |l| (l & 15 >= n).then(|| l - n)),
            bound,
            add,
        ));
    }
    c.push(dpp_case(
        "v_add_nc_u32 dpp row_shl:1".into(),
        dpp16("v_add_nc_u32", 0, &[v(1), v(2)], 0x101, false, false),
        Box::new(|l| ((l & 15) < 15).then(|| l + 1)),
        false,
        add,
    ));

    // Constant operands (inline integers read as bits, inline floats,
    // literals) in the places the title puts them.
    const KM1: u16 = 193; // -1
    const KF_M4: u16 = 247;
    const KF_INV2PI: u16 = 248;
    for (name, op, src, mods) in [
        ("v_sub_f32", F2::Sub, [KF_HALF, v(2)], None),
        ("v_sub_f32", F2::Sub, [KF_M4, v(2)], None),
        ("v_add_f32", F2::Add, [KF_INV2PI, v(2)], None),
        ("v_add_f32", F2::Add, [LITERAL, v(2)], None),
        ("v_mul_f32", F2::Mul, [LITERAL, v(2)], None),
        (
            "v_mul_legacy_f32",
            F2::MulLegacy,
            [KF_MINUS_ONE, v(2)],
            None,
        ),
        ("v_mul_legacy_f32", F2::MulLegacy, [K0, v(2)], None),
        (
            "v_mul_legacy_f32",
            F2::MulLegacy,
            [LITERAL, v(2)],
            Some(m(0, 0, true, 0)),
        ),
        (
            "v_mul_legacy_f32",
            F2::MulLegacy,
            [LITERAL, v(2)],
            Some(none),
        ),
        (
            "v_mul_legacy_f32",
            F2::MulLegacy,
            [v(1), v(2)],
            Some(m(0, 2, false, 0)),
        ),
        ("v_max_f32", F2::Max, [K0, v(2)], None),
        ("v_max_f32", F2::Max, [K1, v(2)], None),
        ("v_max_f32", F2::Max, [KM1, v(2)], None),
        ("v_max_f32", F2::Max, [LITERAL, v(2)], None),
        ("v_max_f32", F2::Max, [v(1), v(2)], Some(m(0, 3, true, 0))),
        ("v_min_f32", F2::Min, [KF_ONE, v(2)], None),
        ("v_add_f32", F2::Add, [v(1), KF_HALF], Some(none)),
        ("v_add_f32", F2::Add, [v(1), v(2)], Some(m(0, 0, true, 0))),
        (
            "v_sub_f32",
            F2::Sub,
            [KF_ONE, v(1)],
            Some(m(2, 0, false, 0)),
        ),
        ("v_sub_f32", F2::Sub, [v(1), v(2)], Some(m(2, 0, false, 0))),
        ("v_sub_f32", F2::Sub, [v(1), v(2)], Some(none)),
    ] {
        c.push(binary_f32_with(name, op, src, mods));
    }
    for (src, mods) in [
        ([v(1), KF_HALF, KF_HALF], none),
        ([v(1), v(2), KF_ONE], m(0, 1, false, 0)),
        ([LITERAL, v(2), KF_ONE], none),
        ([v(1), v(2), LITERAL], none),
        ([v(1), v(2), LITERAL], m(2, 0, false, 0)),
        ([LITERAL, v(2), v(3)], m(0, 4, false, 0)),
        ([v(1), v(2), v(3)], m(0, 0, true, 0)),
        ([v(1), KF_HALF, KF_ONE], m(0, 0, true, 0)),
        ([v(1), v(2), v(3)], m(0, 2, false, 0)),
        ([LITERAL, v(2), v(3)], none),
        ([v(1), v(2), LITERAL], m(0, 1, false, 0)),
        ([v(1), KF_HALF, LITERAL], none),
    ] {
        c.push(ternary_f32("v_fma_f32", F3::Fma, src, mods));
    }
    for (name, src) in [
        ("v_fmac_f32", [LITERAL, v(2)]),
        ("v_fmac_f32", [KF_HALF, v(2)]),
        ("v_mac_f32", [KF_M4, v(2)]),
    ] {
        let mut inputs = pairs(F32S);
        for (i, x) in inputs.iter_mut().enumerate() {
            x[3] = F32S[(i * 5 + 2) % F32S.len()];
        }
        c.push(case(
            format!("{name} {src:?}"),
            e32(name, 0, &src, None),
            inputs,
            move |x, z| {
                let p = fin(operand_bits(src[0], &x, false), 0, &none, z);
                let (q, acc) = (fin(x[1], 1, &none, z), fin(x[3], 2, &none, z));
                [
                    p.mul_add(q, acc),
                    fl(flush((p * q).to_bits(), z.results)) + acc,
                ]
                .into_iter()
                .flat_map(|r| fout(r, &none, z, 0))
                .collect()
            },
        ));
    }
    for &(name, f) in int2 {
        for src in [[K1, v(2)], [LITERAL, v(2)], [KM1, v(2)]] {
            let body = match gfx10::valu_opcode(name) {
                Some((Encoding::Vop2, _)) => e32(name, 0, &src, None),
                _ => e64(name, 0, &src, none),
            };
            c.push(int_case(
                format!("{name} {src:?}"),
                body,
                pairs(INTS),
                move |x| f(operand_bits(src[0], &x, false), x[1]),
            ));
        }
        if !matches!(gfx10::valu_opcode(name), Some((Encoding::Vop2, _))) {
            continue;
        }
        let src = [v(1), 136u16]; // src1 an inline 8
        c.push(int_case(
            format!("{name} e64 {src:?}"),
            e64(name, 0, &src, none),
            pairs(INTS),
            move |x| f(x[0], 8),
        ));
    }
    for &(name, f) in int3 {
        for src in [
            [v(1), 136, 132],
            [LITERAL, v(2), v(3)],
            [v(1), 130, v(3)],
            [v(1), v(2), K0],
        ] {
            if name == "v_perm_b32" {
                continue;
            }
            c.push(int_case(
                format!("{name} {src:?}"),
                e64(name, 0, &src, none),
                pairs(INTS),
                move |x| {
                    let s: Vec<u32> = (0..3).map(|k| operand_bits(src[k], &x, false)).collect();
                    f(s[0], s[1], s[2])
                },
            ));
        }
    }
    for &(op, f) in icmp {
        let name: &'static str = Box::leak(format!("v_cmp_{op}").into_boxed_str());
        for src in [[K1, v(2)], [LITERAL, v(2)]] {
            let mut body = e32(name, 0, &src, None);
            body.extend(cnd());
            c.push(int_case(
                format!("{name} {src:?}"),
                body,
                pairs(INTS),
                move |x| u32::from(f(operand_bits(src[0], &x, false), x[1])),
            ));
        }
        let mut body = e64(name, VCC as u8, &[K0, v(2)], none);
        body.extend(cnd());
        c.push(int_case(
            format!("{name} e64 0"),
            body,
            pairs(INTS),
            move |x| u32::from(f(0, x[1])),
        ));
    }
    for &(op, f) in fcmp {
        let name: &'static str = Box::leak(format!("v_cmp_{op}_f32").into_boxed_str());
        for src in [[K0, v(2)], [KF_HALF, v(2)], [LITERAL, v(2)]] {
            let mut body = e32(name, 0, &src, None);
            body.extend(cnd());
            c.push(case(
                format!("{name} {src:?}"),
                body,
                pairs(F32S),
                move |x, z| {
                    vec![Want::Bits(u32::from(f(
                        fin(operand_bits(src[0], &x, false), 0, &none, z),
                        fin(x[1], 1, &none, z),
                    )))]
                },
            ));
        }
    }
    {
        let mut body = e64("v_cmp_class_f32", VCC as u8, &[v(1), LITERAL], none);
        body.extend(cnd());
        c.push(case(
            "v_cmp_class_f32 literal",
            body,
            singles(F32S),
            move |x, z| {
                // 0x3e2aaaab: classes 0, 1, 3, 5, 7, 9, 11... of ten: sNaN, qNaN, -normal, -0, +denormal, +inf.
                let b = flush(x[0], z.inputs);
                let (neg, e, mant) = (b >> 31 != 0, b >> 23 & 0xFF, b & 0x7F_FFFF);
                let k = match (e, mant) {
                    (0xFF, m) if m != 0 => u32::from(m & 0x40_0000 != 0),
                    (0xFF, _) => {
                        if neg {
                            2
                        } else {
                            9
                        }
                    }
                    (0, 0) => {
                        if neg {
                            5
                        } else {
                            6
                        }
                    }
                    (0, _) => {
                        if neg {
                            4
                        } else {
                            7
                        }
                    }
                    _ => {
                        if neg {
                            3
                        } else {
                            8
                        }
                    }
                };
                vec![Want::Bits(LIT >> k & 1)]
            },
        ));
    }
    {
        let mut inputs = pairs(F32S);
        for (i, x) in inputs.iter_mut().enumerate() {
            x[2] = u32::from(i % 3 != 0);
        }
        let pre = e32("v_cmp_ne_u32", 0, &[K0, v(3)], None);
        for (src, label) in [
            ([K0, v(2), VCC], "e32 0 v"),
            ([v(1), K1, VCC], "1"),
            ([KF_ONE, KF_HALF, VCC], "1.0 0.5"),
            ([v(1), LITERAL, VCC], "literal"),
        ] {
            let mut body = pre.clone();
            if label == "e32 0 v" {
                body.extend(e32("v_cndmask_b32", 0, &src[..2], None));
            } else {
                body.extend(e64("v_cndmask_b32", 0, &src, none));
            }
            c.push(int_case(
                format!("v_cndmask_b32 {label}"),
                body,
                inputs.clone(),
                move |x| {
                    let k = usize::from(x[2] != 0);
                    operand_bits(src[k], &x, false)
                },
            ));
        }
    }

    // ds_swizzle_b32 with the offsets the title uses: quad patterns
    // (bit 15) and and/or/xor masks within 32 lanes.
    let (e, swizzle) = opcode("ds_swizzle_b32");
    assert_eq!(e, Encoding::Ds);
    for offset in [
        0x8000u32, 0x80AA, 0x8055, 0x001C, 0x003C, 0x005C, 0x80F5, 0x80EE, 0x80A0, 0x8044, 0x201F,
        0x041F, 0x401F, 0x081F, 0x241F, 0x481F, 0x101F,
    ] {
        let body = vec![
            0xD800_0000 | swizzle << 18 | offset,
            1, // vaddr v1 (the source), vdst v0
        ];
        let src = move |l: usize| -> Option<usize> {
            Some(if offset & 0x8000 != 0 {
                l & !3 | (offset >> (2 * (l & 3)) & 3) as usize
            } else {
                let (and, or, xor) = (offset & 0x1F, offset >> 5 & 0x1F, offset >> 10 & 0x1F);
                (((l as u32 & and) | or) ^ xor) as usize
            })
        };
        c.push(dpp_case(
            format!("ds_swizzle_b32 offset:{offset:#x}"),
            body,
            Box::new(src),
            false,
            mov,
        ));
    }

    // 64-bit compares (the inline constant sign-extended).
    for (name, f) in [
        (
            "v_cmp_eq_u64",
            (|a: u64, b: u64| a == b) as fn(u64, u64) -> bool,
        ),
        ("v_cmp_ne_u64", |a, b| a != b),
        ("v_cmp_lt_u64", |a, b| a < b),
    ] {
        let mut inputs = pairs(INTS);
        for (i, x) in inputs.iter_mut().enumerate() {
            if i % 4 == 0 {
                x[2] = x[0];
                x[3] = x[1];
            } else {
                x[3] = INTS[(i * 11) % INTS.len()];
            }
        }
        let mut body = e32(name, 0, &[v(1), v(3)], None);
        body.extend(cnd());
        c.push(int_case(name, body, inputs.clone(), move |x| {
            let (a, b) = (
                u64::from(x[0]) | u64::from(x[1]) << 32,
                u64::from(x[2]) | u64::from(x[3]) << 32,
            );
            u32::from(f(a, b))
        }));
        let mut body = e64(name, VCC as u8, &[v(1), KM1], none);
        body.extend(cnd());
        c.push(int_case(format!("{name} -1"), body, inputs, move |x| {
            u32::from(f(u64::from(x[0]) | u64::from(x[1]) << 32, u64::MAX))
        }));
    }

    // Integer v_cmpx (EXEC is the result) with a constant src0.
    for &(op, f) in icmp {
        let name: &'static str = Box::leak(format!("v_cmpx_{op}").into_boxed_str());
        if gfx10::valu_opcode(name).is_none() {
            continue;
        }
        for src in [[v(1), v(2)], [K1, v(2)]] {
            let mut body = vec![0x7E00_0280]; // v_mov_b32 v0, 0
            body.push(sop1("s_mov_b32", 21, 126));
            body.extend(e32(name, 0, &src, None));
            body.push(0x7E00_0281); // v_mov_b32 v0, 1
            body.push(sop1("s_mov_b32", 126, 21));
            c.push(int_case(
                format!("{name} {src:?}"),
                body,
                pairs(INTS),
                move |x| u32::from(f(operand_bits(src[0], &x, false), x[1])),
            ));
        }
    }
    // 64-bit shifts: v[2:3] by v1 into v[8:9], then the low or high dword.
    for (name, f) in [
        (
            "v_lshlrev_b64",
            (|n: u32, x: u64| x << (n & 63)) as fn(u32, u64) -> u64,
        ),
        ("v_lshrrev_b64", |n, x| x >> (n & 63)),
        ("v_ashrrev_i64", |n, x| ((x as i64) >> (n & 63)) as u64),
    ] {
        for high in [false, true] {
            let mut body = e64(name, 8, &[v(1), v(2)], none);
            body.push(if high { 0x7E00_0309 } else { 0x7E00_0308 }); // v_mov_b32 v0, v9 / v8
            c.push(int_case(
                format!("{name} {}", if high { "high" } else { "low" }),
                body,
                pairs(INTS),
                move |x| {
                    let r = f(x[0], u64::from(x[1]) | u64::from(x[2]) << 32);
                    if high { (r >> 32) as u32 } else { r as u32 }
                },
            ));
        }
    }

    // v_writelane_b32: the lane named takes the scalar whatever EXEC says
    // ("ignores exec mask"); the others keep their value. Lane 1 of the
    // first wave is outside EXEC in the masked run, lane 3 inside; the
    // lane select reads its low 5 bits on waves of 32.
    for (lane_code, lane, data, value) in [
        (K1, 1usize, 193u16, 0xFFFF_FFFFu32),
        (131, 3, KF_ONE, 0x3F80_0000),
        (K0 + 33, 1, 192, 64),
    ] {
        c.push(Case {
            label: format!("v_writelane_b32 lane {lane} (select {})", lane_code - K0),
            body: e64("v_writelane_b32", 0, &[data, lane_code], Mods::default()),
            inputs: (0..LANES).map(|i| [0, 0, 0, old(i)]).collect(),
            want: Box::new(move |all, i, _| vec![Want::Bits(if i % 32 == lane { value } else { all[i][3] })]),
            lanes: false,
            exec_free: true,
            group: LANES,
        });
    }

    // v_readlane_b32 s21, v1, lane, then v0 = s21 (s20 holds the masked run's
    // EXEC): every lane of the wave
    // gets the lane's v1, a lane outside EXEC too; the select's low 5 bits.
    for (lane_code, lane) in [(K1, 1usize), (K0 + 33, 1), (K0 + 30, 30)] {
        let mut body = e64("v_readlane_b32", 21, &[v(1), lane_code], Mods::default());
        body.push(0x7E00_0215); // v_mov_b32 v0, s21
        c.push(Case {
            label: format!("v_readlane_b32 lane {lane} (select {})", lane_code - K0),
            body,
            inputs: (0..LANES).map(|i| [0x1000_0000 | i as u32, 0, 0, old(i)]).collect(),
            want: Box::new(move |all, i, _| vec![Want::Bits(all[i - i % 32 + lane][0])]),
            lanes: false,
            exec_free: false,
            group: LANES,
        });
    }

    // Scalar operations: each wave's first lane's operands, read into
    // s16-s18; the result (or SCC) back in v0.
    c.extend(scalar_cases());
    c
}

/// An f32 operation of two sources (`src` may name constants) in the VOP3
/// form with `m`, or (`m` None) the 32-bit form.
fn binary_f32_with(name: &'static str, op: F2, src: [u16; 2], m: Option<Mods>) -> Case {
    let mods = m.unwrap_or_default();
    let body = match m {
        Some(m) => e64(name, 0, &src, m),
        None => e32(name, 0, &src, None),
    };
    let label = format!(
        "{name} {src:?} {}",
        m.map_or("e32".into(), |m| format!("{m:?}"))
    );
    case(label, body, pairs(F32S), move |x, z| {
        let s = |k: usize| operand_bits(src[k], &x, false);
        let r = f2(op, fin(s(0), 0, &mods, z), fin(s(1), 1, &mods, z));
        let mut out = fout(r, &mods, z, 0);
        if matches!(op, F2::MulLegacy) && src.iter().any(|&k| k < 256) && r == 0.0 {
            out.push(Want::RdnaZero);
        }
        out
    })
}

/// SOP2 `name sdst, src0, src1`.
fn sop2(name: &str, sdst: u8, src0: u8, src1: u8) -> u32 {
    let (e, o) = opcode(name);
    assert_eq!(e, Encoding::Sop2, "{name}");
    0x8000_0000 | o << 23 | u32::from(sdst) << 16 | u32::from(src1) << 8 | u32::from(src0)
}

/// SOPC `name src0, src1`.
fn sopc(name: &str, src0: u8, src1: u8) -> u32 {
    let (e, o) = opcode(name);
    assert_eq!(e, Encoding::Sopc, "{name}");
    0xBF00_0000 | o << 16 | u32::from(src1) << 8 | u32::from(src0)
}

/// SOPK `name sdst, imm`.
fn sopk(name: &str, sdst: u8, imm: u16) -> u32 {
    let (e, o) = opcode(name);
    assert_eq!(e, Encoding::Sopk, "{name}");
    0xB000_0000 | o << 23 | u32::from(sdst) << 16 | u32::from(imm)
}

/// A scalar case: `body` reads s16, s17 (and s18) and leaves its result
/// in s20 (with `scc`, SCC is the result).
fn scalar_case(
    label: String,
    mut body: Vec<u32>,
    scc: bool,
    f: impl Fn(u32, u32, u32) -> u32 + 'static,
) -> Case {
    let mut words = Vec::new();
    for (s, vr) in [(16u32, 257u32), (17, 258), (18, 259)] {
        // v_readfirstlane_b32 sN, vM
        words.push(0x7E00_0000 | s << 17 | 0x02 << 9 | vr);
    }
    words.append(&mut body);
    if scc {
        words.push(sop2("s_cselect_b32", 20, K1 as u8, K0 as u8));
    }
    words.push(0x7E00_0214); // v_mov_b32 v0, s20
    let xs: &[u32] = &[
        0,
        1,
        0x1F,
        0x21,
        0x8000,
        0xFFFF,
        0x0010_0004,
        0x1234_5678,
        0x7FFF_FFFF,
        0x8000_0000,
        0xFFFF_FFFF,
        0xDEAD_BEEF,
        0x0008_0003,
    ];
    let mut inputs = Vec::new();
    for (i, &a) in xs.iter().enumerate() {
        for (j, &b) in xs.iter().enumerate() {
            let cc = xs[(i * 5 + j * 3) % xs.len()];
            for _ in 0..64 {
                inputs.push([a, b, cc, 0]);
            }
        }
    }
    Case {
        label,
        body: words,
        inputs,
        want: Box::new(move |all, i, _| {
            let x = all[i - i % 64];
            vec![Want::Bits(f(x[0], x[1], x[2]))]
        }),
        lanes: true,
        exec_free: false,
        group: 1024,
    }
}

fn scalar_cases() -> Vec<Case> {
    let mut c = Vec::new();
    let sop2s: &[(&str, fn(u32, u32) -> (u32, bool))] = &[
        ("s_add_u32", |a, b| {
            let (r, o) = a.overflowing_add(b);
            (r, o)
        }),
        ("s_sub_u32", |a, b| {
            let (r, o) = a.overflowing_sub(b);
            (r, o)
        }),
        ("s_add_i32", |a, b| {
            let (r, o) = (a as i32).overflowing_add(b as i32);
            (r as u32, o)
        }),
        ("s_sub_i32", |a, b| {
            let (r, o) = (a as i32).overflowing_sub(b as i32);
            (r as u32, o)
        }),
        ("s_min_i32", |a, b| {
            ((a as i32).min(b as i32) as u32, (a as i32) < (b as i32))
        }),
        ("s_min_u32", |a, b| (a.min(b), a < b)),
        ("s_max_i32", |a, b| {
            ((a as i32).max(b as i32) as u32, (a as i32) > (b as i32))
        }),
        ("s_max_u32", |a, b| (a.max(b), a > b)),
        ("s_and_b32", |a, b| (a & b, a & b != 0)),
        ("s_or_b32", |a, b| (a | b, a | b != 0)),
        ("s_xor_b32", |a, b| (a ^ b, a ^ b != 0)),
        ("s_andn2_b32", |a, b| (a & !b, a & !b != 0)),
        ("s_orn2_b32", |a, b| (a | !b, a | !b != 0)),
        ("s_nand_b32", |a, b| (!(a & b), !(a & b) != 0)),
        ("s_nor_b32", |a, b| (!(a | b), !(a | b) != 0)),
        ("s_xnor_b32", |a, b| (!(a ^ b), !(a ^ b) != 0)),
        ("s_lshl_b32", |a, b| (a << (b & 31), a << (b & 31) != 0)),
        ("s_lshr_b32", |a, b| (a >> (b & 31), a >> (b & 31) != 0)),
        ("s_ashr_i32", |a, b| {
            (
                ((a as i32) >> (b & 31)) as u32,
                ((a as i32) >> (b & 31)) != 0,
            )
        }),
        ("s_bfm_b32", |a, b| {
            (((1u32 << (a & 31)).wrapping_sub(1)) << (b & 31), false)
        }),
        ("s_mul_i32", |a, b| (a.wrapping_mul(b), false)),
        ("s_mul_hi_u32", |a, b| {
            (((u64::from(a) * u64::from(b)) >> 32) as u32, false)
        }),
        ("s_mul_hi_i32", |a, b| {
            (
                ((i64::from(a as i32) * i64::from(b as i32)) >> 32) as u32,
                false,
            )
        }),
        ("s_bfe_u32", |a, b| {
            let (off, w) = (b & 31, (b >> 16) & 0x7F);
            let r = if w == 0 {
                0
            } else if w >= 32 {
                a >> off
            } else {
                (a >> off) & ((1u32 << w) - 1)
            };
            (r, r != 0)
        }),
        ("s_bfe_i32", |a, b| {
            let (off, w) = (b & 31, (b >> 16) & 0x7F);
            let r = if w == 0 {
                0
            } else if w >= 32 {
                ((a as i32) >> off) as u32
            } else {
                let x = (a >> off) & ((1u64 << w) - 1) as u32;
                ((x << (32 - w)) as i32 >> (32 - w)) as u32
            };
            (r, r != 0)
        }),
        ("s_lshl1_add_u32", |a, b| {
            let (r, o) = (a << 1).overflowing_add(b);
            (r, o || a >> 31 != 0)
        }),
        ("s_lshl2_add_u32", |a, b| {
            let (r, o) = (a << 2).overflowing_add(b);
            (r, o || a >> 30 != 0)
        }),
    ];
    for &(name, f) in sop2s {
        if gfx10::valu_opcode(name).is_none() {
            continue;
        }
        c.push(scalar_case(
            name.to_string(),
            vec![sop2(name, 20, 16, 17)],
            false,
            move |a, b, _| f(a, b).0,
        ));
        // SCC where the ISA defines it.
        // (the signed sums' SCC, overflow, is refused by the translator: not read by the title)
        if !matches!(
            name,
            "s_bfm_b32" | "s_mul_i32" | "s_mul_hi_u32" | "s_mul_hi_i32" | "s_add_i32" | "s_sub_i32"
        ) && !name.starts_with("s_pack")
        {
            c.push(scalar_case(
                format!("{name} scc"),
                vec![sop2(name, 21, 16, 17)],
                true,
                move |a, b, _| u32::from(f(a, b).1),
            ));
        }
        // An inline constant and a literal as src1.
        c.push(scalar_case(
            format!("{name} 8"),
            vec![sop2(name, 20, 16, 136)],
            false,
            move |a, _, _| f(a, 8).0,
        ));
        c.push(scalar_case(
            format!("{name} literal"),
            vec![sop2(name, 20, 16, 255), 0x0005_0003],
            false,
            move |a, _, _| f(a, 0x0005_0003).0,
        ));
    }
    // Carry chains: s_addc/subb take SCC from a compare of s18 with 0.
    for (name, f) in [
        (
            "s_addc_u32",
            (|a: u32, b: u32, c: bool| {
                let s = u64::from(a) + u64::from(b) + u64::from(c);
                (s as u32, s >> 32 != 0)
            }) as fn(u32, u32, bool) -> (u32, bool),
        ),
        ("s_subb_u32", |a, b, c| {
            let d = i64::from(a) - i64::from(b) - i64::from(c);
            (d as u32, d < 0)
        }),
        ("s_cselect_b32", |a, b, c| (if c { a } else { b }, c)),
    ] {
        let pre = sopc("s_cmp_lg_u32", 18, K0 as u8);
        c.push(scalar_case(
            name.to_string(),
            vec![pre, sop2(name, 20, 16, 17)],
            false,
            move |a, b, cc| f(a, b, cc != 0).0,
        ));
        if name != "s_cselect_b32" {
            c.push(scalar_case(
                format!("{name} scc"),
                vec![pre, sop2(name, 21, 16, 17)],
                true,
                move |a, b, cc| u32::from(f(a, b, cc != 0).1),
            ));
        }
    }
    let sopcs: &[(&str, fn(u32, u32) -> bool)] = &[
        ("s_cmp_eq_u32", |a, b| a == b),
        ("s_cmp_lg_u32", |a, b| a != b),
        ("s_cmp_lt_u32", |a, b| a < b),
        ("s_cmp_gt_u32", |a, b| a > b),
        ("s_cmp_le_u32", |a, b| a <= b),
        ("s_cmp_ge_u32", |a, b| a >= b),
        ("s_cmp_lt_i32", |a, b| (a as i32) < (b as i32)),
        ("s_cmp_gt_i32", |a, b| (a as i32) > (b as i32)),
        ("s_cmp_le_i32", |a, b| (a as i32) <= (b as i32)),
        ("s_cmp_ge_i32", |a, b| (a as i32) >= (b as i32)),
        ("s_cmp_eq_i32", |a, b| a == b),
        ("s_bitcmp1_b32", |a, b| a >> (b & 31) & 1 != 0),
        ("s_bitcmp0_b32", |a, b| a >> (b & 31) & 1 == 0),
    ];
    for &(name, f) in sopcs {
        c.push(scalar_case(
            name.to_string(),
            vec![sopc(name, 16, 17)],
            true,
            move |a, b, _| u32::from(f(a, b)),
        ));
    }
    for (name, imm, f) in [
        (
            "s_cmpk_eq_i32",
            0xFFF0u16,
            (|a: u32, k: u32| a == k) as fn(u32, u32) -> bool,
        ),
        ("s_cmpk_lg_i32", 0x0020, |a, k| a != k),
        ("s_cmpk_lt_i32", 0x8000, |a, k| (a as i32) < (k as i32)),
        ("s_cmpk_gt_i32", 0x0021, |a, k| (a as i32) > (k as i32)),
        ("s_cmpk_eq_u32", 0xFFFF, |a, k| a == k),
        ("s_cmpk_lt_u32", 0x8000, |a, k| a < k),
        ("s_cmpk_gt_u32", 0x0020, |a, k| a > k),
    ] {
        // The signed forms sign-extend the immediate, the unsigned ones zero-extend it.
        let k = if name.ends_with("i32") {
            imm as i16 as i32 as u32
        } else {
            u32::from(imm)
        };
        c.push(scalar_case(
            format!("{name} {imm:#x}"),
            vec![sopk(name, 16, imm)],
            true,
            move |a, _, _| u32::from(f(a, k)),
        ));
    }
    for (name, imm, f) in [
        (
            "s_movk_i32",
            0x8001u16,
            (|_: u32, k: u32| k) as fn(u32, u32) -> u32,
        ),
        ("s_addk_i32", 0xFFF0, |a, k| a.wrapping_add(k)),
        ("s_mulk_i32", 0x8003, |a, k| a.wrapping_mul(k)),
    ] {
        let k = imm as i16 as i32 as u32;
        let mut body = Vec::new();
        if name != "s_movk_i32" {
            body.push(sop1("s_mov_b32", 20, 16));
        }
        body.push(sopk(name, 20, imm));
        c.push(scalar_case(
            format!("{name} {imm:#x}"),
            body,
            false,
            move |a, _, _| f(a, k),
        ));
    }
    let sop1s: &[(&str, fn(u32) -> u32)] = &[
        ("s_not_b32", |a| !a),
        ("s_brev_b32", u32::reverse_bits),
        ("s_bcnt1_i32_b32", u32::count_ones),
        ("s_ff1_i32_b32", |a| {
            if a == 0 { u32::MAX } else { a.trailing_zeros() }
        }),
        ("s_flbit_i32_b32", |a| {
            if a == 0 { u32::MAX } else { a.leading_zeros() }
        }),
        ("s_flbit_i32", |a| {
            let n = if a >> 31 != 0 {
                (!a).leading_zeros()
            } else {
                a.leading_zeros()
            };
            if n == 32 { u32::MAX } else { n }
        }),
        ("s_abs_i32", |a| (a as i32).wrapping_abs() as u32),
        ("s_mov_b32", |a| a),
    ];
    for &(name, f) in sop1s {
        if gfx10::valu_opcode(name).is_none() {
            continue;
        }
        c.push(scalar_case(
            name.to_string(),
            vec![sop1(name, 20, 16)],
            false,
            move |a, _, _| f(a),
        ));
    }
    for (name, f) in [
        (
            "s_bitset0_b32",
            (|d: u32, a: u32| d & !(1 << (a & 31))) as fn(u32, u32) -> u32,
        ),
        ("s_bitset1_b32", |d, a| d | 1 << (a & 31)),
    ] {
        let body = vec![sop1("s_mov_b32", 20, 17), sop1(name, 20, 16)];
        c.push(scalar_case(
            name.to_string(),
            body,
            false,
            move |a, b, _| f(b, a),
        ));
    }
    // 64-bit shifts of numbers: the low dword back, then the high (s_bfm_b64,
    // which the title uses, is refused by the translator: not here).
    for (name, f) in [
        (
            "s_lshl_b64",
            (|x: u64, n: u32| x << (n & 63)) as fn(u64, u32) -> u64,
        ),
        ("s_lshr_b64", |x, n| x >> (n & 63)),
        ("s_ashr_i64", |x, n| ((x as i64) >> (n & 63)) as u64),
    ] {
        for high in [false, true] {
            let mut body = vec![sop2(name, 22, 16, 18)];
            body.push(sop1("s_mov_b32", 20, if high { 23 } else { 22 }));
            c.push(scalar_case(
                format!("{name} {}", if high { "high" } else { "low" }),
                body,
                false,
                move |a, b, cc| {
                    let x = u64::from(a) | u64::from(b) << 32;
                    let r = f(x, cc);
                    if high { (r >> 32) as u32 } else { r as u32 }
                },
            ));
        }
    }
    c
}

/// Runs `cases` (all of them unless `only` names some) and returns the
/// failures, one line each.
fn run(cases: Vec<Case>) -> Vec<String> {
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let host = match Host::new(false).or_else(|_| Host::new(true)) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("no SM 6.6 device ({e}); not run");
            return Vec::new();
        }
    };
    let all_lanes = std::env::var_os("VICTORY_ISA_ALL").is_some_and(|v| v == "1");
    let mut failures = Vec::new();
    let mut ran = 0;
    for case in &cases {
        // Sanity: the words decode as one instruction of the name meant.
        let words: Vec<u8> = case.body.iter().flat_map(|w| w.to_le_bytes()).collect();
        if let Err(e) = gfx10::decode(&[words, S_ENDPGM.to_le_bytes().to_vec()].concat()) {
            failures.push(format!("{}: does not decode: {e}", case.label));
            continue;
        }
        // (host RDNA bits, lanes outside EXEC, f16 results rounded to nearest,
        // the form of legacy products)
        use lower::LegacyMul;
        // (a test's own form of legacy products, if it set one)
        let outer = lower::TEST_LEGACY_MUL.get();
        let base = outer.unwrap_or(LegacyMul::Exact);
        let mut runs = vec![(super::rdna::ALL, false, false, base)];
        if !case.label.starts_with("s_") {
            // (scalar operations: nothing the RDNA settings change)
            runs.insert(0, (0, false, false, base));
        }
        if !case.lanes {
            runs.push((super::rdna::ALL, true, false, base));
        }
        if case.label.contains("f16") {
            runs.push((super::rdna::ALL, false, true, base));
        }
        if case.label.contains("legacy") {
            // (`VICTORY_LEGACY_MUL=or` is exact too)
            runs.push((super::rdna::ALL, false, false, LegacyMul::Or));
        }
        for (rdna, masked, nearest, legacy) in runs {
            let what = format!(
                "{} [rdna {rdna}{}{}{}]",
                case.label,
                if masked { ", masked" } else { "" },
                if nearest { ", f16 nearest" } else { "" },
                match legacy {
                    LegacyMul::Exact => "",
                    LegacyMul::Or => ", legacy or",
                    LegacyMul::Data => ", legacy data",
                    LegacyMul::Plain => ", legacy plain",
                }
            );
            RTZ_OK.store(!nearest, std::sync::atomic::Ordering::Relaxed);
            RDNA_LEGACY.store(
                rdna & super::rdna::LEGACY != 0,
                std::sync::atomic::Ordering::Relaxed,
            );
            lower::TEST_RDNA.set(Some(rdna));
            lower::TEST_F16_NEAREST.set(Some(nearest));
            lower::TEST_LEGACY_MUL.set(Some(legacy));
            let built = super::intersect_tests::build_compute_shader(&native(
                &program(&case.body, masked),
                case.group,
            ));
            lower::TEST_RDNA.set(None);
            lower::TEST_F16_NEAREST.set(None);
            lower::TEST_LEGACY_MUL.set(outer);
            let shader = match built {
                Ok((s, _)) => s,
                Err(e) => {
                    failures.push(format!("{what}: not translated: {e}"));
                    continue;
                }
            };
            let (root, pso) = match host.compute_pipeline(&shader) {
                Ok(p) => p,
                Err(e) => {
                    failures.push(format!("{what}: no pipeline: {e}"));
                    continue;
                }
            };
            let mut bad = 0;
            let mut shown = Vec::new();
            for chunk in case.inputs.chunks(case.group) {
                let mut lanes: Vec<[u32; 4]> = chunk.to_vec();
                while lanes.len() < case.group {
                    lanes.push(chunk[lanes.len() % chunk.len()]);
                }
                let active = |i: usize| !masked || i % 3 != 1;
                let data: Vec<u32> = lanes
                    .iter()
                    .enumerate()
                    .flat_map(|(i, x)| [x[0], x[1], x[2], x[3], u32::from(active(i)), 0, 0, 0])
                    .collect();
                let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                for u in &shader.user_data {
                    ud[u.index as usize] = 0;
                }
                let out = match host.dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(ud))],
                        views: &[
                            View::Buffer {
                                data: &data,
                                stride: Stride::Raw,
                            },
                            View::RawUav(case.group as u32),
                        ],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                ) {
                    Ok(o) => o,
                    Err(e) => {
                        failures.push(format!("{what}: dispatch failed: {e}"));
                        break;
                    }
                };
                for (i, &got) in out[0].iter().enumerate().take(chunk.len()) {
                    let wants = if active(i) || case.exec_free {
                        FTZ_MODES
                            .iter()
                            .flat_map(|&z| (case.want)(&lanes, i, z))
                            .collect()
                    } else {
                        vec![Want::Bits(lanes[i][3])]
                    };
                    if !wants.iter().any(|w| w.matches(got)) {
                        bad += 1;
                        if all_lanes || shown.len() < 4 {
                            let x = lanes[i];
                            shown.push(format!(
                                "    lane {i}: operands {:08x} {:08x} {:08x} old {:08x}: got {got:08x} ({}), want {:?}",
                                x[0], x[1], x[2], x[3], fl(got), &wants[..wants.len().min(2)]
                            ));
                        }
                    }
                }
            }
            ran += 1;
            if bad > 0 {
                failures.push(format!(
                    "{what}: {bad} of {} lanes differ\n{}",
                    case.inputs.len(),
                    shown.join("\n")
                ));
            }
        }
    }
    eprintln!(
        "{ran} programs run, {} cases, {} failures",
        cases.len(),
        failures.len()
    );
    failures
}

#[test]
fn single_instructions_give_what_rdna2_gives() {
    let only = std::env::var("VICTORY_ISA_ONLY").ok();
    let cases: Vec<Case> = cases()
        .into_iter()
        .filter(|c| only.as_deref().is_none_or(|o| c.label.contains(o)))
        .collect();
    let failures = run(cases);
    assert!(
        failures.is_empty(),
        "{} failing:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The legacy products of a program and the zero tests each form keeps: two
/// factors read from memory (`v1 × v2`), and a reciprocal the program computes
/// times one read (`(1 / v1) × v2`). `data` takes what is read to be finite
/// (the clean-up drops the first product's tests) and keeps the reciprocal's
/// product tested, so 0 times the infinity
/// `1 / 0` is still 0 there (on the device below).
#[test]
fn legacy_products_test_the_factors_each_form_asks() {
    use lower::LegacyMul;
    let body = [
        e32("v_rcp_f32", 9, &[v(1)], None),
        e32("v_mul_legacy_f32", 10, &[v(9), v(2)], None),
        e32("v_mul_legacy_f32", 11, &[v(1), v(2)], None),
        e32("v_add_f32", 0, &[v(10), v(11)], None),
    ]
    .concat();
    let native = native(&program(&body, false), LANES);
    let p = crate::ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = crate::structure::structure(&p).expect("structure");
    let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = crate::io::raise(&p, &native).expect("io::raise");
    // (zero tests made, then dropped by the clean-up once every join is known)
    for (form, rdna, tests, dropped) in [
        (LegacyMul::Exact, 0, 2, 0),
        (LegacyMul::Exact, super::rdna::ALL, 2, 0),
        (LegacyMul::Or, super::rdna::ALL, 2, 0),
        (LegacyMul::Data, super::rdna::ALL, 2, 1),
        (LegacyMul::Plain, super::rdna::ALL, 0, 0),
    ] {
        super::bitcode::opt::LEGACY_DROPPED.set(0);
        lower::TEST_RDNA.set(Some(rdna));
        lower::TEST_LEGACY_MUL.set(Some(form));
        let lowered = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        });
        lower::TEST_RDNA.set(None);
        lower::TEST_LEGACY_MUL.set(None);
        let lowered = lowered.unwrap_or_else(|e| panic!("{form:?}: {e}"));
        assert_eq!(lowered.zero_tests, tests, "{form:?}, rdna {rdna}");
        assert_eq!(super::bitcode::opt::LEGACY_DROPPED.get(), dropped, "{form:?}, rdna {rdna}");
    }
    // On the device: lanes whose v1 is 0 get 0 + 0 (the reciprocal's
    // infinity times v2 = 0 is 0, as on the console).
    let zeros = |x: [u32; 4], _| {
        let (a, b) = (f32::from_bits(x[0]), f32::from_bits(x[1]));
        let r = if a == 0.0 && b == 0.0 { 0.0 } else { legacy_mul(1.0 / a, b) + legacy_mul(a, b) };
        vec![Want::F32 { bits: r.to_bits(), ulp: 2, zs: true }]
    };
    let inputs: Vec<[u32; 4]> = [(0.0f32, 0.0f32), (0.0, 2.0), (2.0, 0.0), (4.0, 3.0), (-0.0, 0.0), (0.5, -1.0)]
        .iter()
        .map(|&(a, b)| [a.to_bits(), b.to_bits(), 0, 0])
        .collect();
    let mut failures = Vec::new();
    for form in [LegacyMul::Exact, LegacyMul::Or, LegacyMul::Data] {
        let c = case(format!("legacy pair {form:?}"), body.clone(), inputs.clone(), zeros);
        lower::TEST_LEGACY_MUL.set(Some(form));
        failures.extend(run(vec![c]));
        lower::TEST_LEGACY_MUL.set(None);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}