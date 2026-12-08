use super::*;
use crate::proto::Entry;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};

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
    assert_eq!(app.tabs[1].title(), "a.txt");
    assert_eq!(app.tabs[1].panes[0].long_title(), "web:/home/u/a.txt");
    assert_eq!(sent(&buf), [ToAgent::ReadFile { req: 3, path: "/home/u/a.txt".into() }], "a file opens as a view");
    assert!(app.viewing() && app.files_host() == Some("web"), "the files panel stays while viewing");
    app.handle(Event::File("web".into(), "/home/u/a.txt".into(), Ok("one\ntwo\nthree\n".into())));
    key(&mut app, KeyCode::End);
    let rows = app.tabs[1].panes[0].parser.lock().unwrap().screen().size().0.get() as usize;
    assert_eq!(
        app.tabs[1].panes[0].view.as_ref().unwrap().scroll,
        3usize.saturating_sub(rows),
        "short file: no scroll"
    );

    // `e` edits it in $EDITOR in another tab; a clean exit closes that tab and reloads the view.
    key(&mut app, KeyCode::Char('e'));
    assert_eq!(app.tabs.len(), 3);
    let edit_id = app.tabs[2].panes[0].id;
    assert!(matches!(&sent(&buf)[..], [ToAgent::Edit { id, path, .. }] if *id == edit_id && path == "/home/u/a.txt"));
    app.handle(Event::RemoteExit(edit_id, 0));
    assert_eq!((app.tabs.len(), app.tab), (2, 1), "clean editor exit closes its tab");
    assert_eq!(sent(&buf), [ToAgent::ReadFile { req: 4, path: "/home/u/a.txt".into() }], "the view reloads");
    prefixed(&mut app, KeyCode::Char('x'));
    app.handle(Event::RemoteExit(id, 1));
    assert_eq!(app.tabs.len(), 1, "a shell exit keeps the pane so the user can read it");

    // At the root, ← asks for the parent directory.
    app.focus = Focus::Files;
    app.tabs[0].panes[0].exit_code = None;
    key(&mut app, KeyCode::Home);
    key(&mut app, KeyCode::Left);
    assert_eq!(sent(&buf), [ToAgent::ListDir { req: 5, path: "/home".into() }]);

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
    assert!(matches!(&sent(&buf)[..], [ToAgent::ReadFile { path, .. }] if path == "/r/f"));

    app.focus = Focus::Sidebar;
    for code in [KeyCode::End, KeyCode::Down] {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    assert_eq!(app.selected(), Some("web".into()), "host list clamps too");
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
    assert_eq!((app.sel, app.tabs.len(), app.hosts.len()), (1, 1, 2), "listed host is selected, not duplicated");
    app.open_host("me@x".into());
    assert_eq!(app.hosts[0], "me@x", "unlisted host is added at the top");
    assert_eq!((app.sel, app.tabs.len(), app.focus), (0, 2, Focus::Panes));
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
    assert_eq!(app.shown().len(), 3, "ssh config hosts only, no local entry");
    app.sel = 2;
    for c in "WEB".chars() {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT));
    }
    assert_eq!(app.shown(), ["web-1", "web-2"]);
    app.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    app.layout(Rect::new(0, 0, 80, 24));
    assert_eq!(app.selected(), Some("web-2".into()));
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.filter.is_empty());
    app.filter = "db".into();
    assert_eq!(app.shown(), ["DB"]);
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
    let h = "h";
    assert_eq!(app.status("other"), HostStatus::Idle);
    app.connecting.insert("h".into());
    assert_eq!(app.status(h), HostStatus::Connecting);
    app.connecting.clear();
    assert_eq!(app.status(h), HostStatus::Connected, "a live pane counts as connected");
    app.handle(Event::RemoteExit(1, 255));
    app.handle(Event::Disconnected("h".into()));
    assert_eq!(app.tabs[0].panes[0].exit_code, Some(255));
    assert_eq!(app.status(h), HostStatus::Failed);
}

#[test]
fn mouse_focuses_tabs_and_panes() {
    let mut app = app_with_tabs(&["a", "b"]);
    app.tabs[1].panes.push(Pane::pending(9, "b".into(), 10, 20));
    app.focus = Focus::Sidebar;
    let a = app.areas();
    // " 1:a × " is 7 columns wide, so this click lands on the second tab's title.
    app.on_mouse(MouseEventKind::Down(MouseButton::Left), Position::new(a.tabbar.x + 8, a.tabbar.y));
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

#[test]
fn file_click_opens_a_tab_once_and_x_closes_it() {
    let (tx, _rx) = std::sync::mpsc::channel();
    let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 100, 30));
    let buf = app.fake_conn("web");
    app.open_tab(Some("web".into()));
    app.layout(app.area);
    let entries = vec![Entry { name: "d".into(), dir: true }, Entry { name: "f.rs".into(), dir: false }];
    app.handle(Event::Dir("web".into(), "/r".into(), entries));
    sent(&buf);
    let rows = app.areas().file_rows;
    let click = |app: &mut App, row: u16| {
        app.on_mouse(MouseEventKind::Down(MouseButton::Left), Position::new(rows.x + 2, rows.y + row));
        app.layout(app.area);
    };

    click(&mut app, 1);
    assert_eq!(sent(&buf), [ToAgent::ListDir { req: 2, path: "/r/d".into() }], "one click expands a dir");
    app.handle(Event::Dir("web".into(), "/r/d".into(), vec![]));
    click(&mut app, 2);
    assert_eq!((app.tabs.len(), app.tab, app.focus), (2, 1, Focus::Panes), "one click opens a file as a tab");
    assert_eq!(app.tabs[1].title(), "f.rs");
    assert_eq!(crate::ui::tab_label(1, &app.tabs[1]), " 2:≡ f.rs × ");

    app.tab = 0;
    click(&mut app, 2);
    assert_eq!((app.tabs.len(), app.tab), (2, 1), "the file's tab is reused, not opened twice");

    // The second tab's "×" is the second-to-last column of its label.
    let x = app.areas().tabbar.x
        + (crate::ui::tab_label(0, &app.tabs[0]) + &crate::ui::tab_label(1, &app.tabs[1])).chars().count() as u16
        - 2;
    app.on_mouse(MouseEventKind::Down(MouseButton::Left), Position::new(x, app.areas().tabbar.y));
    assert_eq!((app.tabs.len(), app.tab), (1, 0), "× closes the tab");
}

#[test]
fn terminal_dock_follows_the_current_host() {
    let (tx, _rx) = std::sync::mpsc::channel();
    let mut app = App::new(vec!["a".into(), "b".into()], tx, Rect::new(0, 0, 100, 30));
    let (buf_a, buf_b) = (app.fake_conn("a"), app.fake_conn("b"));
    app.open_tab(Some("a".into()));
    app.open_tab(Some("b".into()));
    app.tab = 0;
    app.layout(app.area);
    sent(&buf_a);
    sent(&buf_b);

    prefixed(&mut app, KeyCode::Char('t'));
    app.layout(app.area);
    assert_eq!((app.dock_open, app.focus), (true, Focus::Dock));
    let dock_a = app.dock_pane().unwrap().id;
    assert!(matches!(sent(&buf_a)[..], [ToAgent::Open { id, .. }, ..] if id == dock_a), "dock shell on host a");
    key(&mut app, KeyCode::Char('z'));
    assert!(sent(&buf_a).contains(&ToAgent::Input { id: dock_a, data: b"z".to_vec() }), "keys go to the dock");

    // Another tab on another host: the dock shows a terminal there; a's dock shell is kept.
    prefixed(&mut app, KeyCode::Char('n'));
    app.layout(app.area);
    let dock_b = app.dock_pane().unwrap().id;
    assert_ne!(dock_b, dock_a);
    assert!(sent(&buf_b).iter().any(|m| matches!(m, ToAgent::Open { id, .. } if *id == dock_b)));
    assert_eq!(app.dock.len(), 2);

    // ctrl+b t: focus the dock when it is open but not focused, hide it when it is.
    app.focus = Focus::Panes;
    prefixed(&mut app, KeyCode::Char('t'));
    assert_eq!(app.focus, Focus::Dock);
    prefixed(&mut app, KeyCode::Char('t'));
    assert_eq!((app.dock_open, app.focus), (false, Focus::Panes));
    assert!(app.dock_pane().is_none() && app.dock.len() == 2, "hiding keeps the shells");

    // The tab bar button shows it again; a click inside focuses it; an exit is routed to the dock pane.
    let btn = app.areas().dock_btn;
    app.on_mouse(MouseEventKind::Down(MouseButton::Left), Position::new(btn.x + 1, btn.y));
    app.layout(app.area);
    assert_eq!((app.dock_open, app.focus), (true, Focus::Dock));
    app.focus = Focus::Panes;
    let d = app.areas().dock;
    app.on_mouse(MouseEventKind::Down(MouseButton::Left), Position::new(d.x + 2, d.y + 2));
    assert_eq!(app.focus, Focus::Dock);
    app.handle(Event::RemoteExit(dock_b, 0));
    assert_eq!(app.dock_pane().unwrap().exit_code, Some(0));
    key(&mut app, KeyCode::Enter);
    assert_ne!(app.dock_pane().unwrap().id, dock_b, "enter restarts an exited dock shell");

    // ctrl+b x closes the dock shell and hides the dock.
    prefixed(&mut app, KeyCode::Char('x'));
    assert_eq!((app.dock_open, app.focus, app.dock.len(), app.tabs.len()), (false, Focus::Panes, 1, 2));
}

/// Two panes on `web` (a shell and an editor), both attached to a fake connection.
fn app_with_remote_panes() -> App {
    let (tx, _rx) = std::sync::mpsc::channel();
    let mut app = App::new(vec!["web".into()], tx, Rect::new(0, 0, 100, 30));
    app.fake_conn("web");
    app.open_tab(Some("web".into()));
    app.open_tab_with(Some("web".into()), Some("/etc/hosts".into()));
    app.layout(app.area);
    assert!(app.tabs.iter().all(|t| t.panes[0].is_remote()));
    app
}

fn panes(app: &App) -> Vec<&Pane> {
    app.tabs.iter().flat_map(|t| &t.panes).collect()
}

#[test]
fn dropped_connection_reconnects_panes_in_place() {
    let mut app = app_with_remote_panes();
    let ids: Vec<usize> = panes(&app).iter().map(|p| p.id).collect();
    app.handle(Event::Disconnected("web".into()));
    // Auto attempt: panes wait for the new connection, keeping their screens.
    assert!(panes(&app).iter().all(|p| p.is_pending() && !p.lost && p.exit_code.is_none()));
    assert!(panes(&app)[0].screen_text().contains("[connection lost]"));
    assert_eq!(app.status("web"), HostStatus::Connecting);

    let (conn, buf) = Conn::fake();
    app.on_connected("web".into(), Ok(conn));
    let msgs = sent(&buf);
    assert!(matches!(msgs[0], ToAgent::Open { id, .. } if id == ids[0]), "shell reopens under the same id: {msgs:?}");
    assert!(matches!(&msgs[1], ToAgent::Edit { id, path, .. } if *id == ids[1] && path == "/etc/hosts"));
    assert_eq!(msgs[2], ToAgent::WatchPorts);
    assert!(panes(&app).iter().all(|p| p.is_remote() && p.exit_code.is_none()));
    assert_eq!(app.status("web"), HostStatus::Connected);
}

#[test]
fn quick_drop_waits_for_the_user_and_failed_reconnect_keeps_panes() {
    let mut app = app_with_remote_panes();
    app.connected_at.insert("web".into(), Instant::now()); // just connected
    app.handle(Event::Disconnected("web".into()));
    assert!(panes(&app).iter().all(|p| p.lost && p.exit_code == Some(255)), "no auto retry for a short-lived link");
    assert_eq!(app.status("web"), HostStatus::Failed);

    app.focus = Focus::Panes;
    key(&mut app, KeyCode::Char('r'));
    assert!(panes(&app).iter().all(|p| p.is_pending()), "r reconnects every lost pane of the host, not just one");

    app.on_connected("web".into(), Err("ssh: connect to host web port 22: Operation timed out".into()));
    assert!(panes(&app).iter().all(|p| p.lost && p.is_pending()), "no plain-ssh fallback after a drop");
    assert!(app.error.as_deref().unwrap().contains("reconnect failed, host unreachable"), "{:?}", app.error);

    // Meanwhile a fresh connection came up (e.g. a new tab): enter reattaches to it without connecting again.
    let buf = app.fake_conn("web");
    key(&mut app, KeyCode::Enter);
    assert!(panes(&app).iter().all(|p| p.is_remote()));
    let msgs = sent(&buf);
    assert!(matches!(msgs[0], ToAgent::Open { .. }) && matches!(msgs[1], ToAgent::Edit { .. }), "{msgs:?}");
    assert!(
        msgs.iter().any(|m| matches!(m, ToAgent::ListDir { path, .. } if path.is_empty())),
        "file tree reloads: {msgs:?}"
    );
    assert!(app.connecting.is_empty());
}

#[test]
fn dropped_connection_reconnects_the_dock_shell_too() {
    let mut app = app_with_remote_panes();
    prefixed(&mut app, KeyCode::Char('t'));
    app.layout(app.area);
    let dock = app.dock_pane().unwrap().id;
    app.handle(Event::Disconnected("web".into()));
    assert!(app.dock_pane().unwrap().is_pending(), "the dock shell waits for the new connection as well");

    let (conn, buf) = Conn::fake();
    app.on_connected("web".into(), Ok(conn));
    assert!(sent(&buf).iter().any(|m| matches!(m, ToAgent::Open { id, .. } if *id == dock)));
    assert!(app.dock_pane().unwrap().is_remote());
}
