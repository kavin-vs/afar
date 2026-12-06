//! App state and input handling. No drawing in here.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::{Position, Rect};

use crate::Event;
use crate::files::{Tree, parent};
use crate::pane::Pane;
use crate::ports::{self, Tunnel};
use crate::proto::ToAgent;
use crate::remote::{self, Conn};
use crate::ui::{Areas, areas, pane_inner, pane_rects, tab_label};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Sidebar,
    Files,
    Ports,
    Panes,
}

/// State of one forwarded port.
pub enum Fwd {
    Starting,
    Active(Tunnel),
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HostStatus {
    Idle,
    Connecting,
    Connected,
    Failed,
}

pub struct Tab {
    pub panes: Vec<Pane>,
    pub focus: usize,
    /// The first split picks the direction; later splits add panes in that direction.
    // ponytail: one split direction per tab; switch to a split tree when mixed layouts are needed.
    pub stacked: bool,
}

impl Tab {
    pub fn title(&self) -> String {
        self.panes[self.focus].title()
    }
}

pub struct App {
    /// Sidebar entries: `None` is the local machine.
    pub hosts: Vec<Option<String>>,
    /// Typed while the sidebar has focus; narrows the host list.
    pub filter: String,
    /// Index into `shown()`.
    pub sel: usize,
    pub offset: usize,
    pub tabs: Vec<Tab>,
    pub tab: usize,
    pub focus: Focus,
    pub prefix: bool,
    pub quit: bool,
    pub error: Option<String>,
    failed: HashSet<String>,
    /// Live agent connections, one per host.
    conns: HashMap<String, Conn>,
    connecting: HashSet<String>,
    /// Remote file tree per host; kept while the connection lives.
    pub trees: HashMap<String, Tree>,
    next_req: usize,
    /// Listening ports reported by each host's agent.
    pub ports: HashMap<String, Vec<u16>>,
    /// Forwards keyed by (host, remote port).
    pub forwards: HashMap<(String, u16), Fwd>,
    pub port_sel: usize,
    pub port_offset: usize,
    /// One-shot note for the status bar (cleared on the next key).
    pub info: Option<String>,
    area: Rect,
    next_id: usize,
    tx: Sender<Event>,
}

impl App {
    pub fn new(hosts: Vec<String>, tx: Sender<Event>, area: Rect) -> Self {
        let mut hosts: Vec<Option<String>> = hosts.into_iter().map(Some).collect();
        hosts.insert(0, None);
        Self {
            hosts,
            filter: String::new(),
            sel: 0,
            offset: 0,
            tabs: vec![],
            tab: 0,
            focus: Focus::Sidebar,
            prefix: false,
            quit: false,
            error: None,
            failed: HashSet::new(),
            conns: HashMap::new(),
            connecting: HashSet::new(),
            trees: HashMap::new(),
            next_req: 0,
            ports: HashMap::new(),
            forwards: HashMap::new(),
            port_sel: 0,
            port_offset: 0,
            info: None,
            area,
            next_id: 0,
            tx,
        }
    }

    /// Hosts matching the filter (case-insensitive substring). "local" counts as a name.
    pub fn shown(&self) -> Vec<&Option<String>> {
        let f = self.filter.to_lowercase();
        self.hosts.iter().filter(|h| h.as_deref().unwrap_or("local").to_lowercase().contains(&f)).collect()
    }

    /// The host whose files the sidebar shows: the focused pane's host, when it runs on the agent.
    pub fn files_host(&self) -> Option<&str> {
        let tab = self.tabs.get(self.tab)?;
        let p = tab.panes.get(tab.focus)?;
        p.host.as_deref().filter(|h| p.is_remote() && self.conns.contains_key(*h))
    }

    pub fn areas(&self) -> Areas {
        let n = self.host_ports().map_or(0, |(_, p)| p.len());
        areas(self.area, self.files_host().is_some(), n)
    }

    /// Ports of the host whose files are shown, if it reported any.
    pub fn host_ports(&self) -> Option<(&str, &Vec<u16>)> {
        let h = self.files_host()?;
        self.ports.get(h).filter(|p| !p.is_empty()).map(|p| (h, p))
    }

    fn selected_port(&self) -> Option<(String, u16)> {
        self.host_ports().and_then(|(h, p)| p.get(self.port_sel).map(|&p| (h.to_string(), p)))
    }

    fn start_forward(&mut self, host: &str, port: u16) {
        self.forwards.insert((host.to_string(), port), Fwd::Starting);
        ports::start(host.to_string(), port, self.tx.clone());
    }

    /// Click/enter on a port: forward it, or stop the forward.
    fn toggle_forward(&mut self, host: String, port: u16) {
        match self.forwards.remove(&(host.clone(), port)) {
            Some(Fwd::Active(t)) => {
                self.info = Some(format!("stopped forwarding {host}:{port}"));
                ports::stop(host, port, t);
            }
            // Removing the entry cancels it: `Forwarded` will undo the forward when it lands.
            Some(Fwd::Starting) => {}
            Some(Fwd::Failed) | None => self.start_forward(&host, port),
        }
    }

    fn on_forwarded(&mut self, host: String, port: u16, res: Result<Tunnel, String>) {
        let key = (host.clone(), port);
        let starting = matches!(self.forwards.get(&key), Some(Fwd::Starting));
        match res {
            Ok(t) if starting => {
                self.info = Some(format!("{host}:{port} → localhost:{}", t.local));
                self.forwards.insert(key, Fwd::Active(t));
            }
            Err(e) if starting => {
                self.error = Some(format!("forward {host}:{port}: {e}"));
                self.forwards.insert(key, Fwd::Failed);
            }
            // Stopped or disconnected while starting.
            Ok(t) => ports::stop(host, port, t),
            Err(_) => {}
        }
    }

    fn list_dir(&mut self, host: &str, path: String) {
        if let Some(c) = self.conns.get(host) {
            self.next_req += 1;
            remote::send(&c.stdin, &ToAgent::ListDir { req: self.next_req, path });
        }
    }

    /// Selections are clamped where they change, not later in `layout()`: keys arriving in one batch
    /// (fast typing, paste) are handled before the next layout.
    fn last_host(&self) -> usize {
        self.shown().len().saturating_sub(1)
    }

    fn selected(&self) -> Option<Option<String>> {
        self.shown().get(self.sel).map(|h| (*h).clone())
    }

    pub fn status(&self, host: &Option<String>) -> HostStatus {
        let live = self.tabs.iter().flat_map(|t| &t.panes).any(|p| &p.host == host && p.exit_code.is_none());
        match host {
            Some(h) if self.connecting.contains(h) => HostStatus::Connecting,
            Some(h) if self.conns.contains_key(h) => HostStatus::Connected,
            _ if live => HostStatus::Connected,
            Some(h) if self.failed.contains(h) => HostStatus::Failed,
            _ => HostStatus::Idle,
        }
    }

    /// Records the screen size and resizes every pane to fit. Call before each draw.
    pub fn layout(&mut self, area: Rect) {
        self.area = area;
        let a = self.areas();
        match self.files_host().map(str::to_string) {
            Some(h) if !self.trees.contains_key(&h) => {
                self.trees.insert(h.clone(), Tree::default());
                self.list_dir(&h, String::new()); // home
            }
            Some(h) => self.trees.get_mut(&h).unwrap().clamp(a.file_rows.height as usize),
            None if self.focus == Focus::Files => self.focus = Focus::Panes,
            None => {}
        }
        let n = self.host_ports().map_or(0, |(_, p)| p.len());
        if n == 0 && self.focus == Focus::Ports {
            self.focus = Focus::Panes;
        }
        self.port_sel = self.port_sel.min(n.saturating_sub(1));
        let visible = (a.port_rows.height as usize).max(1);
        self.port_offset = self.port_offset.min(self.port_sel).max((self.port_sel + 1).saturating_sub(visible));
        self.sel = self.sel.min(self.shown().len().saturating_sub(1));
        let visible = (a.hosts.height as usize).max(1);
        self.offset = self.offset.min(self.sel).max((self.sel + 1).saturating_sub(visible));
        for tab in &mut self.tabs {
            let rects = pane_rects(a.panes, tab.panes.len(), tab.stacked);
            for (pane, rect) in tab.panes.iter_mut().zip(rects) {
                let inner = pane_inner(rect);
                pane.resize(inner.height.max(1), inner.width.max(1));
            }
        }
    }

    /// Remote hosts go through the agent: attach now if connected, otherwise start connecting and return a pending pane.
    fn spawn(&mut self, host: Option<String>, edit: Option<String>) -> Option<Pane> {
        let inner = pane_inner(self.areas().panes);
        let (rows, cols) = (inner.height.max(1), inner.width.max(1));
        self.next_id += 1;
        if let Some(h) = host.clone() {
            self.failed.remove(&h);
            let mut pane = Pane::pending(self.next_id, h.clone(), rows, cols);
            pane.edit = edit;
            if let Some(conn) = self.conns.get(&h) {
                pane.attach(conn.stdin.clone());
            } else if self.connecting.insert(h.clone()) {
                remote::connect(h, self.tx.clone());
            }
            return Some(pane);
        }
        match Pane::local(self.next_id, None, rows, cols, self.tx.clone()) {
            Ok(p) => {
                self.error = None;
                Some(p)
            }
            Err(e) => {
                self.error = Some(format!("spawn failed: {e}"));
                None
            }
        }
    }

    pub fn open_tab(&mut self, host: Option<String>) {
        self.open_tab_with(host, None);
    }

    /// `afar <host>`: select the host in the sidebar (adding it if ssh config doesn't list it) and connect.
    pub fn open_host(&mut self, host: String) {
        let h = Some(host.clone());
        if !self.hosts.contains(&h) {
            self.hosts.insert(1, h.clone()); // right under "local"
        }
        self.sel = self.shown().iter().position(|x| **x == h).unwrap_or(0);
        self.open_tab(h);
    }

    fn open_tab_with(&mut self, host: Option<String>, edit: Option<String>) {
        if let Some(pane) = self.spawn(host, edit) {
            self.tabs.push(Tab { panes: vec![pane], focus: 0, stacked: false });
            self.tab = self.tabs.len() - 1;
            self.focus = Focus::Panes;
        }
    }

    /// A new pane on the same host as the focused one.
    fn split(&mut self, stacked: bool) {
        let Some(host) = self.tabs.get(self.tab).map(|t| t.panes[t.focus].host.clone()) else { return };
        if let Some(pane) = self.spawn(host, None) {
            let tab = &mut self.tabs[self.tab];
            if tab.panes.len() == 1 {
                tab.stacked = stacked;
            }
            tab.focus += 1;
            tab.panes.insert(tab.focus, pane);
            self.focus = Focus::Panes;
        }
    }

    fn close_pane(&mut self) {
        if let Some(id) = self.tabs.get(self.tab).map(|t| t.panes[t.focus].id) {
            self.remove_pane(id);
        }
    }

    fn remove_pane(&mut self, id: usize) {
        let Some((ti, pi)) =
            self.tabs.iter().enumerate().find_map(|(ti, t)| t.panes.iter().position(|p| p.id == id).map(|pi| (ti, pi)))
        else {
            return;
        };
        let tab = &mut self.tabs[ti];
        tab.panes.remove(pi);
        if tab.focus > pi || tab.focus >= tab.panes.len() {
            tab.focus = tab.focus.saturating_sub(1);
        }
        if tab.panes.is_empty() {
            self.tabs.remove(ti);
            if self.tab > ti || self.tab >= self.tabs.len() {
                self.tab = self.tab.saturating_sub(1);
            }
        }
        if self.tabs.is_empty() {
            self.focus = Focus::Sidebar;
        }
    }

    fn restart_focused(&mut self) {
        let Some((host, edit)) =
            self.tabs.get(self.tab).map(|t| (t.panes[t.focus].host.clone(), t.panes[t.focus].edit.clone()))
        else {
            return;
        };
        if let Some(pane) = self.spawn(host, edit) {
            let tab = &mut self.tabs[self.tab];
            tab.panes[tab.focus] = pane;
        }
    }

    fn pane_mut(&mut self, id: usize) -> Option<&mut Pane> {
        self.tabs.iter_mut().flat_map(|t| &mut t.panes).find(|p| p.id == id)
    }

    fn on_connected(&mut self, host: String, res: Result<Conn, String>) {
        self.connecting.remove(&host);
        let pending = self
            .tabs
            .iter_mut()
            .flat_map(|t| &mut t.panes)
            .filter(|p| p.host.as_ref() == Some(&host) && p.is_pending());
        match res {
            Ok(conn) => {
                for p in pending {
                    p.attach(conn.stdin.clone());
                }
                remote::send(&conn.stdin, &ToAgent::WatchPorts);
                self.conns.insert(host, conn);
            }
            // No agent: run plain `ssh host` in a local PTY instead. It can show prompts and errors to the user.
            Err(reason) => {
                for p in pending {
                    let (r, c) = p.parser.lock().unwrap().screen().size();
                    match Pane::local(p.id, p.host.clone(), r.get(), c.get(), self.tx.clone()) {
                        Ok(local) => *p = local,
                        Err(e) => {
                            p.feed(format!("{e}\r\n").as_bytes());
                            p.exit_code = Some(1);
                        }
                    }
                }
                // The hint is what to do; the raw reason is the fallback when we don't recognize the error.
                let why = remote::hint(&reason, &host).unwrap_or(reason);
                self.error = Some(format!("{host}: plain ssh, {why}"));
            }
        }
    }

    fn focused_pane(&mut self) -> Option<&mut Pane> {
        let tab = self.tabs.get_mut(self.tab)?;
        tab.panes.get_mut(tab.focus)
    }

    fn cycle(i: usize, len: usize, fwd: bool) -> usize {
        if len == 0 {
            0
        } else if fwd {
            (i + 1) % len
        } else {
            (i + len - 1) % len
        }
    }

    pub fn handle(&mut self, ev: Event) {
        match ev {
            Event::Output => {}
            Event::Exited(id) => {
                let failed = self.tabs.iter_mut().flat_map(|t| &mut t.panes).find(|p| p.id == id).and_then(|p| {
                    p.mark_exited();
                    (p.exit_code == Some(255)).then(|| p.host.clone()).flatten().map(|h| (h, p.screen_text()))
                });
                // A plain ssh pane exited 255: ssh printed why in the pane, so turn that into a hint.
                if let Some((h, text)) = failed {
                    if let Some(why) = remote::hint(&text, &h) {
                        self.error = Some(format!("{h}: {why}"));
                    }
                    self.failed.insert(h);
                }
            }
            Event::Connected(host, res) => self.on_connected(host, res),
            Event::RemoteData(id, data) => {
                if let Some(p) = self.pane_mut(id) {
                    p.feed(&data);
                }
            }
            Event::RemoteExit(id, code) => {
                let Some(p) = self.pane_mut(id) else { return };
                p.exit_code = Some(code);
                // A clean editor exit closes its tab, like closing a file tab in VS Code.
                if code == 0 && p.edit.is_some() {
                    self.remove_pane(id);
                }
            }
            Event::Dir(host, path, entries) => {
                if let Some(t) = self.trees.get_mut(&host) {
                    t.apply(&path, entries);
                }
            }
            Event::AgentError(host, msg) => self.error = Some(format!("{host}: {msg}")),
            Event::Ports(host, now) => {
                // VS Code behavior: a port that starts listening after we connected is forwarded automatically.
                for p in ports::new_ports(self.ports.get(&host), &now) {
                    if !self.forwards.contains_key(&(host.clone(), p)) {
                        self.start_forward(&host, p);
                    }
                }
                self.ports.insert(host, now);
            }
            Event::Forwarded(host, port, res) => self.on_forwarded(host, port, res),
            Event::Disconnected(host) => {
                self.conns.remove(&host);
                self.trees.remove(&host);
                self.ports.remove(&host);
                // The ControlMaster (and with it every forward) goes away with the connection.
                self.forwards.retain(|(h, _), _| h != &host);
                self.failed.insert(host.clone());
                for p in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
                    if p.host.as_ref() == Some(&host) && p.is_remote() && p.exit_code.is_none() {
                        p.feed(b"\r\n[connection lost]\r\n");
                        p.exit_code = Some(255);
                    }
                }
            }
            Event::Input(CtEvent::Key(key)) if key.kind != KeyEventKind::Release => self.on_key(key),
            Event::Input(CtEvent::Mouse(m)) => self.on_mouse(m.kind, Position::new(m.column, m.row)),
            Event::Input(_) => {}
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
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
                        self.open_tab(h);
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
            Focus::Panes => {
                let Some(p) = self.focused_pane() else { return };
                if p.exit_code.is_none() {
                    p.send_key(key);
                } else if key.code == KeyCode::Enter {
                    self.restart_focused();
                }
            }
        }
    }

    fn on_files_key(&mut self, code: KeyCode) {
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
            KeyCode::Enter => self.open_tab_with(Some(host), Some(row.path)),
            KeyCode::Left if row.dir && row.open && row.depth > 0 => t.collapse(t.sel),
            KeyCode::Left => match t.parent_index(t.sel) {
                Some(i) => t.sel = i,
                None => self.list_dir(&host, parent(&row.path)), // at the root: go up a level
            },
            KeyCode::Esc => self.focus = Focus::Panes,
            _ => {}
        }
    }

    /// Click on a file row: select it; a click on an already-selected row opens/toggles it.
    fn on_files_click(&mut self, y: u16, file_rows: Rect) {
        let Some(t) = self.files_host().and_then(|h| self.trees.get(h)) else { return };
        let i = t.offset + (y - file_rows.y) as usize;
        if i >= t.rows.len() {
            return;
        }
        let again = self.focus == Focus::Files && t.sel == i;
        self.focus = Focus::Files;
        if let Some(t) = self.files_host().map(str::to_string).and_then(|h| self.trees.get_mut(&h)) {
            t.sel = i;
        }
        if again {
            self.on_files_key(KeyCode::Enter);
        }
    }

    fn on_mouse(&mut self, kind: MouseEventKind, at: Position) {
        let a = self.areas();
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if a.hosts.contains(at) {
                    let i = self.offset + (at.y - a.hosts.y) as usize;
                    self.sel = i;
                    if let Some(h) = self.selected() {
                        self.filter.clear();
                        self.open_tab(h);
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
                } else if a.tabbar.contains(at) {
                    let mut x = a.tabbar.x;
                    for (i, t) in self.tabs.iter().enumerate() {
                        x += tab_label(i, &t.title()).chars().count() as u16;
                        if at.x < x {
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
            MouseEventKind::ScrollUp if a.sidebar.contains(at) => self.sel = self.sel.saturating_sub(3),
            MouseEventKind::ScrollDown if a.sidebar.contains(at) => self.sel = (self.sel + 3).min(self.last_host()),
            _ => {}
        }
    }
}

#[cfg(test)]
impl App {
    /// Pretends `host` is connected; returns the buffer that collects messages sent to its agent.
    pub fn fake_conn(&mut self, host: &str) -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
        let (conn, buf) = Conn::fake();
        self.conns.insert(host.into(), conn);
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Entry;

    fn sent(buf: &std::sync::Mutex<Vec<u8>>) -> Vec<ToAgent> {
        let msgs = std::mem::take(&mut *buf.lock().unwrap());
        msgs.split(|&b| b == b'\n').filter(|l| !l.is_empty()).map(|l| serde_json::from_slice(l).unwrap()).collect()
    }

    fn key(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.layout(app.area);
    }

    #[test]
    fn file_tree_browse_and_edit() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 100, 30));
        let buf = app.fake_conn("web");
        app.open_tab(Some("web".into()));
        app.layout(app.area);
        let id = app.tabs[0].panes[0].id;
        let first = sent(&buf);
        assert!(matches!(first[0], ToAgent::Open { id: i, .. } if i == id), "attached at once: {first:?}");
        assert!(first.contains(&ToAgent::ListDir { req: 1, path: "".into() }), "root listing requested: {first:?}");
        assert_eq!(app.files_host(), Some("web"));

        let entries = vec![Entry { name: "src".into(), dir: true }, Entry { name: "a.txt".into(), dir: false }];
        app.handle(Event::Dir("web".into(), "/home/u".into(), entries));
        prefixed(&mut app, KeyCode::Char('f'));
        assert_eq!(app.focus, Focus::Files);

        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Enter);
        assert_eq!(sent(&buf), [ToAgent::ListDir { req: 2, path: "/home/u/src".into() }]);
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.tabs.len(), 2, "file opens in a new tab");
        assert_eq!(app.tabs[1].title(), "web:a.txt");
        let edit_id = app.tabs[1].panes[0].id;
        assert!(
            matches!(&sent(&buf)[..], [ToAgent::Edit { id, path, .. }] if *id == edit_id && path == "/home/u/a.txt")
        );

        app.handle(Event::RemoteExit(edit_id, 0));
        assert_eq!((app.tabs.len(), app.tab), (1, 0), "clean editor exit closes its tab");
        app.handle(Event::RemoteExit(id, 1));
        assert_eq!(app.tabs.len(), 1, "a shell exit keeps the pane so the user can read it");

        // At the root, ← asks for the parent directory.
        app.focus = Focus::Files;
        app.tabs[0].panes[0].exit_code = None;
        key(&mut app, KeyCode::Home);
        key(&mut app, KeyCode::Left);
        assert_eq!(sent(&buf), [ToAgent::ListDir { req: 3, path: "/home".into() }]);

        app.handle(Event::Disconnected("web".into()));
        assert!(app.trees.is_empty() && app.files_host().is_none());
        app.layout(app.area);
        assert_ne!(app.focus, Focus::Files, "files focus is dropped when the host goes away");
    }

    #[test]
    fn end_then_enter_in_one_batch_acts_on_last_row() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 100, 30));
        let buf = app.fake_conn("web");
        app.open_tab(Some("web".into()));
        app.layout(app.area);
        let entries = vec![Entry { name: "d".into(), dir: true }, Entry { name: "f".into(), dir: false }];
        app.handle(Event::Dir("web".into(), "/r".into(), entries));
        sent(&buf);
        app.focus = Focus::Files;
        // No layout() between keys: this is how a burst of input is handled.
        for code in [KeyCode::End, KeyCode::Down, KeyCode::Enter] {
            app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        assert!(matches!(&sent(&buf)[..], [ToAgent::Edit { path, .. }] if path == "/r/f"));

        app.focus = Focus::Sidebar;
        for code in [KeyCode::End, KeyCode::Down] {
            app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        assert_eq!(app.selected(), Some(Some("web".into())), "host list clamps too");
    }

    #[test]
    fn ports_auto_forward_toggle_and_cleanup() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 100, 30));
        let buf = app.fake_conn("web");
        app.open_tab(Some("web".into()));
        app.layout(app.area);
        sent(&buf);
        let (c, _) = Conn::fake();
        app.on_connected("web".into(), Ok(c));
        // on_connected replaced the conn with a new fake; we only check the message went to it via its own buffer.
        let buf = app.fake_conn("web");
        let key_of = |p: u16| ("web".to_string(), p);

        app.handle(Event::Ports("web".into(), vec![22, 5432]));
        assert!(app.forwards.is_empty(), "ports present at connect are listed, not forwarded");
        app.handle(Event::Ports("web".into(), vec![22, 3000, 5432]));
        assert!(matches!(app.forwards.get(&key_of(3000)), Some(Fwd::Starting)), "new port auto-forwards");
        app.handle(Event::Forwarded("web".into(), 3000, Ok(Tunnel::fake(3000))));
        assert!(matches!(app.forwards.get(&key_of(3000)), Some(Fwd::Active(t)) if t.local == 3000));
        assert!(app.info.as_deref().unwrap().contains("localhost:3000"));

        // Keyboard: ctrl+b P, select 3000 (row 1), enter stops; enter again restarts; a failure is shown.
        app.layout(app.area);
        prefixed(&mut app, KeyCode::Char('P'));
        assert_eq!(app.focus, Focus::Ports);
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Enter);
        assert!(!app.forwards.contains_key(&key_of(3000)), "enter stops an active forward");
        key(&mut app, KeyCode::Enter);
        assert!(matches!(app.forwards.get(&key_of(3000)), Some(Fwd::Starting)));
        app.handle(Event::Forwarded("web".into(), 3000, Err("bind: in use".into())));
        assert!(matches!(app.forwards.get(&key_of(3000)), Some(Fwd::Failed)));
        assert!(app.error.as_deref().unwrap().contains("bind: in use"));

        // Toggling while starting cancels; the late success is undone, not shown as active.
        key(&mut app, KeyCode::Enter); // failed → starting
        key(&mut app, KeyCode::Enter); // starting → cancelled
        app.handle(Event::Forwarded("web".into(), 3000, Ok(Tunnel::fake(3000))));
        assert!(!app.forwards.contains_key(&key_of(3000)));
        assert!(sent(&buf).is_empty(), "forwarding never goes through the agent channel");

        app.start_forward("web", 5432);
        app.handle(Event::Disconnected("web".into()));
        assert!(app.forwards.is_empty() && app.ports.is_empty());
        app.layout(app.area);
        assert_ne!(app.focus, Focus::Ports);
    }

    #[test]
    fn open_host_from_cli() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["a".into(), "b".into()], tx, Rect::new(0, 0, 100, 30));
        app.fake_conn("b");
        app.fake_conn("me@x");
        app.open_host("b".into());
        assert_eq!((app.sel, app.tabs.len(), app.hosts.len()), (2, 1, 3), "listed host is selected, not duplicated");
        app.open_host("me@x".into());
        assert_eq!(app.hosts[1], Some("me@x".into()), "unlisted host is added under local");
        assert_eq!((app.sel, app.tabs.len(), app.focus), (1, 2, Focus::Panes));
    }

    #[test]
    fn ssh_failures_show_a_hint() {
        // No panes: a pending pane would fall back to a real `ssh` process, and tests never spawn ssh.
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 100, 30));
        app.on_connected("web".into(), Err("Permission denied (publickey).".into()));
        assert!(app.error.as_deref().unwrap().contains("ssh-add"), "{:?}", app.error);
        app.on_connected("web".into(), Err("weird new failure".into()));
        assert_eq!(app.error.as_deref(), Some("web: plain ssh, weird new failure"));
    }

    #[test]
    fn connect_asks_agent_for_ports() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec![], tx, Rect::new(0, 0, 100, 30));
        let (conn, buf) = Conn::fake();
        app.on_connected("h".into(), Ok(conn));
        assert_eq!(sent(&buf), [ToAgent::WatchPorts]);
    }

    #[test]
    fn plain_and_local_panes_have_no_file_tree() {
        let mut app = app_with_tabs(&["a"]);
        app.fake_conn("a");
        assert_eq!(app.files_host(), None, "pending pane is not on the agent yet");
        prefixed(&mut app, KeyCode::Char('f'));
        assert_eq!(app.focus, Focus::Panes);
    }

    #[test]
    fn filter_narrows_and_clamps_selection() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web-1".into(), "DB".into(), "web-2".into()], tx, Rect::new(0, 0, 80, 24));
        assert_eq!(app.shown().len(), 4); // local + 3
        app.sel = 3;
        for c in "WEB".chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT));
        }
        assert_eq!(app.shown(), [&Some("web-1".to_string()), &Some("web-2".to_string())]);
        app.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        app.layout(Rect::new(0, 0, 80, 24));
        assert_eq!(app.selected(), Some(Some("web-2".into())));
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.filter.is_empty());
        app.filter = "loc".into();
        assert_eq!(app.shown(), [&None]);
    }

    fn app_with_tabs(hosts: &[&str]) -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec![], tx, Rect::new(0, 0, 80, 24));
        for (i, h) in hosts.iter().enumerate() {
            let pane = Pane::pending(i + 1, h.to_string(), 10, 40);
            app.tabs.push(Tab { panes: vec![pane], focus: 0, stacked: false });
        }
        app.next_id = hosts.len();
        app.focus = Focus::Panes;
        app
    }

    fn prefixed(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert!(app.prefix);
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(!app.prefix, "prefix is one-shot");
    }

    #[test]
    fn prefix_keys_switch_and_close_tabs() {
        let mut app = app_with_tabs(&["a", "b", "c"]);
        prefixed(&mut app, KeyCode::Char('2'));
        assert_eq!(app.tab, 1);
        prefixed(&mut app, KeyCode::Char('9')); // no tab 9: ignored
        assert_eq!(app.tab, 1);
        prefixed(&mut app, KeyCode::Char('n'));
        prefixed(&mut app, KeyCode::Char('n'));
        assert_eq!(app.tab, 0, "next wraps");
        prefixed(&mut app, KeyCode::Char('p'));
        assert_eq!(app.tab, 2, "prev wraps");
        prefixed(&mut app, KeyCode::Char('x'));
        assert_eq!((app.tabs.len(), app.tab), (2, 1), "closing the last tab clamps the index");
        prefixed(&mut app, KeyCode::Char('x'));
        prefixed(&mut app, KeyCode::Char('x'));
        assert!(app.tabs.is_empty());
        assert_eq!(app.focus, Focus::Sidebar);
        prefixed(&mut app, KeyCode::Char('h'));
        prefixed(&mut app, KeyCode::Char('q'));
        assert!(app.quit);
    }

    #[test]
    fn host_status_follows_connection_events() {
        let mut app = app_with_tabs(&["h"]);
        let h = Some("h".to_string());
        assert_eq!(app.status(&Some("other".into())), HostStatus::Idle);
        app.connecting.insert("h".into());
        assert_eq!(app.status(&h), HostStatus::Connecting);
        app.connecting.clear();
        assert_eq!(app.status(&h), HostStatus::Connected, "a live pane counts as connected");
        app.handle(Event::RemoteExit(1, 255));
        app.handle(Event::Disconnected("h".into()));
        assert_eq!(app.tabs[0].panes[0].exit_code, Some(255));
        assert_eq!(app.status(&h), HostStatus::Failed);
    }

    #[test]
    fn mouse_focuses_tabs_and_panes() {
        let mut app = app_with_tabs(&["a", "b"]);
        app.tabs[1].panes.push(Pane::pending(9, "b".into(), 10, 20));
        app.focus = Focus::Sidebar;
        let a = app.areas();
        // " 1:a " is 5 columns wide, so this click lands on the second tab.
        app.on_mouse(MouseEventKind::Down(MouseButton::Left), Position::new(a.tabbar.x + 6, a.tabbar.y));
        assert_eq!((app.tab, app.focus), (1, Focus::Panes));
        let right = pane_rects(a.panes, 2, false)[1];
        app.on_mouse(MouseEventKind::Down(MouseButton::Left), Position::new(right.x + 1, right.y + 1));
        assert_eq!(app.tabs[1].focus, 1);
        app.on_mouse(MouseEventKind::Down(MouseButton::Left), Position::new(0, 0));
        assert_eq!(app.focus, Focus::Sidebar);
    }

    #[test]
    fn exited_pane_ignores_keys_and_cycle_handles_empty() {
        let mut app = app_with_tabs(&["a"]);
        app.tabs[0].panes[0].exit_code = Some(0);
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert!(app.filter.is_empty());
        assert_eq!(App::cycle(0, 0, true), 0);
        assert_eq!(App::cycle(0, 3, false), 2);
    }
}
