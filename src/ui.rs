//! Layout geometry and rendering. Rendering only reads App, it never changes it.

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use crate::app::{App, Focus, Fwd, HostStatus, Tab};

const SIDEBAR_WIDTH: u16 = 28;
const PANEL_WIDTH: u16 = 32;

pub struct Areas {
    pub sidebar: Rect,
    /// The host rows inside the sidebar.
    pub hosts: Rect,
    /// Right-hand panel with FILES and PORTS; zero width when no remote pane is focused.
    pub panel: Rect,
    /// FILES section (header row + rows) inside the panel.
    pub files: Rect,
    pub file_rows: Rect,
    /// PORTS section under FILES (header row + rows); zero height when no ports are known.
    pub ports: Rect,
    pub port_rows: Rect,
    pub tabbar: Rect,
    /// Button at the right end of the tab bar that shows/hides the terminal dock.
    pub dock_btn: Rect,
    pub panes: Rect,
    /// Terminal dock across the bottom of the middle area; zero height when hidden.
    pub dock: Rect,
    pub status: Rect,
}

pub const DOCK_LABEL: &str = " >_ terminal ";

/// `ports` = number of ports to list (the section shows at most 6 rows and scrolls). `dock` = terminal dock shown.
pub fn areas(area: Rect, show_files: bool, ports: usize, dock: bool) -> Areas {
    let [body, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let [sidebar, main] = Layout::horizontal([Constraint::Length(SIDEBAR_WIDTH), Constraint::Min(1)]).areas(body);
    let (main, panel) = if show_files {
        let [m, p] = Layout::horizontal([Constraint::Min(1), Constraint::Length(PANEL_WIDTH)]).areas(main);
        (m, p)
    } else {
        (main, Rect { x: main.right(), width: 0, ..main })
    };
    let [tabbar, work] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(main);
    let (panes, dock) = if dock {
        let [p, d] = Layout::vertical([Constraint::Min(3), Constraint::Percentage(40)]).areas(work);
        (p, d)
    } else {
        (work, Rect { y: work.bottom(), height: 0, ..work })
    };
    let w = (DOCK_LABEL.len() as u16).min(tabbar.width);
    let dock_btn = Rect { x: tabbar.right() - w, width: w, ..tabbar };
    let inner = Block::new().borders(Borders::RIGHT).inner(sidebar);
    // Row 0: app title, row 1: "HOSTS" header, rest: host list.
    let hosts = Rect { y: inner.y + 2, height: inner.height.saturating_sub(2), ..inner };
    let side = Block::new().borders(Borders::LEFT).inner(panel);
    let ports_h = if show_files && ports > 0 { ports.min(6) as u16 + 1 } else { 0 };
    let [files, ports] = Layout::vertical([Constraint::Min(0), Constraint::Length(ports_h)]).areas(side);
    let rows_of = |r: Rect| Rect { y: r.y + 1, height: r.height.saturating_sub(1), ..r };
    Areas {
        sidebar,
        hosts,
        panel,
        files,
        file_rows: rows_of(files),
        ports,
        port_rows: rows_of(ports),
        tabbar,
        dock_btn,
        panes,
        dock,
        status,
    }
}

/// Outer rects of a tab's panes: equal splits in one direction.
pub fn pane_rects(area: Rect, n: usize, stacked: bool) -> Vec<Rect> {
    let dir = if stacked { Direction::Vertical } else { Direction::Horizontal };
    Layout::default().direction(dir).constraints(vec![Constraint::Ratio(1, n.max(1) as u32); n]).split(area).to_vec()
}

pub fn pane_inner(rect: Rect) -> Rect {
    Block::bordered().inner(rect)
}

/// ` 1:web × `, or ` 2:≡ main.rs × ` for a file. The last 3 columns are the close button.
pub fn tab_label(i: usize, tab: &Tab) -> String {
    let icon = if tab.panes[tab.focus].edit.is_some() { "≡ " } else { "" };
    format!(" {}:{icon}{} × ", i + 1, tab.title())
}

pub fn draw(f: &mut Frame, app: &App) {
    let ports = app.host_ports().map_or(0, |(_, p)| p.len());
    let a = areas(f.area(), app.files_host().is_some(), ports, app.dock_open);
    draw_sidebar(f, app, &a);
    draw_panel(f, app, &a);
    draw_tabbar(f, app, &a);
    draw_panes(f, app, a.panes);
    if let Some(p) = app.dock_pane() {
        let title = format!("terminal · {}", p.host.as_deref().unwrap_or("local"));
        draw_pane(f, p, a.dock, &title, app.focus == Focus::Dock);
    }
    draw_status(f, app, a.status);
}

fn status_dot(s: HostStatus) -> Span<'static> {
    match s {
        HostStatus::Connected => "● ".green(),
        HostStatus::Connecting => "◌ ".yellow(),
        HostStatus::Failed => "✕ ".red(),
        HostStatus::Idle => "○ ".dark_gray(),
    }
}

fn draw_sidebar(f: &mut Frame, app: &App, a: &Areas) {
    let search = if app.filter.is_empty() {
        Line::from(" HOSTS  type to filter".dark_gray())
    } else {
        Line::from(vec![" / ".dark_gray(), app.filter.clone().yellow(), "▏".into()])
    };
    let header = vec![Line::from(" afar-cli".bold()), search];
    f.render_widget(Paragraph::new(header).block(Block::new().borders(Borders::RIGHT)), a.sidebar);

    let shown = app.shown();
    let mut rows: Vec<Line> = shown
        .iter()
        .enumerate()
        .skip(app.offset)
        .take(a.hosts.height as usize)
        .map(|(i, h)| {
            let mut line = Line::from(vec![Span::raw(" "), status_dot(app.status(h)), Span::raw(h.as_str())]);
            if i == app.sel {
                line =
                    line.style(if app.focus == Focus::Sidebar { Style::new().reversed() } else { Style::new().bold() });
            }
            line
        })
        .collect();
    if shown.is_empty() {
        let msg = if app.hosts.is_empty() { "  no hosts in ~/.ssh/config" } else { "  no match" };
        rows.push(Line::from(msg.dark_gray()));
    }
    f.render_widget(Paragraph::new(rows), a.hosts);
}

/// Right-hand panel: the focused remote host's FILES, with its PORTS underneath.
fn draw_panel(f: &mut Frame, app: &App, a: &Areas) {
    let Some(host) = app.files_host() else { return };
    f.render_widget(Block::new().borders(Borders::LEFT), a.panel);
    draw_files(f, app, host, a);
    if let Some((host, ports)) = app.host_ports() {
        draw_ports(f, app, host, ports, a);
    }
}

fn draw_ports(f: &mut Frame, app: &App, host: &str, ports: &[u16], a: &Areas) {
    let header = Line::from(vec![" PORTS ".dark_gray().bold(), "click twice to forward".dark_gray()]);
    f.render_widget(Paragraph::new(header), Rect { height: 1.min(a.ports.height), ..a.ports });
    let rows: Vec<Line> = ports
        .iter()
        .enumerate()
        .skip(app.port_offset)
        .take(a.port_rows.height as usize)
        .map(|(i, &p)| {
            let (dot, note) = match app.forwards.get(&(host.to_string(), p)) {
                Some(Fwd::Active(t)) => ("● ".green(), format!(" → localhost:{}", t.local)),
                Some(Fwd::Starting) => ("◌ ".yellow(), " …".into()),
                Some(Fwd::Failed) => ("✕ ".red(), " failed".into()),
                None => ("○ ".dark_gray(), String::new()),
            };
            let line = Line::from(vec![Span::raw(" "), dot, Span::raw(p.to_string()), note.dark_gray()]);
            match (i == app.port_sel, app.focus == Focus::Ports) {
                (true, true) => line.style(Style::new().reversed()),
                (true, false) => line.style(Style::new().bold()),
                _ => line,
            }
        })
        .collect();
    f.render_widget(Paragraph::new(rows), a.port_rows);
}

fn draw_files(f: &mut Frame, app: &App, host: &str, a: &Areas) {
    let header = Line::from(vec![" FILES ".dark_gray().bold(), host.to_string().dark_gray()]);
    f.render_widget(Paragraph::new(header), Rect { height: 1.min(a.files.height), ..a.files });
    let Some(tree) = app.trees.get(host).filter(|t| !t.rows.is_empty()) else {
        f.render_widget(Paragraph::new("  loading…".dark_gray()), a.file_rows);
        return;
    };
    let rows: Vec<Line> = tree
        .rows
        .iter()
        .enumerate()
        .skip(tree.offset)
        .take(a.file_rows.height as usize)
        .map(|(i, r)| {
            let icon = match (r.dir, r.open) {
                (true, true) => "▾ ",
                (true, false) => "▸ ",
                _ => "  ",
            };
            let name = if r.dir { r.name.clone().blue() } else { r.name.clone().into() };
            let line = Line::from(vec![Span::raw(" ".repeat(r.depth as usize + 1)), icon.dark_gray(), name]);
            match (i == tree.sel, app.focus == Focus::Files) {
                (true, true) => line.style(Style::new().reversed()),
                (true, false) => line.style(Style::new().bold()),
                _ => line,
            }
        })
        .collect();
    f.render_widget(Paragraph::new(rows), a.file_rows);
}

fn draw_tabbar(f: &mut Frame, app: &App, a: &Areas) {
    let spans: Vec<Span> = app
        .tabs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let label = tab_label(i, t);
            if i == app.tab { label.black().on_cyan() } else { label.into() }
        })
        .collect();
    f.render_widget(Paragraph::new(Line::from(spans)), a.tabbar);
    let btn = if app.dock_open { DOCK_LABEL.black().on_cyan() } else { DOCK_LABEL.dark_gray() };
    f.render_widget(Paragraph::new(btn), a.dock_btn);
}

fn draw_panes(f: &mut Frame, app: &App, area: Rect) {
    let Some(tab) = app.tabs.get(app.tab) else {
        let msg = vec![
            Line::from(""),
            Line::from("no open terminals".bold()),
            Line::from(""),
            Line::from("click a host on the left, or select it and press enter"),
            Line::from("ctrl+b c  opens a local shell"),
        ];
        f.render_widget(Paragraph::new(msg).centered().dark_gray(), area);
        return;
    };
    for (i, (pane, rect)) in tab.panes.iter().zip(pane_rects(area, tab.panes.len(), tab.stacked)).enumerate() {
        draw_pane(f, pane, rect, &pane.long_title(), i == tab.focus && app.focus == Focus::Panes);
    }
}

/// One pane in a bordered box: a terminal screen, or a file view.
fn draw_pane(f: &mut Frame, pane: &crate::pane::Pane, rect: Rect, title: &str, focused: bool) {
    let border = if focused { Style::new().cyan() } else { Style::new().dark_gray() };
    let block = Block::bordered().title(format!(" {title} ")).border_style(border);
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    if let Some(view) = &pane.view {
        return draw_view(f, view, inner);
    }
    render_screen(f, inner, pane.parser.lock().unwrap().screen(), focused && pane.exit_code.is_none());
    if let Some(code) = pane.exit_code {
        let msg = if pane.lost {
            " connection lost · enter/r: reconnect · ctrl+b x: close ".to_string()
        } else if code == 255 && pane.host.is_some() {
            " ssh failed (exit 255) · enter: retry · ctrl+b x: close ".to_string()
        } else {
            format!(" exited ({code}) · enter: restart · ctrl+b x: close ")
        };
        let bar = Rect { y: inner.bottom().saturating_sub(1), height: 1.min(inner.height), ..inner };
        f.render_widget(Paragraph::new(msg).style(Style::new().white().on_red()), bar);
    }
}

/// A read-only file: line numbers in a dim gutter, then the text.
// ponytail: no horizontal scroll or syntax colors; long lines are cut at the pane edge.
fn draw_view(f: &mut Frame, view: &crate::files::View, area: Rect) {
    let lines = match &view.lines {
        None => return f.render_widget(Paragraph::new(" loading…".dark_gray()), area),
        Some(Err(e)) => return f.render_widget(Paragraph::new(format!(" {e}").red()), area),
        Some(Ok(l)) => l,
    };
    let width = lines.len().to_string().len().max(3);
    let rows: Vec<Line> = lines
        .iter()
        .enumerate()
        .skip(view.scroll)
        .take(area.height as usize)
        .map(|(i, l)| Line::from(vec![format!("{:>width$} ", i + 1).dark_gray(), Span::raw(l.as_str())]))
        .collect();
    f.render_widget(Paragraph::new(rows), area);
}

fn draw_status(f: &mut Frame, app: &App, area: Rect) {
    let hint = if app.prefix {
        " PREFIX  c local · t terminal · % split │ · \" split ─ · x close · n/p tab · o pane · h hosts · f files · q quit"
    } else if app.focus == Focus::Sidebar {
        " type to filter · ↑↓ select · enter connect · esc clear/back · ctrl+b prefix"
    } else if app.focus == Focus::Dock {
        " terminal · ctrl+b t hide · ctrl+b o back to tabs · ctrl+b x close"
    } else if app.focus == Focus::Panes && app.viewing() {
        " ↑↓ PgUp PgDn scroll · e edit in $EDITOR · r reload · ctrl+b x close · ctrl+b f files"
    } else if app.focus == Focus::Ports {
        " ↑↓ select · enter forward/stop · esc terminals"
    } else if app.focus == Focus::Files {
        " ↑↓ select · enter open/expand · ← collapse/up · esc terminals"
    } else if app.host_ports().is_some() {
        " ctrl+b prefix · ctrl+b h hosts · ctrl+b f files · ctrl+b P ports"
    } else if app.files_host().is_some() {
        " ctrl+b prefix · ctrl+b h hosts · ctrl+b f files"
    } else {
        " ctrl+b prefix · ctrl+b h hosts"
    };
    let mut line = Line::from(hint);
    // The message goes first: on a narrow terminal the hint is what gets cut off, not the error.
    if let Some(err) = &app.error {
        line = Line::from(vec![format!(" {err} ").white().on_red(), Span::raw(hint)]);
    } else if let Some(info) = &app.info {
        line = Line::from(vec![format!(" {info} ").black().on_green(), Span::raw(hint)]);
    }
    f.render_widget(Paragraph::new(line).style(Style::new().reversed()), area);
}

fn render_screen(f: &mut Frame, area: Rect, screen: &vt100::Screen, show_cursor: bool) {
    let buf = f.buffer_mut();
    for row in 0..area.height {
        for col in 0..area.width {
            let Some(cell) = screen.cell(row, col) else { continue };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut style = Style::new().fg(color(cell.fgcolor())).bg(color(cell.bgcolor()));
            for (on, m) in [
                (cell.bold(), Modifier::BOLD),
                (cell.dim(), Modifier::DIM),
                (cell.italic(), Modifier::ITALIC),
                (cell.underline(), Modifier::UNDERLINED),
                (cell.inverse(), Modifier::REVERSED),
            ] {
                if on {
                    style = style.add_modifier(m);
                }
            }
            let sym = if cell.has_contents() { cell.contents() } else { " " };
            if let Some(c) = buf.cell_mut((area.x + col, area.y + row)) {
                c.set_symbol(sym).set_style(style);
            }
        }
    }
    if show_cursor && !screen.hide_cursor() {
        let (r, c) = screen.cursor_position();
        f.set_cursor_position(Position::new(area.x + c, area.y + r));
    }
}

fn color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn layout_geometry() {
        let a = areas(Rect::new(0, 0, 80, 24), false, 3, false);
        assert_eq!(a.sidebar, Rect::new(0, 0, SIDEBAR_WIDTH, 23));
        assert_eq!(a.hosts, Rect::new(0, 2, SIDEBAR_WIDTH - 1, 21));
        assert_eq!(a.tabbar, Rect::new(SIDEBAR_WIDTH, 0, 80 - SIDEBAR_WIDTH, 1));
        assert_eq!(a.panes, Rect::new(SIDEBAR_WIDTH, 1, 80 - SIDEBAR_WIDTH, 22));
        assert_eq!(a.status, Rect::new(0, 23, 80, 1));

        let side = pane_rects(Rect::new(0, 0, 40, 10), 2, false);
        assert_eq!(side.iter().map(|r| r.width).sum::<u16>(), 40);
        let stacked = pane_rects(Rect::new(0, 0, 40, 10), 2, true);
        assert_eq!(stacked.iter().map(|r| r.height).sum::<u16>(), 10);
        assert_eq!(pane_inner(Rect::new(0, 0, 10, 5)), Rect::new(1, 1, 8, 3));

        assert_eq!(a.panel.width, 0, "no right panel without a remote pane");

        // A remote pane is focused: FILES sits in a right panel, the sidebar keeps only hosts.
        let f = areas(Rect::new(0, 0, 80, 24), true, 0, false);
        assert_eq!(f.hosts, a.hosts, "the sidebar is the same with or without files");
        assert_eq!(f.panel, Rect::new(80 - PANEL_WIDTH, 0, PANEL_WIDTH, 23));
        assert_eq!(f.tabbar.right(), f.panel.x, "tabs and panes stop at the panel");
        assert_eq!(f.panes.right(), f.panel.x);
        assert_eq!(
            f.files,
            Rect::new(f.panel.x + 1, 0, PANEL_WIDTH - 1, 23),
            "files fill the panel, right of its border"
        );
        assert_eq!(f.file_rows, Rect { y: f.files.y + 1, height: f.files.height - 1, ..f.files });
        assert_eq!(a.file_rows.area(), 0, "no files section without a remote pane");
        assert_eq!(a.port_rows.area(), 0, "no ports section without a remote pane");

        let p = areas(Rect::new(0, 0, 80, 24), true, 3, false);
        assert_eq!(p.ports.height, 4, "header + 3 rows");
        assert_eq!(p.ports.bottom(), 23);
        assert_eq!(p.files.bottom(), p.ports.y);
        assert_eq!(p.ports.x, p.files.x, "ports sit under files in the panel");
        assert_eq!(areas(Rect::new(0, 0, 80, 40), true, 50, false).port_rows.height, 6, "capped, then scrolls");

        // The dock takes the bottom of the middle area, under the tabs and left of the files panel.
        let d = areas(Rect::new(0, 0, 80, 24), true, 0, true);
        assert_eq!(a.dock.height, 0, "no dock unless open");
        assert_eq!((d.panes.bottom(), d.dock.bottom()), (d.dock.y, d.status.y));
        assert_eq!((d.dock.x, d.dock.right()), (d.panes.x, d.panel.x));
        assert!(d.dock.height >= 8 && d.panes.height >= 3, "{d:?}", d = d.dock);
        assert_eq!((d.dock_btn.right(), d.dock_btn.width), (d.tabbar.right(), DOCK_LABEL.len() as u16));
    }

    #[test]
    fn draws_file_tree() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 80, 24));
        app.fake_conn("web");
        app.open_tab(Some("web".into()));
        app.layout(Rect::new(0, 0, 80, 24));
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let text = |term: &Terminal<TestBackend>| -> String {
            term.backend().buffer().content().iter().map(|c| c.symbol()).collect()
        };
        term.draw(|f| draw(f, &app)).unwrap();
        assert!(text(&term).contains("loading…"));
        let entries = vec![crate::proto::Entry { name: "src".into(), dir: true }];
        app.handle(crate::Event::Dir("web".into(), "/srv".into(), entries));
        term.draw(|f| draw(f, &app)).unwrap();
        for want in ["FILES web", "▾ /srv", "▸ src", "ctrl+b f files"] {
            assert!(text(&term).contains(want), "missing {want:?}");
        }

        app.handle(crate::Event::Ports("web".into(), vec![22]));
        app.handle(crate::Event::Ports("web".into(), vec![22, 3000]));
        app.handle(crate::Event::Forwarded("web".into(), 3000, Ok(crate::ports::Tunnel::fake(3001))));
        app.layout(Rect::new(0, 0, 80, 24));
        term.draw(|f| draw(f, &app)).unwrap();
        for want in ["PORTS", "○ 22", "● 3000 → localhost:3001", "web:3000 → localhost:3001"] {
            assert!(text(&term).contains(want), "missing {want:?}");
        }
        app.info = None; // cleared by the next key press; then the hint fits
        term.draw(|f| draw(f, &app)).unwrap();
        assert!(text(&term).contains("ctrl+b P ports"));
    }

    #[test]
    fn draws_empty_state_and_hosts() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 80, 24));
        app.layout(Rect::new(0, 0, 80, 24));
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| draw(f, &app)).unwrap();
        let text: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        for want in ["afar-cli", "web", "no open terminals", "ctrl+b prefix"] {
            assert!(text.contains(want), "missing {want:?}");
        }
        assert!(!text.contains("○ local"), "the sidebar lists ssh config hosts only");

        let (tx, _rx) = std::sync::mpsc::channel();
        let app = App::new(vec![], tx, Rect::new(0, 0, 80, 24));
        term.draw(|f| draw(f, &app)).unwrap();
        let text: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("no hosts in ~/.ssh/config"));
    }

    #[test]
    fn draws_terminal_dock() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 80, 24));
        app.fake_conn("web");
        app.open_tab(Some("web".into()));
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let text = |term: &Terminal<TestBackend>| -> String {
            term.backend().buffer().content().iter().map(|c| c.symbol()).collect()
        };
        app.layout(Rect::new(0, 0, 80, 24));
        term.draw(|f| draw(f, &app)).unwrap();
        assert!(text(&term).contains(DOCK_LABEL) && !text(&term).contains("terminal · web"));
        use crossterm::event::{Event as Ct, KeyCode, KeyEvent, KeyModifiers};
        app.handle(crate::Event::Input(Ct::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL))));
        app.handle(crate::Event::Input(Ct::Key(KeyEvent::from(KeyCode::Char('t')))));
        app.layout(Rect::new(0, 0, 80, 24));
        term.draw(|f| draw(f, &app)).unwrap();
        for want in ["terminal · web", "ctrl+b t hide"] {
            assert!(text(&term).contains(want), "missing {want:?}");
        }
    }

    #[test]
    fn draws_file_view_with_line_numbers() {
        let mut term = Terminal::new(TestBackend::new(20, 3)).unwrap();
        let text = |term: &Terminal<TestBackend>| -> String {
            term.backend().buffer().content().iter().map(|c| c.symbol()).collect()
        };
        let mut v = crate::files::View::default();
        term.draw(|f| draw_view(f, &v, f.area())).unwrap();
        assert!(text(&term).contains("loading…"));
        v.set(Ok((1..=5).map(|i| format!("line{i}\n")).collect()));
        v.scroll_by(2, 3);
        term.draw(|f| draw_view(f, &v, f.area())).unwrap();
        let t = text(&term);
        assert!(t.contains("  3 line3") && t.contains("  5 line5") && !t.contains("line2"), "{t:?}");
        v.set(Err("binary file".into()));
        term.draw(|f| draw_view(f, &v, f.area())).unwrap();
        assert!(text(&term).contains("binary file"));
    }
}
