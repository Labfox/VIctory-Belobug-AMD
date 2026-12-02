//! Cube and cube array image accesses as the console compiler writes them.
//!
//! A `TextureCube` access is a cube one (`dim:SQ_RSRC_IMG_CUBE`) whose
//! address is the face coordinates (`v_cubesc`/`v_cubetc` over
//! `|v_cubema|`, plus 1.5) and the face (`v_cubeid`); the host takes a
//! direction instead ([`Lower::cube_direction`]). A `TextureCubeArray`
//! access is a 2D-array one through the cube array's descriptor, its face
//! operand `v_cubeid` plus 8 times the rounded slice ([`Lower::cube_array`]):
//! the host's view of that descriptor is a cube array, so the access is
//! lowered as one (DXIL kind 9).

use std::collections::{HashMap, HashSet};

use super::{Bin, Cast, Fields, Inst, Lower, Operand, Reg, Site, Source, V, Value, pred};

thread_local! {
    /// The resource kinds (DXIL's) the console compiler noted for some of
    /// the program's descriptor loads, by the load's byte offset in the code
    /// ([`with_view_kinds`], `crate::native::ProgramNotes`).
    static VIEW_KINDS: std::cell::RefCell<Vec<(u32, u8)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether `v` is a cube face as the console compiler computes one for a
/// cube array access ([`Lower::cube_array`]): `v_cubeid_f32`, a copy of
/// one, or one plus 8.0 times something (`v_mac_f32`/`v_fmac_f32` into it,
/// `v_fma_f32`/`v_mad_f32` with it as the addend), with no modifiers.
fn cube_face(defs: &HashMap<Value, &Inst>, v: Value, depth: u8) -> bool {
    const EIGHT: u32 = 0x4100_0000;
    let Some(inst) = defs.get(&v).filter(|_| depth < 6) else {
        return false;
    };
    let Fields::Valu(x) = &inst.fields else {
        return false;
    };
    if x.neg != 0 || x.abs != 0 || x.omod != 0 || x.clamp || x.dpp.is_some() || x.sdwa.is_some() {
        return false;
    }
    let value = |op: &Operand| match *op {
        Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
        Operand::Scalar { code, .. } => inst.read(Reg::S(code)),
        _ => None,
    };
    let eight = |op: Option<&Operand>| match op {
        Some(Operand::Literal(EIGHT)) => true,
        Some(op @ Operand::Scalar { .. }) => value(op).and_then(|w| defs.get(&w)).is_some_and(|d| {
            d.name() == "s_mov_b32" && matches!(&d.fields, Fields::Sop { src, .. } if src.first() == Some(&Operand::Literal(EIGHT)))
        }),
        _ => false,
    };
    let face = |op: Option<&Operand>| op.and_then(value).is_some_and(|w| cube_face(defs, w, depth + 1));
    match inst.name() {
        "v_cubeid_f32" => true,
        "v_mov_b32" => face(x.src.first()),
        "v_mac_f32" | "v_fmac_f32" => (eight(x.src.first()) || eight(x.src.get(1))) && face(x.dst.as_ref()),
        "v_fma_f32" | "v_mad_f32" => (eight(x.src.first()) || eight(x.src.get(1))) && face(x.src.get(2)),
        _ => false,
    }
}

/// Runs `lower` with the descriptor loads' noted resource kinds
/// ([`crate::native::DescriptorLoad`]: byte offset, kind).
pub(crate) fn with_view_kinds<R>(kinds: Vec<(u32, u8)>, lower: impl FnOnce() -> R) -> R {
    let before = VIEW_KINDS.replace(kinds);
    let result = lower();
    VIEW_KINDS.set(before);
    result
}

/// Whether a 2D-array image access whose descriptor is a cube array's is
/// lowered as a cube array access (the default; `VICTORY_CUBE_ARRAYS=0`:
/// as a 2D array access, as before).
fn cube_arrays_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CUBE_ARRAYS").is_none_or(|v| v != "0"))
}

impl Lower<'_> {
    /// The resource kind an image access of `kind` (DXIL's) takes: a 2D
    /// array's sample, gather, level query or size through a cube array's
    /// descriptor ([`Self::cube_array`]) is a cube array's (9).
    pub(super) fn cube_array_kind(&mut self, kind: u32, uav: bool, name: &str, src: &Source) -> u32 {
        let read = name.starts_with("image_sample")
            || name.starts_with("image_gather")
            || name == "image_get_resinfo"
            || name == "image_get_lod";
        if kind == 7 && !uav && read && self.cube_array(src) { 9 } else { kind }
    }

    /// A sample's coordinates as the host takes them, for a cube (kind 5)
    /// or a cube array (9); others are left.
    pub(super) fn cube_coords(&mut self, kind: u32, cs: &mut [V], level_query: bool) {
        match kind {
            5 => {
                let dir = self.cube_direction(cs[0], cs[1], cs[2]);
                cs[..3].copy_from_slice(&dir);
            }
            9 => self.cube_array_coords(cs, level_query),
            _ => {}
        }
    }

    /// A cube array access's coordinates as the host takes them: `cs[2]`,
    /// the face plus 8 × the cube's index (the slice the code rounded),
    /// becomes the direction and the cube's index (none for a level query).
    fn cube_array_coords(&mut self, cs: &mut [V], level_query: bool) {
        let c = self.cur;
        let (eighth, eight) = (self.s.m.f32(0.125f32.to_bits()), self.s.m.f32(8.0f32.to_bits()));
        let cube = self.s.m.bin(c, Bin::Mul, cs[2], eighth);
        let cube = self.unary(27, cube); // round toward -inf
        let base = self.s.m.bin(c, Bin::Mul, cube, eight);
        let face = self.s.m.bin(c, Bin::Sub, cs[2], base);
        let dir = self.cube_direction(cs[0], cs[1], face);
        cs[..3].copy_from_slice(&dir);
        cs[3] = if level_query { self.s.m.undef(self.s.t.f32) } else { cube };
    }

    /// Whether the descriptor `src` of a 2D-array image access is a cube
    /// array's. The console compiler writes every access of a
    /// `TextureCubeArray` (samples, gathers, level queries, sizes) as one of
    /// a 2D array (`dim:SQ_RSRC_IMG_2D_ARRAY`) with the face coordinates
    /// (`v_cubesc`/`v_cubetc` over `|v_cubema|`, plus 1.5) and the face
    /// `v_cubeid` plus 8 × the rounded slice; the descriptor is a cube's
    /// (checked against its compiler, GDK 2610, for every such method). Its
    /// `TextureCube` accesses are cube ones (`dim:SQ_RSRC_IMG_CUBE`) with the
    /// bare face, so a cube array is never read through those.
    ///
    /// A descriptor is a cube array's when the compiler's notes say so for
    /// the load it comes from ([`with_view_kinds`]), or when some 2D-array
    /// access through it takes an address the face makes (`v_cubeid`, alone
    /// or plus 8 × something); a note of another kind says it is not.
    fn cube_array(&mut self, src: &Source) -> bool {
        if !cube_arrays_on() {
            return false;
        }
        if self.cube_arrays.is_none() {
            self.cube_arrays = Some(self.find_cube_arrays());
        }
        let set = self.cube_arrays.as_ref().expect("just made");
        src.leaves().iter().any(|l| matches!(l, Source::Loaded { load, .. } if set.contains(load)))
    }

    fn find_cube_arrays(&self) -> HashSet<Site> {
        let p = self.x.p;
        let kinds = VIEW_KINDS.with_borrow(Clone::clone);
        let mut defs: HashMap<Value, &Inst> = HashMap::new();
        let mut noted: HashMap<Site, u8> = HashMap::new();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    defs.insert(v, inst);
                }
                if inst.name().starts_with("s_load_dword")
                    && let Some(&(_, kind)) = kinds.iter().find(|k| k.0 as usize == inst.machine.offset)
                {
                    noted.insert((b, i), kind);
                }
            }
        }
        let mut found: HashSet<Site> =
            noted.iter().filter(|(_, k)| **k == crate::native::KIND_TEXTURE_CUBE_ARRAY).map(|(s, _)| *s).collect();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let Fields::Image { dim: 5, addr, a16: false, .. } = &inst.fields else {
                    continue;
                };
                let face = addr.iter().any(|a| match *a {
                    Operand::Vector { reg, dwords } => (0..dwords)
                        .filter_map(|k| inst.read(Reg::V(reg + k)))
                        .any(|v| cube_face(&defs, v, 0)),
                    _ => false,
                });
                if !face {
                    continue;
                }
                if let Some(src) = self.descriptors.get(&((b, i), false)) {
                    for leaf in src.leaves() {
                        if let Source::Loaded { load, .. } = leaf {
                            found.insert(*load);
                        }
                    }
                }
            }
        }
        found.retain(|s| noted.get(s).is_none_or(|&k| k == crate::native::KIND_TEXTURE_CUBE_ARRAY));
        found
    }

    /// The direction a cube sample's face coordinates stand for: the
    /// console takes s and t in [1, 2] (`v_cubesc`/`v_cubetc` over
    /// `|v_cubema|`, plus 1.5) and the face id (`v_cubeid`), which the
    /// host's cube sampling turns back into the same texel. A cube array's
    /// face operand adds 8 × the slice ([`Lower::cube_array`]); the caller
    /// takes that apart first.
    pub(super) fn cube_direction(&mut self, s: V, t: V, face: V) -> [V; 3] {
        let c = self.cur;
        let k = |l: &mut Self, v: f32| l.s.m.f32(v.to_bits());
        let (two, three) = (k(self, 2.0), k(self, 3.0));
        let u = self.s.m.bin(c, Bin::Mul, s, two);
        let u = self.s.m.bin(c, Bin::Sub, u, three);
        let v = self.s.m.bin(c, Bin::Mul, t, two);
        let v = self.s.m.bin(c, Bin::Sub, v, three);
        let z = self.s.m.f32(0x8000_0000);
        let (nu, nv) = (
            self.s.m.bin(c, Bin::Sub, z, u),
            self.s.m.bin(c, Bin::Sub, z, v),
        );
        let (one, mone) = (k(self, 1.0), k(self, -1.0));
        let f = self.s.m.cast(c, Cast::FpToUi, face, self.s.t.i32);
        // Per face +x, -x, +y, -y, +z, -z.
        let table = [
            [one, mone, u, u, u, nu],
            [nv, nv, one, mone, nv, nv],
            [nu, u, v, nv, one, mone],
        ];
        table.map(|row| {
            let mut r = row[0];
            for (n, &x) in row.iter().enumerate().skip(1) {
                let kn = self.s.m.i32(n as u32);
                let is = self.s.m.cmp(c, pred::EQ, f, kn);
                r = self.s.m.select(c, is, x, r);
            }
            r
        })
    }
}
