# afar-cli

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icon-dark.png" />
    <img src="assets/icon.png" alt="afar-cli" width="100" />
  </picture>
</p>

<p align="center">
  <a href="#install">install</a> · <a href="#use">use</a> · <a href="TODO.md">roadmap</a> · <a href="CONTRIBUTING.md">contributing</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-666666?labelColor=333333" alt="Apache 2.0 license" /></a>
  <a href="https://github.com/kavin-vs/afar-cli/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/kavin-vs/afar-cli/ci.yml?branch=main&label=ci&labelColor=333333" alt="CI status" /></a>
  <a href="https://github.com/kavin-vs/afar-cli/releases/latest"><img src="https://img.shields.io/github/v/release/kavin-vs/afar-cli?label=release&labelColor=333333&color=666666" alt="latest release" /></a>
  <a href="https://github.com/kavin-vs/afar-cli/stargazers"><img src="https://img.shields.io/github/stars/kavin-vs/afar-cli?labelColor=333333&color=666666&logo=github" alt="GitHub stars" /></a>
</p>

---

**Your remote machines, one terminal window.**

afar-cli is a terminal UI for working on servers over SSH. Pick a host from the sidebar and you get shells,
tabs, split panes and a file tree on that machine, all in the terminal you already use. It's one Rust
binary: no Electron, no daemon to set up, nothing to install on the server by hand.

- **Every host in one place.** Your `~/.ssh/config` hosts are already in the sidebar (including `Include`d
  files). Type to filter, press enter, you're in. Each host shows live status: connected, connecting or failed.
- **Sets itself up on the server.** On first connect afar-cli copies itself to the host and runs there as a small
  agent, the way VS Code's Remote-SSH does. One SSH connection carries every pane. No ports opened on
  the remote, no root needed.
- **Your SSH, unchanged.** afar-cli runs your system `ssh`, so keys, `ssh-agent`, ProxyJump, hardware keys and
  2FA work exactly as they do today. A host that wants a password still works: it opens as a plain `ssh` pane.
- **Keyboard and mouse.** tmux-style `ctrl+b` prefix keys, and click to connect, switch tabs or focus a pane.
- **Browse remote files.** A file tree for the current host. Open any file in your `$EDITOR`, on the server.
- **Port forwarding.** The sidebar lists the ports listening on the host. Forward one with a click; a server you
  start after connecting is forwarded to `localhost` automatically.

> **Status: early.** Terminals, hosts, tabs, splits, the agent, the file tree and port forwarding work.
> See [TODO.md](TODO.md) for the roadmap.

## Install

```bash
cargo install --git https://github.com/kavin-vs/afar-cli
```

Or download a prebuilt binary from [Releases](https://github.com/kavin-vs/afar-cli/releases).

On macOS, `just app` (from a clone) also installs `~/Applications/afar-cli.app`, so afar-cli shows up in Launchpad and
Spotlight and opens in a Terminal window.

## Use

```bash
afar-cli              # pick a host from ~/.ssh/config in the sidebar
afar-cli web-1        # connect straight to a host (ssh config alias or user@host)
afar-cli --help
```

| Key | Action |
|---|---|
| type, ↑↓, enter | filter hosts, pick one, connect |
| `ctrl+b c` | new local shell tab |
| `ctrl+b %` / `ctrl+b "` | split side by side / stacked |
| `ctrl+b x` | close pane |
| `ctrl+b n` / `p` / `1`–`9` | next / previous / numbered tab |
| `ctrl+b o` or arrows | next pane |
| `ctrl+b h` | focus hosts |
| `ctrl+b f` | focus the file tree (↑↓ move, enter/→ expand or open in `$EDITOR`, ← collapse) |
| `ctrl+b P` | focus ports (enter forwards / stops; ports that open after you connect forward automatically) |
| enter / `r` on a lost pane | reconnect the host; its panes come back in place (afar-cli also tries once by itself) |
| `ctrl+b q` | quit |

### Servers on a different OS or CPU

When the server matches your machine (say, Linux x86_64 to Linux x86_64), afar-cli uploads itself. Otherwise it
downloads the matching agent from this version's [release](https://github.com/kavin-vs/afar-cli/releases), checks
its SHA-256, caches it in `~/.afar-cli/cache/`, and uploads that. Agents are static binaries, so they run on old
distros too.

Building from source, or no internet on your machine? Build the Linux agents yourself; afar-cli prefers them:

```bash
brew install just zig && cargo install --locked cargo-zigbuild
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
just agents   # → ~/.afar-cli/agents/afar-cli-linux-{x86_64,aarch64}
```

## Contributing

Bug reports and ideas are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md). If you're coding with an AI
agent, point it at [AGENTS.md](AGENTS.md) first.

## License

[Apache-2.0](LICENSE)
