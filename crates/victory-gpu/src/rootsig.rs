//! Root signatures of our own shaders, made here rather than taken from the
//! compiled shader. Under Wine `D3DCompile` is vkd3d-shader's compiler,
//! which ignores `[RootSignature]` and embeds none, so `CreateRootSignature`
//! on the shader's bytes fails there. The flags are those a version 1.1 root
//! signature string gets by default, so the result is what the string in
//! the shader describes.

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

/// One root parameter, as a root signature string names it.
#[derive(Clone, Copy)]
pub(crate) enum Param {
    /// `RootConstants(num32BitConstants=count, b<register>)`.
    Constants { register: u32, count: u32 },
    /// `UAV(u<register>)`: a root descriptor.
    Uav(u32),
    /// `SRV(t<register>)`: a root descriptor.
    Srv(u32),
    /// `DescriptorTable(SRV(t<register>, numDescriptors=count))`.
    SrvTable { register: u32, count: u32, visibility: D3D12_SHADER_VISIBILITY },
    /// `DescriptorTable(UAV(u<register>, numDescriptors=count))`.
    UavTable { register: u32, count: u32 },
    /// `StaticSampler(s<register>, ...)`: no parameter, a static sampler.
    Sampler(Sampler),
    /// `RootFlags(...)`: no parameter, the root signature's flags.
    Flags(D3D12_ROOT_SIGNATURE_FLAGS),
}

/// A static sampler as a root signature string gives it: what the string
/// does not say takes the defaults of the string's grammar (anisotropic,
/// wrap, a bias of 0, anisotropy 16, less-equal, opaque white, the whole
/// level range).
#[derive(Clone, Copy)]
pub(crate) struct Sampler {
    pub(crate) register: u32,
    pub(crate) filter: D3D12_FILTER,
    pub(crate) address: [D3D12_TEXTURE_ADDRESS_MODE; 3],
    pub(crate) visibility: D3D12_SHADER_VISIBILITY,
}

impl Sampler {
    fn at(register: u32) -> Sampler {
        Sampler {
            register,
            filter: D3D12_FILTER_ANISOTROPIC,
            address: [D3D12_TEXTURE_ADDRESS_MODE_WRAP; 3],
            visibility: D3D12_SHADER_VISIBILITY_ALL,
        }
    }

    fn desc(&self) -> D3D12_STATIC_SAMPLER_DESC {
        D3D12_STATIC_SAMPLER_DESC {
            Filter: self.filter,
            AddressU: self.address[0],
            AddressV: self.address[1],
            AddressW: self.address[2],
            MipLODBias: 0.0,
            MaxAnisotropy: 16,
            ComparisonFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_WHITE,
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
            ShaderRegister: self.register,
            RegisterSpace: 0,
            ShaderVisibility: self.visibility,
        }
    }
}

/// The root signature of `params` (with the static samplers and flags among
/// them).
pub(crate) fn make(device: &ID3D12Device, params: &[Param], what: &str) -> windows::core::Result<ID3D12RootSignature> {
    let samplers: Vec<D3D12_STATIC_SAMPLER_DESC> =
        params.iter().filter_map(|p| if let Param::Sampler(s) = p { Some(s.desc()) } else { None }).collect();
    let flags = params
        .iter()
        .fold(D3D12_ROOT_SIGNATURE_FLAG_NONE, |all, p| if let Param::Flags(f) = *p { all | f } else { all });
    let params: Vec<Param> = params.iter().copied().filter(|p| !matches!(p, Param::Sampler(_) | Param::Flags(_))).collect();
    let params = &params[..];
    // The ranges first: the parameters point into them.
    let ranges: Vec<D3D12_DESCRIPTOR_RANGE1> = params
        .iter()
        .map(|p| {
            let (kind, register, count, flags) = match *p {
                Param::SrvTable { register, count, .. } => (
                    D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                    register,
                    count,
                    D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                ),
                Param::UavTable { register, count } => {
                    (D3D12_DESCRIPTOR_RANGE_TYPE_UAV, register, count, D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE)
                }
                _ => (D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, 0, D3D12_DESCRIPTOR_RANGE_FLAG_NONE),
            };
            D3D12_DESCRIPTOR_RANGE1 {
                RangeType: kind,
                NumDescriptors: count,
                BaseShaderRegister: register,
                RegisterSpace: 0,
                Flags: flags,
                OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
            }
        })
        .collect();
    let built: Vec<D3D12_ROOT_PARAMETER1> = params
        .iter()
        .zip(&ranges)
        .map(|(p, range)| match *p {
            Param::Constants { register, count } => D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: register, RegisterSpace: 0, Num32BitValues: count },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            Param::Uav(register) => D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: register,
                        RegisterSpace: 0,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            Param::Srv(register) => D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: register,
                        RegisterSpace: 0,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            Param::SrvTable { .. } | Param::UavTable { .. } => D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: range },
                },
                ShaderVisibility: match *p {
                    Param::SrvTable { visibility, .. } => visibility,
                    _ => D3D12_SHADER_VISIBILITY_ALL,
                },
            },
            Param::Sampler(_) | Param::Flags(_) => unreachable!("taken out above"),
        })
        .collect();
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: built.len() as u32,
                pParameters: built.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: if samplers.is_empty() { std::ptr::null() } else { samplers.as_ptr() },
                Flags: flags,
            },
        },
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut error: Option<ID3DBlob> = None;
    // SAFETY: `desc` points at the live `built`, `ranges` and `samplers`; the blobs are
    // read in full before they are released.
    unsafe {
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(error.GetBufferPointer().cast::<u8>(), error.GetBufferSize());
                tracing::warn!("{what} root signature: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

/// The parameters a root signature string of ours describes: the subset
/// our passes write (`RootConstants(num32BitConstants=N, bR)`, `SRV(tR)`,
/// `UAV(uR)`, `DescriptorTable(SRV(tR[, numDescriptors=N])[, visibility=V])`
/// and the same with `UAV` (visibility all only), `StaticSampler(sR[,
/// filter=F][, addressU/V/W=A][, visibility=V])` and
/// `RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT)`). `None` for anything
/// else, rather than a root signature that says less than the string.
pub(crate) fn parse(rs: &str) -> Option<Vec<Param>> {
    let inside = |s: &str, name: &str| -> Option<String> {
        let s = s.trim();
        let rest = s.strip_prefix(name)?.trim_start().strip_prefix('(')?.strip_suffix(')')?;
        Some(rest.to_owned())
    };
    let register = |s: &str, prefix: char| -> Option<u32> { s.trim().strip_prefix(prefix)?.parse().ok() };
    let pair = |field: &str| -> Option<(String, String)> {
        let (key, value) = field.split_once('=')?;
        Some((key.trim().to_owned(), value.trim().to_owned()))
    };
    // `tR[, numDescriptors=N]` (also `uR`).
    let range = |args: &str, prefix: char| -> Option<(u32, u32)> {
        let fields = split_top(args)?;
        let reg = register(fields.first()?, prefix)?;
        let mut count = 1;
        for field in &fields[1..] {
            let (key, value) = pair(field)?;
            if key != "numDescriptors" {
                return None;
            }
            count = value.parse().ok()?;
        }
        Some((reg, count))
    };
    split_top(rs)?
        .into_iter()
        .map(|part| {
            if let Some(args) = inside(part, "RootConstants") {
                let (count, reg) = args.split_once(',')?;
                let count = count.trim().strip_prefix("num32BitConstants")?.trim_start().strip_prefix('=')?;
                Some(Param::Constants { register: register(reg, 'b')?, count: count.trim().parse().ok()? })
            } else if let Some(args) = inside(part, "DescriptorTable") {
                let fields = split_top(&args)?;
                let mut visibility = D3D12_SHADER_VISIBILITY_ALL;
                for field in &fields[1..] {
                    let (key, value) = pair(field)?;
                    if key != "visibility" {
                        return None;
                    }
                    visibility = shader_visibility(&value)?;
                }
                let first = fields.first()?;
                if let Some(srv) = inside(first, "SRV") {
                    let (register, count) = range(&srv, 't')?;
                    Some(Param::SrvTable { register, count, visibility })
                } else {
                    let (register, count) = range(&inside(first, "UAV")?, 'u')?;
                    (visibility == D3D12_SHADER_VISIBILITY_ALL).then_some(Param::UavTable { register, count })
                }
            } else if let Some(args) = inside(part, "StaticSampler") {
                let fields = split_top(&args)?;
                let mut sampler = Sampler::at(register(fields.first()?, 's')?);
                for field in &fields[1..] {
                    let (key, value) = pair(field)?;
                    match key.as_str() {
                        "filter" => sampler.filter = filter(&value)?,
                        "addressU" => sampler.address[0] = address(&value)?,
                        "addressV" => sampler.address[1] = address(&value)?,
                        "addressW" => sampler.address[2] = address(&value)?,
                        "visibility" => sampler.visibility = shader_visibility(&value)?,
                        _ => return None,
                    }
                }
                Some(Param::Sampler(sampler))
            } else if let Some(args) = inside(part, "RootFlags") {
                let mut flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;
                for flag in args.split('|') {
                    flags |= match flag.trim() {
                        "0" => D3D12_ROOT_SIGNATURE_FLAG_NONE,
                        "ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT" => D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
                        _ => return None,
                    };
                }
                Some(Param::Flags(flags))
            } else if let Some(args) = inside(part, "SRV") {
                Some(Param::Srv(register(&args, 't')?))
            } else {
                Some(Param::Uav(register(&inside(part, "UAV")?, 'u')?))
            }
        })
        .collect()
}

/// `text` split at the commas outside parentheses; `None` if they do not
/// balance.
fn split_top(text: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0u32, 0);
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    parts.push(&text[start..]);
    Some(parts)
}

fn shader_visibility(name: &str) -> Option<D3D12_SHADER_VISIBILITY> {
    Some(match name {
        "SHADER_VISIBILITY_ALL" => D3D12_SHADER_VISIBILITY_ALL,
        "SHADER_VISIBILITY_VERTEX" => D3D12_SHADER_VISIBILITY_VERTEX,
        "SHADER_VISIBILITY_HULL" => D3D12_SHADER_VISIBILITY_HULL,
        "SHADER_VISIBILITY_DOMAIN" => D3D12_SHADER_VISIBILITY_DOMAIN,
        "SHADER_VISIBILITY_GEOMETRY" => D3D12_SHADER_VISIBILITY_GEOMETRY,
        "SHADER_VISIBILITY_PIXEL" => D3D12_SHADER_VISIBILITY_PIXEL,
        _ => return None,
    })
}

fn filter(name: &str) -> Option<D3D12_FILTER> {
    Some(match name {
        "FILTER_MIN_MAG_MIP_POINT" => D3D12_FILTER_MIN_MAG_MIP_POINT,
        "FILTER_MIN_MAG_POINT_MIP_LINEAR" => D3D12_FILTER_MIN_MAG_POINT_MIP_LINEAR,
        "FILTER_MIN_MAG_LINEAR_MIP_POINT" => D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT,
        "FILTER_MIN_MAG_MIP_LINEAR" => D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        "FILTER_ANISOTROPIC" => D3D12_FILTER_ANISOTROPIC,
        _ => return None,
    })
}

fn address(name: &str) -> Option<D3D12_TEXTURE_ADDRESS_MODE> {
    Some(match name {
        "TEXTURE_ADDRESS_WRAP" => D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        "TEXTURE_ADDRESS_MIRROR" => D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
        "TEXTURE_ADDRESS_CLAMP" => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        "TEXTURE_ADDRESS_BORDER" => D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        _ => return None,
    })
}

/// [`make`] of what the root signature string `rs` describes ([`parse`]).
pub(crate) fn from_rs(device: &ID3D12Device, rs: &str, what: &str) -> windows::core::Result<ID3D12RootSignature> {
    let Some(params) = parse(rs) else {
        tracing::warn!("{what} root signature: {rs:?} is not a string this layer reads");
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG));
    };
    make(device, &params, what)
}

/// [`from_rs`] of the `#define RS "..."` line of an HLSL source of ours.
pub(crate) fn of_source(device: &ID3D12Device, source: &str, what: &str) -> windows::core::Result<ID3D12RootSignature> {
    of_define(device, source, "RS", what)
}

/// [`from_rs`] of the `#define <name> "..."` line of an HLSL source of ours
/// (a source with several root signatures names them apart).
pub(crate) fn of_define(device: &ID3D12Device, source: &str, name: &str, what: &str) -> windows::core::Result<ID3D12RootSignature> {
    match define_of(source, name) {
        Some(rs) => from_rs(device, rs, what),
        None => {
            tracing::warn!("{what} root signature: no `#define {name}` in its source");
            Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))
        }
    }
}

/// What the source's `#define RS "..."` line describes, if it is there and
/// a string [`parse`] reads.
#[cfg(test)]
pub(crate) fn parse_source(source: &str) -> Option<Vec<Param>> {
    parse(rs_of(source)?)
}

/// The string of the source's `#define RS "..."` line.
#[cfg(test)]
fn rs_of(source: &str) -> Option<&str> {
    define_of(source, "RS")
}

/// The string of the source's `#define <name> "..."` line.
fn define_of<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    source.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("#define ")?.trim_start().strip_prefix(name)?;
        // (`RS` is not `RS_EXT`.)
        rest.starts_with([' ', '\t']).then_some(())?;
        rest.trim().strip_prefix('"')?.strip_suffix('"')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn describe(params: &[Param]) -> Vec<String> {
        params
            .iter()
            .map(|p| match *p {
                Param::Constants { register, count } => format!("c b{register} x{count}"),
                Param::Uav(r) => format!("uav u{r}"),
                Param::Srv(r) => format!("srv t{r}"),
                Param::SrvTable { register, count, visibility } => {
                    format!("srv-table t{register} x{count} vis{}", visibility.0)
                }
                Param::UavTable { register, count } => format!("uav-table u{register} x{count}"),
                Param::Sampler(s) => format!(
                    "sampler s{} f{} a{}{}{} vis{}",
                    s.register, s.filter.0, s.address[0].0, s.address[1].0, s.address[2].0, s.visibility.0
                ),
                Param::Flags(f) => format!("flags {}", f.0),
            })
            .collect()
    }

    #[test]
    fn our_root_signature_strings_parse_as_they_read() {
        let exposure = "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0)), DescriptorTable(SRV(t1)), UAV(u0), UAV(u1), UAV(u2)";
        assert_eq!(
            describe(&parse(exposure).unwrap()),
            ["c b0 x4", "srv-table t0 x1 vis0", "srv-table t1 x1 vis0", "uav u0", "uav u1", "uav u2"]
        );
        let lux = "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u3)), UAV(u0)";
        assert_eq!(describe(&parse(lux).unwrap()), ["c b0 x4", "srv-table t0 x1 vis0", "uav-table u3 x1", "uav u0"]);
        assert_eq!(describe(&parse("RootConstants(num32BitConstants = 1, b0)").unwrap()), ["c b0 x1"]);
        let compare = "RootConstants(num32BitConstants=6, b0), SRV(t0), UAV(u0), UAV(u1)";
        assert_eq!(describe(&parse(compare).unwrap()), ["c b0 x6", "srv t0", "uav u0", "uav u1"]);
        assert_eq!(
            describe(&parse("DescriptorTable(SRV(t2, numDescriptors=8))").unwrap()),
            ["srv-table t2 x8 vis0"]
        );
    }

    #[test]
    fn a_sources_rs_line_is_found() {
        let source = "\n#define RS \"RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)\"\ncbuffer Part : register(b0) {};\n";
        assert_eq!(rs_of(source), Some("RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"));
        assert_eq!(rs_of("[numthreads(1, 1, 1)] void main() {}"), None);
    }

    #[test]
    fn samplers_flags_and_table_visibility_parse() {
        // The overlay's painter.
        let paint = "RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0), visibility=SHADER_VISIBILITY_PIXEL), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, visibility=SHADER_VISIBILITY_PIXEL)";
        let (lin, clamp, wrap) = (D3D12_FILTER_MIN_MAG_MIP_LINEAR.0, D3D12_TEXTURE_ADDRESS_MODE_CLAMP.0, D3D12_TEXTURE_ADDRESS_MODE_WRAP.0);
        assert_eq!(
            describe(&parse(paint).unwrap()),
            [
                format!("flags {}", D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT.0),
                "c b0 x4".to_owned(),
                format!("srv-table t0 x1 vis{}", D3D12_SHADER_VISIBILITY_PIXEL.0),
                format!("sampler s0 f{lin} a{clamp}{clamp}{wrap} vis{}", D3D12_SHADER_VISIBILITY_PIXEL.0),
            ]
        );
        // The indirect light stand-in's: a sampler with spaces around `=`.
        let ambient = "UAV(u4), DescriptorTable(SRV(t1)), StaticSampler(s0, filter = FILTER_MIN_MAG_MIP_LINEAR)";
        assert_eq!(
            describe(&parse(ambient).unwrap()),
            ["uav u4".to_owned(), "srv-table t1 x1 vis0".to_owned(), format!("sampler s0 f{lin} a{wrap}{wrap}{wrap} vis0")]
        );
        assert_eq!(describe(&parse("StaticSampler(s0)").unwrap()).len(), 1);
    }

    #[test]
    fn a_named_define_is_found_and_not_a_longer_one() {
        let source = "#define RS_EXT \"UAV(u5)\"\n#define RS \"UAV(u0)\"\n";
        assert_eq!(define_of(source, "RS"), Some("UAV(u0)"));
        assert_eq!(define_of(source, "RS_EXT"), Some("UAV(u5)"));
        assert_eq!(define_of(source, "RS_E"), None);
    }

    #[test]
    fn strings_it_does_not_read_are_refused() {
        // Spaces, CBVs, filters and flags it does not know: not guessed.
        assert!(parse("RootFlags(DENY_VERTEX_SHADER_ROOT_ACCESS), UAV(u0)").is_none());
        assert!(parse("StaticSampler(s0, comparisonFunc=COMPARISON_LESS)").is_none());
        assert!(parse("StaticSampler(s0, filter=FILTER_COMPARISON_MIN_MAG_MIP_LINEAR)").is_none());
        assert!(parse("DescriptorTable(UAV(u0), visibility=SHADER_VISIBILITY_PIXEL)").is_none());
        assert!(parse("UAV(u0, space=1)").is_none());
        assert!(parse("CBV(b0)").is_none());
        assert!(parse("UAV(u0").is_none());
    }
}
