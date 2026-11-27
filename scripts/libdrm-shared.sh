#!/usr/bin/env bash
# Makes ~/.local/share/victory/libdrm-shared: a copy of the system's libdrm_amdgpu whose
# amdgpu_create_bo_from_user_mem asks USERPTR without ANONONLY (flags 0xe -> 0xc), so that
# RADV can give the card pages of a file: Wine's sections are files, and the title's memory
# views are sections. The kernel takes it (REGISTER stays set). Only the game loads it
# (play-linux.sh --shared-views puts it on LD_LIBRARY_PATH). Run again after a libdrm update.
set -euo pipefail
src=$(readlink -f /usr/lib/libdrm_amdgpu.so.1)
out="$HOME/.local/share/victory/libdrm-shared"
mkdir -p "$out"
cp "$src" "$out/"
dst="$out/$(basename "$src")"
ln -sf "$(basename "$src")" "$out/libdrm_amdgpu.so.1"
python3 - "$dst" <<'PY'
import struct, subprocess, sys
path = sys.argv[1]
syms = subprocess.check_output(["nm", "-D", path], text=True)
fn = next(int(l.split()[0], 16) for l in syms.splitlines() if l.endswith(" amdgpu_create_bo_from_user_mem"))
data = bytearray(open(path, "rb").read())
# The function's file offset: through the LOAD segment that holds it.
hdr = subprocess.check_output(["readelf", "-lW", path], text=True)
for l in hdr.splitlines():
    p = l.split()
    if p and p[0] == "LOAD":
        off, va, size = int(p[1], 16), int(p[2], 16), int(p[4], 16)
        if va <= fn < va + size:
            at = fn - va + off
            break
# movl $0xe, disp8(%rsp): c7 44 24 XX 0e 00 00 00 (the args.flags store).
window = data[at:at + 0x100]
hits = [i for i in range(len(window) - 8) if window[i:i + 3] == b"\xc7\x44\x24" and window[i + 4:i + 8] == b"\x0e\x00\x00\x00"]
if len(hits) != 1:
    sys.exit(f"flags store not found once in amdgpu_create_bo_from_user_mem ({len(hits)}): not patched")
data[at + hits[0] + 4] = 0x0c
open(path, "wb").write(data)
print(f"patched {path}: USERPTR flags 0xe -> 0xc at {at + hits[0] + 4:#x}")
PY
