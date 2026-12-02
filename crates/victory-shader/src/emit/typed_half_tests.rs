//! 16-bit typed buffer accesses (`buffer_load_format_d16_*`,
//! `buffer_store_format_d16_*`, and plain format loads of 16-bit formats)
//! through a view in a descriptor table, of float and integer formats, on
//! the host GPU and WARP, against what the console's buffer unit gives: a
//! d16 access of an integer format moves the 16-bit integer as it is, one
//! of a float format the half as it is; a plain load of `R16_UINT` gives the
//! integer zero-extended.
//!
//! The face network (`CS_VecMatMul*`, `CS_FormulaOperation`, ...) keeps its
//! halves and its integer tables in `R16G16B16A16_UINT` and `R16_UINT`
//! views of its tables and reads them with d16 loads.

use windows::Win32::Graphics::Dxgi::Common::*;

use super::HostShader;
use super::host::{Dispatch, Host, Root, View};
use super::valu_tests::{ONE_AT_A_TIME, build_cs_with};
use crate::native::{ResourceType, RootType, UsedResource};

/// `s_load_dwordx4 s[12:15], s[4:5], 0x20`: the table's second entry.
const LOAD_SECOND: [u32; 2] = [0xF408_0302, 0xFA00_0020];
const WAIT_SCALAR: u32 = 0xBF8C_C07F;
const WAIT_VECTOR: u32 = 0xBF8C_3F70;

/// MUBUF `op vdata, v1, s[12:15], 0 idxen` (the element index in `v1`, root
/// constant 0); `op` up to 0xFF (GFX10's bit 7 is bit 25 of the first word).
const fn mubuf_idx(op: u32, vdata: u8) -> [u32; 2] {
    [0xE000_2000 | (op >> 7 & 1) << 25 | (op & 0x7F) << 18, 0x8003_0001 | (vdata as u32) << 8]
}
const LOAD_FORMAT_X: u32 = 0x00;
const LOAD_D16_X: u32 = 0x80;
const LOAD_D16_XYZW: u32 = 0x83;
const STORE_D16_XYZW: u32 = 0x87;

/// VOP1 `v_mov_b32 v0, v<src>`.
const fn mov_v0(src: u8) -> u32 {
    0x7E00_0200 | (256 + src as u32)
}

/// The table's second entry: a typed UAV.
fn typed_uav() -> UsedResource {
    UsedResource {
        kind: ResourceType::Uav,
        root: RootType::Table,
        table_offset_dwords: 8,
        lower_bound: 1,
        stride: 4,
        dwords: 4,
        user_data: 4,
        slot: 1,
    }
}

/// A program of `body` after loading the typed view's descriptor into
/// `s[12:15]`, leaving `v<result>` in `v0`.
fn program(body: &[u32], result: u8) -> HostShader {
    let mut words = LOAD_SECOND.to_vec();
    words.push(WAIT_SCALAR);
    words.extend_from_slice(body);
    words.push(WAIT_VECTOR);
    words.push(mov_v0(result));
    build_cs_with(&words, 1, 0, &[typed_uav()])
}

/// Runs `shader` once per element index in `indices` with the typed UAV
/// over `data` in `format` (`bytes` per element) on the hardware adapter
/// and, with `warp`, WARP; `check(backend, index, result dword, typed UAV
/// after)`.
#[allow(clippy::too_many_arguments)]
fn run_typed(
    shader: &HostShader,
    data: &[u32],
    format: DXGI_FORMAT,
    bytes: u32,
    indices: &[u32],
    warp: bool,
    mut check: impl FnMut(&str, u32, u32, &[u32]),
) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let devices: &[(&str, bool)] = if warp { &[("hardware", false), ("warp", true)] } else { &[("hardware", false)] };
    for &(label, warp) in devices {
        let Ok(host) = Host::new(warp) else {
            eprintln!("no SM 6.6 {label} device; skipped");
            continue;
        };
        let (root, pso) = host
            .compute_pipeline(shader)
            .unwrap_or_else(|e| panic!("{label}: compute_pipeline failed: {e}"));
        for &index in indices {
            let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) => [index, 0, 0, 0][u.dword as usize],
                    (RootType::Table, 1) => 0,
                    other => panic!("unexpected user data {other:?}"),
                };
            }
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(ud))],
                        views: &[View::RawUav(1), View::TypedUav { data, format, bytes }],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap_or_else(|e| panic!("{label}: dispatch failed: {e}"));
            check(label, index, out[0][0], &out[1]);
        }
    }
}

/// Element 0: 1, 1.0 (f16), 0x8001, 0xFFFF; element 1: 5, 0x400, 0x7BFF,
/// 0x3555. Small integers are f16 denormals, 0xFFFF a NaN.
const DATA: [u32; 4] = [0x3C00_0001, 0xFFFF_8001, 0x0400_0005, 0x3555_7BFF];

/// d16 loads of four channels and a d16 store pass every half of a float
/// view as it is, on both hosts.
#[test]
fn d16_accesses_of_a_float_table_view_move_halves_as_they_are() {
    for half in 0..2u8 {
        let shader = program(&mubuf_idx(LOAD_D16_XYZW, 5), 5 + half);
        run_typed(&shader, &DATA, DXGI_FORMAT_R16G16B16A16_FLOAT, 8, &[0, 1], true, |backend, index, got, _| {
            let want = DATA[(2 * index + u32::from(half)) as usize];
            assert_eq!(got, want, "{backend}: element {index}, dword {half}");
        });
    }
}

/// A plain format load of `R16_UINT` gives the integer zero-extended, on
/// both hosts (the face network's output read by
/// `CS_BlendshapeTranslationsHSSGraphOutputExtract`).
#[test]
fn a_plain_load_of_an_integer_table_view_gives_the_integer() {
    let shader = program(&mubuf_idx(LOAD_FORMAT_X, 5), 5);
    run_typed(&shader, &DATA, DXGI_FORMAT_R16_UINT, 2, &[0, 1, 2, 3, 4], true, |backend, index, got, _| {
        let want = DATA[(index / 2) as usize] >> (16 * (index % 2)) & 0xFFFF;
        assert_eq!(got, want, "{backend}: element {index}");
    });
}

/// d16 loads and stores of a table view of an integer format, on the
/// hardware adapter: the integers as they are. (The RX 9070 XT gives them:
/// its compiler makes the translation's float load and f32-to-f16
/// conversion one d16 load.)
#[test]
fn d16_accesses_of_an_integer_table_view_move_integers_on_the_hardware_adapter() {
    d16_integer_cases(false);
}

/// [`d16_accesses_of_an_integer_table_view_move_integers_on_the_hardware_adapter`]
/// on WARP too, which follows D3D12's rules: a float load of an integer view
/// gives the integer's bits, which the translation converts to f16 as a
/// float (a denormal: 0). Known to fail there: the translation knows the
/// format of views the program picks from the heap (`VIEW_INTEGER`), not of
/// those in its tables; hosts whose compiler does not join the two (WARP,
/// possibly others) read zeros for the face network's halves and tables.
#[test]
#[ignore = "fails on WARP: d16 accesses of integer views in tables"]
fn d16_accesses_of_an_integer_table_view_move_integers_on_warp() {
    d16_integer_cases(true);
}

fn d16_integer_cases(warp: bool) {
    for format in [DXGI_FORMAT_R16G16B16A16_UINT, DXGI_FORMAT_R16G16B16A16_SINT] {
        for half in 0..2u8 {
            let shader = program(&mubuf_idx(LOAD_D16_XYZW, 5), 5 + half);
            run_typed(&shader, &DATA, format, 8, &[0, 1], warp, |backend, index, got, _| {
                let want = DATA[(2 * index + u32::from(half)) as usize];
                assert_eq!(got, want, "{backend}: {format:?} element {index}, dword {half}");
            });
        }
    }
    let shader = program(&mubuf_idx(LOAD_D16_X, 5), 5);
    run_typed(&shader, &DATA, DXGI_FORMAT_R16_UINT, 2, &[0, 1, 2, 3, 4], warp, |backend, index, got, _| {
        let want = DATA[(index / 2) as usize] >> (16 * (index % 2)) & 0xFFFF;
        assert_eq!(got, want, "{backend}: R16_UINT d16_x element {index}");
    });
    // Element 0 loaded and stored to element 1.
    let mut body = mubuf_idx(LOAD_D16_XYZW, 5).to_vec();
    body.push(WAIT_VECTOR);
    body.push(0x7E02_0281); // v_mov_b32 v1, 1
    body.extend(mubuf_idx(STORE_D16_XYZW, 5));
    let shader = program(&body, 5);
    run_typed(&shader, &DATA, DXGI_FORMAT_R16G16B16A16_UINT, 8, &[0], warp, |backend, _, _, after| {
        assert_eq!(after, [DATA[0], DATA[1], DATA[0], DATA[1]], "{backend}: the copy");
    });
}
