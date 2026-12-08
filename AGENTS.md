# afar-cli: instructions for coding agents

afar-cli is one Rust binary. `afar-cli` runs a mouse-first TUI (sidebar, tabs, split panes, `ctrl+b` prefix).
`afar-cli agent` runs on the remote host and talks to the TUI over ssh stdio. Read `PLAN.md` for the design and `TODO.md` for what is left.

## Commands

```bash
cargo run                         # TUI
cargo run -- agent                # agent; type JSON lines on stdin to poke it
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
just check                        # the three above
just agents                       # cross-build Linux agents into ~/.afar-cli/agents (needs zig + cargo-zigbuild)
git config core.hooksPath .githooks   # once per clone: runs the checks above before push
```

Finish every change with fmt + clippy + test green. Do not bypass hooks (`--no-verify`).

## Map

| File | Owns |
|---|---|
| `src/main.rs` | entry, CLI parsing (`afar-cli`, `afar-cli <host>`, `agent`, `--version`, `--help`), event loop, `Event` enum |
| `src/app/mod.rs` | `App` state and actions (open/split/close, connection events). No drawing |
| `src/app/input.rs` | keyboard and mouse → `App` actions |
| `src/app/tests.rs` | `App` tests, using `Pane::pending` and `App::fake_conn` instead of real ssh |
| `src/ui.rs` | geometry (`areas`, `pane_rects`) + `draw`. Reads `App`, never mutates it |
| `src/pane.rs` | one terminal: vt100 parser + backend (local PTY, remote agent PTY, pending), key encoding |
| `src/ports.rs` | listening-port detection (agent) + `ssh -L` forwarding (client); `start`/`stop` are no-ops under `cfg(test)` |
| `src/files.rs` | remote file tree model (flat rows, expand/collapse/re-root). Pure data |
| `src/hosts.rs` | `~/.ssh/config` host aliases (+ `Include`) |
| `src/remote.rs` | client side of the agent: `ssh()` base command, launch script, agent binary lookup + release download (SHA-256 checked), upload, message pump |
| `src/proto.rs` | wire messages shared by client and agent |
| `src/agent.rs` | remote side: PTYs over stdin/stdout |

## Rules

- **State is separate from runtime.** Logic in `App` must be testable without a real PTY or ssh. Test with
  `Pane::pending` panes, not live shells.
- **Render is pure.** `ui::draw` takes `&App`. Geometry helpers are shared by `ui` and mouse hit-testing in `app`
  so clicks and drawing can never disagree.
- **Use the system `ssh`.** No `russh`/`ssh2`. The user's config, keys, agent, ProxyJump and 2FA must keep working.
  Remote commands go through `remote::sh()`; scripts must not contain `'` or `!` (fish/csh).
- **The wire format is a contract.** Old agents stay installed on remotes. Do not rename or retag `proto.rs`
  variants; add new ones. `proto::tests::wire_format_is_stable` must not be edited just to make it pass.
- **Never block the UI thread on the network.** Connect/upload run on threads and report back via `Event`.
- **Platform code stays behind `#[cfg]` in the smallest scope**, as in `remote::ssh` (ControlMaster is unix only).
- **Never name other TUI projects** in code, docs or commits. Describe behavior in our own words.
- **Reuse UI patterns.** New screens follow the existing sidebar / tab bar / status-bar hint language.
- **Few files.** Split a file only past ~500 lines. No new dependency for what a few lines can do.
- Leave a `ponytail:` comment on any deliberate shortcut, naming its limit and the upgrade path.

## Tests

- Unit tests live next to the code in `#[cfg(test)] mod tests`.
- Every bug fix adds a test that fails without the fix.
- UI changes: assert on a `ratatui::backend::TestBackend` buffer (see `ui::tests`).
- Tests must not spawn `ssh`, touch the network, or depend on `~/.ssh` of the machine. Use temp dirs.

## Git

- Default branch `main`. Branch per change, PR into `main`; CI must be green.
- Conventional commit subjects: `feat(remote): ...`, `fix(pane): ...`, `docs: ...` (enforced by `.githooks/commit-msg` and CI).
- Never commit `target/`, built binaries, `.env`, keys, or `.claude/settings.local.json`. `Cargo.lock` **is** committed (binary crate).
