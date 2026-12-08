# afar-cli — plan

A single Rust binary that runs in your terminal, works as a mouse-first TUI (a sidebar, tabs and split
panes), and does what **VS Code Remote-SSH** does: pick a host, set up a
helper on it, and work there. That means remote terminals, a remote file tree and port forwards.

We start with a small version and add to it in phases.

---

## 1. What we studied

### Stack
| Area | Choice |
|---|---|
| UI | `ratatui` + `crossterm` TUI, sidebar, tabs, split panes, tmux-style prefix (`ctrl+b`) + mouse |
| PTY | `portable-pty` (crates.io) |
| Terminal emulator | `vt100` crate (pure Rust, no extra toolchain). Swap later if we need it |
| Async | `tokio` |
| Config | `toml` |
| Serialization | `serde` + `serde_json` (switch to bincode only if profiling shows a need) |
| SSH | shells out to the **system `ssh`** binary, `uname` to detect the platform, installs its own binary on the remote, bridges over ssh stdio |
| Architecture rules | state separate from runtime, pure render, platform code isolated |

Remote setup follows the VS Code Remote pattern: detect the remote OS and architecture, install a matching
binary, start it, and bridge over ssh stdio. We leave out detach, sessions and plugins until they are needed.

### VS Code Remote-SSH (what we copy: behavior)
The extension itself is closed source. We studied `jeanp413/open-remote-ssh` (the open-source copy used by
VSCodium) and VS Code's `RemoteAuthorityResolver`.

1. It reads hosts from `~/.ssh/config` and shows them in the Remote Explorer.
2. On connect, it runs the **local OpenSSH** `ssh host`, using the user's keys, agent, ProxyJump and 2FA.
3. It runs an install script on the remote (`echo <base64> | base64 -d | bash -l`). The script:
   - detects the platform and architecture with `uname -sm`
   - checks `~/.vscode-server/bin/<commit>/` and downloads the server tarball if it is missing
   - starts `code-server --port=0 --connection-token=<uuid>`, or on a socket path
   - prints `listeningOn==<port>==` so the client can read it
4. It opens an SSH tunnel (`-L local:127.0.0.1:remotePort`) and resolves the authority to `127.0.0.1:localPort` plus the token.
5. The client then talks to the remote server, which hosts terminals, the file system, extensions and
   auto-detected port forwards.

**What we keep:** steps 1 to 5, with our own small agent in place of `code-server`.
**What we drop:** the extension host, the editor, the marketplace, Settings Sync and telemetry.
**What we simplify:** we use the ssh process's **stdio** as the transport instead of a TCP port plus
tunnel plus token. Nothing listens on a remote port, so no token is needed. Port forwards still use
`-L`/`-R` through the ssh master connection.

---

## 2. Big picture

```mermaid
flowchart LR
    subgraph Local["Local machine (macOS / Linux / Windows)"]
        TUI["afar-cli TUI<br/>ratatui + crossterm"]
        Hosts["~/.ssh/config<br/>parser"]
        Conn["Connection manager<br/>(one per host)"]
        SSH["system ssh process"]
        TUI --> Hosts
        TUI --> Conn
        Conn -->|spawn, own stdio| SSH
    end

    subgraph Remote["Remote host"]
        Agent["afar-cli agent<br/>(same binary, `afar-cli agent`)"]
        PTY["PTYs (shells)"]
        FS["File system"]
        Ports["Listening ports<br/>(/proc/net/tcp)"]
        Agent --> PTY
        Agent --> FS
        Agent --> Ports
    end

    SSH <-->|"stdin/stdout<br/>framed JSON messages"| Agent
```

One binary handles both sides: `afar-cli` runs the TUI and `afar-cli agent` runs the remote side. CI
cross-compiles it for linux x64/arm64, macOS x64/arm64 and Windows x64.

---

## 3. Connect flow (VS Code Remote-SSH, adapted)

```mermaid
sequenceDiagram
    actor U as User
    participant T as TUI
    participant C as Connection mgr
    participant S as ssh (local process)
    participant R as Remote shell
    participant A as Remote agent

    U->>T: pick host from sidebar (from ~/.ssh/config)
    T->>C: connect(host)
    C->>S: ssh -T host 'uname -sm; cat ~/.afar-cli/bin/VERSION'
    S->>R: run
    R-->>C: "Linux x86_64" + version (or missing)
    alt agent missing or version mismatch
        C->>C: get binary for target (release URL or local cache)
        C->>S: ssh host 'mkdir -p ~/.afar-cli/bin && cat > …tmp && chmod +x && mv'
        Note over C,S: upload by piping bytes to stdin, with no scp/sftp dependency<br/>(phase 4: let the remote curl the binary itself if it has internet)
    end
    C->>S: ssh -T host '~/.afar-cli/bin/afar-cli agent'
    S->>A: start
    A-->>C: Hello{version, os, home}
    C-->>T: Connected (status dot turns green)
    U->>T: open terminal
    T->>C: OpenPty{id, cols, rows}
    C->>A: OpenPty
    A-->>C: PtyData{id, bytes} (stream)
    C-->>T: feed vt100 parser → render pane
```

### Errors (shown in the status bar, never as a crash)
- `Permission denied (publickey…)` → hint: `ssh-add` or check the key
- `Host key verification failed` → hint: run `ssh host` once to accept the key
- exit code 255 → network or ssh failure, so offer **reconnect**
- the agent's stdout closes → mark the host disconnected, freeze its panes, show `[r] reconnect`

---

## 4. Message protocol (agent ⇄ client)

The transport is newline-delimited JSON over ssh stdio. It is easy to debug (`afar-cli agent` can be run
by hand and typed into).
PTY bytes are base64 in JSON for v1.
<!-- ponytail: JSON+base64 costs about 33% extra on PTY traffic; switch to length-prefixed bincode frames if it shows up in profiling. -->

```mermaid
flowchart TB
    subgraph ClientToAgent["Client → Agent"]
        a1["OpenPty {id, cols, rows, cwd?}"]
        a2["PtyInput {id, data}"]
        a3["Resize {id, cols, rows}"]
        a4["ClosePty {id}"]
        a5["ListDir {req, path}  (phase 3)"]
        a6["ReadFile / WriteFile (phase 3)"]
        a7["ListPorts {req} (phase 4)"]
    end
    subgraph AgentToClient["Agent → Client"]
        b1["Hello {version, os, arch, home}"]
        b2["PtyData {id, data}"]
        b3["PtyExit {id, code}"]
        b4["DirEntries {req, entries}"]
        b5["Ports {req, ports}"]
        b6["Error {req?, msg}"]
    end
```

The agent is **one tokio task per PTY** plus a single writer task for stdout. That is the whole
multiplexer.

---

## 5. UI layout

```
┌─ afar-cli ──────────────────┬──────────────────────────────────────────────┐
│ HOSTS                   │ [prod-1: bash] [prod-1: htop] [local: zsh]   │ ← tabs
│ ● prod-1      connected │┌────────────────────────┬───────────────────┐│
│ ○ staging     idle      ││ ~$ tail -f app.log     │ ~$ htop           ││ ← split panes
│ ✕ old-box     failed    ││ ...                    │                   ││
│ + add host              ││                        │                   ││
│                         │└────────────────────────┴───────────────────┘│
│ FILES (prod-1)  phase 3 │                                              │
│ ▸ /var/www              │                                              │
│ PORTS           phase 4 │                                              │
│ 3000 → localhost:3000   │                                              │
├─────────────────────────┴──────────────────────────────────────────────┤
│ ctrl+b: prefix  c new pane  % split  " vsplit  x close  q quit     ●1 │ ← status bar
└────────────────────────────────────────────────────────────────────────┘
```

- **Mouse first:** click a host to connect, click a pane to focus it, drag a split border to resize.
- **Keys:** tmux-style `ctrl+b` prefix. The pane in focus gets every other key.

### App loop

```mermaid
flowchart LR
    In["crossterm events<br/>(key/mouse/resize)"] --> Ev[event channel]
    Net["connection tasks<br/>(PtyData, Hello, Exit)"] --> Ev
    Ev --> Upd["update(&mut AppState, event)"]
    Upd --> View["render(&AppState)<br/>pure, no mutation"]
    View --> Term[terminal]
```

`AppState` is plain data with no I/O, so it can be unit tested. Keep it that way.

---

## 6. Phases (start simple, grow as we go)

| Phase | What ships | Remote agent? |
|---|---|---|
| **0. Skeleton** ✅ | `cargo new`, TUI with sidebar + one local shell pane (portable-pty + vt100), `ctrl+b q` quit | no |
| **1. SSH terminals** ✅ | parse `~/.ssh/config` hosts into the sidebar; connect = run `ssh -t host` **inside a local PTY**; tabs and splits; connection status from the process's exit | **no** (this already gives 80% of the value) |
| **2. Agent** ✅ | `afar-cli agent` subcommand, detect + upload + version check, JSON protocol, PTYs run on the agent over one ssh connection (reconnect: still open, see TODO.md) | yes |
| **3. Remote files** ✅ | sidebar file tree (`ListDir`); `Enter` opens the file in `$EDITOR` **in a remote pane** (no editor of our own) | yes |
| **4. Ports** ✅ | agent reports listening ports; one-click forward with `ssh -O forward -L` over a ControlMaster connection (unix) or a separate `ssh -N -L` (Windows) | yes |
| **5. Polish** | config file (`~/.config/afar-cli/config.toml`), themes, release builds for every OS, install script | — |

Phase 1 is a deliberate shortcut. It needs no agent, no protocol and no install step, and the user still
gets a working multi-host SSH terminal manager. Phase 2 is the step that makes it "Remote-SSH". The agent
only earns its keep when phase 3 and phase 4 need structured data such as the file tree and the port list.

---

## 7. Crates (keep the list short)

| Need | Crate |
|---|---|
| TUI | `ratatui`, `crossterm` |
| PTY (local + agent) | `portable-pty` |
| Terminal emulation | `vt100` |
| Async | `tokio` |
| Protocol | `serde`, `serde_json`, `base64` |
| CLI | `clap` |
| Config | `toml` |
| Dirs | `dirs` |

What we skip: `russh`/`ssh2`, because the system ssh already handles config, agent, ProxyJump, FIDO keys
and 2FA. We also skip `ssh2-config`, because a 40-line parser for `Host`/`HostName`/`User`/`Port` plus
`Include` covers the sidebar, and ssh itself resolves everything else.

---

## 8. Project layout (planned, few files)

```
afar-cli/
├── Cargo.toml
├── src/
│   ├── main.rs        # clap: `afar-cli` (TUI) | `afar-cli agent`
│   ├── app/           # App state + actions (mod.rs), input.rs, tests.rs
│   ├── ui.rs          # render(&AppState), pure
│   ├── pane.rs        # PTY + vt100 parser per pane
│   ├── hosts.rs       # ~/.ssh/config parser
│   ├── remote.rs      # phase 2: detect/upload/spawn agent, connection task
│   ├── proto.rs       # phase 2: message enums shared by both sides
│   └── agent.rs       # phase 2: remote side
└── PLAN.md
```

Split a file only when it grows past about 500 lines.

---

## 8b. Agent binaries (phase 2, as built)
- Install path on the remote: `~/.afar-cli/bin/<content-hash>/afar-cli`. A rebuild changes the hash, which triggers a reinstall.
- Which binary gets uploaded, first match wins: the client's own executable (same OS and arch), then
  `~/.afar-cli/agents/afar-cli-<os>-<arch>` (built locally with `just agents`), then `~/.afar-cli/cache/v<version>/`, filled on demand
  by downloading `afar-cli-<os>-<arch>` from the GitHub release tagged `v<version>` with `curl` and checking it against
  that release's `SHA256SUMS`. Pinning to the client's version keeps both sides on the same protocol.
- The agent connection uses `BatchMode=yes` plus ControlMaster (unix). If it fails (password, unknown host key, no binary), the pane falls back to plain `ssh` in a PTY.

## 9. Cross-platform notes
- **Windows local:** OpenSSH comes with Windows 10 1809 and later; `portable-pty` uses ConPTY. ControlMaster does not work there, so port forwards run a separate `ssh -N -L` process.
- **Windows remote:** out of scope at first. Show "unsupported remote OS" when `uname` fails. (It can be added later through PowerShell.)
- **Agent binary:** linked statically with musl for Linux remotes, so it runs on old glibc distros.

## 10. Decisions to confirm
1. ~~Terminal emulator~~ **decided: `vt100`**.
2. ~~Phase 1 with no agent~~ **done**: plain `ssh <host>` panes.
3. ~~Editing remote files~~ **done**: `$VISUAL`/`$EDITOR` runs in a remote tab; no editor of our own.
