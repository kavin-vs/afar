//! The client side of an agent connection. It installs the agent if missing, starts it over system ssh, and pumps its messages.
//!
//! Flow: one ssh call runs a launch script. The script either `exec`s an installed agent (it prints Hello)
//! or prints `AFAR_NEED <uname -s> <uname -m>`. In that case we upload the matching binary and try once more.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::Event;
use crate::proto::{FromAgent, ToAgent, write_line};

/// Where messages to the agent go: the ssh process's stdin (or a buffer in tests).
pub type Shared = Arc<Mutex<Box<dyn Write + Send>>>;

pub struct Conn {
    pub stdin: Shared,
    child: Option<Child>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
impl Conn {
    /// A connection whose messages land in the returned buffer.
    pub fn fake() -> (Self, Arc<Mutex<Vec<u8>>>) {
        #[derive(Clone)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Buf(Arc::default());
        (Self { stdin: Arc::new(Mutex::new(Box::new(buf.clone()))), child: None }, buf.0)
    }
}

pub fn send(stdin: &Shared, msg: &ToAgent) {
    // ponytail: blocking write on the UI thread; move to a writer thread if a slow link stalls input.
    let _ = write_line(&mut *stdin.lock().unwrap(), msg);
}

/// Connects in the background; the result arrives as `Event::Connected`.
pub fn connect(host: String, tx: Sender<Event>) {
    std::thread::spawn(move || {
        let res = try_connect(&host, &tx);
        let _ = tx.send(Event::Connected(host, res));
    });
}

/// Base ssh command. BatchMode: never prompt, because a prompt would draw over the TUI.
/// Hosts that need a password fail here and fall back to a plain ssh pane, where the user can type it.
fn ssh(host: &str) -> Command {
    let mut c = Command::new("ssh");
    c.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15"]);
    // Share one authenticated connection between the launch, the upload and (later) port forwards.
    #[cfg(unix)]
    if let Some(dir) = std::env::home_dir().map(|h| h.join(".afar/cm"))
        && std::fs::create_dir_all(&dir).is_ok()
    {
        c.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=60", "-o"]);
        c.arg(format!("ControlPath={}/%C", dir.display()));
    }
    c.arg("--").arg(host);
    c
}

/// Wraps a POSIX sh script so it runs the same whatever the remote login shell is (bash, zsh, fish, csh).
/// The script must not contain `'` or `!`, which fish and csh treat specially even inside single quotes.
fn sh(script: &str) -> String {
    assert!(!script.contains(['\'', '!']), "remote script must not contain ' or !");
    format!("sh -c '{script}'")
}

struct AgentBin {
    os: String,
    arch: String,
    path: PathBuf,
    hash: String,
}

/// Agent binaries we can install: this executable (for remotes on our own platform),
/// plus any `~/.afar/agents/afar-<os>-<arch>` (e.g. a cross-built linux-x86_64).
// ponytail: no release download yet; fetch from GitHub releases once phase 5 publishes them.
fn agent_bins() -> Vec<AgentBin> {
    let mut found: Vec<(String, String, PathBuf)> = vec![];
    if let Ok(exe) = std::env::current_exe() {
        found.push((std::env::consts::OS.into(), std::env::consts::ARCH.into(), exe));
    }
    if let Some(dir) = std::env::home_dir().map(|h| h.join(".afar/agents")) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some((os, arch)) = name.strip_prefix("afar-").and_then(|r| r.split_once('-'))
                && !found.iter().any(|f| f.0 == os && f.1 == arch)
            {
                found.push((os.into(), arch.into(), e.path()));
            }
        }
    }
    found
        .into_iter()
        .filter_map(|(os, arch, path)| {
            let bytes = std::fs::read(&path).ok()?;
            let mut h = DefaultHasher::new();
            h.write(&bytes);
            Some(AgentBin { os, arch, path, hash: format!("{:016x}", h.finish()) })
        })
        .collect()
}

fn uname_patterns(os: &str, arch: &str) -> String {
    let os = match os {
        "macos" => "Darwin",
        "linux" => "Linux",
        o => o,
    };
    match arch {
        "aarch64" => format!("\"{os} aarch64\"|\"{os} arm64\""),
        a => format!("\"{os} {a}\""),
    }
}

/// `uname -s -m` output → (rust os, rust arch).
fn normalize(uname: &str) -> (String, String) {
    let (os, arch) = uname.trim().split_once(' ').unwrap_or((uname, ""));
    let os = match os {
        "Darwin" => "macos".to_string(),
        o => o.to_lowercase(),
    };
    let arch = match arch {
        "arm64" => "aarch64",
        a => a,
    };
    (os, arch.to_string())
}

fn install_dir(hash: &str) -> String {
    format!("$HOME/.afar/bin/{hash}")
}

fn launch_script(bins: &[AgentBin]) -> String {
    let mut s = String::from("P=\"\"; case \"$(uname -s) $(uname -m)\" in ");
    for b in bins {
        s += &format!("{}) P=\"{}/afar\";; ", uname_patterns(&b.os, &b.arch), install_dir(&b.hash));
    }
    s += "esac; if [ -n \"$P\" ] && [ -x \"$P\" ]; then exec \"$P\" agent; fi; echo \"AFAR_NEED $(uname -s) $(uname -m)\"";
    s
}

/// Collects stderr in the background. Waits at most 2s, because a leftover ssh master could keep it open.
fn stderr_of(child: &mut Child) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut err) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            let _ = tx.send(s);
        });
    }
    rx
}

fn last_line(rx: mpsc::Receiver<String>) -> String {
    let s = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("connection failed").trim().to_string()
}

fn try_connect(host: &str, tx: &Sender<Event>) -> Result<Conn, String> {
    let bins = agent_bins();
    for attempt in 0..2 {
        let mut child = ssh(host)
            .arg(sh(&launch_script(&bins)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ssh: {e}"))?;
        let err = stderr_of(&mut child);
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        let _ = out.read_line(&mut line);

        if let Ok(FromAgent::Hello { .. }) = serde_json::from_str(&line) {
            pump(host.to_string(), out, tx.clone());
            let stdin: Shared = Arc::new(Mutex::new(Box::new(child.stdin.take().unwrap())));
            return Ok(Conn { stdin, child: Some(child) });
        }
        let _ = child.kill();
        let _ = child.wait();

        let Some(uname) = line.trim().strip_prefix("AFAR_NEED ") else {
            return Err(last_line(err));
        };
        if attempt == 1 {
            return Err("agent did not start after install".into());
        }
        let (os, arch) = normalize(uname);
        let bin = bins
            .iter()
            .find(|b| b.os == os && b.arch == arch)
            .ok_or_else(|| format!("no agent for {os}-{arch}; add ~/.afar/agents/afar-{os}-{arch}"))?;
        upload(host, bin)?;
    }
    unreachable!()
}

/// Pipes the binary into `cat` on the remote. This needs no scp/sftp. It writes a temp file, then renames it into place.
fn upload(host: &str, bin: &AgentBin) -> Result<(), String> {
    let bytes = std::fs::read(&bin.path).map_err(|e| format!("read {}: {e}", bin.path.display()))?;
    let d = install_dir(&bin.hash);
    let script = format!(
        "mkdir -p \"{d}\" && cat > \"{d}/afar.tmp\" && chmod +x \"{d}/afar.tmp\" && mv \"{d}/afar.tmp\" \"{d}/afar\""
    );
    let mut child = ssh(host)
        .arg(sh(&script))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ssh: {e}"))?;
    let err = stderr_of(&mut child);
    let wrote = child.stdin.take().unwrap().write_all(&bytes);
    let status = child.wait().map_err(|e| e.to_string())?;
    if wrote.is_err() || !status.success() {
        return Err(format!("install failed: {}", last_line(err)));
    }
    Ok(())
}

/// Turns agent output lines into app events. EOF means the connection is gone.
fn pump(host: String, out: BufReader<std::process::ChildStdout>, tx: Sender<Event>) {
    std::thread::spawn(move || {
        for line in out.lines() {
            let Ok(line) = line else { break };
            let ev = match serde_json::from_str(&line) {
                Ok(FromAgent::Data { id, data }) => Event::RemoteData(id, data),
                Ok(FromAgent::Exit { id, code }) => Event::RemoteExit(id, code),
                Ok(FromAgent::DirEntries { path, entries, .. }) => Event::Dir(host.clone(), path, entries),
                Ok(FromAgent::Error { msg, .. }) => Event::AgentError(host.clone(), msg),
                _ => continue,
            };
            if tx.send(ev).is_err() {
                return;
            }
        }
        let _ = tx.send(Event::Disconnected(host));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_bits() {
        assert_eq!(normalize("Darwin arm64"), ("macos".into(), "aarch64".into()));
        assert_eq!(normalize("Linux x86_64\n"), ("linux".into(), "x86_64".into()));
        assert_eq!(uname_patterns("macos", "aarch64"), "\"Darwin aarch64\"|\"Darwin arm64\"");
        let bins = vec![AgentBin { os: "linux".into(), arch: "x86_64".into(), path: "x".into(), hash: "ab".into() }];
        let s = launch_script(&bins);
        assert!(s.contains("\"Linux x86_64\") P=\"$HOME/.afar/bin/ab/afar\";;"));
        sh(&s); // panics if the script picked up a quote
    }

    #[test]
    #[should_panic(expected = "must not contain")]
    fn sh_rejects_quotes() {
        sh("echo 'hi'");
    }

    #[test]
    fn normalize_edges() {
        assert_eq!(normalize("Linux aarch64"), ("linux".into(), "aarch64".into()));
        assert_eq!(normalize("FreeBSD"), ("freebsd".into(), "".into()));
        assert_eq!(uname_patterns("linux", "x86_64"), "\"Linux x86_64\"");
        assert_eq!(install_dir("ff"), "$HOME/.afar/bin/ff");
        let s = launch_script(&[]);
        assert!(s.contains("AFAR_NEED"), "no binaries: script still reports the platform");
    }
}
