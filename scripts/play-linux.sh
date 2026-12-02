#!/usr/bin/env bash
# Starts the title on Linux under Proton, with the settings of scripts/play.ps1.
#   scripts/play-linux.sh --exe <path of your own copy's executable> [options]
# --safe         without the newer, faster ways (the first thing to try when something is wrong)
# --ray-tracing  the title's own ray-traced indirect light
# --low-memory   for 16 GB PCs and integrated GPUs: Series S profile, the residency budgets
#                (VICTORY_RESIDENCY=1) and smaller card buffers, after codec-d/cool_fox's 4 GB profile;
#                title memory in place where it is private memory (VICTORY_INPLACE=1, which the
#                in-place probe shows reads and writes on RADV under vkd3d-proton), and windows of
#                title memory on a 256 KiB grid with tails (on the Vega: 1.3 GB of title memory
#                under them at the first world frames instead of 2.3, and the load got further)
# --shared-views  the card uses the title's views of memory in place (renderer port #1), through
#                a copy of libdrm_amdgpu whose USERPTR also takes pages of a file (without
#                ANONONLY; Wine's sections are files): ~/.local/share/victory/libdrm-shared, made
#                by scripts/libdrm-shared.sh. Checked at the start; off again if it does not hold.
# --build B      target/x86_64-pc-windows-msvc/B (diag, the default, or release); scripts/build-linux.sh makes it
# Anything after `--` is passed as KEY=VALUE settings: -- VICTORY_PANEL=1
#
# RAM: the title runs under a memory cap of its own (systemd-run --user --scope): what is
# available at the start less KEEP_FREE_MB (2048), at least 2048 MiB, with 2 GiB of swap, so
# that when memory runs out the kernel ends the title, not the desktop's programs (on the
# Vega 7 the card's memory is the PC's). RAM_CAP=0: no cap. After lobomfz/VIctory-xmem run.sh.
#
# Proton: $PROTON_DIR, else the newest GE-Proton under ~/.local/share/Steam/compatibilitytools.d
# (`umu-run` with PROTONPATH=GE-Proton downloads one). Prefix: $WINEPREFIX, else
# ~/.local/share/victory/prefix, made by umu-run or Proton on first use.
#
# The D3D12 and DXGI DLLs must be Proton's (vkd3d-proton, DXVK), not Wine's built-in ones,
# which are vkd3d: no mesh shaders, no SM 6.6. Proton's own launcher sets that; Proton's
# `wine`, run directly as here, needs WINEDLLOVERRIDES.
#
# The HLSL compiler should be Microsoft's d3dcompiler_47 of a Windows 10 or later SDK: Wine's
# own (vkd3d-shader) refuses most of the layer's compute passes (stores to indexed groupshared
# memory, isnan, GetDimensions on RW textures), and the one `winetricks d3dcompiler_47` installs
# (the Windows 8.1 SDK's, 6.3.9600) has no shader model 5.1. scripts/d3dcompiler-linux.sh puts
# one beside victory.exe; it is loaded from there or from the prefix's system32.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"

exe="" safe=0 rt=0 low=0 shared=0 build=diag more=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --exe) exe="$2"; shift 2 ;;
        --safe) safe=1; shift ;;
        --ray-tracing) rt=1; shift ;;
        --low-memory) low=1; shift ;;
        --shared-views) shared=1; shift ;;
        --build) build="$2"; shift 2 ;;
        --) shift; more=("$@"); break ;;
        -h|--help) sed -n '2,23p' "$0"; exit 0 ;;
        *) echo "unknown option $1 (--help)" >&2; exit 1 ;;
    esac
done
[[ -n "$exe" ]] || { echo "--exe <path of your copy's executable> is needed" >&2; exit 1; }
[[ -f "$exe" ]] || { echo "No $exe." >&2; exit 1; }
victory="$root/target/x86_64-pc-windows-msvc/$build/victory.exe"
[[ -f "$victory" ]] || { echo "No $victory. Build it first: scripts/build-linux.sh" >&2; exit 1; }

proton="${PROTON_DIR:-$(ls -d "$HOME"/.local/share/Steam/compatibilitytools.d/GE-Proton* 2>/dev/null | sort -V | tail -1)}"
wine="$proton/files/bin/wine"
[[ -x "$wine" ]] || { echo "No Proton found. Get one: GAMEID=umu-0 PROTONPATH=GE-Proton umu-run wineboot -u" >&2; exit 1; }
export WINEPREFIX="${WINEPREFIX:-$HOME/.local/share/victory/prefix}"
[[ -d "$WINEPREFIX/drive_c" ]] || { echo "No prefix at $WINEPREFIX. Make it: GAMEID=umu-0 WINEPREFIX=$WINEPREFIX PROTONPATH=GE-Proton umu-run wineboot -u" >&2; exit 1; }

# Microsoft's HLSL compiler if it is there, of a Windows 10 or later SDK (Wine's own DLLs say
# "Wine builtin DLL" or "Wine placeholder DLL" in their first bytes; the 8.1 SDK's is 6.3).
native_compiler() {
    [[ -f "$1" ]] && ! head -c 128 "$1" | grep -aqE 'Wine (builtin|placeholder) DLL' || return 1
    command -v strings >/dev/null || return 0
    local version
    version="$(strings -el "$1" | grep -A1 '^FileVersion$' | tail -1)"
    [[ "${version%%.*}" =~ ^[0-9]+$ ]] && (( ${version%%.*} >= 10 ))
}
compiler=""
if native_compiler "$(dirname "$victory")/d3dcompiler_47.dll" || native_compiler "$WINEPREFIX/drive_c/windows/system32/d3dcompiler_47.dll"; then
    compiler=";d3dcompiler_47=n"
else
    echo "No HLSL compiler of a Windows 10 SDK: most of the layer's compute passes will not build (argument clamps, indirect light)." >&2
    echo "Get Microsoft's beside victory.exe once: D3DCOMPILER_ACCEPT_LICENSE=1 scripts/d3dcompiler-linux.sh $(dirname "$victory")" >&2
fi

# (Settings left over in this shell go, as in play.ps1; where your files are stays.)
while IFS='=' read -r name _; do
    case "$name" in
        VICTORY_CONFIG|VICTORY_GAME_DIR|VICTORY_CACHE_DIR|VICTORY_DATA_DIR|VICTORY_FIDELITYFX_DIR) ;;
        VICTORY_*) unset "$name" ;;
    esac
done < <(env)

export VICTORY_TEXTURE_NO_WAIT=1 VICTORY_RELAY=2 VICTORY_WIDE_BACK=1 VICTORY_CARD_REHASH_RUNS=1 \
    VICTORY_JOIN_COPIES=1 VICTORY_INDIRECT_WINDOW=1 VICTORY_RELAY_COPY=1 VICTORY_CARD_STEPS=2 \
    VICTORY_INDIRECT_BATCH=2 VICTORY_MAP_THREADS=1 VICTORY_TITLE_PRIORITIES=0 VICTORY_CARD_AWAKE=1 \
    VICTORY_SHOW_AFTER=1 VICTORY_AMBIENT=0.8 VICTORY_D3D12_DRED=light
# Below 15 fps (an integrated GPU) the title's game time falls behind the
# clock unless its step may be longer (crate::hooks in victory-loader).
export VICTORY_SIM_MAX_STEP_MS="${VICTORY_SIM_MAX_STEP_MS:-100}"
if [[ $safe == 1 ]]; then
    export VICTORY_UNDER_WIDE=0 VICTORY_LAND_ECHO=0
else
    export VICTORY_THIN=1 VICTORY_JOIN_PARTS=8 VICTORY_UPLOAD_AHEAD=1
fi
[[ $rt == 1 ]] && export VICTORY_BVH_BUILDER=1
console=()
if [[ $low == 1 ]]; then
    console=(--console series-s)
    export VICTORY_RESIDENCY=1 VICTORY_CARD_BUFFERS_MIN_KB=4096 VICTORY_CARD_BUFFERS_MB=256 VICTORY_D3D12_BACKGROUND=0
    export VICTORY_INPLACE=1 VICTORY_WINDOW_KB=256 VICTORY_WINDOW_TAILS=1 VICTORY_ASK_HOT=1
fi
if [[ $shared == 1 ]]; then
    lib="$HOME/.local/share/victory/libdrm-shared"
    [[ -e "$lib/libdrm_amdgpu.so.1" ]] || { echo "no $lib/libdrm_amdgpu.so.1: run scripts/libdrm-shared.sh" >&2; exit 1; }
    export LD_LIBRARY_PATH="$lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" VICTORY_PORT_CONSTANTS=1
fi
for kv in "${more[@]}"; do export "${kv?}"; done

export WINEDLLOVERRIDES="d3d12=n;d3d12core=n;dxgi=n;d3d11=n;d3d10core=n$compiler${WINEDLLOVERRIDES:+;$WINEDLLOVERRIDES}"
export WINEDEBUG="${WINEDEBUG:--all}"
# vkd3d-proton's pipeline cache, kept out of the checkout.
export VKD3D_SHADER_CACHE_PATH="${VKD3D_SHADER_CACHE_PATH:-$HOME/.cache/victory/vkd3d}"
mkdir -p "$VKD3D_SHADER_CACHE_PATH"

# Wine does not translate arguments: the title's path as Windows sees it (Z: is /).
abs="$(realpath "$exe")"
winexe="Z:${abs//\//\\}"
cd "$root"   # victory.toml is looked for here
if [[ "${RAM_CAP:-1}" == 0 ]] || ! command -v systemd-run >/dev/null; then
    exec "$wine" "$victory" run "$winexe" --execute "${console[@]}"
fi
avail=$(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo)
cap=$((avail - ${KEEP_FREE_MB:-2048}))
(( cap < 2048 )) && cap=2048
echo "RAM: the title may use $cap MiB ($avail MiB available, ${KEEP_FREE_MB:-2048} kept free; RAM_CAP=0: no cap)"
if (( cap < ${WANT_RAM_MB:-8192} )); then
    echo "  that is little for the world: it may swap and stutter. Close what holds memory (largest now):"
    ps -eo rss=,comm= --sort=-rss | head -5 | awk '{printf "    %6d MiB  %s\n", $1/1024, $2}'
fi
exec systemd-run --user --scope --collect -q --unit "victory-$$" -p "MemoryMax=${cap}M" -p MemorySwapMax=2G -- \
    "$wine" "$victory" run "$winexe" --execute "${console[@]}"
