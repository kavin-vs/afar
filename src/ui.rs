//! Layout geometry and rendering. Rendering only reads App, it never changes it.

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use crate::app::{App, Focus, HostStatus};

const SIDEBAR_WIDTH: u16 = 28;

pub struct Areas {
    pub sidebar: Rect,
    /// The host rows inside the sidebar.
    pub hosts: Rect,
    /// FILES section (header row + rows); zero height when no remote pane is focused.
    pub files: Rect,
    pub file_rows: Rect,
    pub tabbar: Rect,
    pub panes: Rect,
    pub status: Rect,
}

pub fn areas(area: Rect, show_files: bool) -> Areas {
    let [body, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let [sidebar, main] = Layout::horizontal([Constraint::Length(SIDEBAR_WIDTH), Constraint::Min(1)]).areas(body);
    let [tabbar, panes] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(main);
    let inner = Block::new().borders(Borders::RIGHT).inner(sidebar);
    // Row 0: app title, row 1: "HOSTS" header, rest: host list.
    let list = Rect { y: inner.y + 2, height: inner.height.saturating_sub(2), ..inner };
    let (hosts, files) = if show_files {
        let [h, f] = Layout::vertical([Constraint::Percentage(40), Constraint::Min(0)]).areas(list);
        (h, f)
    } else {
        (list, Rect { y: list.bottom(), height: 0, ..list })
    };
    let file_rows = Rect { y: files.y + 1, height: files.height.saturating_sub(1), ..files };
    Areas { sidebar, hosts, files, file_rows, tabbar, panes, status }
}

/// Outer rects of a tab's panes: equal splits in one direction.
pub fn pane_rects(area: Rect, n: usize, stacked: bool) -> Vec<Rect> {
    let dir = if stacked { Direction::Vertical } else { Direction::Horizontal };
    Layout::default().direction(dir).constraints(vec![Constraint::Ratio(1, n.max(1) as u32); n]).split(area).to_vec()
}

pub fn pane_inner(rect: Rect) -> Rect {
    Block::bordered().inner(rect)
}

pub fn tab_label(i: usize, title: &str) -> String {
    format!(" {}:{} ", i + 1, title)
}

pub fn draw(f: &mut Frame, app: &App) {
    let a = areas(f.area(), app.files_host().is_some());
    draw_sidebar(f, app, &a);
    draw_tabbar(f, app, a.tabbar);
    draw_panes(f, app, a.panes);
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
    let header = vec![Line::from(" afar".bold()), search];
    f.render_widget(Paragraph::new(header).block(Block::new().borders(Borders::RIGHT)), a.sidebar);

    let shown = app.shown();
    let mut rows: Vec<Line> = shown
        .iter()
        .enumerate()
        .skip(app.offset)
        .take(a.hosts.height as usize)
        .map(|(i, h)| {
            let mut line = Line::from(vec![
                Span::raw(" "),
                status_dot(app.status(h)),
                Span::raw(h.as_deref().unwrap_or("local").to_string()),
            ]);
            if i == app.sel {
                line =
                    line.style(if app.focus == Focus::Sidebar { Style::new().reversed() } else { Style::new().bold() });
            }
            line
        })
        .collect();
    if shown.is_empty() {
        rows.push(Line::from("  no match".dark_gray()));
    }
    f.render_widget(Paragraph::new(rows), a.hosts);

    if let Some(host) = app.files_host() {
        draw_files(f, app, host, a);
    }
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

fn draw_tabbar(f: &mut Frame, app: &App, area: Rect) {
    let spans: Vec<Span> = app
        .tabs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let label = tab_label(i, &t.title());
            if i == app.tab { label.black().on_cyan() } else { label.into() }
        })
        .collect();
    f.render_widget(Paragraph::new(Line::from(spans)), area);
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
        let focused = i == tab.focus && app.focus == Focus::Panes;
        let border = if focused { Style::new().cyan() } else { Style::new().dark_gray() };
        let block = Block::bordered().title(format!(" {} ", pane.title())).border_style(border);
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        render_screen(f, inner, pane.parser.lock().unwrap().screen(), focused && pane.exit_code.is_none());
        if let Some(code) = pane.exit_code {
            let msg = if code == 255 && pane.host.is_some() {
                " ssh failed (exit 255) · enter: retry · ctrl+b x: close ".to_string()
            } else {
                format!(" exited ({code}) · enter: restart · ctrl+b x: close ")
            };
            let bar = Rect { y: inner.bottom().saturating_sub(1), height: 1.min(inner.height), ..inner };
            f.render_widget(Paragraph::new(msg).style(Style::new().white().on_red()), bar);
        }
    }
}

fn draw_status(f: &mut Frame, app: &App, area: Rect) {
    let hint = if app.prefix {
        " PREFIX  c local · % split │ · \" split ─ · x close · n/p tab · o pane · h hosts · f files · q quit"
    } else if app.focus == Focus::Sidebar {
        " type to filter · ↑↓ select · enter connect · esc clear/back · ctrl+b prefix"
    } else if app.focus == Focus::Files {
        " ↑↓ select · enter open/expand · ← collapse/up · esc terminals"
    } else if app.files_host().is_some() {
        " ctrl+b prefix · ctrl+b h hosts · ctrl+b f files"
    } else {
        " ctrl+b prefix · ctrl+b h hosts"
    };
    let mut line = Line::from(hint);
    if let Some(err) = &app.error {
        line = Line::from(vec![Span::raw(hint), Span::raw("  "), format!(" {err} ").white().on_red()]);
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
        let a = areas(Rect::new(0, 0, 80, 24), false);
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
        assert_eq!(tab_label(0, "web"), " 1:web ");

        let f = areas(Rect::new(0, 0, 80, 24), true);
        assert_eq!(f.hosts.y, 2);
        assert_eq!(f.files.y, f.hosts.bottom(), "files sit right under hosts");
        assert_eq!(f.file_rows, Rect { y: f.files.y + 1, height: f.files.height - 1, ..f.files });
        assert_eq!(f.file_rows.bottom(), 23);
        assert_eq!(a.file_rows.height, 0, "no files section without a remote pane");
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
    }

    #[test]
    fn draws_empty_state_and_hosts() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 80, 24));
        app.layout(Rect::new(0, 0, 80, 24));
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| draw(f, &app)).unwrap();
        let text: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        for want in ["afar", "local", "web", "no open terminals", "ctrl+b prefix"] {
            assert!(text.contains(want), "missing {want:?}");
        }
    }
}
