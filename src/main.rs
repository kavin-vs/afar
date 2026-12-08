mod agent;
mod app;
mod files;
mod hosts;
mod pane;
mod ports;
mod proto;
mod remote;
mod ui;

use std::sync::mpsc;

use anyhow::Result;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event as CtEvent};
use ratatui::layout::Rect;

pub enum Event {
    Input(CtEvent),
    /// A local PTY produced output (already fed to its parser).
    Output,
    /// A local PTY hit EOF.
    Exited(usize),
    /// Agent connection attempt finished; `Err` = fall back to plain ssh, with the reason.
    Connected(String, Result<remote::Conn, String>),
    RemoteData(usize, Vec<u8>),
    RemoteExit(usize, u32),
    Disconnected(String),
    /// A directory listing from a host's agent: (host, absolute path, entries).
    Dir(String, String, Vec<proto::Entry>),
    AgentError(String, String),
    /// A file for the viewer: (host, path, text or why it can't be shown).
    File(String, String, Result<String, String>),
    /// Listening ports on a host changed.
    Ports(String, Vec<u16>),
    /// A forward attempt finished: (host, remote port, tunnel or error).
    Forwarded(String, u16, Result<ports::Tunnel, String>),
}

const USAGE: &str = "\
afar-cli: work on remote machines over SSH from your terminal

Usage:
  afar-cli            open the TUI (hosts come from ~/.ssh/config)
  afar-cli <host>     open the TUI connected to <host> (an ssh config alias or user@host)
  afar-cli agent      remote side; afar-cli runs this on the host itself
  afar-cli --version  print the version
  afar-cli --help     print this help
";

#[derive(Debug, PartialEq)]
enum Cmd {
    Tui(Option<String>),
    Agent,
    Version,
    Help,
}

fn parse(args: &[String]) -> Result<Cmd, String> {
    match args {
        [] => Ok(Cmd::Tui(None)),
        [a] if a == "agent" => Ok(Cmd::Agent),
        [a] if a == "--version" || a == "-V" => Ok(Cmd::Version),
        [a] if a == "--help" || a == "-h" => Ok(Cmd::Help),
        // A leading '-' would reach ssh as an option; refuse it here.
        [a] if a.starts_with('-') => Err(format!("unknown option: {a}")),
        [host] => Ok(Cmd::Tui(Some(host.clone()))),
        _ => Err("too many arguments".into()),
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let host = match parse(&args) {
        Ok(Cmd::Agent) => return agent::run(),
        Ok(Cmd::Version) => {
            println!("afar-cli {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Ok(Cmd::Help) => {
            print!("{USAGE}");
            return Ok(());
        }
        Ok(Cmd::Tui(host)) => host,
        Err(e) => {
            eprint!("afar-cli: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    let (tx, rx) = mpsc::channel();
    let input_tx = tx.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if input_tx.send(Event::Input(ev)).is_err() {
                break;
            }
        }
    });

    let mut terminal = ratatui::init();
    crossterm::execute!(std::io::stdout(), EnableMouseCapture)?;
    let size = terminal.size()?;
    let mut app = app::App::new(hosts::load(), tx, Rect::new(0, 0, size.width, size.height));
    if let Some(h) = host {
        app.open_host(h);
    }

    let result = (|| -> Result<()> {
        while !app.quit {
            let s = terminal.size()?;
            app.layout(Rect::new(0, 0, s.width, s.height));
            terminal.draw(|f| ui::draw(f, &app))?;
            app.handle(rx.recv()?);
            // Drain queued events so a burst of output costs one redraw.
            while let Ok(ev) = rx.try_recv() {
                app.handle(ev);
            }
        }
        Ok(())
    })();
    let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Cmd, String> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn cli() {
        assert_eq!(p(&[]), Ok(Cmd::Tui(None)));
        assert_eq!(p(&["web"]), Ok(Cmd::Tui(Some("web".into()))));
        assert_eq!(p(&["me@10.0.0.5"]), Ok(Cmd::Tui(Some("me@10.0.0.5".into()))));
        assert_eq!(p(&["agent"]), Ok(Cmd::Agent));
        assert_eq!(p(&["--version"]), Ok(Cmd::Version));
        assert_eq!(p(&["-V"]), Ok(Cmd::Version));
        assert_eq!(p(&["-h"]), Ok(Cmd::Help));
        assert!(p(&["-oProxyCommand=x"]).is_err(), "never pass dash args on to ssh");
        assert!(p(&["a", "b"]).is_err());
    }
}
