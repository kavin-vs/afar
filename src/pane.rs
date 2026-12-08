use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::Event;
use crate::proto::ToAgent;
use crate::remote::{self, Shared};

enum Backend {
    /// A PTY on this machine: a local shell, or plain `ssh host` (the fallback when there is no agent).
    Local { master: Box<dyn MasterPty + Send>, writer: Box<dyn Write + Send>, child: Box<dyn Child + Send + Sync> },
    /// A PTY run by the remote agent; `Pane::id` is its id on the wire.
    Remote(Shared),
    /// Waiting for the agent connection.
    Pending,
    /// A read-only file view; there is no process.
    View,
}

/// One terminal: a vt100 parser holding its screen, plus whatever produces the bytes.
pub struct Pane {
    pub id: usize,
    pub host: Option<String>,
    /// Remote file opened in `$EDITOR` instead of a shell. Set before `attach`.
    pub edit: Option<String>,
    pub parser: Arc<Mutex<vt100::Parser>>,
    /// Set once the process ends (255 = ssh/connection failure).
    pub exit_code: Option<u32>,
    /// Some for a read-only file view (then `edit` is the file's path).
    pub view: Option<crate::files::View>,
    /// Its agent connection dropped (or a reconnect failed): enter/`r` reconnects the host.
    pub lost: bool,
    backend: Backend,
}

fn nz(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n.max(1)).unwrap()
}

fn new_parser(rows: u16, cols: u16) -> Arc<Mutex<vt100::Parser>> {
    Arc::new(Mutex::new(vt100::Parser::new(nz(rows), nz(cols), 1000)))
}

impl Pane {
    pub fn local(id: usize, host: Option<String>, rows: u16, cols: u16, tx: Sender<Event>) -> Result<Self> {
        let cmd = match &host {
            // System ssh: picks up ~/.ssh/config, keys, agent, ProxyJump, 2FA.
            Some(h) => {
                let mut c = CommandBuilder::new("ssh");
                c.args(["--", h]);
                c
            }
            None => {
                let mut c = CommandBuilder::new_default_prog();
                if let Ok(cwd) = std::env::current_dir() {
                    c.cwd(cwd);
                }
                c
            }
        };
        let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;
        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let parser = new_parser(rows, cols);

        let p = parser.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                p.lock().unwrap().process(&buf[..n]);
                if tx.send(Event::Output).is_err() {
                    return;
                }
            }
            let _ = tx.send(Event::Exited(id));
        });

        Ok(Self {
            id,
            host,
            edit: None,
            parser,
            exit_code: None,
            view: None,
            lost: false,
            backend: Backend::Local { master: pair.master, writer, child },
        })
    }

    pub fn pending(id: usize, host: String, rows: u16, cols: u16) -> Self {
        let parser = new_parser(rows, cols);
        parser.lock().unwrap().process(format!("connecting to {host}…\r\n").as_bytes());
        Self {
            id,
            host: Some(host),
            edit: None,
            parser,
            exit_code: None,
            view: None,
            lost: false,
            backend: Backend::Pending,
        }
    }

    /// A read-only view of `path` on `host`; its text arrives later through `View::set`.
    pub fn viewer(id: usize, host: String, path: String, rows: u16, cols: u16) -> Self {
        Self {
            id,
            host: Some(host),
            edit: Some(path),
            parser: new_parser(rows, cols),
            exit_code: None,
            view: Some(crate::files::View::default()),
            lost: false,
            backend: Backend::View,
        }
    }

    /// A lost pane waits for a new connection, keeping its screen; `attach` then opens a fresh shell
    /// (or the editor again) under the same id.
    pub fn reset_pending(&mut self) {
        self.feed("\r\n[reconnecting…]\r\n".as_bytes());
        self.backend = Backend::Pending;
        self.exit_code = None;
        self.lost = false;
    }

    pub fn is_pending(&self) -> bool {
        matches!(self.backend, Backend::Pending)
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.backend, Backend::Remote(_))
    }

    /// Pending → remote: ask the agent to open a PTY at the current size.
    pub fn attach(&mut self, stdin: Shared) {
        let mut p = self.parser.lock().unwrap();
        p.process(b"\x1b[2J\x1b[H");
        let (rows, cols) = p.screen().size();
        let (id, rows, cols) = (self.id, rows.get(), cols.get());
        remote::send(
            &stdin,
            &match self.edit.clone() {
                Some(path) => ToAgent::Edit { id, rows, cols, path },
                None => ToAgent::Open { id, rows, cols },
            },
        );
        drop(p);
        self.backend = Backend::Remote(stdin);
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.lock().unwrap().process(bytes);
    }

    /// The visible screen as plain text.
    pub fn screen_text(&self) -> String {
        self.parser.lock().unwrap().screen().contents()
    }

    /// The host, or the file name for an editor pane (its tab shows a file icon).
    pub fn title(&self) -> String {
        match self.edit.as_deref().map(crate::files::parent_and_name) {
            Some((_, name)) => name.to_string(),
            None => self.host.as_deref().unwrap_or("local").to_string(),
        }
    }

    /// Pane border title: the title, plus `host:path` for a file so it is clear where it lives.
    pub fn long_title(&self) -> String {
        match (&self.host, &self.edit) {
            (Some(h), Some(path)) => format!("{h}:{path}"),
            _ => self.title(),
        }
    }

    /// Local PTY hit EOF: reap the child and record its exit code.
    pub fn mark_exited(&mut self) {
        if let Backend::Local { child, .. } = &mut self.backend {
            self.exit_code = Some(child.wait().map(|s| s.exit_code()).unwrap_or(1));
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let mut p = self.parser.lock().unwrap();
        let (r, c) = p.screen().size();
        if (r.get(), c.get()) == (rows, cols) {
            return;
        }
        p.set_size(nz(rows), nz(cols));
        match &self.backend {
            Backend::Local { master, .. } => {
                let _ = master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
            }
            Backend::Remote(stdin) => remote::send(stdin, &ToAgent::Resize { id: self.id, rows, cols }),
            Backend::Pending | Backend::View => {}
        }
    }

    pub fn send_key(&mut self, key: KeyEvent) {
        let app_cursor = self.parser.lock().unwrap().screen().application_cursor();
        let Some(data) = encode_key(key, app_cursor) else { return };
        match &mut self.backend {
            Backend::Local { writer, .. } => {
                let _ = writer.write_all(&data);
                let _ = writer.flush();
            }
            Backend::Remote(stdin) => remote::send(stdin, &ToAgent::Input { id: self.id, data }),
            Backend::Pending | Backend::View => {}
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        if self.exit_code.is_some() {
            return;
        }
        match &mut self.backend {
            Backend::Local { child, .. } => {
                let _ = child.kill();
            }
            Backend::Remote(stdin) => remote::send(stdin, &ToAgent::Close { id: self.id }),
            Backend::Pending | Backend::View => {}
        }
    }
}

/// crossterm key → bytes a terminal would send.
// ponytail: covers common keys only; add kitty keyboard protocol if apps need full modifier fidelity.
pub fn encode_key(key: KeyEvent, app_cursor: bool) -> Option<Vec<u8>> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let arrow = |c: char| {
        let prefix = if app_cursor { "\x1bO" } else { "\x1b[" };
        format!("{prefix}{c}").into_bytes()
    };
    let mut out = match key.code {
        KeyCode::Char(c) if ctrl => {
            let c = c.to_ascii_lowercase();
            match c {
                'a'..='z' => vec![c as u8 - b'a' + 1],
                ' ' | '@' => vec![0],
                '[' => vec![0x1b],
                '\\' => vec![0x1c],
                ']' => vec![0x1d],
                _ => return None,
            }
        }
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => arrow('A'),
        KeyCode::Down => arrow('B'),
        KeyCode::Right => arrow('C'),
        KeyCode::Left => arrow('D'),
        KeyCode::Home => arrow('H'),
        KeyCode::End => arrow('F'),
        KeyCode::Delete => b"\x1b[3~".to_vec(),
        KeyCode::Insert => b"\x1b[2~".to_vec(),
        KeyCode::PageUp => b"\x1b[5~".to_vec(),
        KeyCode::PageDown => b"\x1b[6~".to_vec(),
        KeyCode::F(n) => match n {
            1..=4 => format!("\x1bO{}", (b'P' + n - 1) as char).into_bytes(),
            5 => b"\x1b[15~".to_vec(),
            6..=10 => format!("\x1b[{}~", n + 11).into_bytes(),
            11 | 12 => format!("\x1b[{}~", n + 12).into_bytes(),
            _ => return None,
        },
        _ => return None,
    };
    if alt {
        out.insert(0, 0x1b);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(code: KeyCode, m: KeyModifiers) -> Vec<u8> {
        encode_key(KeyEvent::new(code, m), false).unwrap()
    }

    #[test]
    fn keys() {
        assert_eq!(k(KeyCode::Char('c'), KeyModifiers::CONTROL), vec![3]);
        assert_eq!(k(KeyCode::Char('x'), KeyModifiers::ALT), b"\x1bx");
        assert_eq!(k(KeyCode::Up, KeyModifiers::NONE), b"\x1b[A");
        assert_eq!(encode_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), true).unwrap(), b"\x1bOA");
        assert_eq!(k(KeyCode::F(1), KeyModifiers::NONE), b"\x1bOP");
        assert_eq!(k(KeyCode::F(12), KeyModifiers::NONE), b"\x1b[24~");
    }

    #[test]
    fn more_keys() {
        assert_eq!(k(KeyCode::Char(' '), KeyModifiers::CONTROL), vec![0]);
        assert_eq!(k(KeyCode::Char('A'), KeyModifiers::CONTROL), vec![1]);
        assert_eq!(k(KeyCode::Char('é'), KeyModifiers::NONE), "é".as_bytes());
        assert_eq!(k(KeyCode::BackTab, KeyModifiers::NONE), b"\x1b[Z");
        assert_eq!(k(KeyCode::F(5), KeyModifiers::NONE), b"\x1b[15~");
        assert_eq!(k(KeyCode::F(6), KeyModifiers::NONE), b"\x1b[17~");
        assert_eq!(k(KeyCode::Enter, KeyModifiers::ALT), b"\x1b\r");
        assert_eq!(encode_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::CONTROL), false), None);
        assert_eq!(encode_key(KeyEvent::new(KeyCode::F(13), KeyModifiers::NONE), false), None);
    }

    #[test]
    fn pending_pane_shows_status_and_resizes() {
        let mut p = Pane::pending(1, "box".into(), 5, 30);
        assert!(p.is_pending() && !p.is_remote());
        assert_eq!(p.title(), "box");
        assert!(p.parser.lock().unwrap().screen().contents().contains("connecting to box"));
        p.resize(10, 40);
        let (r, c) = p.parser.lock().unwrap().screen().size();
        assert_eq!((r.get(), c.get()), (10, 40));
        p.resize(0, 0); // clamped to 1x1, must not panic
    }
}
