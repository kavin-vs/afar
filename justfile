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

# Build afar.app into ~/Applications: a Launchpad/Spotlight entry that opens afar in a Terminal window.
[macos]
app:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --locked --release
    version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
    app=target/release/afar.app
    rm -rf "$app" && mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    sips -s format icns assets/icon.png --out "$app/Contents/Resources/afar.icns" >/dev/null
    cp target/release/afar "$app/Contents/MacOS/afar"
    # ponytail: always Terminal.app; read a preferred terminal from env/config if users ask for iTerm/Ghostty.
    printf '%s\n' '#!/bin/sh' 'exec open -a Terminal "$(dirname "$0")/afar"' > "$app/Contents/MacOS/afar-launch"
    chmod +x "$app/Contents/MacOS/afar-launch"
    printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?>' \
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
        '<plist version="1.0"><dict>' \
        '<key>CFBundleName</key><string>afar</string>' \
        '<key>CFBundleIdentifier</key><string>dev.afar.app</string>' \
        '<key>CFBundleExecutable</key><string>afar-launch</string>' \
        '<key>CFBundleIconFile</key><string>afar</string>' \
        '<key>CFBundlePackageType</key><string>APPL</string>' \
        "<key>CFBundleShortVersionString</key><string>$version</string>" \
        '<key>LSUIElement</key><true/>' \
        '</dict></plist>' > "$app/Contents/Info.plist"
    plutil -lint "$app/Contents/Info.plist"
    mkdir -p ~/Applications && rm -rf ~/Applications/afar.app && cp -R "$app" ~/Applications/
    echo "installed ~/Applications/afar.app"
