//! `afar-cli agent`: the remote side. It reads ToAgent lines on stdin, runs PTYs, and writes FromAgent lines on stdout.
//! When stdin closes (the ssh connection drops) every shell is killed.

use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::sync::mpsc::{self, Sender};

use anyhow::Result;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::proto::{Entry, FromAgent, ToAgent, write_line};

struct Pty {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

pub fn run() -> Result<()> {
    let (tx, rx) = mpsc::channel::<FromAgent>();
    // One writer thread owns stdout, so lines from different PTYs never interleave.
    std::thread::spawn(move || {
        let mut out = io::stdout().lock();
        for msg in rx {
            if write_line(&mut out, &msg).is_err() {
                break;
            }
        }
    });
    tx.send(FromAgent::Hello {
        version: env!("CARGO_PKG_VERSION").into(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
    })?;

    let mut ptys: HashMap<usize, Pty> = HashMap::new();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<ToAgent>(&line) else { continue };
        handle(msg, &mut ptys, &tx);
    }
    // ponytail: shells die with the connection; add detach/reattach when sessions must survive drops.
    for p in ptys.values_mut() {
        let _ = p.killer.kill();
    }
    Ok(())
}

fn handle(msg: ToAgent, ptys: &mut HashMap<usize, Pty>, tx: &Sender<FromAgent>) {
    match msg {
        ToAgent::Open { id, rows, cols } => start(id, rows, cols, None, ptys, tx),
        ToAgent::Edit { id, rows, cols, path } => start(id, rows, cols, Some(path), ptys, tx),
        ToAgent::WatchPorts => crate::ports::watch(tx.clone()),
        ToAgent::ListDir { req, path } => {
            // Own thread: a slow disk or NFS mount must not stall keystrokes to the shells.
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(match list_dir(&path) {
                    Ok((path, entries)) => FromAgent::DirEntries { req, path, entries },
                    Err(e) => FromAgent::Error { req, msg: format!("{path}: {e}") },
                });
            });
        }
        ToAgent::ReadFile { req, path } => {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(match read_file(&path) {
                    Ok(text) => FromAgent::FileData { req, path, text },
                    Err(msg) => FromAgent::FileError { req, path, msg },
                });
            });
        }
        ToAgent::Input { id, data } => {
            if let Some(p) = ptys.get_mut(&id) {
                let _ = p.writer.write_all(&data);
                let _ = p.writer.flush();
            }
        }
        ToAgent::Resize { id, rows, cols } => {
            if let Some(p) = ptys.get(&id) {
                let _ = p.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
            }
        }
        ToAgent::Close { id } => {
            if let Some(mut p) = ptys.remove(&id) {
                let _ = p.killer.kill();
            }
        }
    }
}

fn start(
    id: usize,
    rows: u16,
    cols: u16,
    edit: Option<String>,
    ptys: &mut HashMap<usize, Pty>,
    tx: &Sender<FromAgent>,
) {
    match open(id, rows, cols, edit, tx.clone()) {
        Ok(p) => {
            ptys.insert(id, p);
        }
        Err(e) => {
            let _ = tx.send(FromAgent::Data { id, data: format!("afar-cli agent: {e}\r\n").into_bytes() });
            let _ = tx.send(FromAgent::Exit { id, code: 1 });
        }
    }
}

/// Lists `path` (empty → home), resolving it to an absolute path. Directories come first; symlinks count as what they point to.
fn list_dir(path: &str) -> io::Result<(String, Vec<Entry>)> {
    let path = if path.is_empty() { std::env::home_dir().unwrap_or_else(|| "/".into()) } else { path.into() };
    let path = std::fs::canonicalize(path)?;
    let mut entries: Vec<Entry> = std::fs::read_dir(&path)?
        .flatten()
        .map(|e| Entry {
            name: e.file_name().to_string_lossy().into_owned(),
            dir: std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir()),
        })
        .collect();
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
    Ok((path.to_string_lossy().into_owned(), entries))
}

/// Largest file the viewer gets; bigger files are opened in `$EDITOR` instead.
const MAX_VIEW: u64 = 1 << 20;

/// A text file for the viewer. Binary files (a NUL in the first 8 KiB) and files over `MAX_VIEW` are refused.
fn read_file(path: &str) -> Result<String, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > MAX_VIEW {
        return Err(format!("too large to view ({} KiB); press e to open it in $EDITOR", len / 1024));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Err("binary file; press e to open it in $EDITOR".into());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `$VISUAL`/`$EDITOR`/vi on `path`, run through a POSIX login shell so profile-set EDITOR is seen.
// ponytail: fish/csh users get /bin/sh -l, which skips their rc files; read their EDITOR another way if anyone asks.
fn editor_command(path: &str) -> CommandBuilder {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| ["/bash", "/zsh", "/sh", "/dash", "/ksh"].iter().any(|n| s.ends_with(n)))
        .unwrap_or_else(|| "/bin/sh".into());
    let mut c = CommandBuilder::new(shell);
    c.args(["-l", "-c", "exec \"${VISUAL:-${EDITOR:-vi}}\" \"$0\"", path]);
    c
}

fn open(id: usize, rows: u16, cols: u16, edit: Option<String>, tx: Sender<FromAgent>) -> Result<Pty> {
    let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;
    let mut cmd = match edit {
        Some(path) => editor_command(&path),
        None => CommandBuilder::new_default_prog(), // the user's login shell
    };
    cmd.env("TERM", "xterm-256color");
    if let Some(home) = std::env::home_dir() {
        cmd.cwd(home);
    }
    let mut child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    let killer = child.clone_killer();
    let mut reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(FromAgent::Data { id, data: buf[..n].to_vec() }).is_err() {
                break;
            }
        }
        let code = child.wait().map(|s| s.exit_code()).unwrap_or(1);
        let _ = tx.send(FromAgent::Exit { id, code });
    });
    Ok(Pty { master: pair.master, writer, killer })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_dir_sorts_dirs_first_and_resolves_path() {
        let d = std::env::temp_dir().join(format!("afar-cli-ls-{}", std::process::id()));
        std::fs::create_dir_all(d.join("zdir")).unwrap();
        std::fs::write(d.join("a.txt"), "").unwrap();
        std::fs::write(d.join(".hidden"), "").unwrap();
        let (path, entries) = list_dir(d.to_str().unwrap()).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(
            path,
            std::fs::canonicalize(std::env::temp_dir()).unwrap().join(d.file_name().unwrap()).to_string_lossy()
        );
        let names: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.dir)).collect();
        assert_eq!(names, [("zdir", true), (".hidden", false), ("a.txt", false)]);
        assert!(list_dir("/does/not/exist").is_err());
    }

    #[test]
    fn read_file_refuses_binary_and_missing() {
        let d = std::env::temp_dir().join(format!("afar-cli-read-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("t.txt"), b"a\nb\xff").unwrap();
        std::fs::write(d.join("b.bin"), [1, 0, 2]).unwrap();
        let p = |n: &str| d.join(n).to_string_lossy().into_owned();
        assert_eq!(read_file(&p("t.txt")).unwrap(), "a\nb\u{fffd}");
        assert!(read_file(&p("b.bin")).unwrap_err().contains("binary"));
        assert!(read_file(&p("missing")).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
