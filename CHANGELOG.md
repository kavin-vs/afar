# Changelog

## Unreleased

### Added
- `just app` (macOS): installs `~/Applications/afar-cli.app`, which opens afar-cli in a Terminal window.

## 0.1.1 (2026-12-07)

### Fixed
- Connecting from a machine with a long home folder path fell back to plain `ssh` (no file tree, no ports)
  because ssh's control socket path was too long. afar-cli now uses a short private folder in `/tmp` for it.

## 0.1.0 (2026-12-06)

First release.

- Terminal UI: hosts from `~/.ssh/config` (with `Include`), tabs, split panes, tmux-style `ctrl+b` keys, mouse.
- On first connect afar-cli installs itself on the server as an agent: picks the matching binary, downloads it
  from the GitHub release if needed (SHA-256 checked), uploads it over ssh. Falls back to plain `ssh` when the
  agent can't run, with a hint for common ssh failures.
- Remote file tree; opens files in `$EDITOR` on the server.
- Ports: lists listening ports, forwards with a click, auto-forwards servers started after connecting.
- `afar-cli <host>`, `afar-cli --version`, `afar-cli --help`.
- Prebuilt binaries for Linux (x86_64, aarch64, static), macOS (x86_64, aarch64) and Windows (x86_64).
