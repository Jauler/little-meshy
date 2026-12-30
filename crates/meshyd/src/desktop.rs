//! The clipboard of the user's desktop, for the service "clipboard". `meshyd` can't reach that
//! itself, so `meshy clipboard` runs in the user's session and talks to it here, through a
//! socket that only this user may open. See `doc/clipboard.md`.
//!
//! Per connection there is one [`Request`], and then lines of JSON with [`Message`]s.

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::future::{BoxFuture, FutureExt};
use meshy_core::services::{Config, Kind, ServiceOption};
use meshy_core::Cause;
use meshy_services::clipboard::{Copied, Desk, Place, MAX_TEXT};
use nix::unistd::{chown, User};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{debug, info, Instrument};

use crate::people;
use crate::settings::SocketPath;
use crate::socket::is_socket;

/// In bytes. JSON can need 6 for a single one of the text.
const LONGEST_LINE: u64 = 6 * MAX_TEXT as u64 + 1000;
/// For the request to arrive
const REQUEST: Duration = Duration::from_secs(10);

/// Has no `Debug`, so that no text gets into logs
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Request {
    /// Send [`Message::Settings`], and then a [`Message::Copied`] whenever another device has
    /// copied something
    Watch,
    /// Send this to the other devices. Answered with [`Message::Shared`].
    Share(String),
    /// Ask the others for the newest copy. Answered with [`Message::Copied`] or
    /// [`Message::Nothing`].
    Ask,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Message {
    Settings {
        /// Whether to share everything that is copied
        send: bool,
    },
    Copied {
        text: String,
        /// The device's name
        from: String,
        /// How long ago it was copied
        age_ms: u64,
    },
    Nothing,
    Shared(Vec<Delivery>),
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    /// The device's name
    pub to: String,
    /// Why it didn't get there
    pub problem: Option<String>,
}

impl From<Copied> for Message {
    fn from(copied: Copied) -> Self {
        Self::Copied {
            age_ms: copied.age().as_millis().try_into().unwrap_or(u64::MAX),
            text: copied.text.to_string(),
            from: copied.from.name,
        }
    }
}

/// When something was copied, by the clock of this machine
pub fn time(age_ms: u64) -> SystemTime {
    let time = SystemTime::now().checked_sub(Duration::from_millis(age_ms));
    time.unwrap_or(SystemTime::UNIX_EPOCH)
}

pub struct Desktop {
    socket: PathBuf,
    /// Unless the admin chooses another one
    user: String,
}

impl Desktop {
    pub fn new(socket: &SocketPath) -> Self {
        Self {
            socket: socket.clipboard(),
            user: people::default_user(),
        }
    }
}

impl Place for Desktop {
    fn is_phone(&self) -> bool {
        false
    }

    fn options(&self) -> Vec<ServiceOption> {
        let help = "Only this user can send and see copies on this device.";
        vec![
            ServiceOption {
                name: "send".into(),
                label: "Send automatically".into(),
                help: "Everything that is copied on this device's desktop goes to the others at \
                       once, except what a password manager marks as secret. Without it, only \
                       what is sent with \"meshy copy\"."
                    .into(),
                kind: Kind::Switch { default: false },
            },
            people::option(help, &self.user),
        ]
    }

    fn open(&self, config: &Config, desk: Desk) -> Result<BoxFuture<'static, Cause>, Cause> {
        let user = people::chosen(config)?;
        let send = config.get("send").and_then(|v| v.as_bool());
        let send = send.unwrap_or(false);
        let socket = Socket::listen(&self.socket, &user)?;
        let path = self.socket.display();
        info!(user = user.name, %path, send, "the desktop can connect");
        Ok(serve(socket, user, send, desk).boxed())
    }
}

/// Removes its file at the end, so that `meshy` can tell that the service is off
struct Socket {
    listener: UnixListener,
    path: PathBuf,
}

impl Socket {
    fn listen(path: &Path, user: &User) -> io::Result<Self> {
        // The other socket makes sure that no second daemon runs, so it's left over
        if is_socket(path) {
            debug!(path = %path.display(), "removing the socket that a crash left behind");
            std::fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        let path = path.to_owned();
        let socket = Self { listener, path };
        std::fs::set_permissions(&socket.path, Permissions::from_mode(0o600))?;
        chown(&socket.path, Some(user.uid), Some(user.gid))?;
        Ok(socket)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            debug!(%error, "can't remove the socket");
        }
    }
}

/// Runs until it's dropped
async fn serve(socket: Socket, user: User, send: bool, desk: Desk) -> Cause {
    let desk = Arc::new(desk);
    let mut connections = JoinSet::new();
    loop {
        let stream = tokio::select! {
            accepted = socket.listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => return error.into(),
            },
            Some(_) = connections.join_next() => continue,
        };
        // Root can open it as well, but the clipboard isn't root's
        match stream.peer_cred() {
            Ok(peer) if peer.uid() == user.uid.as_raw() => {}
            other => {
                debug!(?other, "not from the user, closing the connection");
                continue;
            }
        }
        let desk = desk.clone();
        let connection = async move {
            match talk(stream, send, &desk).await {
                Ok(()) => debug!("the desktop's program has disconnected"),
                Err(error) => debug!(%error, "the connection to the desktop's program broke"),
            }
        };
        connections.spawn(connection.in_current_span());
    }
}

async fn talk(stream: UnixStream, send: bool, desk: &Desk) -> Result<(), Cause> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = lines(reader);
    let request = timeout(REQUEST, read(&mut reader)).await??;
    let request = request.ok_or("it didn't say anything")?;
    let answer = match request {
        Request::Watch => {
            debug!(send, "the desktop's program is watching");
            return watch(reader, writer, send, desk).await;
        }
        Request::Share(text) => {
            debug!(bytes = text.len(), "the desktop wants to share a copy");
            desk.share(text).await.map(|all| {
                let all = all.into_iter().map(|d| Delivery {
                    to: d.to,
                    problem: d.problem,
                });
                Message::Shared(all.collect())
            })
        }
        Request::Ask => {
            debug!("the desktop asks for the newest copy");
            let newest = desk.ask().await;
            newest.map(|newest| newest.map_or(Message::Nothing, Message::from))
        }
    };
    let answer = answer.unwrap_or_else(|e| Message::Error(e.to_string()));
    Ok(write(&mut writer, &answer).await?)
}

async fn watch(
    mut reader: Lines,
    mut writer: OwnedWriteHalf,
    send: bool,
    desk: &Desk,
) -> Result<(), Cause> {
    write(&mut writer, &Message::Settings { send }).await?;
    let mut newest = desk.newest();
    // There may be one already. The program decides whether it's news.
    newest.mark_changed();
    loop {
        tokio::select! {
            changed = newest.changed() => changed?,
            // Nothing more is expected, so this is the end
            _ = read::<Request>(&mut reader) => return Ok(()),
        }
        let copied = newest.borrow_and_update().clone();
        if let Some(copied) = copied.filter(|c| c.from.key != desk.own().key) {
            write(&mut writer, &Message::from(copied)).await?;
        }
    }
}

pub type Lines = tokio::io::Take<BufReader<OwnedReadHalf>>;

pub fn lines(reader: OwnedReadHalf) -> Lines {
    BufReader::new(reader).take(0)
}

/// Nothing if the other end has closed the connection
pub async fn read<T: for<'a> Deserialize<'a>>(reader: &mut Lines) -> io::Result<Option<T>> {
    reader.set_limit(LONGEST_LINE);
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&line)?))
}

pub async fn write<T: Serialize>(writer: &mut OwnedWriteHalf, message: &T) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::unistd::geteuid;

    #[tokio::test]
    async fn long_texts_with_anything_in_them_get_through() {
        let (one, other) = UnixStream::pair().unwrap();
        let (_reader, mut writer) = one.into_split();
        let mut reader = lines(other.into_split().0);
        // The worst case for JSON
        let texts = ["a\nb\"ą".to_owned(), "\u{1}".repeat(MAX_TEXT)];
        let sent = texts.clone();
        tokio::spawn(async move {
            for text in sent {
                write(&mut writer, &Request::Share(text)).await.unwrap();
            }
        });
        for text in texts {
            let got: Option<Request> = read(&mut reader).await.unwrap();
            assert!(got == Some(Request::Share(text)));
        }
        assert!(read::<Request>(&mut reader).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn only_the_user_can_open_the_socket() {
        let name = format!("meshyd-{}-clipboard.sock", std::process::id());
        let path = std::env::temp_dir().join(name);
        let me = User::from_uid(geteuid()).unwrap().unwrap();
        let socket = Socket::listen(&path, &me).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // As after a crash
        std::mem::forget(socket);
        drop(Socket::listen(&path, &me).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn the_defaults_fit_the_options() {
        let path = SocketPath {
            socket: "/run/meshy.sock".into(),
        };
        let desktop = Desktop::new(&path);
        assert_eq!(desktop.socket, Path::new("/run/meshy-clipboard.sock"));
        for option in desktop.options() {
            option.kind.check(&option.kind.default()).unwrap();
        }
    }
}
