//! Cube samples with gradients select their level by the footprint (after
//! DexNom/VIctory 921d8d3b).

use super::host::{Dispatch, Host, Root, View};
use super::intersect_tests::build_compute_shader;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use windows::Win32::Graphics::Direct3D12::*;

/// The level is the red channel on all six faces so every sample returns
/// its selected mip directly (including the fraction with trilinear filtering).
#[test]
fn guest_cube_gradient_selects_mip_by_footprint() {
    const SIZE: usize = 64;
    const MIPS: u16 = 7;
    let mut words = vec![
        0xBE81_0380,
        0xBE83_0380, // s1, s3 = 0 (upper halves of the tables)
        0xF40C_0400,
        0xFA00_0000, // cube SRV to s[16:23] from s[0:1]
        0xF408_0300,
        0xFA00_0020, // raw output UAV to s[12:15] from s[0:1]+32
        0xF408_0601,
        0xFA00_0000, // sampler to s[24:27] from s[2:3]
        0x7E1E_0280, // v15 = 0 for output byte offsets
    ];
    let cases = [
        // image_sample_d: successive XY footprints (in texels).
        (0x22, 1.0, 0.0, 0.0),
        (0x22, 2.0, 0.0, 1.0),
        (0x22, 16.0, 0.0, 4.0),
        (0x22, 0.000001, 0.0, 0.0),
        (0x22, 0.0, 0.0, 0.0),
        // image_sample_d_cl: an instruction-specified minimum level.
        (0x23, 1.0, 3.0, 3.0),
        (0x23, 16.0, 2.0, 4.0),
        (0x23, 0.0, 2.0, 2.0),
        // image_sample_l and image_sample_lz: the level is given directly.
        (0x24, 0.0, 2.0, 2.0),
        (0x27, 0.0, 0.0, 0.0),
    ];
    for (i, &(op, footprint, lod, _)) in cases.iter().enumerate() {
        let delta = footprint / SIZE as f32;
        let mut addr = Vec::new();
        if op == 0x22 || op == 0x23 {
            addr.extend([delta, 0.0, 0.0, delta]); // derivatives along the face
        }
        addr.extend([1.5f32, 1.5, 0.0]); // positive X face, center
        if op == 0x23 || op == 0x24 {
            addr.push(lod);
        }
        for (reg, value) in addr.iter().enumerate() {
            words.extend([0x7E00_02FF | ((reg as u32) << 17), value.to_bits()]);
        }
        // MIMG, CUBE, dmask:R, v0... inputs, SRV s16, sampler s24, result v10.
        words.extend([0xF000_0118 | (op << 18), 0x00C4_0A00]);
        // buffer_store_dword v10, v15, s[12:15], 0 offen offset:i*4
        words.extend([0xE070_1000 | (i as u32 * 4), 0x8003_0A0F]);
    }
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
    let native = NativeProgram {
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
    };
    let (shader, _) = build_compute_shader(&native).unwrap();
    let texels: Vec<_> = (0..6)
        .flat_map(|_| {
            (0..MIPS).flat_map(|mip| std::iter::repeat_n([f32::from(mip); 4], (SIZE >> mip).pow(2)))
        })
        .collect();
    let sampler = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxLOD: f32::MAX,
        MaxAnisotropy: 1,
        ..Default::default()
    };
    for (name, warp) in [("WARP", true), ("hardware", false)] {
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
                    roots: vec![(
                        0,
                        Root::Constants(vec![0; shader.user_data_dwords() as usize]),
                    )],
                    views: &[
                        View::Cube(SIZE as u32, MIPS, &texels),
                        View::RawUav(cases.len() as u32),
                    ],
                    samplers: &[sampler],
                    groups: [1, 1, 1],
                },
            )
            .unwrap();
        let levels: Vec<_> = out[0].iter().copied().map(f32::from_bits).collect();
        let expected = cases.map(|(_, _, _, mip)| mip);
        assert_eq!(levels.as_slice(), expected, "{name}");
    }
}

/// A compute program's `image_sample` and `image_sample_b` take their level
/// from the quad of lanes, as the console's hardware does, with
/// `VICTORY_CS_DERIVATIVES=1`; without it they read level 0 (the bias as
/// the level).
#[test]
fn compute_implicit_samples_take_the_level_from_the_quad() {
    const SIZE: usize = 64;
    const MIPS: u16 = 7;
    // Neighbouring lanes 4 texels apart in u and in v: level 2.
    let step = 4.0f32 / SIZE as f32;
    let vop2 = |op: u32, vdst: u32, vsrc1: u32, src0: u32| op << 25 | vdst << 17 | vsrc1 << 9 | src0;
    let vop1 = |op: u32, vdst: u32, src0: u32| 0x7E00_0000 | vdst << 17 | op << 9 | src0;
    let mut words = vec![
        0xBE81_0380,
        0xBE83_0380, // s1, s3 = 0
        0xF40C_0400,
        0xFA00_0000, // 2D SRV to s[16:23] from s[0:1]
        0xF408_0300,
        0xFA00_0020, // raw output UAV to s[12:15] from s[0:1]+32
        0xF408_0601,
        0xFA00_0000, // sampler to s[24:27] from s[2:3]
    ];
    // u = 0.5 + step * (lane & 1) in v4, v = 0.5 + step * (lane >> 1) in v5.
    for (reg, op) in [(4u32, 0x1Bu32), (5, 0x16)] {
        words.push(vop2(op, reg, 0, 129)); // v_and_b32 v4, 1, v0 / v_lshrrev_b32 v5, 1, v0
        words.push(vop1(0x06, reg, 256 + reg)); // v_cvt_f32_u32
        words.extend([vop2(0x08, reg, reg, 255), step.to_bits()]); // v_mul_f32 by the step
        words.push(vop2(0x03, reg, reg, 240)); // v_add_f32 0.5
    }
    words.extend([vop1(0x01, 3, 255), 1.0f32.to_bits()]); // v_mov_b32 v3, 1.0 (the bias)
    words.push(vop2(0x1A, 15, 0, 130)); // v_lshlrev_b32 v15, 2, v0
    // image_sample v10, v[4:5] and image_sample_b v11, v[3:5]: 2D, red.
    words.extend([0xF000_0108 | 0x20 << 18, 0x00C4_0A04]);
    words.extend([0xF000_0108 | 0x25 << 18, 0x00C4_0B03]);
    words.extend([0xE070_1000, 0x8003_0A0F]); // buffer_store_dword v10, v15 offen
    words.extend([0xE070_1000 | 16, 0x8003_0B0F]); // v11 at +16
    words.push(0xBF81_0000);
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
    let native = NativeProgram {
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
            threads: [4, 1, 1],
        }),
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    let texels: Vec<_> = (0..MIPS)
        .flat_map(|mip| std::iter::repeat_n([f32::from(mip); 4], (SIZE >> mip).pow(2)))
        .collect();
    let sampler = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxLOD: f32::MAX,
        MaxAnisotropy: 1,
        ..Default::default()
    };
    for (on, expected) in [(false, [0.0, 1.0]), (true, [2.0, 3.0])] {
        super::lower::TEST_CS_DERIVATIVES.set(Some(on));
        let built = build_compute_shader(&native);
        super::lower::TEST_CS_DERIVATIVES.set(None);
        let (shader, _) = built.unwrap();
        for (name, warp) in [("WARP", true), ("hardware", false)] {
            let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let Ok(host) = Host::new(warp) else {
                eprintln!("no SM 6.6 {name} device; skipped");
                continue;
            };
            let (root, pso) = match host.compute_pipeline(&shader) {
                Ok(p) => p,
                // Lanes read as the console's: the program declares its wave
                // size, which a host of other waves refuses.
                Err(e) if !host.runs_wave32() => {
                    eprintln!("{name}: no 32-lane waves, skipped ({e})");
                    continue;
                }
                Err(e) => panic!("{name}, derivatives {on}: {e}"),
            };
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(vec![0; shader.user_data_dwords() as usize]))],
                        views: &[View::Mipped(SIZE as u32, MIPS, &texels), View::RawUav(8)],
                        samplers: &[sampler],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap();
            let levels: Vec<_> = out[0].iter().copied().map(f32::from_bits).collect();
            for lane in 0..4 {
                let got = [levels[lane], levels[4 + lane]];
                let near = got.iter().zip(expected).all(|(g, e)| (g - e).abs() < 0.05);
                assert!(near, "{name}, derivatives {on}, lane {lane}: {got:?}, not {expected:?}");
            }
        }
    }
}
