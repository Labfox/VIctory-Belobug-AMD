//! The geometry shader that completes the console's rectangle lists (list
//! topology 17, pipeline topology type 19). A rectangle comes as three
//! vertices, three corners of a screen-aligned rectangle; the hardware
//! draws the whole rectangle and continues every vertex shader output
//! linearly into the fourth corner. The host has no such topology: the
//! draw goes out as a triangle list with this shader behind the translated
//! vertex shader, so vertex counts, vertex numbers, indices and indirect
//! arguments stay the title's, and each rectangle arrives here as one
//! triangle.
//!
//! Which vertex is the corner between the other two varies:
//! the title's full-screen rectangles come as top left, bottom left, bottom
//! right (the second), its tiled lighting as top left, bottom left, top
//! right (the first). The corner is the vertex that shares x with one of
//! the others and y with the other; the fourth vertex lies opposite it,
//! `a + b - corner` for the position and every float output. That holds
//! for three vertices with one positive w (then it is the same in clip
//! space and on the screen, whatever the interpolation mode); three that
//! differ in w, or are not such corners, stay the triangle they make.
//!
//! Flat values are the first vertex's: both triangles start with it (the
//! halves on either side of the diagonal through it, turning as the three
//! vertices do), which is the vertex the host takes a flat input from, and
//! the fourth vertex's integer outputs are the first vertex's.
//!
//! shortcut: that the console takes a rectangle's flat values from its
//! first vertex follows from the hardware's provoking-vertex setting for
//! triangles; it is not measured on a rectangle.

use super::bitcode::{Attr, Bin, Term, V, pred};
use super::container::SigElement;
use super::shader::{Geometry, Shader};
use crate::ShaderError;
use crate::dxbc::{Container, FourCC};

/// Vertices emitted per rectangle: two triangles.
const VERTICES: u32 = 6;

/// The scalars a geometry shader may emit per invocation (vertices times
/// output components).
const MAX_SCALARS: u32 = 1024;

/// The geometry shader (a DXIL container) for rectangle lists drawn with
/// the translated vertex shader `vs` and, if the pipeline has one, the
/// translated pixel shader `ps` (both as [`super::HostShader::dxil`]). Its
/// inputs and outputs are the vertex shader's outputs, register for
/// register, so it links with both. A pixel shader that declares a
/// primitive id gets the rectangle's number, which the host leaves to the
/// geometry stage when there is one.
pub fn rect_list_gs(vs: &[u8], ps: Option<&[u8]>) -> Result<Vec<u8>, ShaderError> {
    let sig = |dxil: &[u8], fourcc| -> Result<Vec<SigElement>, ShaderError> {
        let c = Container::parse(dxil)?;
        match c.part(fourcc) {
            Some(part) => super::signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let outputs = sig(vs, FourCC::OSG1)?;
    let wanted = match ps {
        Some(ps) => sig(ps, FourCC::ISG1)?,
        None => Vec::new(),
    };
    build(outputs, &wanted)
}

/// [`rect_list_gs`] from the vertex shader's outputs and the pixel
/// shader's inputs.
fn build(mut outputs: Vec<SigElement>, ps_inputs: &[SigElement]) -> Result<Vec<u8>, ShaderError> {
    let unsupported = |what| ShaderError::Unsupported { offset: 0, what };
    if outputs.iter().any(|e| e.row.is_none()) {
        return Err(unsupported("a rectangle list output without a register"));
    }
    let Some(position) = outputs
        .iter()
        .position(|e| e.kind == 3 && e.comp == 9 && e.cols == 4)
    else {
        return Err(unsupported("a rectangle list without a four-component position"));
    };
    for e in &mut outputs {
        // Interpolation as `emit_program` declares a vertex shader's
        // outputs; a geometry shader's inputs carry the same modes.
        e.interp = match (e.kind, e.comp) {
            (3, _) => 4,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        };
        e.usage = (1 << e.cols) - 1;
    }
    let mut s = Shader::new(false);
    s.geometry = Some(Geometry {
        max_vertices: VERTICES,
    });
    s.inputs = outputs.clone();
    // The primitive id the pixel shader declares, as one more output.
    let wanted = ps_inputs
        .iter()
        .find(|e| e.kind == 10 && e.row.is_some())
        .filter(|_| !outputs.iter().any(|o| o.kind == 10));
    let primitive = match wanted {
        Some(e) => {
            // Alone in its columns, and in a row of constant elements.
            let clash = outputs.iter().any(|o| {
                let overlap = o.col < e.col + e.cols && e.col < o.col + o.cols;
                o.row == e.row && (o.interp != 1 || overlap)
            });
            if clash {
                return Err(unsupported(
                    "a rectangle list whose primitive id shares a register with a vertex output",
                ));
            }
            outputs.push(SigElement {
                interp: 1,
                usage: (1 << e.cols) - 1,
                ..e.clone()
            });
            Some(outputs.len() - 1)
        }
        None => None,
    };
    let scalars: u32 = outputs.iter().map(|e| u32::from(e.cols)).sum();
    if scalars * VERTICES > MAX_SCALARS {
        return Err(unsupported(
            "a rectangle list with more output components than a geometry shader emits",
        ));
    }
    s.outputs = outputs;
    let b = s.entry;

    // Every input of the three vertices: [element][column][vertex].
    let mut corners: Vec<Vec<[V; 3]>> = Vec::new();
    for id in 0..s.inputs.len() {
        let mut columns = Vec::new();
        for col in 0..s.inputs[id].cols {
            columns.push([0, 1, 2].map(|vertex| load(&mut s, id, col, vertex)));
        }
        corners.push(columns);
    }

    // One positive w, and no two vertices in one place.
    let (x, y, w) = (
        corners[position][0],
        corners[position][1],
        corners[position][3],
    );
    let zero = s.m.f32(0);
    let mut plain = s.m.cmp(b, pred::OGT, w[0], zero);
    for &other in &w[1..] {
        let one_w = same(&mut s, other, w[0]);
        plain = both(&mut s, plain, one_w);
    }
    for (i, j) in [(0, 1), (0, 2), (1, 2)] {
        let (same_x, same_y) = (same(&mut s, x[i], x[j]), same(&mut s, y[i], y[j]));
        let together = both(&mut s, same_x, same_y);
        let apart = not(&mut s, together);
        plain = both(&mut s, plain, apart);
    }
    // corner[i]: vertex i is the corner between the other two (the first
    // that shares x with one of them and y with the other).
    let mut corner: Vec<V> = Vec::new();
    for i in 0..3 {
        let (a, c) = ((i + 1) % 3, (i + 2) % 3);
        let (xa, yc) = (same(&mut s, x[i], x[a]), same(&mut s, y[i], y[c]));
        let (xc, ya) = (same(&mut s, x[i], x[c]), same(&mut s, y[i], y[a]));
        let (one, other) = (both(&mut s, xa, yc), both(&mut s, xc, ya));
        let shares = either(&mut s, one, other);
        let mut here = both(&mut s, shares, plain);
        for &found in &corner {
            let earlier = not(&mut s, found);
            here = both(&mut s, here, earlier);
        }
        corner.push(here);
    }

    // What the six emitted vertices carry: [element][column][vertex].
    let mut emitted: Vec<Vec<[V; 6]>> = Vec::new();
    for (id, columns) in corners.iter().enumerate() {
        let float = s.inputs[id].comp == 9;
        let mut out = Vec::new();
        for &[p0, p1, p2] in columns {
            // The fourth vertex: `a + b - corner`. Integers (flat), and
            // three vertices without a corner, keep the first vertex's
            // value; the second triangle of the latter is then empty.
            let mut fourth = p0;
            if float {
                for (k, (a, c, at)) in [(p1, p2, p0), (p2, p0, p1), (p0, p1, p2)]
                    .into_iter()
                    .enumerate()
                {
                    let sum = s.m.bin(b, Bin::Add, a, c);
                    let opposite = s.m.bin(b, Bin::Sub, sum, at);
                    fourth = s.m.select(b, corner[k], opposite, fourth);
                }
            }
            // Corner first: (v0, v1, v3), (v0, v3, v2). Second: (v0, v1,
            // v2), (v0, v2, v3). Third: (v0, v1, v2), (v0, v3, v1).
            let third = s.m.select(b, corner[0], fourth, p2);
            let fifth = s.m.select(b, corner[1], p2, fourth);
            let sixth = s.m.select(b, corner[0], p2, p1);
            let sixth = s.m.select(b, corner[1], fourth, sixth);
            out.push([p0, p1, third, p0, fifth, sixth]);
        }
        emitted.push(out);
    }

    // The rectangle's number: the triangle's, three vertices a rectangle.
    let mut number = None;
    if let Some(id) = primitive {
        let n = s.op(b, "primitiveID.i32", Attr::ReadNone, s.t.i32, 108, &[]);
        number = Some((id, n));
    }
    let stream = s.m.i8(0);
    for vertex in 0..VERTICES as usize {
        for (id, columns) in emitted.iter().enumerate() {
            let name = if s.outputs[id].comp == 9 {
                "storeOutput.f32"
            } else {
                "storeOutput.i32"
            };
            for (col, values) in columns.iter().enumerate() {
                let args = [
                    s.m.i32(id as u32),
                    s.m.i32(0),
                    s.m.i8(col as u8),
                    values[vertex],
                ];
                s.op(b, name, Attr::NoUnwind, s.t.void, 5, &args);
            }
        }
        if let Some((id, n)) = number {
            let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(0), n];
            s.op(b, "storeOutput.i32", Attr::NoUnwind, s.t.void, 5, &args);
        }
        s.op(b, "emitStream", Attr::NoUnwind, s.t.void, 97, &[stream]);
        // The strip ends after the first triangle.
        if vertex == 2 {
            s.op(b, "cutStream", Attr::NoUnwind, s.t.void, 98, &[stream]);
        }
    }
    s.m.terminate(b, Term::Ret);
    Ok(s.finish())
}

/// Whether a pipeline of the translated vertex shader `vs` and pixel shader
/// `ps` needs [`barycentric_gs`]: the pixel shader reads
/// [`super::PULLED_BARYCENTRICS`] (its pulled form, on a host without
/// barycentrics) and the vertex shader does not write them (it is the
/// title's own, not the pull vertex shader of an emulated mesh draw).
pub fn needs_barycentric_gs(vs: &[u8], ps: &[u8]) -> Result<bool, ShaderError> {
    let bary = |e: &SigElement| e.kind == 0 && e.name.eq_ignore_ascii_case(super::PULLED_BARYCENTRICS);
    let ins = signature_of(ps, FourCC::ISG1)?;
    let outs = signature_of(vs, FourCC::OSG1)?;
    Ok(ins.iter().any(bary) && !outs.iter().any(bary))
}

fn signature_of(dxil: &[u8], fourcc: FourCC) -> Result<Vec<SigElement>, ShaderError> {
    let c = Container::parse(dxil)?;
    match c.part(fourcc) {
        Some(part) => super::signature(part.data),
        None => Ok(Vec::new()),
    }
}

/// The geometry shader (a DXIL container) between the title's vertex shader
/// `vs` and a pixel shader `ps` that reads [`super::PULLED_BARYCENTRICS`]
/// ([`needs_barycentric_gs`]): the host has no barycentrics (RADV before
/// RDNA2), so the pixel shader's pulled form reads them as inputs, and here
/// each triangle gets them: `(1,0,0)`, `(0,1,0)`, `(0,0,1)` at its three
/// vertices, in the pixel shader's own rows and interpolation (perspective
/// and not), which interpolate into the host's weights as the pull vertex
/// shader's do. Everything else the vertex shader writes passes through,
/// register for register; an output in a row the barycentrics take that the
/// pixel shader does not read is left out. A primitive id the pixel shader
/// declares is the triangle's (the host leaves it to the geometry stage).
///
/// Without it such a pipeline was refused ("no corresponding output
/// signature element for VICTORYBARY0"): heads, faces and other draws of
/// the title's opening scenes went missing on the Vega 7.
pub fn barycentric_gs(vs: &[u8], ps: &[u8]) -> Result<Vec<u8>, ShaderError> {
    build_barycentric(signature_of(vs, FourCC::OSG1)?, &signature_of(ps, FourCC::ISG1)?)
}

fn build_barycentric(mut outputs: Vec<SigElement>, ps_inputs: &[SigElement]) -> Result<Vec<u8>, ShaderError> {
    let unsupported = |what| ShaderError::Unsupported { offset: 0, what };
    if outputs.iter().any(|e| e.row.is_none()) {
        return Err(unsupported("a barycentric geometry stage after an output without a register"));
    }
    for e in &mut outputs {
        // As `build` (rectangles): the modes a vertex shader declares.
        e.interp = match (e.kind, e.comp) {
            (3, _) => 4,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        };
        e.usage = (1 << e.cols) - 1;
    }
    let is_bary = |e: &SigElement| e.kind == 0 && e.name.eq_ignore_ascii_case(super::PULLED_BARYCENTRICS);
    let bary: Vec<SigElement> = ps_inputs.iter().filter(|e| e.row.is_some() && is_bary(e)).cloned().collect();
    if bary.is_empty() {
        return Err(unsupported("a barycentric geometry stage for a pixel shader without pulled barycentrics"));
    }
    let overlap = |a: &SigElement, b: &SigElement| a.row == b.row && a.col < b.col + b.cols && b.col < a.col + a.cols;
    // The vertex shader's outputs that go on: all but those in a row the
    // barycentrics take (refused if the pixel shader reads one, or it is the
    // position).
    let mut pass: Vec<usize> = Vec::new();
    for (i, o) in outputs.iter().enumerate() {
        if bary.iter().any(|b| b.row == o.row) {
            let read = ps_inputs.iter().any(|e| !is_bary(e) && overlap(e, o));
            if o.kind == 3 || read {
                return Err(unsupported("a vertex shader output in the row of the pulled barycentrics"));
            }
            continue;
        }
        pass.push(i);
    }
    let mut outs: Vec<SigElement> = pass.iter().map(|&i| outputs[i].clone()).collect();
    let bary_at = outs.len();
    outs.extend(bary.iter().map(|b| SigElement { usage: (1 << b.cols) - 1, ..b.clone() }));
    let wanted = ps_inputs
        .iter()
        .find(|e| e.kind == 10 && e.row.is_some())
        .filter(|_| !outputs.iter().any(|o| o.kind == 10))
        .cloned();
    let primitive = match wanted {
        Some(e) => {
            if outs.iter().any(|o| o.row == e.row && (o.interp != 1 || overlap(o, &e))) {
                return Err(unsupported("a barycentric geometry stage whose primitive id shares a register"));
            }
            outs.push(SigElement { interp: 1, usage: (1 << e.cols) - 1, ..e });
            Some(outs.len() - 1)
        }
        None => None,
    };
    let scalars: u32 = outs.iter().map(|e| u32::from(e.cols)).sum();
    if scalars * 3 > MAX_SCALARS {
        return Err(unsupported("a barycentric geometry stage with more output components than it emits"));
    }

    let mut s = Shader::new(false);
    s.geometry = Some(Geometry { max_vertices: 3 });
    s.inputs = outputs;
    s.outputs = outs;
    let b = s.entry;
    let (one, zero) = (s.m.f32(1f32.to_bits()), s.m.f32(0));
    let number = primitive.map(|id| (id, s.op(b, "primitiveID.i32", Attr::ReadNone, s.t.i32, 108, &[])));
    let stream = s.m.i8(0);
    for vertex in 0..3u32 {
        for (out, &input) in pass.iter().enumerate() {
            let float = s.outputs[out].comp == 9;
            for col in 0..s.inputs[input].cols {
                let v = load(&mut s, input, col, vertex);
                let name = if float { "storeOutput.f32" } else { "storeOutput.i32" };
                let args = [s.m.i32(out as u32), s.m.i32(0), s.m.i8(col), v];
                s.op(b, name, Attr::NoUnwind, s.t.void, 5, &args);
            }
        }
        for k in 0..bary.len() {
            let id = bary_at + k;
            for col in 0..s.outputs[id].cols {
                let x = if u32::from(col) == vertex { one } else { zero };
                let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(col), x];
                s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
            }
        }
        if let Some((id, n)) = number {
            let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(0), n];
            s.op(b, "storeOutput.i32", Attr::NoUnwind, s.t.void, 5, &args);
        }
        s.op(b, "emitStream", Attr::NoUnwind, s.t.void, 97, &[stream]);
    }
    s.m.terminate(b, Term::Ret);
    Ok(s.finish())
}

/// Column `col` of input `id` at vertex `vertex` of the triangle.
fn load(s: &mut Shader, id: usize, col: u8, vertex: u32) -> V {
    let (name, ty) = if s.inputs[id].comp == 9 {
        ("loadInput.f32", s.t.f32)
    } else {
        ("loadInput.i32", s.t.i32)
    };
    let args = [
        s.m.i32(id as u32),
        s.m.i32(0),
        s.m.i8(col),
        s.m.i32(vertex),
    ];
    let entry = s.entry;
    s.op(entry, name, Attr::ReadNone, ty, 4, &args)
}

/// Two floats are equal.
fn same(s: &mut Shader, a: V, b: V) -> V {
    let entry = s.entry;
    s.m.cmp(entry, pred::OEQ, a, b)
}

fn both(s: &mut Shader, a: V, b: V) -> V {
    let entry = s.entry;
    s.m.bin(entry, Bin::And, a, b)
}

fn either(s: &mut Shader, a: V, b: V) -> V {
    let entry = s.entry;
    s.m.bin(entry, Bin::Or, a, b)
}

fn not(s: &mut Shader, a: V) -> V {
    let (entry, on) = (s.entry, s.m.bool(true));
    s.m.bin(entry, Bin::Xor, a, on)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(name: &str, index: u32, kind: u8, comp: u8, row: u32, cols: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index,
            kind,
            comp,
            interp: 0,
            row: Some(row),
            col: 0,
            cols,
            usage: 0,
            half: false,
        }
    }

    /// A position, a float interpolant and an integer one.
    fn outputs() -> Vec<SigElement> {
        vec![
            element("SV_Position", 0, 3, 9, 0, 4),
            element("TEXCOORD", 0, 0, 9, 1, 4),
            element("TEXCOORD", 1, 0, 5, 2, 2),
        ]
    }

    /// The barycentric stage passes the vertex shader's outputs through and
    /// adds the pixel shader's pulled barycentrics in its rows; an output in
    /// their row that the pixel shader does not read is left out.
    #[test]
    fn the_barycentric_stage_adds_the_pulled_barycentrics() {
        let mut vs = outputs();
        vs.push(element("TEXCOORD", 2, 0, 9, 3, 4));
        let mut bary = element(super::super::PULLED_BARYCENTRICS, 0, 0, 9, 3, 3);
        bary.interp = 2;
        let mut flat = element(super::super::PULLED_BARYCENTRICS, 1, 0, 9, 4, 3);
        flat.interp = 4;
        let ps = [element("SV_Position", 0, 3, 9, 0, 4), element("TEXCOORD", 0, 0, 9, 1, 4), bary, flat];
        let gs = build_barycentric(vs, &ps).unwrap();
        let c = Container::parse(&gs).unwrap();
        assert_eq!(c.part(FourCC::DXIL).unwrap().data[..4], [0x66, 0, 2, 0]);
        let outs = super::super::signature(c.part(FourCC::OSG1).unwrap().data).unwrap();
        let rows: Vec<_> = outs.iter().map(|e| (e.name.as_str(), e.index, e.row)).collect();
        assert_eq!(
            rows,
            [
                ("SV_Position", 0, Some(0)),
                ("TEXCOORD", 0, Some(1)),
                ("TEXCOORD", 1, Some(2)),
                (super::super::PULLED_BARYCENTRICS, 0, Some(3)),
                (super::super::PULLED_BARYCENTRICS, 1, Some(4)),
            ]
        );
        let ins = super::super::signature(c.part(FourCC::ISG1).unwrap().data).unwrap();
        assert_eq!(ins.len(), 4);
    }

    /// A pixel shader that reads a vertex output in the barycentrics' row is refused.
    #[test]
    fn a_read_output_in_the_barycentric_row_is_refused() {
        let mut vs = outputs();
        vs.push(element("TEXCOORD", 2, 0, 9, 3, 4));
        let bary = element(super::super::PULLED_BARYCENTRICS, 0, 0, 9, 3, 3);
        let ps = [element("TEXCOORD", 2, 0, 9, 3, 1), bary];
        assert!(build_barycentric(vs, &ps).is_err());
    }

    /// The stage is a geometry shader of triangles in and six strip
    /// vertices out, with the vertex shader's outputs on both sides and
    /// the primitive id the pixel shader declares; the validator, where
    /// there is one, accepts it.
    #[test]
    fn the_rectangle_stage_is_a_geometry_shader() {
        let wanted = [element("SV_PrimitiveID", 0, 10, 5, 3, 1)];
        let gs = build(outputs(), &wanted).unwrap();
        let c = Container::parse(&gs).unwrap();
        // Program version: geometry (2), shader model 6.6.
        assert_eq!(c.part(FourCC::DXIL).unwrap().data[..4], [0x66, 0, 2, 0]);
        let psv = c.part(FourCC::PSV0).unwrap().data;
        // Triangles in, triangle strips out, stream 0, a position.
        assert_eq!(psv[4..17], [3, 0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 1]);
        // Geometry stage, six vertices, three inputs, four outputs.
        assert_eq!(psv[28..34], [2, 0, 6, 0, 3, 4]);
        let sig = |fourcc| super::super::signature(c.part(fourcc).unwrap().data).unwrap();
        let (ins, outs) = (sig(FourCC::ISG1), sig(FourCC::OSG1));
        assert_eq!(ins.len(), 3);
        assert_eq!(outs.len(), 4);
        for (i, o) in ins.iter().zip(&outs) {
            assert_eq!((&i.name, i.index, i.row), (&o.name, o.index, o.row));
            assert_eq!((i.col, i.cols, i.comp), (o.col, o.cols, o.comp));
        }
        assert_eq!((outs[3].kind, outs[3].row), (10, Some(3)));
        #[cfg(windows)]
        if let Ok(mut v) = super::super::validator::Validator::load(
            super::super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut gs.clone()).unwrap();
            let plain = build(outputs(), &[]).unwrap();
            v.validate(&mut plain.clone()).unwrap();
        }
    }

    /// Refused with a reason: no position, a primitive id in a register a
    /// vertex output has, more components than six vertices may carry.
    #[test]
    fn rectangle_stages_that_cannot_be_made_are_refused() {
        assert!(build(outputs()[1..].to_vec(), &[]).is_err());
        let taken = [element("SV_PrimitiveID", 0, 10, 5, 1, 1)];
        assert!(build(outputs(), &taken).is_err());
        let mut many = vec![element("SV_Position", 0, 3, 9, 0, 4)];
        many.extend((1..=43).map(|row| element("TEXCOORD", row - 1, 0, 9, row, 4)));
        assert!(build(many, &[]).is_err());
    }

    /// A vertex shader that passes a position and a float4 through, and a
    /// pixel shader that writes the float4.
    #[cfg(windows)]
    fn pass_through() -> (super::super::HostShader, super::super::HostShader) {
        let position = SigElement {
            interp: 4,
            usage: 15,
            ..element("SV_Position", 0, 3, 9, 0, 4)
        };
        let coord = SigElement {
            interp: 2,
            usage: 15,
            ..element("TEXCOORD", 0, 0, 9, 1, 4)
        };
        let mut vs = Shader::new(false);
        vs.inputs = vec![
            SigElement {
                usage: 15,
                ..element("POSITION", 0, 0, 9, 0, 4)
            },
            SigElement {
                interp: 0,
                ..coord.clone()
            },
        ];
        vs.outputs = vec![position.clone(), coord.clone()];
        let mut ps = Shader::new(true);
        ps.inputs = vec![
            SigElement {
                usage: 0,
                ..position
            },
            coord,
        ];
        ps.outputs = vec![SigElement {
            usage: 15,
            ..element("SV_Target", 0, 16, 9, 0, 4)
        }];
        // Vertex: output id from input id. Pixel: target 0 from input 1.
        for (s, copies) in [(&mut vs, &[(0, 0), (1, 1)][..]), (&mut ps, &[(1, 0)][..])] {
            let b = s.entry;
            for &(from, to) in copies {
                for col in 0..4 {
                    let args = [s.m.i32(from), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
                    let v = s.op(b, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
                    let args = [s.m.i32(to), s.m.i32(0), s.m.i8(col), v];
                    s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &args);
                }
            }
            s.m.terminate(b, Term::Ret);
        }
        let host = |stage, s: Shader| super::super::HostShader {
            stage,
            dxil: s.finish(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            mesh_form: None,
        };
        (
            host(crate::native::HwStage::Vs, vs),
            host(crate::native::HwStage::Ps, ps),
        )
    }

    /// Three corners of the whole target, the corner between the other two
    /// first (as the tiled lighting sends its tiles), second (as
    /// full-screen rectangles come) or third: with the stage every texel
    /// is drawn and the interpolant continues into the fourth corner's
    /// half; without it part of the target is not drawn.
    #[test]
    #[cfg(windows)]
    fn rectangles_are_drawn_whole() {
        use super::super::host::{Draw, Host};
        let Ok(host) = Host::new(false) else {
            eprintln!("no SM 6.6 device; skipped");
            return;
        };
        let (vs, ps) = pass_through();
        if let Ok(mut v) = super::super::validator::Validator::load(
            super::super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut vs.dxil.clone()).unwrap();
            v.validate(&mut ps.dxil.clone()).unwrap();
        }
        let gs = rect_list_gs(&vs.dxil, Some(&ps.dxil[..])).unwrap();
        let root = host.root_signature(&vs, &ps).unwrap();
        // Position (z 0.5, w 1) and an interpolant that is the position.
        let vertex = |(x, y): (f32, f32)| [x, y, 0.5, 1.0, x, y, 0.0, 1.0];
        for (name, corners) in [
            ("corner first", [(-1.0, 1.0), (-1.0, -1.0), (1.0, 1.0)]),
            ("corner second", [(-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)]),
            ("corner third", [(-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]),
        ] {
            let vertices = corners.map(vertex).concat();
            let draw = |gs: Option<&[u8]>| {
                let pso = host
                    .pipeline_with_gs(&root, &vs.dxil, gs, &ps.dxil)
                    .unwrap();
                let d = Draw {
                    roots: Vec::new(),
                    textures: &[],
                    samplers: &[],
                    vertices: &vertices,
                    stride: 32,
                    size: (8, 8),
                    mesh_groups: 0,
                };
                host.draw(&root, &pso, &d).unwrap()
            };
            let whole = draw(Some(&gs[..]));
            for (i, texel) in whole.iter().enumerate() {
                let (x, y) = ((i % 8) as f32, (i / 8) as f32);
                let want = [(x + 0.5) / 4.0 - 1.0, 1.0 - (y + 0.5) / 4.0, 0.0, 1.0];
                assert!(
                    texel.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4),
                    "{name}: texel {i} is {texel:?}, not {want:?}"
                );
            }
            let half = draw(None);
            let missing = half.iter().zip(&whole).filter(|(a, b)| a != b).count();
            assert!(missing >= 24, "{name}: only {missing} texels need the stage");
        }
    }
}
