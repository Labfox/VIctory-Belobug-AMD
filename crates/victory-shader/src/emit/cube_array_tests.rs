//! Cube arrays as the console compiler writes them (checked against its
//! output for `TextureCubeArray` samples, gathers, level queries and sizes):
//! every access is a 2D-array one (`dim:SQ_RSRC_IMG_2D_ARRAY`) whose
//! address is the face coordinates `v_cubesc`/`v_cubetc` over `|v_cubema|`
//! plus 1.5, then `v_cubeid` plus 8 times the rounded slice
//! (`v_rndne_f32`, `v_mac_f32 face, 8.0, slice`), through the cube array's
//! own descriptor. The host's view is the title's cube array: these read
//! the right cube and face of it.

use super::host::{Dispatch, Host, Root, View};
use super::intersect_tests::build_compute_shader;
use crate::gfx10::{self, Encoding};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use windows::Win32::Graphics::Direct3D12::*;

const SIZE: u32 = 4;
const CUBES: u32 = 3;
const LITERAL: u32 = 255;

fn v(n: u32) -> u32 {
    256 + n
}

fn op(name: &str) -> (Encoding, u32) {
    let (e, o) = gfx10::valu_opcode(name).unwrap_or_else(|| panic!("no opcode for {name}"));
    (e, u32::from(o))
}

/// `name dst, src0` (VOP1) with an optional literal.
fn vop1(name: &str, dst: u32, src0: u32, lit: Option<u32>) -> Vec<u32> {
    let (e, o) = op(name);
    assert_eq!(e, Encoding::Vop1, "{name}");
    let mut w = vec![0x7E00_0000 | dst << 17 | o << 9 | src0];
    w.extend(lit);
    w
}

/// `name dst, src0, vsrc1` (VOP2) with an optional literal.
fn vop2(name: &str, dst: u32, src0: u32, vsrc1: u32, lit: Option<u32>) -> Vec<u32> {
    let (e, o) = op(name);
    assert_eq!(e, Encoding::Vop2, "{name}");
    let mut w = vec![o << 25 | dst << 17 | vsrc1 << 9 | src0];
    w.extend(lit);
    w
}

/// The VOP3 form, `abs` per source.
fn vop3(name: &str, dst: u32, src: [u32; 3], abs: u32) -> Vec<u32> {
    let o = match op(name) {
        (Encoding::Vop1, o) => 0x180 + o,
        (Encoding::Vop2, o) => 0x100 + o,
        (_, o) => o,
    };
    vec![0xD400_0000 | o << 16 | abs << 8 | dst, src[2] << 18 | src[1] << 9 | src[0]]
}

/// A compute program of one lane that samples the cube array at each
/// (direction, slice) of `cases` as the console compiler does and stores
/// the red channels; `face_as_compiled` false gives the face operand as a
/// plain number instead (nothing in the code says cube).
fn program(cases: &[([f32; 3], f32)], face_as_compiled: bool) -> NativeProgram {
    let mut words = vec![
        0xBE81_0380,
        0xBE83_0380, // s1, s3 = 0 (upper halves of the tables)
        0xF40C_0400,
        0xFA00_0000, // cube array SRV to s[16:23] from s[0:1]
        0xF408_0300,
        0xFA00_0020, // raw output UAV to s[12:15] from s[0:1]+32
        0xF408_0601,
        0xFA00_0000, // sampler to s[24:27] from s[2:3]
    ];
    words.extend(vop1("v_mov_b32", 15, 128, None)); // v15 = 0: output offsets
    for (i, &(dir, slice)) in cases.iter().enumerate() {
        for (k, x) in dir.iter().enumerate() {
            words.extend(vop1("v_mov_b32", 3 + k as u32, LITERAL, Some(x.to_bits())));
        }
        words.extend(vop1("v_mov_b32", 6, LITERAL, Some(slice.to_bits())));
        let d = [v(3), v(4), v(5)];
        words.extend(vop3("v_cubema_f32", 7, d, 0));
        words.extend(vop3("v_cubesc_f32", 0, d, 0));
        words.extend(vop3("v_cubetc_f32", 1, d, 0));
        words.extend(vop3("v_rcp_f32", 7, [v(7), 128, 128], 1));
        words.extend(vop1("v_mov_b32", 8, LITERAL, Some(1.5f32.to_bits())));
        words.extend(vop3("v_fma_f32", 0, [v(0), v(7), v(8)], 0));
        words.extend(vop3("v_fma_f32", 1, [v(1), v(7), v(8)], 0));
        words.extend(vop1("v_rndne_f32", 6, v(6), None));
        if face_as_compiled {
            words.extend(vop3("v_cubeid_f32", 2, d, 0));
            words.extend(vop2("v_mac_f32", 2, LITERAL, 6, Some(8.0f32.to_bits())));
        } else {
            // The same number, made without the cube instructions.
            let face = cube_face(dir) as f32 + 8.0 * slice.round_ties_even();
            words.extend(vop1("v_mov_b32", 2, LITERAL, Some(face.to_bits())));
        }
        // image_sample_lz v10, v[0:2], s[16:23], s[24:27] dmask:0x1 dim:2D_ARRAY
        words.extend([0xF000_0128 | 0x27 << 18, 0x00C4_0A00]);
        // buffer_store_dword v10, v15, s[12:15], 0 offen offset:i*4
        words.extend([0xE070_1000 | (i as u32 * 4), 0x8003_0A0F]);
    }
    // `GetDimensions` of the cube array as the compiler writes it:
    // image_get_resinfo v11, v15 (level 0), s[16:23] dmask:0x4 dim:2D_ARRAY
    // unorm, whose third channel is the count of cubes; stored after the
    // samples.
    words.extend([0xF000_1428 | 0x0E << 18, 0x0004_0B0F]);
    words.extend([0xE070_1000 | (cases.len() as u32 * 4), 0x8003_0B0F]);
    words.push(0xBF81_0000); // s_endpgm
    let table = |slot, user_data| RootParam {
        root: RootType::Table,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 0,
        user_data,
        slot,
    };
    let range = |kind, at, words, slot, user_data| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: at,
        lower_bound: 0,
        stride: 0,
        dwords: words,
        user_data,
        slot,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 16,
        layout: vec![table(0, 0), table(1, 2)],
        used: vec![
            range(ResourceType::Srv, 0, 8, 0, 0),
            range(ResourceType::Uav, 8, 4, 0, 0),
            range(ResourceType::Sampler, 0, 4, 1, 2),
        ],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 3 << 1,
            threads: [1, 1, 1],
        }),
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    }
}

/// The face a direction's major axis picks: +x, -x, +y, -y, +z, -z.
fn cube_face(d: [f32; 3]) -> u32 {
    let a = d.map(f32::abs);
    let axis = if a[2] >= a[0] && a[2] >= a[1] {
        2
    } else if a[1] >= a[0] {
        1
    } else {
        0
    };
    2 * axis + u32::from(d[axis as usize] < 0.0)
}

fn cases() -> Vec<([f32; 3], f32)> {
    let dirs = [
        [1.0, 0.25, -0.1],
        [-1.0, -0.2, 0.3],
        [0.1, 1.0, 0.2],
        [-0.3, -1.0, 0.1],
        [0.2, -0.1, 1.0],
        [0.1, 0.3, -1.0],
    ];
    let mut out = Vec::new();
    for (k, d) in dirs.into_iter().enumerate() {
        // Every cube, and a slice the code rounds (1.4 to 1, 1.6 to 2).
        out.push((d, (k % CUBES as usize) as f32));
        out.push((d, if k % 2 == 0 { 1.4 } else { 1.6 }));
    }
    out
}

/// Runs `native` against a cube array whose texels hold face + 10 × cube
/// in red, point-sampled: each case reads the texel of its face and cube.
fn run(native: &NativeProgram, cases: &[([f32; 3], f32)], kinds: Vec<(u32, u8)>) {
    let built = super::lower::with_view_kinds(kinds, || build_compute_shader(native));
    let (shader, _) = built.unwrap();
    let texels: Vec<_> = (0..CUBES * 6)
        .flat_map(|slice| std::iter::repeat_n([(slice % 6 + 10 * (slice / 6)) as f32; 4], (SIZE * SIZE) as usize))
        .collect();
    let sampler = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxLOD: f32::MAX,
        MaxAnisotropy: 1,
        ..Default::default()
    };
    let expected: Vec<f32> = cases
        .iter()
        .map(|&(d, s)| (cube_face(d) + 10 * (s.round_ties_even() as u32).min(CUBES - 1)) as f32)
        .collect();
    for (name, warp) in [("WARP", true), ("hardware", false)] {
        let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(host) = Host::new(warp) else {
            eprintln!("no SM 6.6 {name} device; skipped");
            continue;
        };
        let (root, pso) = host.compute_pipeline(&shader).unwrap();
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(vec![0; shader.user_data_dwords() as usize]))],
                    views: &[View::CubeArray(SIZE, CUBES, &texels), View::RawUav(cases.len() as u32 + 1)],
                    samplers: &[sampler],
                    groups: [1, 1, 1],
                },
            )
            .unwrap();
        let got: Vec<_> = out[0][..cases.len()].iter().copied().map(f32::from_bits).collect();
        assert_eq!(got, expected, "{name}");
        assert_eq!(out[0][cases.len()], CUBES, "{name}: the count of cubes");
    }
}

#[test]
fn cube_array_samples_read_the_face_and_cube_the_code_names() {
    let cases = cases();
    run(&program(&cases, true), &cases, Vec::new());
}

/// Without the cube instructions, the compiler's note of the descriptor
/// load (`TextureCubeArray`, DXIL's kind 9) says it is a cube array.
#[test]
fn a_noted_cube_array_is_one_without_the_cube_instructions() {
    let cases = cases();
    // The SRV's `s_load_dwordx8` is the third instruction, at byte 8.
    run(&program(&cases, false), &cases, vec![(8, crate::native::KIND_TEXTURE_CUBE_ARRAY)]);
}

/// A note of another kind (a 2D array) keeps a 2D-array access one, whatever
/// the address looks like.
#[test]
fn a_noted_2d_array_stays_one() {
    let native = program(&cases(), true);
    let built = super::lower::with_view_kinds(vec![(8, 7)], || build_compute_shader(&native));
    let (shader, _) = built.unwrap();
    let cube_kind = super::lower::with_view_kinds(Vec::new(), || build_compute_shader(&native)).unwrap().0;
    assert_ne!(shader.dxil, cube_kind.dxil, "the note changes nothing");
}
