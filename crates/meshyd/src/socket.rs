//! The socket between `meshyd` and `meshy`. See [`meshy_core::control`] for what is said.

use std::future::Future;
use std::io::{self, BufRead, ErrorKind, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream as StdStream;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use meshy_core::control::{Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;
use tracing::{debug, info, warn};

/// Members of this group may use the socket
const GROUP: &str = "meshy";
/// No request comes close to this size
const MAX_REQUEST: u64 = 4096;
/// Long enough for joining, which waits for the hub twice at most
const TIMEOUT: Duration = Duration::from_secs(45);

/// Fails if another daemon answers on this path, and replaces a file that a crash left
pub fn listen(path: &Path) -> io::Result<UnixListener> {
    match StdStream::connect(path) {
        Ok(_) => {
            return Err(io::Error::new(
                ErrorKind::AddrInUse,
                "another meshyd is already running",
            ))
        }
        // Connecting to an ordinary file is refused as well, and that isn't ours to delete
        Err(e) if e.kind() == ErrorKind::ConnectionRefused && is_socket(path) => {
            debug!(path = %path.display(), "removing the socket that a crash left behind");
            std::fs::remove_file(path)?;
        }
        Err(e) => debug!(path = %path.display(), reason = %e, "no other daemon is running"),
    }
    let listener = UnixListener::bind(path)?;
    // The group can't change anything, see Asker
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    match nix::unistd::Group::from_name(GROUP) {
        Ok(Some(group)) => {
            nix::unistd::chown(path, None, Some(group.gid))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
            info!(group = GROUP, "the group may use the socket");
        }
        other => debug!(
            ?other,
            group = GROUP,
            "no such group, only root may use the socket"
        ),
    }
    Ok(listener)
}

pub fn is_socket(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

/// Who sent a request
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker {
    /// Root, or the user that runs the daemon
    Owner,
    /// Anyone else who may use the socket
    Other,
}

fn asker(stream: &UnixStream) -> io::Result<Asker> {
    let user = stream.peer_cred()?.uid();
    if user == 0 || user == nix::unistd::geteuid().as_raw() {
        return Ok(Asker::Owner);
    }
    Ok(Asker::Other)
}

/// Answers requests until it's dropped
pub async fn serve<F>(
    listener: UnixListener,
    answer: impl Fn(Asker, Request) -> F + Send + Sync + 'static,
) where
    F: Future<Output = Response> + Send + 'static,
{
    let answer = Arc::new(answer);
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                warn!(%error, "can't accept a connection");
                // Usually too many open files, which won't be over at once
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let answer = answer.clone();
        tokio::spawn(async move {
            match timeout(TIMEOUT, talk(stream, &*answer)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => debug!(%error, "a client left early"),
                Err(_) => debug!("a client took too long"),
            }
        });
    }
}

async fn talk<F>(
    mut stream: UnixStream,
    answer: &(impl Fn(Asker, Request) -> F + Sync),
) -> io::Result<()>
where
    F: Future<Output = Response>,
{
    let asker = asker(&stream)?;
    let (reader, mut writer) = stream.split();
    let mut line = String::new();
    let mut reader = BufReader::new(reader.take(MAX_REQUEST));
    reader.read_line(&mut line).await?;
    let response = match serde_json::from_str(&line) {
        Ok(request) => {
            debug!(?request, ?asker, "request received");
            answer(asker, request).await
        }
        Err(e) => {
            debug!(error = %e, "request not understood");
            Response::Error(format!("request not understood: {e}"))
        }
    };
    let mut text = serde_json::to_string(&response)?;
    text.push('\n');
    writer.write_all(text.as_bytes()).await
}

/// The client's side
pub fn ask(path: &Path, request: &Request) -> io::Result<Response> {
    let mut stream = StdStream::connect(path)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    writeln!(stream, "{}", serde_json::to_string(request)?)?;
    let mut line = String::new();
    io::BufReader::new(stream).read_line(&mut line)?;
    if line.is_empty() {
        return Err(io::Error::new(
            ErrorKind::UnexpectedEof,
            "the daemon closed the connection",
        ));
    }
    Ok(serde_json::from_str(&line)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("meshyd-{}-{name}.sock", std::process::id()))
    }

    async fn ask_async(path: &Path, request: Request) -> io::Result<Response> {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || ask(&path, &request))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn requests_are_answered() {
        let path = path("answer");
        let listener = listen(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        tokio::spawn(serve(listener, |asker, request| async move {
            Response::Error(format!("{asker:?} {request:?}"))
        }));
        for request in [Request::Status, Request::Refresh] {
            let expected = Response::Error(format!("Owner {request:?}"));
            assert_eq!(ask_async(&path, request).await.unwrap(), expected);
        }

        let mut stream = UnixStream::connect(&path).await.unwrap();
        stream.write_all(b"hello\n").await.unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).await.unwrap();
        assert!(text.contains("not understood"), "{text}");
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn only_a_dead_socket_is_replaced() {
        let path = path("dead");
        let first = listen(&path).unwrap();
        assert_eq!(listen(&path).unwrap_err().kind(), ErrorKind::AddrInUse);
        drop(first);
        assert!(path.exists(), "like after a crash");
        // Other tests start programs, which hold a copy of the socket for a moment
        for _ in 0..100 {
            if std::os::unix::net::UnixStream::connect(&path).is_err() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        listen(&path).unwrap();

        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "not a socket").unwrap();
        assert!(listen(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not a socket");
        std::fs::remove_file(path).unwrap();
    }
}
