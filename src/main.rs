mod agent;
mod app;
mod files;
mod hosts;
mod pane;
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
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("agent") {
        return agent::run();
    }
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
