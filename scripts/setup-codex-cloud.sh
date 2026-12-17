#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
install_root=${OBSIDIAN_CLI_INSTALL_ROOT:-/workspace/.obsidian-cli}
mkdir -p -- "$install_root"
install_root=$(cd -- "$install_root" && pwd)

if cargo --version >/dev/null 2>&1; then
    cargo_bin=cargo
elif [[ -n ${HOME:-} ]] && "$HOME/.cargo/bin/cargo" --version >/dev/null 2>&1; then
    cargo_bin="$HOME/.cargo/bin/cargo"
else
    export CARGO_HOME="${CARGO_HOME:-$install_root/rust/cargo}"
    export RUSTUP_HOME="${RUSTUP_HOME:-$install_root/rust/rustup}"
    cargo_bin="$CARGO_HOME/bin/cargo"
    if ! "$cargo_bin" --version >/dev/null 2>&1; then
        installer=$(mktemp "$install_root/rustup.XXXXXXXX")
        trap 'rm -f -- "$installer"' EXIT
        curl --proto '=https' --tlsv1.2 --retry 3 -fsSL https://sh.rustup.rs -o "$installer"
        sh "$installer" -y --profile minimal --default-toolchain stable --no-modify-path
    fi
fi

"$cargo_bin" install --locked --path "$repo_root" --root "$install_root"
"$install_root/bin/obsidian-cli" --version
