#!/usr/bin/env bash
# Fetches Microsoft's HLSL compiler (d3dcompiler_47.dll, x64, of the Windows 11 SDK) for running
# under Wine/Proton, and puts it beside victory.exe (or in DIR).
#
#   D3DCOMPILER_ACCEPT_LICENSE=1 scripts/d3dcompiler-linux.sh [DIR]
#
# Why: Wine's own d3dcompiler_47 is vkd3d-shader's, which refuses most of the layer's compute
# passes (stores to indexed groupshared memory, among others). The one `winetricks
# d3dcompiler_47` installs is the Windows 8.1 SDK's (6.3.9600), which has no shader model 5.1
# (cs_5_1, every pass of ours): only a Windows 10 or later SDK's builds them all, root signatures
# embedded included. scripts/play-linux.sh loads the one beside victory.exe.
#
# Where from: Microsoft's Visual Studio channel manifest (what xwin reads), its package
# Win11SDK_10.0.26100, the MSI "Windows SDK for Windows Store Apps Tools" and the cabinets it
# names, each checked against the manifest's SHA-256. The DLL is picked by its version
# information (x64, OriginalFilename d3dcompiler_47.dll). D3DCOMPILER_ACCEPT_LICENSE=1 accepts the
# Windows SDK's licence for it. Needs curl, python3, strings and 7z (or bsdtar).
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
dir="${1:-$root/target/x86_64-pc-windows-msvc/diag}"
: "${D3DCOMPILER_ACCEPT_LICENSE:?set D3DCOMPILER_ACCEPT_LICENSE=1 to accept the Windows SDK licence for d3dcompiler_47.dll}"
for tool in curl python3 strings; do
    command -v "$tool" >/dev/null || { echo "$tool is missing" >&2; exit 1; }
done
if command -v 7z >/dev/null; then extract=(7z e -y); elif command -v bsdtar >/dev/null; then extract=(bsdtar -xf); else
    echo "7z or bsdtar is missing (to open the SDK's cabinets)" >&2; exit 1
fi
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$dir"
curl -fsSL -o "$work/channel.json" https://aka.ms/vs/17/release/channel
python3 -I - "$work" "$dir" "${extract[@]}" <<'EOF'
import hashlib, json, os, re, shutil, subprocess, sys, urllib.request

work, out, extract = sys.argv[1], sys.argv[2], sys.argv[3:]
channel = json.load(open(os.path.join(work, "channel.json")))
url = next(i["payloads"][0]["url"] for i in channel["channelItems"]
           if i.get("type") == "Manifest" and i["id"] == "Microsoft.VisualStudio.Manifests.VisualStudio")
manifest = json.load(urllib.request.urlopen(url))
package = next(p for p in manifest["packages"] if p["id"] == "Win11SDK_10.0.26100")
payloads = {pl["fileName"].split("/")[-1]: pl for pl in package["payloads"]}

def fetch(name):
    pl = payloads[name]
    path = os.path.join(work, re.sub(r"\W", "_", name))
    data = urllib.request.urlopen(pl["url"]).read()
    if hashlib.sha256(data).hexdigest().lower() != pl["sha256"].lower():
        sys.exit(f"{name}: not the bytes the manifest names")
    open(path, "wb").write(data)
    return path

msi = fetch("Windows SDK for Windows Store Apps Tools-x86_en-us.msi")
strings = subprocess.run(["strings", "-n", "6", msi], capture_output=True, text=True).stdout
files = os.path.join(work, "files")
os.makedirs(files)
for cab in sorted(set(re.findall(r"[0-9a-f]{32}\.cab", strings))):
    if cab in payloads:
        path = fetch(cab)
        tool = extract + (["-o" + files, path] if extract[0] == "7z" else [path, "-C", files])
        subprocess.run(tool, capture_output=True, check=True)
        os.remove(path)

def is_it(data):
    if data[:2] != b"MZ":
        return False
    pe = int.from_bytes(data[0x3C:0x40], "little")
    if int.from_bytes(data[pe + 4:pe + 6], "little") != 0x8664:
        return False
    # The version information's OriginalFilename, then (after padding) its value.
    at = data.find("OriginalFilename".encode("utf-16le"))
    value = data[at + 32:at + 32 + 64].decode("utf-16le", "ignore").replace("\0", "")
    return at >= 0 and value.lower().startswith("d3dcompiler_47.dll")

for name in sorted(os.listdir(files)):
    data = open(os.path.join(files, name), "rb").read()
    if is_it(data):
        shutil.copyfile(os.path.join(files, name), os.path.join(out, "d3dcompiler_47.dll"))
        print("d3dcompiler_47.dll (Windows SDK 10.0.26100, x64) ->", out)
        break
else:
    sys.exit("no x64 d3dcompiler_47.dll in that SDK package")
EOF
