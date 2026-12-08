# TODO

What is left to reach the goal in `PLAN.md`. Ordered by
phase; take items top-down. Each item names the test that proves it (see `AGENTS.md` → Tests).

Legend: `[ ]` open · `[x]` done.

## Done (phases 0–2)
- [x] TUI skeleton: sidebar, tab bar, status bar, local shell pane (portable-pty + vt100)
- [x] `~/.ssh/config` hosts with `Include`, type-to-filter sidebar
- [x] Tabs and splits (`ctrl+b` prefix), mouse focus for hosts/tabs/panes
- [x] `afar-cli agent`: detect `uname`, upload over ssh stdin, content-hash versioning, JSON-lines protocol
- [x] Fallback to plain `ssh` pane when the agent cannot run (password, unknown host key, no binary)
- [x] Repo setup: CI (fmt/clippy/test on 3 OSes), release workflow, pre-push hook, AGENTS.md

## Next: first release (v0.1.0)
- [x] Download agents for other platforms from this version's GitHub release, verify against `SHA256SUMS`, cache in `~/.afar-cli/cache/v<version>/` (test: `remote::tests::verify_checks_the_named_line`)
- [x] Merge Dependabot PR #1 (`actions/upload-artifact` 4 → 7) so the release workflow runs on current actions
- [x] Tag `v0.1.0`: release has all 5 binaries + `SHA256SUMS`. Verified end to end from a Mac against a Docker Linux sshd with an empty `~/.afar-cli`: agent downloaded, checksum matched, uploaded, started; file tree and ports work. This found "ControlPath too long" with long home folders (fixed in 0.1.1)
- [ ] Tag `v0.1.1` (ControlPath fix) and check its release the same way
- [ ] Publish to crates.io (claims the `afar-cli` name; enables `cargo install afar-cli`). `cargo publish --dry-run` passes; needs `cargo login` by the owner
- [x] CLI flags: `afar-cli --version`/`-V`, `afar-cli --help`/`-h`, `afar-cli <host>`; unknown `-x` exits 2 and is never passed to ssh (tests: `tests::cli`, `app::tests::open_host_from_cli`)
- [ ] Screenshot / GIF in README

## Phase 2.5: hardening what exists
- [x] Reconnect: lost panes reattach in place (same ids; editors reopen their file); one automatic attempt unless the link lived <10s; enter/`r` retries; a failed reconnect keeps the panes instead of falling back to plain ssh (tests: `app::tests::dropped_connection_reconnects_panes_in_place`, `quick_drop_waits_for_the_user_and_failed_reconnect_keeps_panes`)
- [ ] Reconnect with backoff (several attempts over ~1 min) for laptops waking from sleep
- [ ] Move `remote::send` off the UI thread (writer thread per connection) so a slow link never stalls typing
- [ ] Scrollback view: mouse wheel / `ctrl+b [` scrolls the focused pane (vt100 already keeps 1000 lines)
- [ ] Split tree instead of one direction per tab, so `%` then `"` nests (test: geometry of nested splits)
- [ ] Drag a split border to resize
- [ ] Mouse text selection + copy to clipboard via OSC 52
- [ ] Sidebar click on "local" / a host while a tab for it exists: focus that tab instead of opening a new one?
- [x] Error hints in the status bar for agent fallbacks and plain-ssh exits (key rejected, password, host key, too many keys, unknown host, unreachable, refused) (tests: `remote::tests::error_hints`, `app::tests::ssh_failures_show_a_hint`)
- [x] Split `app.rs` (949 lines) into `app/mod.rs` (state + actions), `app/input.rs` (keys + mouse), `app/tests.rs`
- [ ] Integration test: spawn `afar-cli agent` as a child process (no ssh), send `open`/`input`/`close`, assert `hello`/`data`/`exit` (unix only)

## Phase 2.6: editor-style layout (requested by the owner, 2026-12-07)

Target: three columns, like a code editor.
- **Left:** only the VMs from `~/.ssh/config`. Nothing else in the sidebar.
- **Right:** a panel with tabs; **Files** is the only tab for now. It lists the focused host's files.
- **Middle:** tabs. Clicking a file opens it as a tab here. A terminal opens as a pop-over / dock at the
  bottom of the middle area (like the terminal panel in common editors), not as the main content.

Build it step by step, one PR per step, and review each one before starting the next:
- [x] Step 1: Left sidebar lists ssh-config hosts only ("local" removed; `ctrl+b c` still opens a local shell).
  FILES (and PORTS under it) move to a right panel, shown while a remote pane is focused (test: `ui::tests::layout_geometry`)
- [x] Step 2: Click a file in the right panel → it opens as a tab in the middle (single click; tab title = file name; file icon `≡`; `×` closes; an already-open file switches to its tab) (test: `app::tests::file_click_opens_a_tab_once_and_x_closes_it`)
- [x] Step 3: Built-in read-only file view in the middle tab: line numbers, ↑↓/PgUp/PgDn/wheel scroll, `e` edits in `$EDITOR` in a new tab (its clean exit reloads the view), `r` reloads. New `proto` messages `ReadFile` → `FileData`/`FileError`; binary and >1 MiB files are refused with a hint (tests: `files::tests::view_scrolls_within_the_file`, `agent::tests::read_file_refuses_binary_and_missing`, `ui::tests::draws_file_view_with_line_numbers`, `app::tests::file_tree_browse_and_edit`)
- [x] Step 4: Terminal dock across the bottom 40% of the middle area (a split, so nothing is hidden). `ctrl+b t` or the ` >_ terminal ` tab-bar button shows it; `ctrl+b t` again focuses, then hides it; `ctrl+b x` closes its shell. One dock shell per host, following the current tab (tests: `app::tests::terminal_dock_follows_the_current_host`, `ui::tests::draws_terminal_dock`, `ui::tests::layout_geometry`)
- [ ] Step 5: Right panel tab strip: `Files` now, `Ports` as a second tab (moves out from under FILES)
- [ ] Step 6: Visual polish like the reference screenshot: dark palette, rounded-feel tabs with `×` and `+`, section headers, a subtle status line

## Phase 3: remote files
- [x] `proto`: `ListDir {req, path}` → `DirEntries {req, path, entries}`; `Error {req, msg}`; `Edit {id, rows, cols, path}`
- [x] Agent implements `ListDir` (test: `agent::tests::list_dir_sorts_dirs_first_and_resolves_path`)
- [x] Sidebar "FILES" section for the focused host: expand/collapse with mouse and keys (`ctrl+b f`)
- [x] `Enter` on a file opens `$EDITOR <path>` in a new remote tab; a clean editor exit closes the tab
- [x] `just agents`: cross-build static Linux agents into `~/.afar-cli/agents`
- [~] Remember last opened directory per host: kept while connected; across restarts → with "Persist layout" (phase 5)
- [ ] Refresh: re-list an open directory (`r` in the file tree) and after an editor tab closes
- [ ] Hidden-files toggle (`.` in the file tree), like VS Code's `files.exclude`

## Phase 4: ports
- [x] Agent reports listening TCP ports (`/proc/net/tcp{,6}` on Linux, `lsof` on macOS), pushed on change every 2s (tests: `ports::tests`)
- [x] Sidebar "PORTS" section; click twice / `ctrl+b P` + enter to forward with `ssh -O forward -L` over the ControlMaster (unix); `-O cancel` to stop; `-O exit` when the connection closes
- [x] Windows local: separate `ssh -N -L` process per forward (compiled in CI, not yet run by hand)
- [x] Auto-forward ports that start listening after connect (VS Code behavior); ports already listening are only listed
- [x] `-O forward` against a real sshd (Docker): a server started after connect is auto-forwarded and reachable on localhost; quitting closes the tunnel, the ssh master and the remote agent
- [ ] Script the Docker end-to-end check (`just e2e`) so every release gets it
- [ ] Show the owning process next to each port (`/proc/<pid>/fd` inode match; needs care with other users' processes)
- [ ] "Open in browser" for a forwarded port (`open` / `xdg-open` / `start`)
- [ ] Forward to the address the port listens on, not always `localhost` (ports bound only to a LAN IP)

## Phase 5: polish and distribution
- [ ] Config file `~/.config/afar-cli/config.toml`: keybindings, prefix key, sidebar width, theme
- [ ] `install.sh` (curl | sh) and Homebrew formula
- [ ] Persist layout (tabs, splits, hosts) and restore on start
- [ ] Detach/reattach: agent keeps shells alive across a dropped connection (needs a background agent per host; design first)
- [ ] Windows remotes via PowerShell — out of scope until asked

## Repo / community
- [ ] Turn on branch protection for `main`: require the CI `check` jobs and the `pr-title` job
- [x] `CHANGELOG.md`
- [ ] `SECURITY.md` + enable GitHub private vulnerability reporting (afar-cli uploads and runs binaries on servers)
