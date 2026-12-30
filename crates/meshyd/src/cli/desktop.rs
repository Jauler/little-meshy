//! `meshy send --ask`, for file managers: a window to choose the device, and notifications
//! instead of text. Uses the programs `zenity` and `notify-send`.

use std::io::{self, ErrorKind};
use std::process::Stdio;
use std::time::Duration;

use meshy_core::Cause;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tracing::debug;

use crate::send::{Current, Receiving};
use meshy_services::files::Progress;

/// Most files are through before anyone could read a notification about it
const FIRST: Duration = Duration::from_secs(1);
const EVERY: Duration = Duration::from_secs(2);
/// For a program that should end at once
const SHORT: Duration = Duration::from_secs(5);

fn missing(program: &str, package: &str) -> impl Fn(io::Error) -> Cause {
    let hint = format!("{program} is missing, install the package {package}");
    move |error| match error.kind() {
        ErrorKind::NotFound => hint.clone().into(),
        _ => error.into(),
    }
}

/// Nothing if the person changed their mind
pub async fn choose(devices: &[Receiving], files: usize) -> Result<Option<String>, Cause> {
    let what = match files {
        1 => "the file".into(),
        n => format!("{n} files"),
    };
    let mut window = Command::new("zenity");
    window.args(["--list", "--title=Send with little-meshy", "--hide-header"]);
    window.arg(format!("--text=Send {what} to"));
    window.args(["--width=320", "--height=320", "--ok-label=Send"]);
    window.args(["--column=Device", "--column=State", "--"]);
    for device in devices {
        let state = if device.is_offline { "offline" } else { "" };
        window.args([device.name.as_str(), state]);
    }
    let output = window.stderr(Stdio::null()).output().await;
    let output = output.map_err(missing("zenity", "zenity"))?;
    let chosen = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    debug!(status = %output.status, chosen, "the window was closed");
    Ok((output.status.success() && !chosen.is_empty()).then_some(chosen))
}

/// One notification that is replaced as things change
#[derive(Default)]
pub struct Notification {
    /// The desktop's number for it, once there is one
    id: Option<String>,
    /// Waits for a click. It has to be there for as long as the notification is.
    waiting: Option<(Child, Lines<BufReader<ChildStdout>>)>,
    /// The person has closed it, and doesn't want to see it again until the end
    is_closed: bool,
}

impl Notification {
    fn command(&self, title: &str, text: &str) -> Command {
        let mut command = Command::new("notify-send");
        command.args(["--app-name=little-meshy", "--icon=document-send"]);
        if let Some(id) = &self.id {
            command.arg(format!("--replace-id={id}"));
        }
        // Text can have markup
        let text = text.replace('&', "&amp;").replace('<', "&lt;");
        command.args(["--", title, &text]).kill_on_drop(true);
        command
    }

    /// Returns when the person wants to stop
    pub async fn follow(&mut self, mut progress: watch::Receiver<Progress>, now: &Current<'_>) {
        sleep(FIRST).await;
        while !self.is_closed {
            let Progress { sent, problem } = progress.borrow_and_update().clone();
            let text = problem.map_or_else(|| now.name.to_owned(), |p| format!("Waiting: {p}"));
            if let Err(error) = self.show(&now.title(), &text, now.percent(sent)).await {
                debug!(%error, "can't show the progress");
                break;
            }
            let Some((_, clicks)) = &mut self.waiting else {
                break;
            };
            tokio::select! {
                click = clicks.next_line() => match click {
                    Ok(Some(click)) if click == "stop" => return,
                    // It also ends when the notification was closed
                    _ => self.is_closed = true,
                },
                () = sleep(EVERY) => {}
            }
        }
        std::future::pending().await
    }

    async fn show(&mut self, title: &str, text: &str, percent: u64) -> Result<(), Cause> {
        self.stop_waiting().await;
        let command = self.command(title, text);
        // It would keep the number to itself until somebody clicks
        let mut new = Command::new("stdbuf");
        new.args(["--output=L", "notify-send"]);
        // Options have to be before the text
        new.args(["--print-id", "--action=stop=Stop", "--expire-time=0"]);
        new.arg(format!("--hint=int:value:{percent}"));
        new.args(command.as_std().get_args());
        new.kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = new.spawn()?;
        let output = child.stdout.take().ok_or("it has no output")?;
        let mut lines = BufReader::new(output).lines();
        let id = timeout(SHORT, lines.next_line()).await??;
        self.id = Some(id.ok_or("there is no answer from the desktop")?);
        self.waiting = Some((child, lines));
        Ok(())
    }

    async fn stop_waiting(&mut self) {
        if let Some((mut child, _)) = self.waiting.take() {
            // Killed, as it would close the notification if it could
            let _ = child.kill().await;
        }
    }

    /// The last word, which goes away by itself
    pub async fn end(&mut self, title: &str, text: &str) {
        self.stop_waiting().await;
        let output = timeout(SHORT, self.command(title, text).output()).await;
        match output {
            Ok(Ok(output)) if output.status.success() => {}
            other => debug!(?other, "can't show a notification"),
        }
    }
}
