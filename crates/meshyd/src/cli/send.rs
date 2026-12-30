//! `meshy send`. It talks to the other device itself, with the rights of whoever runs it.
//! `meshyd` only tells where that is.

use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use meshy_core::control::{Request, Response};
use meshy_core::status::{Link, Status};
use meshy_core::Cause;
use meshy_services::files::{address, Progress, Sender, NAME};
use meshyd::settings::SocketPath;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::desktop::{self, Notification};
use crate::{ask, unexpected};

/// How long to tell the other device that we stop
const GOODBYE: Duration = Duration::from_secs(5);
const NOBODY: &str = "no device takes files. Turn that on for some on the hub's page.";

/// The last one is the device, as with `cp`
pub fn send(mut what: Vec<OsString>, socket: &SocketPath) -> Result<(), Cause> {
    let status = status(socket)?;
    let Some(device) = what.pop() else {
        print!("{}", receivers(&status));
        return Ok(());
    };
    let device = device.to_string_lossy();
    if what.is_empty() {
        return Err("say what to send and where to: meshy send photo.jpg laptop".into());
    }
    find(&status, &device)?;
    let files = check(what)?;
    let mut view = View::Terminal;
    runtime()?.block_on(send_all(&files, &device, socket, &mut view))
}

/// Asks for the device in a window. Problems are shown as well, as nobody sees the output.
pub fn send_from_desktop(what: Vec<OsString>, socket: &SocketPath) -> Result<(), Cause> {
    runtime()?.block_on(async {
        let mut notification = Notification::default();
        let result = ask_and_send(what, socket, &mut notification).await;
        match &result {
            Ok(None) => {}
            Ok(Some(sent)) => notification.end(sent, "").await,
            Err(e) => notification.end("Sending failed", &e.to_string()).await,
        }
        result.map(|_| ())
    })
}

/// Returns what to say at the end, or nothing if the person changed their mind
async fn ask_and_send(
    what: Vec<OsString>,
    socket: &SocketPath,
    notification: &mut Notification,
) -> Result<Option<String>, Cause> {
    let files = check(what)?;
    let status = status(socket)?;
    let devices: Vec<_> = devices(&status).filter(|d| d.name != status.name).collect();
    if devices.is_empty() {
        return Err(NOBODY.into());
    }
    let Some(device) = desktop::choose(&devices, files.len()).await? else {
        return Ok(None);
    };
    let mut view = View::Desktop(notification);
    send_all(&files, &device, socket, &mut view).await?;
    Ok(Some(match files.as_slice() {
        [file] => format!("{} was sent to {device}", file.name),
        all => format!("{} files were sent to {device}", all.len()),
    }))
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder.enable_all().build()
}

struct Outgoing {
    path: PathBuf,
    name: String,
    size: u64,
}

/// Before anything is sent
fn check(what: Vec<OsString>) -> Result<Vec<Outgoing>, Cause> {
    let files = what.into_iter().map(|path| {
        let path = PathBuf::from(path);
        let named = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let data = path.metadata().map_err(|e| named(&e))?;
        if data.is_dir() {
            return Err(named(&"folders can't be sent yet, only files").into());
        }
        if !data.is_file() {
            return Err(named(&"it isn't a file").into());
        }
        let name = path.file_name().unwrap_or_default();
        Ok(Outgoing {
            name: name.to_string_lossy().into_owned(),
            size: data.len(),
            path,
        })
    });
    files.collect()
}

/// What is being sent right now, for people
pub struct Current<'a> {
    pub name: &'a str,
    device: &'a str,
    number: usize,
    of: usize,
    /// Of all files, in bytes
    total: u64,
    /// Of the files before this one
    done: u64,
}

impl Current<'_> {
    pub fn title(&self) -> String {
        let device = self.device;
        match self.of {
            1 => format!("Sending to {device}"),
            of => format!("Sending to {device}, {} of {of}", self.number),
        }
    }

    /// Of all files
    pub fn percent(&self, sent: u64) -> u64 {
        percent(self.done + sent, self.total)
    }
}

/// Where people see how it goes
enum View<'a> {
    Terminal,
    Desktop(&'a mut Notification),
}

impl View<'_> {
    /// Returns when the person wants to stop
    async fn follow(&mut self, progress: watch::Receiver<Progress>, now: &Current<'_>, size: u64) {
        match self {
            Self::Terminal => show_line(progress, now, size).await,
            Self::Desktop(notification) => notification.follow(progress, now).await,
        }
    }
}

async fn send_all(
    files: &[Outgoing],
    device: &str,
    socket: &SocketPath,
    view: &mut View<'_>,
) -> Result<(), Cause> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut is_first = true;
    let mut sender = Sender::new(|| {
        // It may have moved, which only the hub knows. The answer helps the try after this.
        if !std::mem::take(&mut is_first) {
            ask(socket, &Request::Refresh)?;
        }
        find(&status(socket)?, device)
    });
    let mut now = Current {
        name: "",
        device,
        number: 0,
        of: files.len(),
        total: files.iter().map(|f| f.size).sum(),
        done: 0,
    };
    for file in files {
        now.name = &file.name;
        now.number += 1;
        let progress = sender.progress();
        let result = tokio::select! {
            result = send_one(&mut sender, file) => result,
            () = view.follow(progress, &now, file.size) => Err("stopped".into()),
            _ = interrupt.recv() => Err("stopped".into()),
            _ = terminate.recv() => Err("stopped".into()),
        };
        clear_line();
        let name = &file.name;
        if let Err(error) = result {
            // Does nothing if the other device doesn't know about the file
            let _ = timeout(GOODBYE, sender.cancel()).await;
            let arrived = match (now.of, now.number) {
                (1, _) => String::new(),
                (all, number) => format!(". {} of {all} files have arrived", number - 1),
            };
            return Err(format!("{name} wasn't sent to {device}: {error}{arrived}").into());
        }
        if matches!(view, View::Terminal) {
            println!("{name} was sent to {device}");
        }
        now.done += file.size;
    }
    Ok(())
}

async fn send_one<F>(sender: &mut Sender<F>, file: &Outgoing) -> Result<(), Cause>
where
    F: FnMut() -> Result<SocketAddr, Cause>,
{
    let content = tokio::fs::File::open(&file.path).await?;
    sender.send(&file.name, &content).await
}

/// Keeps one line up to date. Never ends.
async fn show_line(mut progress: watch::Receiver<Progress>, now: &Current<'_>, size: u64) {
    let (name, device) = (now.name, now.device);
    let mut last_problem = None;
    while io::stderr().is_terminal() || last_problem.is_none() {
        let Progress { sent, problem } = progress.borrow_and_update().clone();
        if io::stderr().is_terminal() {
            let state = match &problem {
                Some(problem) => format!("waiting for {device}: {problem}"),
                None => format!("{}% of {} MB", percent(sent, size), size.div_ceil(1 << 20)),
            };
            eprint!("\r\x1b[K{name}  {state}");
            let _ = io::stderr().flush();
        } else if let Some(problem) = &problem {
            // Once is enough for a log
            eprintln!("waiting for {device}: {problem}");
        }
        last_problem = problem;
        // A terminal is slower than the network
        tokio::time::sleep(Duration::from_millis(100)).await;
        if progress.changed().await.is_err() {
            break;
        }
    }
    std::future::pending().await
}

fn clear_line() {
    if io::stderr().is_terminal() {
        eprint!("\r\x1b[K");
    }
}

fn percent(sent: u64, size: u64) -> u64 {
    // Sizes are far from the limit
    (sent * 100).checked_div(size).unwrap_or(100).min(100)
}

fn status(socket: &SocketPath) -> Result<Status, Cause> {
    match ask(socket, &Request::Status)? {
        Response::Status(status) => Ok(*status),
        other => Err(unexpected(other)),
    }
}

fn find(status: &Status, device: &str) -> Result<SocketAddr, Cause> {
    let mut providers = status.providers.iter().filter(|p| p.name == NAME);
    if let Some(provider) = providers.find(|p| p.member.name == device) {
        return address(provider);
    }
    let is_member = status.name == device || status.peers.iter().any(|p| p.name == device);
    let problem = if is_member {
        format!("{device} doesn't take files. Turn that on for it on the hub's page.")
    } else {
        format!("there is no device {device}")
    };
    Err(format!("{problem}\n{}", receivers(status).trim_end()).into())
}

/// A device that takes files
pub struct Receiving {
    pub name: String,
    /// As far as this device knows
    pub is_offline: bool,
}

fn devices(status: &Status) -> impl Iterator<Item = Receiving> + '_ {
    let providers = status.providers.iter().filter(|p| p.name == NAME);
    providers.map(|provider| {
        let peer = status.peers.iter().find(|p| p.key == provider.member.key);
        Receiving {
            name: provider.member.name.clone(),
            is_offline: peer.is_some_and(|p| p.link == Link::Offline),
        }
    })
}

fn receivers(status: &Status) -> String {
    let names: Vec<_> = devices(status)
        .map(|d| d.name + if d.is_offline { " (offline)" } else { "" })
        .collect();
    if names.is_empty() {
        return format!("{NOBODY}\n");
    }
    format!("these take files: {}\n", names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshy_core::keys::PublicKey;
    use serde_json::json;

    #[test]
    fn only_devices_that_take_files_are_offered() {
        let member = |name: &str, n: u8| {
            json!({"name": name, "ip": format!("100.64.1.{n}"), "key": PublicKey::from([n; 32]),
                   "link": if n == 3 { "offline" } else { "idle" }, "endpoint": null})
        };
        let provider = |service: &str, name, n| json!({"name": service, "member": member(name, n), "contact": {"port": 7}});
        let mut status = json!({
            "name": "laptop", "ip": "100.64.1.1", "key": PublicKey::from([1; 32]),
            "tunnel": null, "relay_connected": true, "problems": [], "services": [],
            "peers": [member("phone", 2), member("nas", 3), member("server", 4)],
            "providers": [provider("files", "phone", 2), provider("files", "nas", 3),
                          provider("logs", "server", 4)],
        });
        let read = |status: &serde_json::Value| -> Status {
            serde_json::from_value(status.clone()).unwrap()
        };
        let known = read(&status);
        assert_eq!(
            receivers(&known),
            "these take files: phone, nas (offline)\n"
        );
        assert_eq!(
            find(&known, "phone").unwrap(),
            "100.64.1.2:7".parse().unwrap()
        );
        let problem = |device| find(&known, device).unwrap_err().to_string();
        assert!(problem("server").starts_with("server doesn't take files"));
        assert!(problem("printer").starts_with("there is no device printer"));
        status["providers"] = json!([]);
        assert!(receivers(&read(&status)).starts_with("no device takes files"));
    }

    #[test]
    fn progress_of_empty_files_is_no_problem() {
        assert_eq!(
            (percent(0, 0), percent(1, 3), percent(3, 3)),
            (100, 33, 100)
        );
    }

    #[test]
    fn progress_counts_all_files() {
        let mut now = Current {
            name: "b.jpg",
            device: "laptop",
            number: 2,
            of: 3,
            total: 1000,
            done: 500,
        };
        assert_eq!(now.title(), "Sending to laptop, 2 of 3");
        assert_eq!(now.percent(250), 75);
        now.of = 1;
        assert_eq!(now.title(), "Sending to laptop");
    }
}
