//! The vertex shader that draws a mesh program run as compute
//! (`docs/mesh-emulation.md`, [`super::with_mesh_as_compute`]).
//!
//! The compute form stores each group's vertices, primitives and
//! per-primitive values into a buffer ([`MeshLayout`]); this shader draws
//! them: a non-indexed triangle-list draw of `groups * max_primitives * 3`
//! vertices, vertex `k` being corner `k % 3` of primitive `k / 3`. It reads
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
//! The buffer is the root SRV [`MESH_OUT_SLOT`] (`t<slot>` in the root-CBV
//! space), the draw's groups from its first byte.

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
#[derive(Debug, Clone)]
pub struct MeshForm {
    pub layout: MeshLayout,
    pub(crate) outputs: Vec<SigElement>,
    pub(crate) prims: Vec<SigElement>,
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

fn find(list: &[SigElement], e: &SigElement) -> Option<usize> {
    list.iter()
        .position(|o| o.index == e.index && o.name.eq_ignore_ascii_case(&e.name))
        .or_else(|| (e.kind != 0).then(|| list.iter().position(|o| o.kind == e.kind && o.index == e.index)).flatten())
}

fn build(form: &MeshForm, ps_inputs: &[SigElement]) -> Result<super::HostShader, ShaderError> {
    let unsupported = |what| ShaderError::Unsupported { offset: 0, what };
    let l = form.layout;
    if form.outputs.iter().chain(&form.prims).any(|e| e.half) {
        return Err(unsupported("pulled mesh outputs of 16 bits"));
    }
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
    s.inputs = vec![SigElement {
        name: "SV_VertexID".into(),
        index: 0,
        kind: 1,
        comp: 5,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 1,
        usage: 1,
        half: false,
    }];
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
    let three = k(&mut s, 3);
    let prim = s.m.bin(b, Bin::UDiv, vertex, three);
    let corner = s.m.bin(b, Bin::URem, vertex, three);
    let maxp = k(&mut s, l.max_primitives);
    let group = s.m.bin(b, Bin::UDiv, prim, maxp);
    let local = s.m.bin(b, Bin::URem, prim, maxp);
    let gd = k(&mut s, l.group_dwords);
    let base = s.m.bin(b, Bin::Mul, group, gd);

    let h = s.root_srv_handle(MESH_OUT_SLOT);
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
    let root_srvs = s.root_srvs.iter().map(|r| r.0).collect();
    Ok(super::HostShader {
        stage: HwStage::Vs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs,
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
    })
}
