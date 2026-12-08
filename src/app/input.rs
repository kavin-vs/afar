//! Keyboard and mouse handling: turns input events into `App` actions.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::*;

impl App {
    pub(super) fn on_key(&mut self, key: KeyEvent) {
        self.info = None;
        let is_prefix = key.code == KeyCode::Char('b') && key.modifiers.contains(KeyModifiers::CONTROL);
        if self.prefix {
            self.prefix = false;
            let n = self.tabs.len();
            match key.code {
                _ if is_prefix => {
                    if let Some(p) = self.focused_pane() {
                        p.send_key(key)
                    }
                }
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Char('c') => self.open_tab(None),
                KeyCode::Char('%') => self.split(false),
                KeyCode::Char('"') => self.split(true),
                KeyCode::Char('x') => self.close_pane(),
                KeyCode::Char('n') => self.tab = Self::cycle(self.tab, n, true),
                KeyCode::Char('p') => self.tab = Self::cycle(self.tab, n, false),
                KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < n => {
                    self.tab = c as usize - '1' as usize;
                    self.focus = Focus::Panes;
                }
                KeyCode::Char('o') | KeyCode::Right | KeyCode::Down | KeyCode::Left | KeyCode::Up => {
                    let fwd = !matches!(key.code, KeyCode::Left | KeyCode::Up);
                    if let Some(t) = self.tabs.get_mut(self.tab) {
                        t.focus = Self::cycle(t.focus, t.panes.len(), fwd);
                        self.focus = Focus::Panes;
                    }
                }
                KeyCode::Char('h') | KeyCode::Char('s') => self.focus = Focus::Sidebar,
                KeyCode::Char('t') => self.toggle_dock(),
                KeyCode::Char('f') if self.files_host().is_some() => self.focus = Focus::Files,
                KeyCode::Char('P') if self.host_ports().is_some() => self.focus = Focus::Ports,
                _ => {}
            }
            return;
        }
        if is_prefix {
            self.prefix = true;
            return;
        }
        match self.focus {
            Focus::Sidebar => match key.code {
                KeyCode::Up => self.sel = self.sel.saturating_sub(1),
                KeyCode::Down => self.sel = (self.sel + 1).min(self.last_host()),
                KeyCode::Home => self.sel = 0,
                KeyCode::End => self.sel = self.last_host(),
                KeyCode::Enter => {
                    if let Some(h) = self.selected() {
                        self.filter.clear();
                        self.open_tab(Some(h));
                    }
                }
                KeyCode::Esc if !self.filter.is_empty() => self.filter.clear(),
                KeyCode::Esc if !self.tabs.is_empty() => self.focus = Focus::Panes,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter.push(c);
                    self.sel = 0;
                }
                _ => {}
            },
            Focus::Files => self.on_files_key(key.code),
            Focus::Ports => {
                let last = self.host_ports().map_or(0, |(_, p)| p.len().saturating_sub(1));
                match key.code {
                    KeyCode::Up => self.port_sel = self.port_sel.saturating_sub(1),
                    KeyCode::Down => self.port_sel = (self.port_sel + 1).min(last),
                    KeyCode::Home => self.port_sel = 0,
                    KeyCode::End => self.port_sel = last,
                    KeyCode::Enter => {
                        if let Some((h, p)) = self.selected_port() {
                            self.toggle_forward(h, p);
                        }
                    }
                    KeyCode::Esc => self.focus = Focus::Panes,
                    _ => {}
                }
            }
            Focus::Dock => {
                let Some(p) = self.focused_pane() else { return };
                if p.exit_code.is_none() {
                    p.send_key(key);
                } else if p.lost && matches!(key.code, KeyCode::Enter | KeyCode::Char('r')) {
                    let host = p.host.clone().unwrap_or_default();
                    self.reconnect(&host);
                } else if key.code == KeyCode::Enter {
                    self.dock.remove(&self.current_host());
                    self.ensure_dock();
                }
            }
            Focus::Panes => {
                let Some(p) = self.focused_pane() else { return };
                if p.view.is_some() {
                    self.on_view_key(key.code);
                } else if p.exit_code.is_none() {
                    p.send_key(key);
                } else if p.lost && matches!(key.code, KeyCode::Enter | KeyCode::Char('r')) {
                    let host = p.host.clone().unwrap_or_default();
                    self.reconnect(&host);
                } else if key.code == KeyCode::Enter {
                    self.restart_focused();
                }
            }
        }
    }

    /// Keys in a file view: scroll, `e` edits in `$EDITOR`, `r` reloads.
    fn on_view_key(&mut self, code: KeyCode) {
        let Some(p) = self.focused_pane() else { return };
        let (Some(host), Some(path)) = (p.host.clone(), p.edit.clone()) else { return };
        let page = p.parser.lock().unwrap().screen().size().0.get() as isize;
        let delta = match code {
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::PageUp => -page,
            KeyCode::PageDown | KeyCode::Char(' ') => page,
            KeyCode::Home | KeyCode::Char('g') => isize::MIN / 2,
            KeyCode::End | KeyCode::Char('G') => isize::MAX / 2,
            KeyCode::Char('e') => return self.open_tab_with(Some(host), Some(path)),
            KeyCode::Char('r') => return self.read_file(&host, path),
            _ => return,
        };
        self.scroll_view(delta);
    }

    /// Scrolls the focused pane's file view, if it is one.
    fn scroll_view(&mut self, delta: isize) {
        let Some(p) = self.focused_pane() else { return };
        let height = p.parser.lock().unwrap().screen().size().0.get() as usize;
        if let Some(v) = &mut p.view {
            v.scroll_by(delta, height);
        }
    }

    pub(super) fn on_files_key(&mut self, code: KeyCode) {
        let Some(host) = self.files_host().map(str::to_string) else { return };
        let Some(t) = self.trees.get_mut(&host) else { return };
        let Some(row) = t.selected().cloned() else {
            if code == KeyCode::Esc {
                self.focus = Focus::Panes;
            }
            return;
        };
        match code {
            KeyCode::Up => t.sel = t.sel.saturating_sub(1),
            KeyCode::Down => t.sel = (t.sel + 1).min(t.rows.len() - 1),
            KeyCode::Home => t.sel = 0,
            KeyCode::End => t.sel = t.rows.len() - 1,
            KeyCode::Enter | KeyCode::Right if row.dir && !row.open => self.list_dir(&host, row.path),
            KeyCode::Enter if row.dir => t.collapse(t.sel),
            KeyCode::Enter => self.open_file(host, row.path),
            KeyCode::Left if row.dir && row.open && row.depth > 0 => t.collapse(t.sel),
            KeyCode::Left => match t.parent_index(t.sel) {
                Some(i) => t.sel = i,
                None => self.list_dir(&host, parent(&row.path)), // at the root: go up a level
            },
            KeyCode::Esc => self.focus = Focus::Panes,
            _ => {}
        }
    }

    /// Click on a file row: select it and open the file / expand or collapse the directory.
    pub(super) fn on_files_click(&mut self, y: u16, file_rows: Rect) {
        let Some(t) = self.files_host().and_then(|h| self.trees.get(h)) else { return };
        let i = t.offset + (y - file_rows.y) as usize;
        if i >= t.rows.len() {
            return;
        }
        self.focus = Focus::Files;
        if let Some(t) = self.files_host().map(str::to_string).and_then(|h| self.trees.get_mut(&h)) {
            t.sel = i;
        }
        self.on_files_key(KeyCode::Enter);
    }

    pub(super) fn on_mouse(&mut self, kind: MouseEventKind, at: Position) {
        let a = self.areas();
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if a.hosts.contains(at) {
                    let i = self.offset + (at.y - a.hosts.y) as usize;
                    self.sel = i;
                    if let Some(h) = self.selected() {
                        self.filter.clear();
                        self.open_tab(Some(h));
                    }
                } else if a.file_rows.contains(at) {
                    self.on_files_click(at.y, a.file_rows);
                } else if a.port_rows.contains(at) {
                    // Like files: the first click selects, a click on the selected row toggles the forward.
                    let i = self.port_offset + (at.y - a.port_rows.y) as usize;
                    let again = self.focus == Focus::Ports && self.port_sel == i;
                    if self.host_ports().is_some_and(|(_, p)| i < p.len()) {
                        self.focus = Focus::Ports;
                        self.port_sel = i;
                        if again && let Some((h, p)) = self.selected_port() {
                            self.toggle_forward(h, p);
                        }
                    }
                } else if a.sidebar.contains(at) {
                    self.focus = Focus::Sidebar;
                } else if a.dock_btn.contains(at) {
                    self.set_dock(!self.dock_open);
                } else if a.dock.contains(at) {
                    self.focus = Focus::Dock;
                } else if a.tabbar.contains(at) {
                    let mut x = a.tabbar.x;
                    for (i, t) in self.tabs.iter().enumerate() {
                        x += tab_label(i, t).chars().count() as u16;
                        if at.x + 3 >= x && at.x < x {
                            self.close_tab(i);
                            break;
                        } else if at.x < x {
                            self.tab = i;
                            self.focus = Focus::Panes;
                            break;
                        }
                    }
                } else if let Some(t) = self.tabs.get_mut(self.tab)
                    && let Some(i) = pane_rects(a.panes, t.panes.len(), t.stacked).iter().position(|r| r.contains(at))
                {
                    t.focus = i;
                    self.focus = Focus::Panes;
                }
            }
            // ponytail: wheel scrolls the host list only; pane scrollback view comes later.
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if a.file_rows.contains(at) => {
                if let Some(t) = self.files_host().map(str::to_string).and_then(|h| self.trees.get_mut(&h)) {
                    let last = t.rows.len().saturating_sub(1);
                    t.sel =
                        if kind == MouseEventKind::ScrollUp { t.sel.saturating_sub(3) } else { (t.sel + 3).min(last) };
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if a.panes.contains(at) => {
                self.scroll_view(if kind == MouseEventKind::ScrollUp { -3 } else { 3 });
            }
            MouseEventKind::ScrollUp if a.sidebar.contains(at) => self.sel = self.sel.saturating_sub(3),
            MouseEventKind::ScrollDown if a.sidebar.contains(at) => self.sel = (self.sel + 3).min(self.last_host()),
            _ => {}
        }
    }
}
