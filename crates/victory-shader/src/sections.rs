//! Graphics programs that the console runtime's pipeline description holds
//! as stages of native code (device method 0x1c8), made into the containers
//! the rest of the translator reads: a `DXIL` part with an `XDAT` index of
//! one `FSSM` blob ([`crate::native::fssm`]), and `ISG1`/`OSG1` signatures.
//!
//! The description (`victory-gpu` `pipeline::create_graphics_sections`):
//! the root signature; a register packet; a header (the input layout's
//! semantic names); seven stage slots, each code and its metadata. Slot 0 is
//! the pixel program, slot 1 a vertex program, slot 2 a mesh program.
//! Observed in run 34 (2026-11-27, 10,277 distinct pipelines in 2.5 min):
//! 7,132 mesh + pixel, the rest vertex + pixel.
//!
//! Stage metadata: a 0x10-byte header (u32 2, u32 size - 0xc, u32 code
//! dwords, u8 0x40, u8, u8, u8), then the 32-byte records of an FSPX
//! program's metadata ([`crate::native::fspx_program`]).
//!
//! Register packet, vertex layout (0x184 bytes) and mesh layout (0x1d8 or
//! 0x1e8): `SPI_SHADER_PGM_RSRC1_PS` at +0x4c in both; then
//!
//! ```text
//!                              vertex  mesh
//! SPI_SHADER_PGM_RSRC1_VS/GS   +0x38   +0x60
//! SPI_SHADER_PGM_RSRC2_VS/GS   +0x3c   +0x64   (GS: LDS_SIZE bits 19-26, 512 B granules)
//! SPI_PS_INPUT_ENA/ADDR        +0x58   +0xac
//! SPI_PS_IN_CONTROL            +0x5c   +0xb0   (NUM_INTERP, bit 15 PS_W32_EN)
//! SPI_SHADER_COL_FORMAT        +0x70   +0xc4
//! ```
//!
//! What is not in the packet is taken from the code: the attributes the
//! pixel program interpolates (`v_interp_*` attr n: input n), the
//! parameters a vertex or mesh program exports (`exp param<n>`: output n),
//! linked by `TEXCOORD<n>` (the console links parameter n to attribute n
//! here: the packet's `SPI_PS_INPUT_CNTL` table reads 0, 1, 2...). A mesh
//! program's group size from how it divides the group id it gets in v5
//! (`v_lshrrev_b32 vX, n, v5`: the id is the group times 2^n), each lane
//! exporting a vertex and a primitive, so 2^n lanes, vertices and
//! primitives; its wave size from `v_mbcnt_hi` (only a 64-lane wave needs
//! the high half of the lane id).
//!
//! shortcut: a vertex program fetches its own vertices from a table of
//! buffer descriptors in its first user SGPRs, which no host binding gives
//! yet: vertex + pixel descriptions are refused.

use crate::ShaderError::{self, Malformed, Unsupported};
use crate::dxbc::{FourCC, build};
use crate::gfx10::{self, Fields, Operand};
use crate::native::{self, HwStage, MeshIo, NativeProgram, PsInput, RootParam, RootType, StageIo, Usage, VsOutput};

/// One stage slot of the description: its code and its metadata.
#[derive(Debug, Clone, Copy)]
pub struct Slot<'a> {
    pub code: &'a [u8],
    pub meta: &'a [u8],
}

/// The containers of a description's stages, by stage name as
/// `victory-gpu` names them ("pixel", "mesh").
pub fn containers(
    root_signature: &[u8],
    packet: &[u8],
    pixel: Option<Slot>,
    vertex: Option<Slot>,
    mesh: Option<Slot>,
) -> Result<Vec<(&'static str, Vec<u8>)>, ShaderError> {
    if vertex.is_some() {
        return Err(Unsupported {
            offset: 0,
            what: "a vertex program that fetches its own vertices (device method 0x1c8)",
        });
    }
    let mesh = mesh.ok_or(Unsupported {
        offset: 0,
        what: "a pipeline description without a mesh program",
    })?;
    let word = |at: usize| -> Result<u32, ShaderError> { crate::dxbc::u32_at(packet, at) };
    let counts = root_constants(root_signature);
    let constants = |slot: u8| counts.get(usize::from(slot)).copied().flatten();
    let mut out = Vec::new();
    let ms = mesh_program(mesh, word(0x60)?, word(0x64)?, &constants)?;
    let StageIo::Ms(io) = &ms.io else { unreachable!() };
    let outputs: Vec<(u8, u8)> = io.outputs.iter().map(|o| (o.param, exported_mask(&ms.code, o.param))).collect();
    out.push(("mesh", container(&ms, &EMPTY_SIGNATURE, &signature(&outputs, false))));
    if let Some(pixel) = pixel {
        let ps = pixel_program(pixel, word(0x4c)?, word(0x50)?, word(0xac)?, word(0xb0)?, &constants)?;
        let StageIo::Ps { inputs, .. } = &ps.io else { unreachable!() };
        let rows: Vec<(u8, u8)> = inputs.iter().map(|i| (i.attr, i.mask)).collect();
        let targets = targets(word(0xc4)?)?;
        out.push(("pixel", container(&ps, &signature(&rows, true), &targets)));
    }
    Ok(out)
}

/// Per root parameter of a serialized root signature (a container with an
/// `RTS0` part, as the host serializes them), its count of 32-bit
/// constants when it is root constants; empty if it is not one.
pub fn root_constants(blob: &[u8]) -> Vec<Option<u32>> {
    let Ok(c) = crate::dxbc::Container::parse(blob) else { return Vec::new() };
    let Some(part) = c.part(FourCC::RTS0) else { return Vec::new() };
    let d = part.data;
    let u = |at: usize| crate::dxbc::u32_at(d, at).ok();
    let (Some(count), Some(at)) = (u(4), u(8)) else { return Vec::new() };
    (0..count.min(64) as usize)
        .map(|i| {
            let entry = at as usize + 12 * i;
            // D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS: register, space, count.
            (u(entry)? == 1).then(|| u(u(entry + 8)? as usize + 8)).flatten()
        })
        .collect()
}

/// The code (to its size in dwords) and the records of a slot's metadata.
fn code_and_records<'a>(slot: Slot<'a>) -> Result<(&'a [u8], &'a [u8]), ShaderError> {
    let dwords = crate::dxbc::u32_at(slot.meta, 8)? as usize;
    if crate::dxbc::u32_at(slot.meta, 0)? != 2 || dwords * 4 > slot.code.len() || dwords == 0 {
        return Err(Malformed("a pipeline description's stage metadata"));
    }
    Ok((&slot.code[..dwords * 4], slot.meta.get(0x10..).unwrap_or(&[])))
}

/// VGPRs from an `RSRC1` (granules of 4 lanes' worth in wave64, 8 in wave32).
fn vgprs(rsrc1: u32, wave64: bool) -> u16 {
    (((rsrc1 & 0x3F) + 1) * if wave64 { 4 } else { 8 }).min(256) as u16
}

fn mesh_program(slot: Slot, rsrc1: u32, rsrc2: u32, constants: &dyn Fn(u8) -> Option<u32>) -> Result<NativeProgram, ShaderError> {
    let (code, records) = code_and_records(slot)?;
    let (layout, used) = native::metadata_records(records, constants)?;
    let insts = gfx10::decode(code)?;
    let wave64 = insts.iter().any(|i| i.name() == Some("v_mbcnt_hi_u32_b32"));
    let layout = split_addresses(layout, HwStage::Ms, &insts, wave64);
    let layout = heap_addresses(layout, HwStage::Ms, &insts, wave64, (rsrc2 >> 1 & 0x1F) as u8);
    // The shift of the group id in v5.
    let shift = insts
        .iter()
        .find_map(|i| {
            if i.name() != Some("v_lshrrev_b32") {
                return None;
            }
            let Fields::Valu(v) = i.fields(wave64) else { return None };
            match v.src.as_slice() {
                [Operand::Const(n @ 129..=136), Operand::Vector { reg: 5, .. }] => Some(n - 128),
                _ => None,
            }
        })
        .ok_or(Unsupported { offset: 0, what: "a mesh program whose group size is not found" })?;
    let lanes = 1u32 << shift;
    let outputs = params(&insts, wave64)
        .into_iter()
        .map(|n| VsOutput { usage: Usage::Generic, row: n + 1, param: n, fp16: false, pack2: false })
        .collect();
    Ok(NativeProgram {
        stage: HwStage::Ms,
        wave64,
        vgprs: vgprs(rsrc1, wave64),
        layout,
        used,
        io: StageIo::Ms(MeshIo {
            outputs,
            clip_cntl: 0,
            threads: lanes,
            max_vertices: lanes,
            max_primitives: lanes,
            topology: 2,
            lds_bytes: (rsrc2 >> 19 & 0xFF) * 512,
        }),
        code: code.to_vec(),
    })
}

fn pixel_program(
    slot: Slot,
    rsrc1: u32,
    rsrc2: u32,
    input_addr: u32,
    in_control: u32,
    constants: &dyn Fn(u8) -> Option<u32>,
) -> Result<NativeProgram, ShaderError> {
    let (code, records) = code_and_records(slot)?;
    let (layout, used) = native::metadata_records(records, constants)?;
    let wave64 = in_control >> 15 & 1 == 0;
    let insts = gfx10::decode(code)?;
    let layout = split_addresses(layout, HwStage::Ps, &insts, wave64);
    let layout = heap_addresses(layout, HwStage::Ps, &insts, wave64, (rsrc2 >> 1 & 0x1F) as u8);
    // Per attribute: channels read, read interpolated, read as 16 bits.
    let mut attrs: std::collections::BTreeMap<u8, (u8, bool, bool)> = Default::default();
    for i in &insts {
        let Some(name) = i.name() else { continue };
        if !name.starts_with("v_interp_") {
            continue;
        }
        let attr = match i.fields(wave64) {
            Fields::Vintrp { attr, .. } => Some(attr),
            Fields::Valu(v) => v.src.iter().copied().find(|o| matches!(o, Operand::Attr { .. })),
            _ => None,
        };
        if let Some(Operand::Attr { index, chan, .. }) = attr {
            let e = attrs.entry(index).or_default();
            e.0 |= 1 << chan;
            e.1 |= !name.starts_with("v_interp_mov");
            e.2 |= name.contains("f16");
        }
    }
    let inputs = attrs
        .into_iter()
        .map(|(attr, (mask, interpolated, fp16))| PsInput {
            usage: Usage::Generic,
            row: attr + 1,
            mask,
            attr,
            flat: !interpolated,
            fp16,
            pack2: false,
            row2: 0,
        })
        .collect();
    Ok(NativeProgram {
        stage: HwStage::Ps,
        wave64,
        vgprs: vgprs(rsrc1, wave64),
        layout,
        used,
        io: StageIo::Ps { inputs, input_addr, db_shader_control: 0, patches: Vec::new() },
        code: code.to_vec(),
    })
}

/// User SGPRs no layout entry names that the code loads descriptors through
/// (directly, or after `s_mov_b32` copies): the console runtime's address of
/// the bound view heap, which it puts in user-data dword 15 for programs
/// that pick descriptors by index (run 37: 5,826 of 7,446 refused mesh
/// programs). A `ResourceHeap` entry each (the heap's base taken as 0, slots
/// by their offset), up to the first SGPR the hardware fills after the user
/// data (`last`).
fn heap_addresses(mut layout: Vec<RootParam>, stage: HwStage, insts: &[gfx10::Instruction], wave64: bool, user: u8) -> Vec<RootParam> {
    let covered = |s: u8, layout: &[RootParam]| {
        layout.iter().any(|p| {
            let first = stage.user_sgpr(p.user_data);
            s >= first && u32::from(s - first) < p.sgprs.max(1)
        })
    };
    let (first, last) = (stage.user_sgpr(0), stage.user_sgpr(user));
    // What each SGPR holds a copy of: an uncovered user SGPR.
    let mut holds: std::collections::HashMap<u8, u8> =
        (first..last).filter(|&s| !covered(s, &layout)).map(|s| (s, s)).collect();
    let mut found = std::collections::BTreeSet::new();
    for i in insts {
        let scalars = |o: &Option<Operand>| match o {
            Some(Operand::Scalar { code, dwords }) => (*code..code.saturating_add(*dwords)).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        match i.fields(wave64) {
            Fields::Sop { dst, src, .. } => {
                let copy = match (i.name(), src.first()) {
                    (Some("s_mov_b32"), Some(Operand::Scalar { code: s, .. })) => holds.get(s).copied(),
                    _ => None,
                };
                for d in scalars(&dst) {
                    match copy {
                        Some(c) => holds.insert(d, c),
                        None => holds.remove(&d),
                    };
                }
            }
            Fields::Smem { base: Operand::Scalar { code: b, .. }, data, .. } => {
                if !i.name().is_some_and(|n| n.starts_with("s_buffer_"))
                    && let Some(&s) = holds.get(&b)
                {
                    found.insert(s);
                }
                for d in scalars(&data) {
                    holds.remove(&d);
                }
            }
            Fields::Valu(v) => {
                for d in scalars(&v.dst) {
                    holds.remove(&d);
                }
            }
            _ => {}
        }
    }
    for s in found {
        layout.push(RootParam {
            root: RootType::ResourceHeap,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: s - first,
            slot: 0xFF,
        });
    }
    layout
}

/// Root constants the code uses as descriptor addresses: the low dword of
/// a scalar load's base pair is the constant's SGPR, or was copied from it
/// (`s_mov_b32 sX, s<constant>`, the high dword then set to 0). The title
/// puts there a GPU descriptor handle of its own (the 32-bit address of a
/// slot in the bound view heap). Each such dword becomes a layout entry of
/// its own of root type `Table` (`table_offset_dwords`: its dword in the
/// constants), so that the descriptor it names is read from the heap as a
/// table's are; the host gives the dword as a table's value, a byte offset
/// in the heap (`victory-gpu` `draw::State::user_value`). The constants
/// around it stay constants.
fn split_addresses(layout: Vec<RootParam>, stage: HwStage, insts: &[gfx10::Instruction], wave64: bool) -> Vec<RootParam> {
    use std::collections::BTreeSet;
    let mut addresses: BTreeSet<(usize, u32)> = BTreeSet::new();
    let constant_of = |sgpr: u8| -> Option<(usize, u32)> {
        layout.iter().enumerate().find_map(|(n, p)| {
            let first = stage.user_sgpr(p.user_data);
            (p.root == RootType::Constants && sgpr >= first && u32::from(sgpr - first) < p.sgprs)
                .then(|| (n, u32::from(sgpr - first)))
        })
    };
    // Which constant dword each SGPR holds, in code order: at entry its own,
    // then what copies bring; any other scalar write clears it.
    // shortcut: code order, not paths: the copies sit before the loads in
    // the descriptions seen.
    let mut holds: std::collections::HashMap<u8, (usize, u32)> =
        (0..=105u8).filter_map(|s| constant_of(s).map(|c| (s, c))).collect();
    for i in insts {
        let fields = i.fields(wave64);
        let scalars = |o: &Option<Operand>| match o {
            Some(Operand::Scalar { code, dwords }) => (*code..code.saturating_add(*dwords)).collect(),
            _ => Vec::new(),
        };
        match &fields {
            Fields::Sop { dst, src, .. } => {
                let copy = match (i.name(), src.first()) {
                    (Some("s_mov_b32"), Some(Operand::Scalar { code: s, .. })) => holds.get(s).copied(),
                    _ => None,
                };
                for d in scalars(dst) {
                    match copy {
                        Some(c) => holds.insert(d, c),
                        None => holds.remove(&d),
                    };
                }
            }
            Fields::Smem { base: Operand::Scalar { code: b, .. }, data, .. } => {
                if let Some(c) = holds.get(b) {
                    addresses.insert(*c);
                }
                for d in scalars(data) {
                    holds.remove(&d);
                }
            }
            Fields::Valu(v) => {
                for d in scalars(&v.dst) {
                    holds.remove(&d);
                }
            }
            _ => {}
        }
    }
    if addresses.is_empty() {
        return layout;
    }
    let mut out = Vec::new();
    for (n, p) in layout.into_iter().enumerate() {
        let marked: Vec<u32> = addresses.iter().filter(|a| a.0 == n).map(|a| a.1).collect();
        if marked.is_empty() {
            out.push(p);
            continue;
        }
        // The plain constants before the first address keep the entry; one
        // after an address is refused (its host value would be read at the
        // entry's dword 0).
        // shortcut: not seen; split them too if a description needs it.
        let mut from = 0;
        for d in marked.iter().copied().chain([p.sgprs]) {
            if d > from && from == 0 {
                out.push(RootParam { sgprs: d, ..p });
            }
            if d < p.sgprs {
                out.push(RootParam { root: RootType::Table, sgprs: 1, user_data: p.user_data + d as u8, table_offset_dwords: d, ..p });
            }
            from = d + 1;
        }
    }
    out
}

/// The parameters `exp param<n>` writes, in order.
fn params(insts: &[gfx10::Instruction], wave64: bool) -> Vec<u8> {
    let mut out: Vec<u8> = insts
        .iter()
        .filter_map(|i| match i.fields(wave64) {
            // Targets 32-63 are param0-31.
            Fields::Exp { target: t @ 32..=63, .. } => Some(t - 32),
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The channels `exp param<n>` writes anywhere in `code`.
fn exported_mask(code: &[u8], param: u8) -> u8 {
    let Ok(insts) = gfx10::decode(code) else { return 0xf };
    insts
        .iter()
        .filter_map(|i| match i.fields(true) {
            Fields::Exp { target, src, .. } if target == 32 + param => {
                Some(src.iter().enumerate().fold(0u8, |m, (k, s)| m | u8::from(s.is_some()) << k))
            }
            _ => None,
        })
        .fold(0, |a, b| a | b)
}

/// A signature part without elements.
const EMPTY_SIGNATURE: [u8; 8] = [0, 0, 0, 0, 8, 0, 0, 0];

/// An `ISG1`/`OSG1` part: `SV_Position` in register 0, then `TEXCOORD<n>`
/// in register n + 1 for each (n, channel mask).
fn signature(rows: &[(u8, u8)], input: bool) -> Vec<u8> {
    let count = 1 + rows.len();
    let mut names = b"SV_Position\0TEXCOORD\0".to_vec();
    let texcoord = 11 + 1;
    let base = 8 + 32 * count;
    let mut out = Vec::with_capacity(base + names.len());
    out.extend((count as u32).to_le_bytes());
    out.extend(8u32.to_le_bytes());
    let mut element = |name: usize, index: u32, system: u32, register: u32, mask: u8| {
        // The used channels: an input reads them, an output leaves the
        // others unwritten (as the validator marks them).
        let rw = if input { mask } else { !mask & 0xf };
        for v in [0, (base + name) as u32, index, system, 3, register] {
            out.extend(v.to_le_bytes());
        }
        out.extend([0xf, rw, 0, 0]);
        out.extend(0u32.to_le_bytes());
    };
    element(0, 0, 1, 0, 0xf);
    for &(n, mask) in rows {
        let mask = if mask == 0 { 0xf } else { mask };
        element(texcoord, u32::from(n), 0, u32::from(n) + 1, mask);
    }
    out.append(&mut names);
    out
}

/// The pixel program's `OSG1`: `SV_Target<n>` in register n for each render
/// target `SPI_SHADER_COL_FORMAT` gives a format (a nibble each), as 32-bit
/// floats. The 16-bit normalized and integer formats (5-8) are refused:
/// their compressed exports carry integers, not f16 values.
fn targets(col_format: u32) -> Result<Vec<u8>, ShaderError> {
    let formats: Vec<(u32, u32)> = (0..8).map(|n| (n, col_format >> (4 * n) & 0xf)).filter(|&(_, f)| f != 0).collect();
    if formats.iter().any(|&(_, f)| (5..=8).contains(&f)) {
        return Err(Unsupported { offset: 0, what: "a 16-bit normalized or integer render target format" });
    }
    let count = formats.len();
    let base = 8 + 32 * count;
    let mut out = Vec::with_capacity(base + 10);
    out.extend((count as u32).to_le_bytes());
    out.extend(8u32.to_le_bytes());
    for &(n, _) in &formats {
        for v in [0, base as u32, n, 64, 3, n] {
            out.extend(v.to_le_bytes());
        }
        out.extend([0xf, 0, 0, 0]);
        out.extend(0u32.to_le_bytes());
    }
    out.extend(b"SV_Target\0");
    Ok(out)
}

/// An empty part that marks the containers made here, for what the
/// translator does only for them ([`crate::resource::sampler_stand_in`]).
pub const MARKER: FourCC = FourCC(*b"V1C8");

fn container(p: &NativeProgram, isg1: &[u8], osg1: &[u8]) -> Vec<u8> {
    let dxil = native::dxil_part_of_fssm(&native::fssm(p));
    build(&[(FourCC::ISG1, isg1), (FourCC::OSG1, osg1), (FourCC::DXIL, &dxil), (MARKER, &[])])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A serialized root signature whose parameter `slot` is `count` root
    /// constants, the ones before it tables.
    fn rts0_with_constants(slot: u32, count: u32) -> Vec<u8> {
        let n = slot + 1;
        let mut d = Vec::new();
        for v in [2, n, 24, 0, 0, 0] {
            d.extend(u32::to_le_bytes(v));
        }
        let payloads = 24 + 12 * n;
        for i in 0..n {
            let kind = if i == slot { 1 } else { 0 };
            for v in [kind, 0, payloads + 12 * i] {
                d.extend(u32::to_le_bytes(v));
            }
        }
        for i in 0..n {
            for v in if i == slot { [0, 0, count] } else { [0, 0, 0] } {
                d.extend(u32::to_le_bytes(v));
            }
        }
        build(&[(FourCC::RTS0, &d)])
    }

    #[test]
    fn root_constants_are_read() {
        assert_eq!(root_constants(&rts0_with_constants(2, 7)), vec![None, None, Some(7)]);
        assert!(root_constants(b"nope").is_empty());
    }

    /// Every `.cdxil` container in `VICTORY_CONTAINERS` (as
    /// `VICTORY_1C8_FAILED` saves them) translated, the errors tallied;
    /// skipped without the variable.
    #[test]
    fn saved_containers_translate() {
        let Some(dir) = std::env::var_os("VICTORY_CONTAINERS") else { return };
        let mut why: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        let mut ok = 0;
        #[cfg(windows)]
        let mut validator = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref());
        #[cfg(windows)]
        println!("validator: {}", if validator.is_ok() { "loaded" } else { "none" });
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "cdxil") {
                continue;
            }
            let c = std::fs::read(&path).unwrap();
            // Rebuilt with the layout fixups of now (16 user SGPRs, as the
            // programs' RSRC2 give).
            let c = {
                let parsed = crate::dxbc::Container::parse(&c).unwrap();
                let part = |f| parsed.part(f).map(|p| p.data.to_vec()).unwrap_or(EMPTY_SIGNATURE.to_vec());
                let mut p = crate::native_programs(parsed.part(FourCC::DXIL).unwrap().data).unwrap().remove(0);
                let insts = gfx10::decode(&p.code).unwrap();
                p.layout = heap_addresses(split_addresses(p.layout, p.stage, &insts, p.wave64), p.stage, &insts, p.wave64, 16);
                container(&p, &part(FourCC::ISG1), &part(FourCC::OSG1))
            };
            // On Windows the validator, where it loads, checks each one too.
            #[cfg(windows)]
            let checked = crate::emit::translate(&c).map_err(|e| e.to_string()).and_then(|s| match &mut validator {
                Ok(v) => v.validate(&mut s.dxil.clone()).map_err(|e| format!("validator: {}", e.lines().next().unwrap_or(""))),
                Err(_) => Ok(()),
            });
            #[cfg(not(windows))]
            let checked = crate::emit::translate(&c).map(|_| ()).map_err(|e| e.to_string());
            match checked {
                Ok(()) => ok += 1,
                Err(text) => {
                    // `VICTORY_SHOW=<file name>`: its layout and code around the offset.
                    if std::env::var_os("VICTORY_SHOW").is_some_and(|f| path.file_name() == Some(f.as_os_str())) {
                        let at = text.split("code at 0x").nth(1).and_then(|s| s.split(':').next()).and_then(|h| usize::from_str_radix(h, 16).ok()).unwrap_or(0);
                        let p = &crate::native_programs(crate::dxbc::Container::parse(&c).unwrap().part(FourCC::DXIL).unwrap().data).unwrap()[0];
                        println!("layout {:?}", p.layout);
                        for i in gfx10::decode(&p.code).unwrap() {
                            if i.offset + std::env::var("VICTORY_SHOW_BEFORE").ok().and_then(|v| v.parse().ok()).unwrap_or(0x40) >= at && i.offset <= at + 0x80 {
                                println!("    {:04x}{} {}", i.offset, if i.offset == at { ">" } else { " " }, i.text(p.wave64));
                            }
                        }
                    }
                    let key = text.split(": ").last().unwrap_or(&text).to_owned();
                    why.entry(key).or_default().push(format!("{} ({text})", path.file_name().unwrap().to_string_lossy()));
                }
            }
        }
        println!("{ok} translated");
        for (k, v) in &why {
            println!("{:5} {k}  e.g. {}", v.len(), v[0]);
        }
    }

    /// Every `1c8-s02-*` dump in `VICTORY_1C8_DUMPS` (written by
    /// `VICTORY_PIPELINE_DUMP`) made into containers and translated; skipped
    /// without the variable. Prints what each gave.
    #[test]
    fn dumped_descriptions_translate() {
        let Some(dir) = std::env::var_os("VICTORY_1C8_DUMPS") else { return };
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        names.sort();
        let (mut ok, mut all) = (0, 0);
        for path in names {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.starts_with("1c8-s02") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let block = |w: &str| -> Option<Vec<u8>> {
                let line = text.lines().find(|l| l.starts_with(&format!("block {w} ")))?;
                let hex = line.rsplit(": ").next()?;
                (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect()
            };
            // (no root signature in the dumps: root constants of slot 4 are 2 dwords, as the
            // title's root signatures give them; user data 15 is the heap's address)
            let root = rts0_with_constants(4, 2);
            let (packet, ps_code, ps_meta, ms_code, ms_meta) =
                (block("w1").unwrap(), block("w5"), block("w7"), block("w13").unwrap(), block("w15").unwrap());
            let pixel = ps_code.as_deref().zip(ps_meta.as_deref()).map(|(code, meta)| Slot { code, meta });
            let made = containers(&root, &packet, pixel, None, Some(Slot { code: &ms_code, meta: &ms_meta }));
            match made {
                Err(e) => {
                    all += 1;
                    println!("{name}: no containers: {e}");
                }
                Ok(cs) => {
                    for (stage, c) in cs {
                        all += 1;
                        match crate::emit::translate(&c) {
                            Ok(_) => {
                                ok += 1;
                                println!("{name} {stage}: translated");
                            }
                            Err(e) => {
                                println!("{name} {stage}: {e}");
                                // The instructions around the offset named.
                                let at = format!("{e}");
                                let at = at.split("code at 0x").nth(1).and_then(|s| s.split(':').next()).and_then(|h| usize::from_str_radix(h, 16).ok());
                                let programs = crate::native_programs(crate::dxbc::Container::parse(&c).unwrap().part(FourCC::DXIL).unwrap().data).unwrap();
                                if let (Some(at), Some(p)) = (at, programs.first())
                                    && std::env::var_os("VICTORY_1C8_SHOW").is_some()
                                {
                                    println!("    layout {:?}", p.layout);
                                    for i in gfx10::decode(&p.code).unwrap() {
                                        if i.offset + 0xa0 >= at && i.offset <= at + 0x20 {
                                            println!("    {:04x}{} {}", i.offset, if i.offset == at { ">" } else { " " }, i.text(p.wave64));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("{ok} of {all} translated");
    }
}
