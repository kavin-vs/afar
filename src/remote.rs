//! The client side of an agent connection. It installs the agent if missing, starts it over system ssh, and pumps its messages.
//!
//! Flow: one ssh call runs a launch script. The script either `exec`s an installed agent (it prints Hello)
//! or prints `AFAR_CLI_NEED <uname -s> <uname -m>`. In that case we upload the matching binary and try once more.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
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
    #[cfg_attr(not(unix), allow(dead_code))] // only the unix ControlMaster cleanup in `drop` reads it
    host: String,
    child: Option<Child>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
            // Close the ControlMaster too. That drops its port forwards now, not ControlPersist (60s) later.
            #[cfg(unix)]
            let _ = ssh(&self.host, &["-O", "exit"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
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
        (Self { stdin: Arc::new(Mutex::new(Box::new(buf.clone()))), host: String::new(), child: None }, buf.0)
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
/// `opts` go before the host (e.g. `-O forward -L …`).
pub fn ssh(host: &str, opts: &[&str]) -> Command {
    let mut c = Command::new("ssh");
    c.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15"]);
    // Share one authenticated connection between the launch, the upload and (later) port forwards.
    #[cfg(unix)]
    if let Some(dir) = control_dir() {
        c.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=60", "-o"]);
        c.arg(format!("ControlPath={}/%C", dir.display()));
    }
    c.args(opts).arg("--").arg(host);
    c
}

/// Folder for ssh control sockets. A unix socket path must fit in ~104 bytes (macOS), and ssh appends
/// `/<40-hex %C>` plus a 17-byte temp suffix while creating it, so a long home folder makes ssh fail with
/// "ControlPath too long". Then use a short private folder in /tmp instead; `None` = no connection sharing.
#[cfg(unix)]
fn control_dir() -> Option<PathBuf> {
    use std::hash::Hash;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let home = std::env::home_dir()?;
    let dir = home.join(".afar-cli/cm");
    if fits_socket(&dir) {
        return std::fs::create_dir_all(&dir).is_ok().then_some(dir);
    }
    let mut h = DefaultHasher::new();
    home.hash(&mut h);
    let dir = PathBuf::from(format!("/tmp/afar-cli-{:08x}", h.finish() as u32));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    // /tmp is shared: only use a real directory that we own and nobody else can read.
    let uid = std::fs::metadata(&home).ok()?.uid();
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    (meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0).then_some(dir)
}

#[cfg(unix)]
fn fits_socket(dir: &Path) -> bool {
    dir.as_os_str().len() + "/".len() + 40 + 17 <= 100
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

/// Agent binaries we can install, first match per platform wins:
/// 1. this executable (for remotes on our own platform),
/// 2. `~/.afar-cli/agents/afar-cli-<os>-<arch>`: ones you built yourself (`just agents`),
/// 3. `~/.afar-cli/cache/v<version>/afar-cli-<os>-<arch>`: ones downloaded from the release (see `download`).
fn agent_bins() -> Vec<AgentBin> {
    let mut found: Vec<AgentBin> = vec![];
    if let Ok(exe) = std::env::current_exe() {
        found.extend(load_bin(std::env::consts::OS, std::env::consts::ARCH, exe));
    }
    let Some(home) = std::env::home_dir() else { return found };
    for dir in [home.join(".afar-cli/agents"), cache_dir(&home)] {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some((os, arch)) = name.strip_prefix("afar-cli-").and_then(|r| r.split_once('-'))
                && !name.ends_with(".tmp")
                && !found.iter().any(|f| f.os == os && f.arch == arch)
            {
                found.extend(load_bin(os, arch, e.path()));
            }
        }
    }
    found
}

fn load_bin(os: &str, arch: &str, path: PathBuf) -> Option<AgentBin> {
    let bytes = std::fs::read(&path).ok()?;
    let mut h = DefaultHasher::new();
    h.write(&bytes);
    Some(AgentBin { os: os.into(), arch: arch.into(), path, hash: format!("{:016x}", h.finish()) })
}

fn cache_dir(home: &Path) -> PathBuf {
    home.join(".afar-cli/cache").join(concat!("v", env!("CARGO_PKG_VERSION")))
}

/// Release asset URL for this exact version, so the agent always speaks our protocol.
fn release_url(file: &str) -> String {
    format!("{}/releases/download/v{}/{file}", env!("CARGO_PKG_REPOSITORY"), env!("CARGO_PKG_VERSION"))
}

/// Downloads the agent for `os`-`arch` from this version's GitHub release, checks it against the release's
/// `SHA256SUMS`, and caches it. Uses the system `curl` (macOS, Linux and Windows 10+ ship it).
// ponytail: the checksum comes from the same release, so it catches corrupt/truncated downloads, not a
// compromised release; add signature checks (minisign/cosign) if releases ever need that guarantee.
fn download(os: &str, arch: &str) -> Result<AgentBin, String> {
    let home = std::env::home_dir().ok_or("no home directory")?;
    let name = format!("afar-cli-{os}-{arch}");
    let sums = curl(&release_url("SHA256SUMS"))?;
    let bytes = curl(&release_url(&name))?;
    verify(&bytes, &String::from_utf8_lossy(&sums), &name)?;
    let dir = cache_dir(&home);
    let path = dir.join(&name);
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(&tmp, &bytes))
        .and_then(|_| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("cache {}: {e}", path.display()))?;
    load_bin(os, arch, path).ok_or_else(|| "cached agent unreadable".into())
}

fn curl(url: &str) -> Result<Vec<u8>, String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--retry", "2", "--connect-timeout", "15", "--max-time", "300", url])
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download {url}: {}", err.trim()));
    }
    Ok(out.stdout)
}

/// Checks `bytes` against the `name` line of a `sha256sum`-format file.
fn verify(bytes: &[u8], sums: &str, name: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let want = sums
        .lines()
        .filter_map(|l| l.split_once(char::is_whitespace))
        .find(|(_, n)| n.trim().trim_start_matches('*') == name)
        .map(|(h, _)| h.to_ascii_lowercase())
        .ok_or_else(|| format!("{name} not listed in SHA256SUMS"))?;
    let got: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err(format!("{name}: checksum mismatch, download rejected"));
    }
    Ok(())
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
    format!("$HOME/.afar-cli/bin/{hash}")
}

fn launch_script(bins: &[AgentBin]) -> String {
    let mut s = String::from("P=\"\"; case \"$(uname -s) $(uname -m)\" in ");
    for b in bins {
        s += &format!("{}) P=\"{}/afar-cli\";; ", uname_patterns(&b.os, &b.arch), install_dir(&b.hash));
    }
    s += "esac; if [ -n \"$P\" ] && [ -x \"$P\" ]; then exec \"$P\" agent; fi; echo \"AFAR_CLI_NEED $(uname -s) $(uname -m)\"";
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
    last_line_of(rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default().as_bytes())
}

/// What to do about a failed ssh, from its error output (case-insensitive substring match).
pub fn hint(err: &str, host: &str) -> Option<String> {
    let e = err.to_lowercase();
    let has = |s: &str| e.contains(s);
    Some(if has("host key verification failed") || has("host identification has changed") {
        format!("host key not trusted: run `ssh {host}` once and check the key")
    } else if has("too many authentication failures") {
        format!("too many keys offered: set IdentitiesOnly yes + IdentityFile for {host} in ~/.ssh/config")
    } else if has("permission denied") && has("publickey") && !has("password") && !has("keyboard-interactive") {
        "key rejected: `ssh-add` your key, or check IdentityFile/User".into()
    } else if has("permission denied") {
        "needs a password: type it in the pane (key auth enables files and ports)".into()
    } else if has("could not resolve hostname") {
        format!("unknown host: check the name or HostName for {host} in ~/.ssh/config")
    } else if has("timed out") || has("no route to host") || has("network is unreachable") {
        "host unreachable: check network/VPN".into()
    } else if has("connection refused") {
        "connection refused: is sshd running, and is the Port right?".into()
    } else {
        return None;
    })
}

/// The last non-empty line of ssh's stderr: that is where ssh puts the actual error.
pub fn last_line_of(stderr: &[u8]) -> String {
    let s = String::from_utf8_lossy(stderr);
    s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("connection failed").trim().to_string()
}

fn try_connect(host: &str, tx: &Sender<Event>) -> Result<Conn, String> {
    let mut bins = agent_bins();
    for attempt in 0..2 {
        let mut child = ssh(host, &[])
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
            return Ok(Conn { stdin, host: host.to_string(), child: Some(child) });
        }
        let _ = child.kill();
        let _ = child.wait();

        let Some(uname) = line.trim().strip_prefix("AFAR_CLI_NEED ") else {
            return Err(last_line(err));
        };
        if attempt == 1 {
            return Err("agent did not start after install".into());
        }
        let (os, arch) = normalize(uname);
        if !bins.iter().any(|b| b.os == os && b.arch == arch) {
            let bin = download(&os, &arch).map_err(|e| {
                format!("no agent for {os}-{arch} ({e}); build one with `just agents` into ~/.afar-cli/agents")
            })?;
            bins.push(bin);
        }
        let bin = bins.iter().find(|b| b.os == os && b.arch == arch).expect("found or downloaded above");
        upload(host, bin)?;
    }
    unreachable!()
}

/// Pipes the binary into `cat` on the remote. This needs no scp/sftp. It writes a temp file, then renames it into place.
fn upload(host: &str, bin: &AgentBin) -> Result<(), String> {
    let bytes = std::fs::read(&bin.path).map_err(|e| format!("read {}: {e}", bin.path.display()))?;
    let d = install_dir(&bin.hash);
    let script = format!(
        "mkdir -p \"{d}\" && cat > \"{d}/afar-cli.tmp\" && chmod +x \"{d}/afar-cli.tmp\" && mv \"{d}/afar-cli.tmp\" \"{d}/afar-cli\""
    );
    let mut child = ssh(host, &[])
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
                Ok(FromAgent::Ports { ports }) => Event::Ports(host.clone(), ports),
                Ok(FromAgent::FileData { path, text, .. }) => Event::File(host.clone(), path, Ok(text)),
                Ok(FromAgent::FileError { path, msg, .. }) => Event::File(host.clone(), path, Err(msg)),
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
    fn error_hints() {
        let h = |e: &str| hint(e, "web").unwrap_or_default();
        assert!(h("Host key verification failed.").contains("ssh web"));
        assert!(h("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@").contains("host key"));
        assert!(h("me@web: Permission denied (publickey).").contains("ssh-add"));
        assert!(h("me@web: Permission denied (publickey,password).").contains("password"));
        assert!(h("Permission denied (keyboard-interactive).").contains("password"));
        assert!(h("Received disconnect: Too many authentication failures").contains("IdentitiesOnly"));
        assert!(h("ssh: Could not resolve hostname web: nodename nor servname").contains("unknown host"));
        assert!(h("ssh: connect to host 10.0.0.9 port 22: Operation timed out").contains("unreachable"));
        assert!(h("ssh: connect to host x port 22: Connection refused").contains("sshd"));
        assert_eq!(hint("something new", "web"), None);
    }

    #[test]
    fn script_bits() {
        assert_eq!(normalize("Darwin arm64"), ("macos".into(), "aarch64".into()));
        assert_eq!(normalize("Linux x86_64\n"), ("linux".into(), "x86_64".into()));
        assert_eq!(uname_patterns("macos", "aarch64"), "\"Darwin aarch64\"|\"Darwin arm64\"");
        let bins = vec![AgentBin { os: "linux".into(), arch: "x86_64".into(), path: "x".into(), hash: "ab".into() }];
        let s = launch_script(&bins);
        assert!(s.contains("\"Linux x86_64\") P=\"$HOME/.afar-cli/bin/ab/afar-cli\";;"));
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
        assert_eq!(install_dir("ff"), "$HOME/.afar-cli/bin/ff");
        let s = launch_script(&[]);
        assert!(s.contains("AFAR_CLI_NEED"), "no binaries: script still reports the platform");
    }

    #[test]
    fn verify_checks_the_named_line() {
        // sha256("abc"), a published test vector
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums =
            format!("0000  afar-cli-macos-aarch64\n{abc}  afar-cli-linux-x86_64\n{abc} *afar-cli-linux-aarch64\n");
        assert_eq!(verify(b"abc", &sums, "afar-cli-linux-x86_64"), Ok(()));
        let upper = format!("{}  afar-cli-linux-x86_64\n", abc.to_uppercase());
        assert_eq!(verify(b"abc", &upper, "afar-cli-linux-x86_64"), Ok(()), "uppercase hex");
        assert_eq!(verify(b"abc", &sums, "afar-cli-linux-aarch64"), Ok(()), "binary-mode '*name' lines");
        assert!(verify(b"abd", &sums, "afar-cli-linux-x86_64").unwrap_err().contains("mismatch"));
        assert!(verify(b"abc", &sums, "afar-cli-macos-aarch64").unwrap_err().contains("mismatch"));
        assert!(verify(b"abc", &sums, "afar-cli-linux-riscv64").unwrap_err().contains("not listed"));
    }

    #[test]
    fn release_url_pins_this_version() {
        let url = release_url("afar-cli-linux-x86_64");
        assert!(url.starts_with("https://github.com/"), "{url}");
        assert!(url.ends_with(&format!("/releases/download/v{}/afar-cli-linux-x86_64", env!("CARGO_PKG_VERSION"))));
    }

    #[test]
    #[cfg(unix)]
    fn control_socket_path_fits() {
        assert!(fits_socket(Path::new("/Users/someone/.afar-cli/cm")));
        assert!(fits_socket(Path::new("/tmp/afar-cli-0123abcd")));
        let long = format!("/Users/{}/.afar-cli/cm", "x".repeat(40));
        assert!(!fits_socket(Path::new(&long)), "long home folders must not be used for the socket");
    }
}
