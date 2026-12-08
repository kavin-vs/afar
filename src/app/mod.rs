//! App state and input handling. No drawing in here.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crossterm::event::{Event as CtEvent, KeyEventKind};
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
    /// The terminal dock under the tabs.
    Dock,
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

/// A connection that dies sooner than this is not reconnected automatically.
const MIN_LIFETIME: Duration = Duration::from_secs(10);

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
    /// Sidebar entries: host aliases from ssh config (plus one given on the command line).
    pub hosts: Vec<String>,
    /// Typed while the sidebar has focus; narrows the host list.
    pub filter: String,
    /// Index into `shown()`.
    pub sel: usize,
    pub offset: usize,
    pub tabs: Vec<Tab>,
    pub tab: usize,
    /// Dock terminals, one per host (`None` = this machine); the dock shows the current tab's host.
    pub dock: HashMap<Option<String>, Pane>,
    pub dock_open: bool,
    pub focus: Focus,
    pub prefix: bool,
    pub quit: bool,
    pub error: Option<String>,
    failed: HashSet<String>,
    /// Live agent connections, one per host.
    conns: HashMap<String, Conn>,
    connecting: HashSet<String>,
    /// Hosts whose lost panes wait on the current connect attempt (a failure must not fall back to plain ssh).
    reconnecting: HashSet<String>,
    connected_at: HashMap<String, Instant>,
    /// `remote::connect`; tests swap in a no-op so they never spawn ssh.
    connect: fn(String, Sender<Event>),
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
        Self {
            hosts,
            filter: String::new(),
            sel: 0,
            offset: 0,
            tabs: vec![],
            tab: 0,
            dock: HashMap::new(),
            dock_open: false,
            focus: Focus::Sidebar,
            prefix: false,
            quit: false,
            error: None,
            failed: HashSet::new(),
            conns: HashMap::new(),
            connecting: HashSet::new(),
            reconnecting: HashSet::new(),
            connected_at: HashMap::new(),
            connect: if cfg!(test) { |_, _| {} } else { remote::connect },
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

    /// Hosts matching the filter (case-insensitive substring).
    pub fn shown(&self) -> Vec<&String> {
        let f = self.filter.to_lowercase();
        self.hosts.iter().filter(|h| h.to_lowercase().contains(&f)).collect()
    }

    /// The host whose files the right panel shows: the focused pane's host, when it runs on the agent
    /// (a shell or editor there, or a file view of it).
    pub fn files_host(&self) -> Option<&str> {
        let tab = self.tabs.get(self.tab)?;
        let p = tab.panes.get(tab.focus)?;
        p.host.as_deref().filter(|h| (p.is_remote() || p.view.is_some()) && self.conns.contains_key(*h))
    }

    /// The focused pane is a file view.
    pub fn viewing(&self) -> bool {
        self.tabs.get(self.tab).and_then(|t| t.panes.get(t.focus)).is_some_and(|p| p.view.is_some())
    }

    pub fn areas(&self) -> Areas {
        let n = self.host_ports().map_or(0, |(_, p)| p.len());
        areas(self.area, self.files_host().is_some(), n, self.dock_open)
    }

    /// Host of the focused tab's pane; `None` = this machine (also when no tab is open).
    pub fn current_host(&self) -> Option<String> {
        self.tabs.get(self.tab).and_then(|t| t.panes[t.focus].host.clone())
    }

    /// The dock terminal on screen, if the dock is open.
    pub fn dock_pane(&self) -> Option<&Pane> {
        self.dock.get(&self.current_host()).filter(|_| self.dock_open)
    }

    /// Shows the dock (starting a terminal on the current host if it has none) or hides it.
    fn set_dock(&mut self, open: bool) {
        self.dock_open = open;
        if open {
            self.ensure_dock();
            self.focus = Focus::Dock;
        } else if self.focus == Focus::Dock {
            self.focus = if self.tabs.is_empty() { Focus::Sidebar } else { Focus::Panes };
        }
    }

    /// `ctrl+b t`: show and focus the dock; when it already has focus, hide it.
    fn toggle_dock(&mut self) {
        if self.dock_open && self.focus != Focus::Dock {
            self.focus = Focus::Dock;
        } else {
            self.set_dock(!self.dock_open);
        }
    }

    fn ensure_dock(&mut self) {
        let host = self.current_host();
        if self.dock.contains_key(&host) {
            return;
        }
        match self.spawn(host.clone(), None) {
            Some(p) => {
                self.dock.insert(host, p);
            }
            // Spawn failed (the error is in the status bar): close rather than retry on every redraw.
            None => self.set_dock(false),
        }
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

    fn selected(&self) -> Option<String> {
        self.shown().get(self.sel).map(|h| (*h).clone())
    }

    pub fn status(&self, host: &str) -> HostStatus {
        let live =
            self.tabs.iter().flat_map(|t| &t.panes).any(|p| p.host.as_deref() == Some(host) && p.exit_code.is_none());
        if self.connecting.contains(host) {
            HostStatus::Connecting
        } else if self.conns.contains_key(host) || live {
            HostStatus::Connected
        } else if self.failed.contains(host) {
            HostStatus::Failed
        } else {
            HostStatus::Idle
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
        if self.dock_open {
            self.ensure_dock(); // the tab may have moved to another host
            let inner = pane_inner(a.dock);
            for p in self.dock.values_mut() {
                p.resize(inner.height.max(1), inner.width.max(1));
            }
        } else if self.focus == Focus::Dock {
            self.focus = Focus::Panes;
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
                (self.connect)(h, self.tx.clone());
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

    /// `afar-cli <host>`: select the host in the sidebar (adding it if ssh config doesn't list it) and connect.
    pub fn open_host(&mut self, host: String) {
        if !self.hosts.contains(&host) {
            self.hosts.insert(0, host.clone());
        }
        self.sel = self.shown().iter().position(|x| **x == host).unwrap_or(0);
        self.open_tab(Some(host));
    }

    fn open_tab_with(&mut self, host: Option<String>, edit: Option<String>) {
        if let Some(pane) = self.spawn(host, edit) {
            self.tabs.push(Tab { panes: vec![pane], focus: 0, stacked: false });
            self.tab = self.tabs.len() - 1;
            self.focus = Focus::Panes;
        }
    }

    /// Opens a read-only view of a remote file in a tab, or switches to the tab that already shows it.
    fn open_file(&mut self, host: String, path: String) {
        let shows = |p: &Pane| p.view.is_some() && p.host.as_ref() == Some(&host) && p.edit.as_ref() == Some(&path);
        if let Some(i) = self.tabs.iter().position(|t| t.panes.iter().any(shows)) {
            self.tab = i;
            self.focus = Focus::Panes;
            return;
        }
        let inner = pane_inner(self.areas().panes);
        self.next_id += 1;
        let pane = Pane::viewer(self.next_id, host.clone(), path.clone(), inner.height.max(1), inner.width.max(1));
        self.read_file(&host, path);
        self.tabs.push(Tab { panes: vec![pane], focus: 0, stacked: false });
        self.tab = self.tabs.len() - 1;
        self.focus = Focus::Panes;
    }

    fn read_file(&mut self, host: &str, path: String) {
        if let Some(c) = self.conns.get(host) {
            self.next_req += 1;
            remote::send(&c.stdin, &ToAgent::ReadFile { req: self.next_req, path });
        }
    }

    /// Asks again for `path` if a view shows it (after an editor saved it, or on `r`).
    fn reload_views(&mut self, host: &str, path: &str) {
        let shown = self
            .tabs
            .iter()
            .flat_map(|t| &t.panes)
            .any(|p| p.view.is_some() && p.host.as_deref() == Some(host) && p.edit.as_deref() == Some(path));
        if shown {
            self.read_file(host, path.to_string());
        }
    }

    /// Closes tab `i` and every pane in it.
    fn close_tab(&mut self, i: usize) {
        let ids: Vec<usize> = self.tabs.get(i).map_or(vec![], |t| t.panes.iter().map(|p| p.id).collect());
        for id in ids {
            self.remove_pane(id);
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
        if self.focus == Focus::Dock {
            self.dock.remove(&self.current_host());
            return self.set_dock(false);
        }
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

    /// Reattach every lost pane of `host` in place, through a new connection (or one that came up meanwhile).
    fn reconnect(&mut self, host: &str) {
        let conn = self.conns.get(host).map(|c| c.stdin.clone());
        let mut any = false;
        let panes = self.tabs.iter_mut().flat_map(|t| &mut t.panes).chain(self.dock.values_mut());
        for p in panes.filter(|p| p.lost && p.host.as_deref() == Some(host)) {
            p.reset_pending();
            if let Some(stdin) = &conn {
                p.attach(stdin.clone());
            }
            any = true;
        }
        if any && conn.is_none() {
            self.failed.remove(host);
            self.reconnecting.insert(host.to_string());
            if self.connecting.insert(host.to_string()) {
                (self.connect)(host.to_string(), self.tx.clone());
            }
        }
    }

    fn pane_mut(&mut self, id: usize) -> Option<&mut Pane> {
        self.tabs.iter_mut().flat_map(|t| &mut t.panes).chain(self.dock.values_mut()).find(|p| p.id == id)
    }

    fn on_connected(&mut self, host: String, res: Result<Conn, String>) {
        self.connecting.remove(&host);
        let reconnecting = self.reconnecting.remove(&host);
        let pending = self
            .tabs
            .iter_mut()
            .flat_map(|t| &mut t.panes)
            .chain(self.dock.values_mut())
            .filter(|p| p.host.as_ref() == Some(&host) && p.is_pending());
        match res {
            Ok(conn) => {
                for p in pending {
                    p.attach(conn.stdin.clone());
                }
                remote::send(&conn.stdin, &ToAgent::WatchPorts);
                self.connected_at.insert(host.clone(), Instant::now());
                self.conns.insert(host, conn);
            }
            // The host worked before, so this is most likely the network: keep the panes and let the user retry,
            // rather than turning them into plain ssh.
            Err(reason) if reconnecting => {
                let why = remote::hint(&reason, &host).unwrap_or(reason);
                for p in pending {
                    p.feed(format!("[reconnect failed: {why}]\r\n").as_bytes());
                    p.exit_code = Some(255);
                    p.lost = true;
                }
                self.failed.insert(host.clone());
                self.error = Some(format!("{host}: reconnect failed, {why}"));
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
        if self.focus == Focus::Dock {
            let host = self.current_host();
            return self.dock.get_mut(&host);
        }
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
                let failed = self.pane_mut(id).and_then(|p| {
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
                // A clean editor exit closes its tab, like closing a file tab in VS Code, and refreshes the file's view.
                if code == 0
                    && let (Some(h), Some(path)) = (p.host.clone(), p.edit.clone())
                {
                    self.remove_pane(id);
                    self.reload_views(&h, &path);
                }
            }
            Event::File(host, path, res) => {
                for p in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
                    if p.host.as_ref() == Some(&host)
                        && p.edit.as_ref() == Some(&path)
                        && let Some(v) = &mut p.view
                    {
                        v.set(res.clone());
                    }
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
                for p in self.tabs.iter_mut().flat_map(|t| &mut t.panes).chain(self.dock.values_mut()) {
                    if p.host.as_ref() == Some(&host) && p.is_remote() && p.exit_code.is_none() {
                        p.feed(b"\r\n[connection lost]\r\n");
                        p.exit_code = Some(255);
                        p.lost = true;
                    }
                }
                // VS Code behavior: try once on our own. Not when the connection died young: that is a crash
                // loop, not a dropped link, and retrying would spin.
                if self.connected_at.remove(&host).is_none_or(|t| t.elapsed() >= MIN_LIFETIME) {
                    self.reconnect(&host);
                }
            }
            Event::Input(CtEvent::Key(key)) if key.kind != KeyEventKind::Release => self.on_key(key),
            Event::Input(CtEvent::Mouse(m)) => self.on_mouse(m.kind, Position::new(m.column, m.row)),
            Event::Input(_) => {}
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

mod input;
#[cfg(test)]
mod tests;
