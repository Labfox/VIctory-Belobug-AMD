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
}

/// The root signature of `params`, without static samplers.
pub(crate) fn make(device: &ID3D12Device, params: &[Param], what: &str) -> windows::core::Result<ID3D12RootSignature> {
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
        })
        .collect();
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: built.len() as u32,
                pParameters: built.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut error: Option<ID3DBlob> = None;
    // SAFETY: `desc` points at the live `built` and `ranges`; the blobs are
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
/// `UAV(uR)`, `DescriptorTable(SRV(tR[, numDescriptors=N]))` and the same
/// with `UAV`), with the default visibility. `None` for anything else,
/// rather than a root signature that says less than the string.
pub(crate) fn parse(rs: &str) -> Option<Vec<Param>> {
    // Split at the commas outside parentheses.
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0u32, 0);
    for (i, c) in rs.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                parts.push(&rs[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&rs[start..]);
    let inside = |s: &str, name: &str| -> Option<String> {
        let s = s.trim();
        let rest = s.strip_prefix(name)?.trim_start().strip_prefix('(')?.strip_suffix(')')?;
        Some(rest.to_owned())
    };
    let register = |s: &str, prefix: char| -> Option<u32> { s.trim().strip_prefix(prefix)?.parse().ok() };
    // `tR[, numDescriptors=N]` (also `uR`).
    let range = |args: &str, prefix: char| -> Option<(u32, u32)> {
        let mut fields = args.split(',');
        let reg = register(fields.next()?, prefix)?;
        let mut count = 1;
        for field in fields {
            let (key, value) = field.split_once('=')?;
            if key.trim() != "numDescriptors" {
                return None;
            }
            count = value.trim().parse().ok()?;
        }
        Some((reg, count))
    };
    parts
        .into_iter()
        .map(|part| {
            if let Some(args) = inside(part, "RootConstants") {
                let (count, reg) = args.split_once(',')?;
                let count = count.trim().strip_prefix("num32BitConstants")?.trim_start().strip_prefix('=')?;
                Some(Param::Constants { register: register(reg, 'b')?, count: count.trim().parse().ok()? })
            } else if let Some(args) = inside(part, "DescriptorTable") {
                if let Some(srv) = inside(&args, "SRV") {
                    let (register, count) = range(&srv, 't')?;
                    Some(Param::SrvTable { register, count, visibility: D3D12_SHADER_VISIBILITY_ALL })
                } else {
                    let (register, count) = range(&inside(&args, "UAV")?, 'u')?;
                    Some(Param::UavTable { register, count })
                }
            } else if let Some(args) = inside(part, "SRV") {
                Some(Param::Srv(register(&args, 't')?))
            } else {
                Some(Param::Uav(register(&inside(part, "UAV")?, 'u')?))
            }
        })
        .collect()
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
    match rs_of(source) {
        Some(rs) => from_rs(device, rs, what),
        None => {
            tracing::warn!("{what} root signature: no `#define RS` in its source");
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
fn rs_of(source: &str) -> Option<&str> {
    source.lines().find_map(|line| line.trim().strip_prefix("#define RS ")?.trim().strip_prefix('"')?.strip_suffix('"'))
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
    fn strings_it_does_not_read_are_refused() {
        // Static samplers, flags, spaces, CBVs: not ours, so not guessed.
        assert!(parse("RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), UAV(u0)").is_none());
        assert!(parse("StaticSampler(s0)").is_none());
        assert!(parse("UAV(u0, space=1)").is_none());
        assert!(parse("CBV(b0)").is_none());
        assert!(parse("UAV(u0").is_none());
    }
}
