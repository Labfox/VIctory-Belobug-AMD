//! The vertex shader that draws a mesh program run as compute
//! (`docs/mesh-emulation.md`, [`super::with_mesh_as_compute`]).
//!
//! The compute form stores each group's vertices, primitives and
//! per-primitive values into a buffer ([`MeshLayout`]); this shader draws
//! them: a non-indexed triangle-list draw of `max_primitives * 3` vertices
//! and one instance per group (`DrawInstanced(max_primitives * 3, groups, 0,
//! 0)`), vertex `k` of instance `g` being corner `k % 3` of group `g`'s
//! primitive `k / 3`. It reads
//! the primitive's indices, then the corner's vertex, and writes what the
//! pixel shader reads, register for register (its input signature is this
//! shader's output signature, as with [`super::rect_list_gs`]):
//!
//! - the mesh program's vertex outputs, by semantic;
//! - its per-primitive outputs, the same value at the three corners (the
//!   pixel shader declares them constant);
//! - [`PULLED_BARYCENTRICS`]: `(1,0,0)`, `(0,1,0)`, `(0,0,1)` at the three
//!   corners, which the pulled pixel shader reads in place of
//!   `SV_Barycentrics` ([`super::with_pulled_pixel`]): every triangle has
//!   vertices of its own, so they interpolate into the host's weights.
//!
//! A culled primitive, or one no lane wrote, has its three indices 0 (the
//! compute form stores it so): three corners in one place, no area, no
//! pixels.
//!
//! The buffer is the root UAV [`MESH_OUT_SLOT`] (`u<slot>` in the root-CBV
//! space, as the compute form writes it: one UAV barrier between them), the
//! draw's groups from its first byte.

use super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::container::SigElement;
use super::lower::{MESH_OUT_SLOT, MeshLayout};
use super::shader::Shader;
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};
use crate::native::HwStage;

/// The semantic of the barycentrics a pulled pixel shader reads (index 0
/// perspective, 1 without perspective).
pub const PULLED_BARYCENTRICS: &str = "VICTORYBARY";

/// A mesh program's compute form: its outputs' layout and the signatures
/// it had as a mesh program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshForm {
    pub layout: MeshLayout,
    pub(crate) outputs: Vec<SigElement>,
    pub(crate) prims: Vec<SigElement>,
}

impl MeshForm {
    /// The form as little-endian words, for a cache ([`Self::from_words`]).
    pub fn to_words(&self) -> Vec<u32> {
        let l = self.layout;
        let mut w = vec![
            l.threads,
            l.max_vertices,
            l.max_primitives,
            self.outputs.len() as u32,
            self.prims.len() as u32,
        ];
        for e in self.outputs.iter().chain(&self.prims) {
            let name = e.name.as_bytes();
            w.push(name.len() as u32);
            w.extend(name.chunks(4).map(|c| {
                let mut b = [0u8; 4];
                b[..c.len()].copy_from_slice(c);
                u32::from_le_bytes(b)
            }));
            w.push(e.index);
            w.push(u32::from_le_bytes([e.kind, e.comp, e.interp, e.cols]));
            w.push(e.row.map_or(u32::MAX, |r| r));
            w.push(u32::from_le_bytes([e.col, e.usage, u8::from(e.half), 0]));
        }
        w
    }

    /// [`Self::to_words`] read back; `None` for words that are not one.
    pub fn from_words(w: &[u32]) -> Option<Self> {
        let mut it = w.iter().copied();
        let mut next = || it.next();
        let (threads, max_vertices, max_primitives) = (next()?, next()?, next()?);
        let (n_out, n_prim) = (next()? as usize, next()? as usize);
        let mut all = Vec::new();
        for _ in 0..n_out.checked_add(n_prim)?.min(4096) {
            let len = next()? as usize;
            let mut name = Vec::new();
            for _ in 0..len.div_ceil(4) {
                name.extend(next()?.to_le_bytes());
            }
            name.truncate(len);
            let index = next()?;
            let [kind, comp, interp, cols] = next()?.to_le_bytes();
            let row = next()?;
            let [col, usage, half, _] = next()?.to_le_bytes();
            all.push(SigElement {
                name: String::from_utf8(name).ok()?,
                index,
                kind,
                comp,
                interp,
                row: (row != u32::MAX).then_some(row),
                col,
                cols,
                usage,
                half: half != 0,
            });
        }
        if all.len() != n_out + n_prim {
            return None;
        }
        let prims = all.split_off(n_out);
        let layout = MeshLayout::new(threads, max_vertices, max_primitives, all.len(), prims.len());
        Some(MeshForm { layout, outputs: all, prims })
    }
}

#[derive(Debug, Clone, Copy)]
enum Source {
    Vertex(usize),
    Primitive(usize),
    Barycentrics,
    Zero,
}

/// The pull vertex shader for `form` drawn with the (pulled) pixel shader
/// `ps`, a translated DXIL container.
pub fn mesh_pull_vs(form: &MeshForm, ps: Option<&[u8]>) -> Result<super::HostShader, ShaderError> {
    let wanted = match ps {
        Some(ps) => {
            let c = Container::parse(ps)?;
            match c.part(FourCC::ISG1) {
                Some(p) => super::signature(p.data)?,
                None => Vec::new(),
            }
        }
        None => Vec::new(),
    };
    build(form, &wanted)
}

/// Checks: the pull vertex shader of a mesh program that writes every input the pixel shader
/// `ps` reads (a translated DXIL container), at one vertex and one primitive per group.
pub fn pull_vs_for_ps(ps: &[u8]) -> Result<super::HostShader, ShaderError> {
    let c = Container::parse(ps)?;
    let inputs = match c.part(FourCC::ISG1) {
        Some(p) => super::signature(p.data)?,
        None => Vec::new(),
    };
    let mut outputs: Vec<SigElement> = inputs
        .iter()
        .filter(|e| e.row.is_some() && matches!(e.kind, 0 | 3 | 6 | 7) && !e.name.eq_ignore_ascii_case(PULLED_BARYCENTRICS))
        .cloned()
        .collect();
    if !outputs.iter().any(|e| e.kind == 3) {
        outputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        });
    }
    for e in &mut outputs {
        e.half = false;
    }
    let layout = super::lower::MeshLayout::new(64, 64, 64, outputs.len(), 0);
    build(&MeshForm { layout, outputs, prims: Vec::new() }, &inputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(name: &str, index: u32, kind: u8, row: u32, cols: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index,
            kind,
            comp: 9,
            interp: 2,
            row: Some(row),
            col: 0,
            cols,
            usage: (1 << cols) - 1,
            half: false,
        }
    }

    fn form() -> MeshForm {
        let outputs = vec![element("SV_Position", 0, 3, 0, 4), element("TEXCOORD", 3, 0, 1, 2)];
        let prims = vec![element("MATERIALID", 0, 0, 0, 1)];
        let layout = MeshLayout::new(64, 64, 126, 2, 1);
        MeshForm { layout, outputs, prims }
    }

    #[test]
    fn a_mesh_form_reads_back_from_its_words() {
        let f = form();
        let back = MeshForm::from_words(&f.to_words()).expect("read back");
        assert_eq!(back.layout, f.layout);
        assert_eq!(back.outputs, f.outputs);
        assert_eq!(back.prims, f.prims);
        assert!(MeshForm::from_words(&f.to_words()[..7]).is_none());
    }

    #[test]
    fn a_group_holds_vertices_then_indices_then_primitive_values() {
        let l = form().layout;
        assert_eq!(l.index_base, 64 * 8);
        assert_eq!(l.primitive_base, 64 * 8 + 126);
        assert_eq!(l.group_dwords, 64 * 8 + 126 + 126 * 4);
    }

    /// The pixel shader's inputs come out register for register, by semantic, with the
    /// barycentrics generated and the rasteriser's own values left to it.
    #[test]
    fn the_pull_shader_writes_what_the_pixel_shader_reads() {
        let mut ps = vec![
            element("SV_Position", 0, 3, 0, 4),
            element("TEXCOORD", 3, 0, 1, 2),
            element("MATERIALID", 0, 0, 2, 1),
            element(PULLED_BARYCENTRICS, 0, 0, 3, 3),
            element("SV_IsFrontFace", 0, 13, 4, 1),
        ];
        ps[2].interp = 1;
        let vs = build(&form(), &ps).expect("built");
        let c = Container::parse(&vs.dxil).expect("a container");
        let out = super::super::signature(c.part(FourCC::OSG1).expect("outputs").data).expect("signature");
        let names: Vec<_> = out.iter().map(|e| (e.name.as_str(), e.row)).collect();
        assert_eq!(
            names,
            [
                ("SV_Position", Some(0)),
                ("TEXCOORD", Some(1)),
                ("MATERIALID", Some(2)),
                (PULLED_BARYCENTRICS, Some(3)),
            ]
        );
        assert_eq!(vs.root_uavs, [MESH_OUT_SLOT]);
    }

    /// 16-bit outputs are 32-bit floats on the host: pulled as any other.
    #[test]
    fn outputs_of_16_bits_are_pulled_as_floats() {
        let mut f = form();
        f.outputs[1].half = true;
        f.prims[0].half = true;
        let ps = [
            element("SV_Position", 0, 3, 0, 4),
            element("TEXCOORD", 3, 0, 1, 2),
            element("MATERIALID", 0, 0, 2, 1),
        ];
        let vs = build(&f, &ps).expect("built");
        let c = Container::parse(&vs.dxil).expect("a container");
        let out = super::super::signature(c.part(FourCC::OSG1).expect("outputs").data).expect("signature");
        assert!(out.iter().all(|e| e.comp == 9 && !e.half));
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn a_primitive_id_from_the_mesh_program_is_refused() {
        let mut f = form();
        f.prims.push(element("SV_PrimitiveID", 0, 10, 1, 1));
        let ps = [element("SV_Position", 0, 3, 0, 4), element("SV_PrimitiveID", 0, 10, 1, 1)];
        assert!(build(&f, &ps).is_err());
    }
}

fn find(list: &[SigElement], e: &SigElement) -> Option<usize> {
    list.iter()
        .position(|o| o.index == e.index && o.name.eq_ignore_ascii_case(&e.name))
        .or_else(|| (e.kind != 0).then(|| list.iter().position(|o| o.kind == e.kind && o.index == e.index)).flatten())
}

fn build(form: &MeshForm, ps_inputs: &[SigElement]) -> Result<super::HostShader, ShaderError> {
    let unsupported = |what| ShaderError::Unsupported { offset: 0, what };
    let l = form.layout;
    // 16-bit outputs (`half`) need nothing of their own: the host declares
    // them 32-bit on both sides, the compute form stores each one as a float
    // (`legacyF16ToF32` as it is written) and the pixel shader reads that
    // float, so they are pulled as any other output.
    let mut outputs: Vec<(SigElement, Source)> = Vec::new();
    for e in ps_inputs.iter().filter(|e| e.row.is_some()) {
        let source = if e.kind == 0 && e.name.eq_ignore_ascii_case(PULLED_BARYCENTRICS) {
            Source::Barycentrics
        } else if let Some(i) = find(&form.outputs, e) {
            Source::Vertex(i)
        } else if let Some(i) = find(&form.prims, e) {
            if e.kind == 10 {
                return Err(unsupported("a pulled mesh program's primitive id"));
            }
            Source::Primitive(i)
        } else if matches!(e.kind, 10 | 12 | 13 | 14 | 15 | 28) {
            // The rasteriser's (front face, sample, coverage, its own
            // primitive id): no output of this stage.
            continue;
        } else {
            // Read by the pixel shader, written by nothing: zero.
            Source::Zero
        };
        outputs.push((e.clone(), source));
    }
    // The position, and clip and cull distances, whether the pixel shader
    // reads them or not.
    let mut next_row = outputs.iter().filter_map(|(e, _)| e.row).max().map_or(0, |r| r + 1);
    for (i, o) in form.outputs.iter().enumerate() {
        if !matches!(o.kind, 3 | 6 | 7) || outputs.iter().any(|(e, _)| e.kind == o.kind && e.index == o.index) {
            continue;
        }
        let mut e = o.clone();
        e.row = Some(next_row);
        e.col = 0;
        next_row += 1;
        outputs.push((e, Source::Vertex(i)));
    }
    if !outputs.iter().any(|(e, _)| e.kind == 3) {
        return Err(unsupported("a pulled mesh program without a position"));
    }

    let mut s = Shader::new(false);
    let system = |name: &str, kind: u8, row: u32| SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp: 5,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 1,
        usage: 1,
        half: false,
    };
    s.inputs = vec![system("SV_VertexID", 1, 0), system("SV_InstanceID", 2, 1)];
    s.outputs = outputs
        .iter()
        .map(|(e, _)| SigElement {
            usage: (1 << e.cols) - 1,
            interp: match (e.kind, e.comp) {
                (3, _) => 4,
                _ => e.interp,
            },
            ..e.clone()
        })
        .collect();
    let b = s.entry;
    let (i32t, f32t) = (s.t.i32, s.t.f32);
    let k = |s: &mut Shader, x: u32| s.m.i32(x);

    let args = [k(&mut s, 0), k(&mut s, 0), s.m.i8(0), s.m.undef(i32t)];
    let vertex = s.op(b, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
    let args = [k(&mut s, 1), k(&mut s, 0), s.m.i8(0), s.m.undef(i32t)];
    let group = s.op(b, "loadInput.i32", Attr::ReadNone, i32t, 4, &args);
    let three = k(&mut s, 3);
    let local = s.m.bin(b, Bin::UDiv, vertex, three);
    let corner = s.m.bin(b, Bin::URem, vertex, three);
    let gd = k(&mut s, l.group_dwords);
    let base = s.m.bin(b, Bin::Mul, group, gd);

    let h = s.root_uav_handle(MESH_OUT_SLOT);
    // `n` dwords from dword `at`, as floats.
    let load = |s: &mut Shader, at: V, n: u8| -> Vec<V> {
        let four = s.m.i32(4);
        let byte = s.m.bin(b, Bin::Mul, at, four);
        let u = s.m.undef(i32t);
        let mask = s.m.i8((1u8 << n) - 1);
        let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, byte, u, mask, four]);
        (0..u32::from(n)).map(|c| s.m.extract(b, r, c)).collect()
    };

    let ib = k(&mut s, l.index_base);
    let at = s.m.bin(b, Bin::Add, base, ib);
    let at = s.m.bin(b, Bin::Add, at, local);
    let dword = load(&mut s, at, 1)[0];
    let dword = s.m.cast(b, Cast::Bitcast, dword, i32t);
    let ten = k(&mut s, 10);
    let shift = s.m.bin(b, Bin::Mul, corner, ten);
    let index = s.m.bin(b, Bin::LShr, dword, shift);
    let mask = k(&mut s, 0x1FF);
    let index = s.m.bin(b, Bin::And, index, mask);
    let vd = k(&mut s, l.vertex_dwords);
    let vbase = s.m.bin(b, Bin::Mul, index, vd);
    let vbase = s.m.bin(b, Bin::Add, base, vbase);
    let pd = k(&mut s, l.primitive_dwords);
    let pbase = s.m.bin(b, Bin::Mul, local, pd);
    let pb = k(&mut s, l.primitive_base);
    let pbase = s.m.bin(b, Bin::Add, pbase, pb);
    let pbase = s.m.bin(b, Bin::Add, base, pbase);

    let (one, zero) = (s.m.f32(1f32.to_bits()), s.m.f32(0));
    for (id, (e, source)) in outputs.iter().enumerate() {
        let values: Vec<V> = match *source {
            Source::Vertex(i) | Source::Primitive(i) => {
                let (from, start) = match *source {
                    Source::Vertex(_) => (&form.outputs[i], vbase),
                    _ => (&form.prims[i], pbase),
                };
                let n = e.cols.min(from.cols);
                let row = s.m.i32(i as u32 * 4);
                let at = s.m.bin(b, Bin::Add, start, row);
                let mut v = load(&mut s, at, n);
                v.resize(usize::from(e.cols), zero);
                v
            }
            Source::Barycentrics => (0..e.cols)
                .map(|c| {
                    let c = s.m.i32(u32::from(c));
                    let here = s.m.cmp(b, pred::EQ, corner, c);
                    s.m.select(b, here, one, zero)
                })
                .collect(),
            Source::Zero => vec![zero; usize::from(e.cols)],
        };
        let float = e.comp == 9;
        let name = if float { "storeOutput.f32" } else { "storeOutput.i32" };
        for (col, &x) in values.iter().enumerate() {
            let x = if float { x } else { s.m.cast(b, Cast::Bitcast, x, i32t) };
            let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col as u8), x];
            s.op(b, name, Attr::NoUnwind, s.t.void, 5, &args);
        }
    }
    let _ = f32t;
    s.m.terminate(b, Term::Ret);
    let root_uavs = s.root_uavs.iter().map(|r| r.0).collect();
    Ok(super::HostShader {
        stage: HwStage::Vs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs,
        root_indexed_views: Vec::new(),
        mesh_form: None,
    })
}
