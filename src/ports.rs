//! Port forwarding, VS Code Remote-SSH style. The agent reports the TCP ports listening on the remote;
//! the client forwards them to this machine with the system ssh (`-L`).

use std::sync::mpsc::Sender;

use crate::proto::FromAgent;

// ---- agent side ----

/// Starts (once) a thread that sends `Ports` whenever the remote's listening set changes.
// ponytail: polls every 2s; switch to netlink sock_diag if many hosts make polling show up.
pub fn watch(tx: Sender<FromAgent>) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(move || {
            let mut last = None;
            loop {
                let now = listening();
                if last.as_ref() != Some(&now) {
                    if tx.send(FromAgent::Ports { ports: now.clone() }).is_err() {
                        return;
                    }
                    last = Some(now);
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });
    });
}

fn listening() -> Vec<u16> {
    #[cfg(target_os = "linux")]
    let mut ports: Vec<u16> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .flat_map(|t| parse_proc_net_tcp(&t))
        .collect();
    #[cfg(target_os = "macos")]
    let mut ports: Vec<u16> = std::process::Command::new("lsof")
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fn"])
        .output()
        .map(|o| parse_lsof(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let mut ports: Vec<u16> = vec![];
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// `/proc/net/tcp{,6}`: field 1 is `ADDR:PORT` (hex), field 3 the state; `0A` = LISTEN.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_net_tcp(text: &str) -> Vec<u16> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.get(3) == Some(&"0A")).then(|| f[1].rsplit_once(':')).flatten()
        })
        .filter_map(|(_, port)| u16::from_str_radix(port, 16).ok())
        .collect()
}

/// `lsof -Fn` lines: `n*:8080`, `n127.0.0.1:631`, `n[::1]:5432` (other lines are p/f records).
#[cfg(any(target_os = "macos", test))]
fn parse_lsof(text: &str) -> Vec<u16> {
    text.lines().filter_map(|l| l.strip_prefix('n')?.rsplit_once(':')?.1.parse().ok()).collect()
}

// ---- client side ----

/// A live forward: `localhost:local` on this machine → `localhost:<remote port>` on the host.
pub struct Tunnel {
    pub local: u16,
    /// Windows has no ControlMaster, so each forward is its own `ssh -N` process, killed on drop.
    #[cfg(windows)]
    child: Option<std::process::Child>,
}

#[cfg(windows)]
impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
impl Tunnel {
    pub fn fake(local: u16) -> Self {
        Self {
            local,
            #[cfg(windows)]
            child: None,
        }
    }
}

/// Ports that appeared since the last report. The first report forwards nothing: those ports were
/// already there before we connected (sshd, databases…), so they are only listed.
pub fn new_ports(prev: Option<&Vec<u16>>, now: &[u16]) -> Vec<u16> {
    match prev {
        None => vec![],
        Some(prev) => now.iter().filter(|p| !prev.contains(p)).copied().collect(),
    }
}

/// The same port number locally if it is free, else any free one.
// ponytail: the port can be taken between this check and ssh binding it; ssh then reports the failure.
fn pick_local(remote: u16) -> u16 {
    use std::net::TcpListener;
    if TcpListener::bind(("127.0.0.1", remote)).is_ok() {
        return remote;
    }
    TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).unwrap_or(0)
}

fn spec(local: u16, remote: u16) -> String {
    format!("127.0.0.1:{local}:localhost:{remote}")
}

/// Forwards in the background; the result arrives as `Event::Forwarded`.
#[cfg(not(test))]
pub fn start(host: String, remote: u16, tx: Sender<crate::Event>) {
    std::thread::spawn(move || {
        let res = open(&host, remote);
        let _ = tx.send(crate::Event::Forwarded(host, remote, res));
    });
}

/// Tests never spawn ssh.
#[cfg(test)]
pub fn start(_host: String, _remote: u16, _tx: Sender<crate::Event>) {}

#[cfg(not(test))]
fn open(host: &str, remote: u16) -> Result<Tunnel, String> {
    use crate::remote::{last_line_of, ssh};
    let local = pick_local(remote);
    let spec = spec(local, remote);
    // Unix: ask the ControlMaster from the agent connection to add the forward. This needs no new login and no extra process.
    #[cfg(unix)]
    {
        let out = ssh(host, &["-O", "forward", "-L", &spec]).output().map_err(|e| format!("ssh: {e}"))?;
        if out.status.success() { Ok(Tunnel { local }) } else { Err(last_line_of(&out.stderr)) }
    }
    #[cfg(windows)]
    {
        use std::process::Stdio;
        let mut child = ssh(host, &["-N", "-o", "ExitOnForwardFailure=yes", "-L", &spec])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ssh: {e}"))?;
        // ExitOnForwardFailure makes ssh exit at once if the forward cannot be set up.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        if let Ok(Some(_)) = child.try_wait() {
            let mut err = vec![];
            let _ = std::io::Read::read_to_end(&mut child.stderr.take().unwrap(), &mut err);
            return Err(last_line_of(&err));
        }
        Ok(Tunnel { local, child: Some(child) })
    }
}

/// Removes a forward. Unix: `-O cancel` on the master (in the background). Windows: dropping the tunnel kills its ssh.
pub fn stop(host: String, remote: u16, t: Tunnel) {
    #[cfg(all(unix, not(test)))]
    std::thread::spawn(move || {
        let _ = crate::remote::ssh(&host, &["-O", "cancel", "-L", &spec(t.local, remote)])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
    #[cfg(any(windows, test))]
    drop((host, remote, t));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_net_tcp() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1 1 0 100 0 0 10 0
   1: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 2 1 0 100 0 0 10 0
   2: 0100007F:0BB8 0100007F:D2F0 01 00000000:00000000 00:00000000 00000000  1000        0 3 1 0 20 4 30 10 -1
";
        assert_eq!(parse_proc_net_tcp(tcp), [22, 3000], "only LISTEN (0A) rows");
        let tcp6 = "  sl  local_address                         remote_address                        st
   0: 00000000000000000000000001000000:1538 00000000000000000000000000000000:0000 0A 00000000:00000000";
        assert_eq!(parse_proc_net_tcp(tcp6), [5432]);
        assert!(parse_proc_net_tcp("").is_empty());
    }

    #[test]
    fn parses_lsof() {
        let out = "p123\nf4\nn*:8080\nf5\nn127.0.0.1:631\np456\nf7\nn[::1]:5432\nnbogus\n";
        assert_eq!(parse_lsof(out), [8080, 631, 5432]);
    }

    #[test]
    fn only_new_ports_auto_forward() {
        assert!(new_ports(None, &[22, 3000]).is_empty(), "first report: list only");
        assert_eq!(new_ports(Some(&vec![22]), &[22, 3000, 8080]), [3000, 8080]);
        assert!(new_ports(Some(&vec![22, 3000]), &[22]).is_empty(), "closed ports are not new");
    }

    #[test]
    fn local_port_and_spec() {
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken = busy.local_addr().unwrap().port();
        let got = pick_local(taken);
        assert!(got != taken && got != 0, "a taken port falls back to a free one");
        assert_eq!(spec(3001, 3000), "127.0.0.1:3001:localhost:3000");
    }
}
