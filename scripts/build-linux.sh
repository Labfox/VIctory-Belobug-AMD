#!/usr/bin/env bash
# Build the Windows binaries from Linux, for running under Wine/Proton.
#
# Needs: rustup (the toolchain and the x86_64-pc-windows-msvc target pinned in
# rust-toolchain.toml are installed on first use), cargo-xwin
# (`cargo install --locked cargo-xwin`), clang-cl and lld-link (Arch: clang,
# lld). cargo-xwin downloads Microsoft's CRT and Windows SDK into
# ~/.cache/cargo-xwin on the first build; XWIN_ACCEPT_LICENSE=1 accepts
# Microsoft's licence for them.
#
#   scripts/build-linux.sh                 # diag profile with diagnostics
#   scripts/build-linux.sh --release       # any other cargo build arguments
#   scripts/build-linux.sh --test          # the portable crates' tests, natively
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

if [[ "${1:-}" == "--test" ]]; then
    # What builds and runs on Linux itself: formats, the shader translator
    # (without its host D3D12 checks), PE parsing, the pipeline store, xtask.
    # A target directory of its own, so it never mixes with the Windows build.
    shift
    CARGO_TARGET_DIR=target/linux exec cargo test --locked --target x86_64-unknown-linux-gnu \
        -p victory-core -p victory-formats -p victory-game -p victory-pe \
        -p victory-pipeline -p victory-shader -p xtask "$@"
fi

command -v cargo-xwin >/dev/null || { echo "cargo-xwin is missing: cargo install --locked cargo-xwin" >&2; exit 1; }
: "${XWIN_ACCEPT_LICENSE:?set XWIN_ACCEPT_LICENSE=1 to accept the licence of the Microsoft CRT and SDK cargo-xwin downloads}"
export XWIN_ACCEPT_LICENSE

if [[ $# -eq 0 ]]; then
    set -- --profile diag -p victory --features diagnostics
fi
exec cargo xwin build --locked --target x86_64-pc-windows-msvc "$@"
