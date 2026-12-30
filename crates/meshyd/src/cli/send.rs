//! `meshy send`. It talks to the other device itself, with the rights of whoever runs it.
//! `meshyd` only tells where that is.

use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use meshy_core::control::{Request, Response};
use meshy_core::status::{Link, Status};
use meshy_core::Cause;
use meshy_services::files::{address, Progress, Sender, NAME};
use meshyd::settings::SocketPath;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::{ask, unexpected};

/// How long to tell the other device that we stop
const GOODBYE: Duration = Duration::from_secs(5);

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
    let files: Vec<PathBuf> = what.into_iter().map(PathBuf::from).collect();
    // Before anything is sent
    for file in &files {
        let named = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
        let data = file.metadata().map_err(|e| named(&e))?;
        if data.is_dir() {
            return Err(named(&"folders can't be sent yet, only files").into());
        }
        if !data.is_file() {
            return Err(named(&"it isn't a file").into());
        }
    }
    let runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = { runtime }.enable_all().build()?;
    runtime.block_on(send_all(&files, &device, socket))
}

async fn send_all(files: &[PathBuf], device: &str, socket: &SocketPath) -> Result<(), Cause> {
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
    for (done, path) in files.iter().enumerate() {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let progress = sender.progress();
        let result = tokio::select! {
            result = send_one(&mut sender, path, &name) => result,
            () = show(progress, path, &name, device) => Ok(()),
            _ = interrupt.recv() => Err("stopped".into()),
            _ = terminate.recv() => Err("stopped".into()),
        };
        clear_line();
        if let Err(error) = result {
            // Does nothing if the other device doesn't know about the file
            let _ = timeout(GOODBYE, sender.cancel()).await;
            let arrived = match (files.len(), done) {
                (1, _) => String::new(),
                (all, done) => format!(". {done} of {all} files have arrived"),
            };
            return Err(format!("{name} wasn't sent to {device}: {error}{arrived}").into());
        }
        println!("{name} was sent to {device}");
    }
    Ok(())
}

async fn send_one<F>(sender: &mut Sender<F>, path: &Path, name: &str) -> Result<(), Cause>
where
    F: FnMut() -> Result<SocketAddr, Cause>,
{
    let file = tokio::fs::File::open(path).await?;
    sender.send(name, &file).await
}

/// Keeps one line up to date. Never ends.
async fn show(mut progress: watch::Receiver<Progress>, path: &Path, name: &str, device: &str) {
    let size = tokio::fs::metadata(path).await.map_or(0, |m| m.len());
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
    (sent * 100).checked_div(size).unwrap_or(100)
}

fn status(socket: &SocketPath) -> Result<Status, Cause> {
    match ask(socket, &Request::Status)? {
        Response::Status(status) => Ok(status),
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

fn receivers(status: &Status) -> String {
    let mut names = vec![];
    for provider in status.providers.iter().filter(|p| p.name == NAME) {
        let peer = status.peers.iter().find(|p| p.key == provider.member.key);
        let is_offline = peer.is_some_and(|p| p.link == Link::Offline);
        let note = if is_offline { " (offline)" } else { "" };
        names.push(format!("{}{note}", provider.member.name));
    }
    if names.is_empty() {
        return "no device takes files. Turn that on for some on the hub's page.\n".into();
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
}
