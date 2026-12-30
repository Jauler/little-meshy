//! `meshy clipboard`, `meshy copy` and `meshy paste`. They only work for the user that the admin
//! has chosen. See `doc/clipboard.md`.

use std::future::pending;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use meshy_core::Cause;
use meshyd::desktop::{lines, read, time, write, Delivery, Lines, Message, Request};
use meshyd::settings::SocketPath;
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tracing::{debug, info, warn};

use crate::wayland::{Clipboard, Copy, Pending};

/// Until the next try to reach `meshyd`
const RETRY: Duration = Duration::from_secs(5);

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_all().build()
}

async fn open(path: &Path, request: &Request) -> Result<(Lines, OwnedWriteHalf), Cause> {
    let stream = UnixStream::connect(path).await.map_err(|e| {
        let path = path.display();
        match e.kind() {
            ErrorKind::PermissionDenied => "the clipboard here belongs to another user. Choose \
                                            the user on the hub's page."
                .into(),
            ErrorKind::NotFound | ErrorKind::ConnectionRefused => {
                "the clipboard isn't shared on this device. Turn that on on the hub's page.".into()
            }
            _ => format!("can't talk to meshyd on {path}: {e}"),
        }
    })?;
    let (reader, mut writer) = stream.into_split();
    write(&mut writer, request).await?;
    Ok((lines(reader), writer))
}

async fn ask(path: &Path, request: &Request) -> Result<Message, Cause> {
    let (mut reader, _writer) = open(path, request).await?;
    match read(&mut reader).await? {
        Some(Message::Error(error)) => Err(error.into()),
        Some(message) => Ok(message),
        None => Err("meshyd closed the connection".into()),
    }
}

async fn share(path: &Path, text: String) -> Result<Vec<Delivery>, Cause> {
    match ask(path, &Request::Share(text)).await? {
        Message::Shared(all) => Ok(all),
        _ => Err("unexpected answer from meshyd".into()),
    }
}

/// `-` stands for what comes in, and nothing for what is on the desktop's clipboard
pub fn copy(words: &[String], socket: &SocketPath) -> Result<(), Cause> {
    runtime()?.block_on(async {
        let text = match words {
            [] => match Clipboard::open()?.first()? {
                Some(Copy::Text(text)) => text.read().await?,
                Some(Copy::Private(why)) => return Err(format!("not sent: {why}").into()),
                None => return Err("nothing was copied on this device".into()),
            },
            [word] if word == "-" => {
                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text)?;
                text
            }
            words => words.join(" "),
        };
        let all = share(&socket.clipboard(), text).await?;
        let (summary, has_worked) = summary(&all);
        if !has_worked {
            return Err(summary.into());
        }
        println!("{summary}");
        Ok(())
    })
}

/// What became of a copy, and whether anyone has it
fn summary(all: &[Delivery]) -> (String, bool) {
    if all.is_empty() {
        let text = "no other device receives copies automatically, but they can ask for this one";
        return (text.into(), true);
    }
    let arrived = all.iter().filter(|d| d.problem.is_none());
    let arrived: Vec<_> = arrived.map(|d| d.to.as_str()).collect();
    let mut lines = vec![];
    if !arrived.is_empty() {
        lines.push(format!("sent to {}", arrived.join(", ")));
    }
    for Delivery { to, problem } in all {
        lines.extend(problem.iter().map(|why| format!("not sent to {to}: {why}")));
    }
    (lines.join("\n"), !arrived.is_empty())
}

/// Writes exactly what was copied, so without a new line at the end
pub fn paste(socket: &SocketPath) -> Result<(), Cause> {
    let path = socket.clipboard();
    match runtime()?.block_on(ask(&path, &Request::Ask))? {
        Message::Copied { text, .. } => {
            let mut out = std::io::stdout();
            out.write_all(text.as_bytes())?;
            Ok(out.flush()?)
        }
        Message::Nothing => Err("no device has copied anything".into()),
        _ => Err("unexpected answer from meshyd".into()),
    }
}

/// Connects the desktop's clipboard with the others, until the desktop ends
pub fn watch(socket: &SocketPath) -> Result<(), Cause> {
    runtime()?.block_on(async {
        let mut desktop = Clipboard::open()?;
        // From before, so nobody knows how old it is
        desktop.first()?;
        let mut helper = Helper {
            path: socket.clipboard(),
            send: false,
            changed: None,
            sending: None,
        };
        let mut daemon = None;
        let mut is_waiting = false;
        loop {
            if daemon.is_none() {
                match connect(&helper.path).await {
                    Ok(connected) => {
                        is_waiting = false;
                        daemon = Some(connected);
                    }
                    Err(error) => {
                        if !std::mem::replace(&mut is_waiting, true) {
                            warn!("waiting: {error}");
                        }
                    }
                }
            }
            tokio::select! {
                copy = desktop.next() => helper.copied(copy?),
                message = next(&mut daemon) => match message {
                    Some(message) => if let Some(text) = helper.told(message) {
                        desktop.set(text)?;
                    },
                    None => daemon = None,
                },
                () = sleep(RETRY), if daemon.is_none() => {}
            }
        }
    })
}

/// What `meshyd` says, until the connection ends. Reading has a task of its own, because a part of
/// a long message would be lost if something else happened in the meantime.
async fn connect(path: &Path) -> Result<mpsc::Receiver<Message>, Cause> {
    let (mut reader, writer) = open(path, &Request::Watch).await?;
    let (tell, told) = mpsc::channel(1);
    tokio::spawn(async move {
        // Closing it would end the connection
        let _writer = writer;
        loop {
            match read(&mut reader).await {
                Ok(Some(message)) => {
                    if tell.send(message).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break debug!("meshyd closed the connection"),
                Err(error) => break debug!(%error, "the connection to meshyd broke"),
            }
        }
    });
    Ok(told)
}

/// Waits forever while there is no connection, and returns nothing when it ends
async fn next(daemon: &mut Option<mpsc::Receiver<Message>>) -> Option<Message> {
    match daemon {
        Some(daemon) => daemon.recv().await,
        None => pending().await,
    }
}

struct Helper {
    path: PathBuf,
    /// Whether to share everything
    send: bool,
    /// When the clipboard got what is on it, as far as that's known
    changed: Option<SystemTime>,
    sending: Option<JoinHandle<()>>,
}

impl Helper {
    /// Somebody copied something on this desktop
    fn copied(&mut self, copy: Copy) {
        self.changed = Some(SystemTime::now());
        // The new one replaces it everywhere
        if let Some(before) = self.sending.take() {
            before.abort();
        }
        match copy {
            Copy::Text(text) if self.send => {
                self.sending = Some(tokio::spawn(send(self.path.clone(), text)));
            }
            Copy::Text(_) => debug!("not sending it, as that's turned off"),
            Copy::Private(why) => debug!(why, "not sending it"),
        }
    }

    /// Returns what should be on the clipboard, if that's something new
    fn told(&mut self, message: Message) -> Option<String> {
        match message {
            Message::Settings { send } => {
                info!(send, "connected to meshyd");
                self.send = send;
                None
            }
            Message::Copied { text, from, age_ms } => {
                let at = time(age_ms);
                let is_news = self.changed.is_none_or(|changed| changed < at);
                debug!(from, age_ms, is_news, "another device has copied something");
                if !is_news {
                    return None;
                }
                self.changed = Some(at);
                Some(text)
            }
            Message::Nothing | Message::Shared(_) | Message::Error(_) => None,
        }
    }
}

async fn send(path: PathBuf, text: Pending) {
    let result = async { share(&path, text.read().await?).await };
    match result.await {
        Ok(all) => debug!(?all, "shared"),
        Err(error) => warn!("a copy wasn't shared: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helper() -> Helper {
        Helper {
            path: "/nowhere".into(),
            send: false,
            changed: None,
            sending: None,
        }
    }

    fn copied(age_ms: u64) -> Message {
        Message::Copied {
            text: "a".into(),
            from: "laptop".into(),
            age_ms,
        }
    }

    #[tokio::test]
    async fn an_older_copy_does_not_replace_a_newer_one() {
        let mut helper = helper();
        assert!(helper.told(copied(60_000)).is_some());
        // After meshyd was restarted, it tells about the same one again
        assert!(helper.told(copied(61_000)).is_none());
        helper.copied(Copy::Private("it isn't text"));
        assert!(helper.told(copied(30_000)).is_none());
        sleep(Duration::from_millis(5)).await;
        assert!(helper.told(copied(0)).is_some());
    }

    #[test]
    fn the_summary_tells_who_has_it() {
        let to = |to: &str, problem: Option<&str>| Delivery {
            to: to.into(),
            problem: problem.map(Into::into),
        };
        assert!(summary(&[]).1);
        let all = [to("a", None), to("b", Some("it's off")), to("c", None)];
        let expected = "sent to a, c\nnot sent to b: it's off";
        assert_eq!(summary(&all), (expected.into(), true));
        assert!(!summary(&all[1..2]).1);
    }
}
