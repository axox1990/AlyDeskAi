use std::io::{self, BufRead, Write};

use alydeskai::{
    control::{ControlError, ControlHandle, SessionEvent, SessionState},
    diag,
    ui_copy::*,
};
use tokio::sync::mpsc;

use super::Error;

// A pending Tokio stdin read can keep runtime shutdown waiting for Enter
// after Stop or double-Escape. The console reader owns no session resources.
fn console() -> io::Result<mpsc::Receiver<io::Result<String>>> {
    let (tx, rx) = mpsc::channel(8);
    std::thread::Builder::new()
        .name("deskdive-stdin".into())
        .spawn(move || {
            for line in io::stdin().lock().lines() {
                let failed = line.is_err();
                if tx.blocking_send(line).is_err() || failed {
                    break;
                }
            }
        })?;
    Ok(rx)
}

fn show(state: SessionState) {
    let text = match state {
        SessionState::Ready => STATUS_READY,
        SessionState::Listening => STATUS_LISTENING,
        SessionState::Running => STATUS_RUNNING,
        SessionState::Paused => STATUS_PAUSED,
        SessionState::Editing => STATUS_EDITING,
        SessionState::Reviewing => STATUS_REVIEWING,
        SessionState::Terminated => STATUS_TERMINATED,
    };
    eprintln!("{text}");
}

pub async fn run(control: &ControlHandle, prompt: Option<String>) -> Result<(), Error> {
    let mut events = control.events().await?;
    let mut lines = console()?;
    let state = control.status().await?.state;
    let mut eof = false;
    let mut writing = false;
    let mut failed = false;
    let mut pending = prompt.is_some();
    eprintln!("Type a command, /resume or quit. {HINT_DOUBLE_ESC}.");
    show(state);
    if state == SessionState::Terminated {
        return Ok(());
    }
    if let Some(text) = prompt {
        control.command(text).await?;
    }
    // Drain a command already accepted from stdin or --prompt. Continuous
    // voice input alone must never keep a closed terminal session running.
    while !eof || pending {
        tokio::select! {
            biased;
            _ = tokio::signal::ctrl_c() => break,
            event = events.recv() => match event? {
                SessionEvent::State(state) => {
                    if writing {
                        println!();
                        writing = false;
                    }
                    show(state);
                    if state == SessionState::Terminated {
                        break;
                    }
                    if !matches!(state, SessionState::Running | SessionState::Reviewing) {
                        pending = false;
                    }
                }
                SessionEvent::Text(delta) => {
                    let mut stdout = io::stdout().lock();
                    stdout.write_all(delta.as_bytes())?;
                    stdout.flush()?;
                    writing = true;
                }
                SessionEvent::Error(reason) => {
                    eprintln!("{}", diag::arabic_error(&reason));
                    failed = true;
                }
                SessionEvent::Note(note) => {
                    eprintln!("{note}");
                }
                SessionEvent::Review { summary, .. } => {
                    eprintln!("Confirm action? {summary}");
                }
                SessionEvent::MicLevel(_)
                | SessionEvent::Partial(_)
                | SessionEvent::UserText(_) => {}
            },
            line = lines.recv(), if !eof => {
                let Some(line) = line else {
                    eof = true;
                    continue;
                };
                let line = line?;
                let text = line.trim();
                if text.is_empty() {
                    continue;
                }
                if text.eq_ignore_ascii_case("quit") || matches!(text, "/quit" | "/stop") {
                    break;
                }
                let resume = text == "/resume";
                let result = if resume { control.resume().await } else { control.command(line).await };
                match result {
                    Ok(()) => {
                        pending |= !resume;
                        failed = false;
                    }
                    Err(ControlError::Blocked(_)) => eprintln!("Use /resume after a pause or finish the current review."),
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    if writing {
        println!();
    }
    if failed && eof {
        return Err("The command did not finish.".into());
    }
    Ok(())
}
