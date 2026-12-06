# List recipes.
default:
    @just --list

# Same gate as CI and the pre-push hook.
check:
    cargo fmt --all --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked

# Cross-build static Linux agents into ~/.afar/agents, where afar looks for remote binaries.
# Needs: zig, cargo-zigbuild, rustup targets x86_64/aarch64-unknown-linux-musl (see README).
agents:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p ~/.afar/agents
    for arch in x86_64 aarch64; do
        cargo zigbuild --locked --release --target "$arch-unknown-linux-musl"
        cp "target/$arch-unknown-linux-musl/release/afar" ~/.afar/agents/afar-linux-$arch
    done
    ls -l ~/.afar/agents
