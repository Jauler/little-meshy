//! The server side of tus, see <https://tus.io/protocols/resumable-upload>.
//!
//! A request can be dropped at any `await`, when its connection breaks. So what an upload has
//! got is always asked from its file, see [`Upload::take`].

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::mem;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use base64::prelude::{Engine, BASE64_STANDARD};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderMap, HeaderValue, CACHE_CONTROL, CONTENT_TYPE, LOCATION, ORIGIN};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use meshy_core::config::Node;
use meshy_core::keys::PublicKey;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch, MutexGuard};
use tokio::task::{spawn_blocking, JoinHandle};
use tokio::time::{timeout, Instant};
use tracing::{debug, info, warn};

use super::names::clean;
use super::{Folder, STALL};

pub const VERSION: &str = "1.0.0";
pub const RESUMABLE: &str = "tus-resumable";
pub const OFFSET: &str = "upload-offset";
pub const LENGTH: &str = "upload-length";
pub const METADATA: &str = "upload-metadata";
pub const DATA: &str = "application/offset+octet-stream";
const EXPIRES: &str = "upload-expires";
const PATH: &str = "/files";

/// An unfinished file is removed this long after the last request about it. Senders give up
/// before that.
pub const EXPIRY: Duration = Duration::from_secs(3600);
/// What has to stay free, in bytes. A full disk harms the whole device.
const KEEP_FREE: u64 = 1 << 30;
/// Otherwise gigabytes could wait for the disk at the end, while the sender hears nothing
const SYNC_EVERY: u64 = 64 << 20;

type Answer = Response<Full<Bytes>>;

pub struct Arrived {
    pub from: PublicKey,
    /// What it's called here
    pub name: String,
}

/// Why a request isn't carried out. People see the text.
#[derive(Debug)]
struct Refusal(StatusCode, String);

impl Refusal {
    fn new(status: StatusCode, text: impl Into<String>) -> Self {
        Self(status, text.into())
    }
}

impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Self {
        let status = match error.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => StatusCode::INSUFFICIENT_STORAGE,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, format!("the file can't be stored: {error}"))
    }
}

/// Runs something that blocks
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    spawn_blocking(work).await.unwrap_or_else(|e| Err(e.into()))
}

enum State {
    Open(File),
    /// All of it is here. Goes on if the request that started it is dropped.
    Saving(JoinHandle<io::Result<String>>),
    Saved,
    Removed,
}

struct Upload {
    id: String,
    /// Nobody else may touch it
    owner: Node,
    /// Already cleaned
    name: String,
    /// As the sender wrote it, because it may ask for it
    metadata: Option<HeaderValue>,
    length: u64,
    folder: Arc<dyn Folder>,
    arrived: mpsc::UnboundedSender<Arrived>,
    /// Roughly how much is here. The file knows it exactly.
    got: AtomicU64,
    touched: Mutex<Instant>,
    /// Counts requests. The newest one goes first, as the sender only makes another one when it
    /// has given up on the last.
    newest: watch::Sender<u64>,
    state: tokio::sync::Mutex<State>,
}

/// The right to work on an upload, until another request comes
struct Turn<'a> {
    state: MutexGuard<'a, State>,
    offset: u64,
    number: u64,
    newest: watch::Receiver<u64>,
}

impl Upload {
    fn touch(&self) {
        *self.touched.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    fn idle(&self) -> Duration {
        let touched = self.touched.lock().unwrap_or_else(PoisonError::into_inner);
        touched.elapsed()
    }

    fn missing(&self) -> u64 {
        self.length.saturating_sub(self.got.load(Ordering::Relaxed))
    }

    /// Interrupts the request that works on it, if any, and finds out how much is here. Saves the
    /// file if that's all.
    async fn take(&self) -> Result<Turn<'_>, Refusal> {
        self.touch();
        let mut newest = self.newest.subscribe();
        let mut number = 0;
        self.newest.send_modify(|n| {
            *n += 1;
            number = *n;
        });
        let mut state = self.state.lock().await;
        if *newest.borrow_and_update() != number {
            return Err(interrupted());
        }
        let offset = match &mut *state {
            State::Open(file) => {
                let position = match file.flush().await {
                    Ok(()) => file.stream_position().await,
                    Err(error) => Err(error),
                };
                match position {
                    Ok(position) => position,
                    // Nobody knows how much of it is on the disk
                    Err(error) => {
                        self.remove(&mut state).await;
                        return Err(error.into());
                    }
                }
            }
            State::Saving(_) | State::Saved => self.length,
            State::Removed => return Err(unknown()),
        };
        self.got.store(offset, Ordering::Relaxed);
        if offset == self.length {
            self.save(&mut state).await?;
        }
        Ok(Turn {
            state,
            offset,
            number,
            newest,
        })
    }

    /// After a failure the upload is gone, or the sender would take it for complete
    async fn save(&self, state: &mut State) -> Result<(), Refusal> {
        *state = match mem::replace(state, State::Removed) {
            State::Open(file) => {
                let (id, name, folder) = (self.id.clone(), self.name.clone(), self.folder.clone());
                // It has just been flushed, so nothing is going on in the background
                let file = file.try_into_std().map_err(|_| {
                    Refusal::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "the file is still in use",
                    )
                })?;
                State::Saving(spawn_blocking(move || {
                    let kept = file.sync_all().and_then(|()| folder.keep(&id, &name));
                    if kept.is_err() {
                        // The reason is worth more than another one from this
                        let _ = folder.remove(&id);
                    }
                    kept
                }))
            }
            other => other,
        };
        if let State::Saving(saving) = state {
            let saved = saving.await.unwrap_or_else(|e| Err(e.into()));
            *state = State::Removed;
            let name = saved?;
            *state = State::Saved;
            // No name, as logs go to another device when something goes wrong
            let (from, size) = (&self.owner.name, self.length);
            info!(id = self.id, size, from, "a file has arrived");
            // Nobody listens any more while the service stops
            let _ = self.arrived.send(Arrived {
                from: self.owner.key,
                name,
            });
        }
        Ok(())
    }

    async fn remove(&self, state: &mut State) {
        // Nothing more is coming
        self.got.store(self.length, Ordering::Relaxed);
        if let State::Open(file) = mem::replace(state, State::Removed) {
            drop(file);
            let (id, folder) = (self.id.clone(), self.folder.clone());
            if let Err(error) = blocking(move || folder.remove(&id)).await {
                warn!(id = self.id, %error, "can't remove an unfinished file");
            }
        }
    }
}

fn interrupted() -> Refusal {
    Refusal::new(StatusCode::CONFLICT, "another request has taken over")
}

fn unknown() -> Refusal {
    Refusal::new(StatusCode::NOT_FOUND, "there is no such upload")
}

#[derive(Clone)]
pub struct Receiver(Arc<Inner>);

struct Inner {
    folder: Mutex<Arc<dyn Folder>>,
    uploads: Mutex<Uploads>,
    arrived: mpsc::UnboundedSender<Arrived>,
}

struct Uploads {
    /// Differs for each start, so an upload from before isn't mistaken for a new one
    start: u128,
    count: u64,
    /// Those that are complete stay for a while, in case the sender didn't hear of it
    all: HashMap<String, Arc<Upload>>,
}

impl Receiver {
    /// The other end hears of each file that has arrived
    pub fn new(folder: Arc<dyn Folder>) -> (Self, mpsc::UnboundedReceiver<Arrived>) {
        let (arrived, others) = mpsc::unbounded_channel();
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let inner = Inner {
            folder: Mutex::new(folder),
            uploads: Mutex::new(Uploads {
                start: since.unwrap_or_default().as_nanos(),
                count: 0,
                all: HashMap::new(),
            }),
            arrived,
        };
        (Self(Arc::new(inner)), others)
    }

    /// Uploads that have begun stay in the old one
    pub fn use_folder(&self, folder: Arc<dyn Folder>) {
        *self.0.folder.lock().unwrap_or_else(PoisonError::into_inner) = folder;
    }

    fn uploads(&self) -> std::sync::MutexGuard<'_, Uploads> {
        self.0
            .uploads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn has_uploads(&self) -> bool {
        !self.uploads().all.is_empty()
    }

    /// Forgets all that nobody has asked about for this long
    pub async fn remove_unfinished(&self, idle: Duration) {
        let old: Vec<_> = {
            let all = &mut self.uploads().all;
            let old: Vec<_> = all.values().filter(|u| u.idle() >= idle).cloned().collect();
            for upload in &old {
                all.remove(&upload.id);
            }
            old
        };
        for upload in old {
            debug!(
                id = upload.id,
                missing = upload.missing(),
                "forgetting an upload"
            );
            upload.remove(&mut *upload.state.lock().await).await;
        }
    }

    pub async fn serve<S>(self, stream: S, member: Node)
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let service = service_fn(|request| async {
            Ok::<_, std::convert::Infallible>(self.answer(request, &member).await)
        });
        let connection = http1::Builder::new()
            .timer(TokioTimer::new())
            // Also ends connections that wait for another request
            .header_read_timeout(STALL)
            .serve_connection(TokioIo::new(stream), service);
        match connection.await {
            Ok(()) => debug!(member = member.name, "disconnected"),
            Err(error) => debug!(member = member.name, %error, "the connection broke"),
        }
    }

    async fn answer(&self, request: Request<Incoming>, member: &Node) -> Answer {
        // The protocol wants this for programs that can't send all methods
        let other = request.headers().get("x-http-method-override");
        let other = other.and_then(|m| Method::from_bytes(m.as_bytes()).ok());
        let method = other.unwrap_or_else(|| request.method().clone());
        let path = request.uri().path().to_owned();
        let result = self.carry_out(&method, &path, request, member).await;
        let mut answer = result.unwrap_or_else(|Refusal(status, text)| {
            debug!(%method, path, %status, text, member = member.name, "refused");
            let mut answer = Response::new(Full::from(text));
            *answer.status_mut() = status;
            answer
        });
        let headers = answer.headers_mut();
        headers.insert(RESUMABLE, HeaderValue::from_static(VERSION));
        if method == Method::OPTIONS || answer.status() == StatusCode::PRECONDITION_FAILED {
            let headers = answer.headers_mut();
            headers.insert("tus-version", HeaderValue::from_static(VERSION));
        }
        answer
    }

    async fn carry_out(
        &self,
        method: &Method,
        path: &str,
        request: Request<Incoming>,
        member: &Node,
    ) -> Result<Answer, Refusal> {
        let headers = request.headers();
        // Browsers add this to all that isn't just reading. Without the check, any web page
        // that is open on one device could send files to the others.
        if headers.contains_key(ORIGIN) {
            let text = "web pages can't send files";
            return Err(Refusal::new(StatusCode::FORBIDDEN, text));
        }
        let below = path.strip_prefix(PATH).ok_or_else(unknown)?;
        if method == Method::OPTIONS {
            let mut answer = empty(StatusCode::NO_CONTENT);
            let extensions = HeaderValue::from_static("creation,expiration,termination");
            answer.headers_mut().insert("tus-extension", extensions);
            return Ok(answer);
        }
        if headers.get(RESUMABLE).is_none_or(|v| v != VERSION) {
            let text = format!("this device understands version {VERSION} of the tus protocol");
            return Err(Refusal::new(StatusCode::PRECONDITION_FAILED, text));
        }
        if below.is_empty() || below == "/" {
            return match *method {
                Method::POST => self.create(headers, member).await,
                _ => Err(not_allowed()),
            };
        }
        let id = below.strip_prefix('/').ok_or_else(unknown)?;
        let upload = self.uploads().all.get(id).cloned();
        let upload = upload.filter(|u| u.owner.key == member.key);
        let upload = upload.ok_or_else(unknown)?;
        let answer = match *method {
            Method::HEAD => look(&upload).await,
            Method::PATCH => append(&upload, request).await,
            Method::DELETE => {
                let mut turn = upload.take().await?;
                debug!(id, offset = turn.offset, "the sender has cancelled");
                upload.remove(&mut turn.state).await;
                self.uploads().all.remove(id);
                Ok(empty(StatusCode::NO_CONTENT))
            }
            _ => Err(not_allowed()),
        };
        upload.touch();
        answer
    }

    async fn create(&self, headers: &HeaderMap, member: &Node) -> Result<Answer, Refusal> {
        let length = number(headers, LENGTH)?;
        let metadata = headers.get(METADATA).cloned();
        let name = metadata.as_ref().and_then(filename);
        let name = clean(&name.unwrap_or_default());
        let folder = {
            let folder = self.0.folder.lock();
            folder.unwrap_or_else(PoisonError::into_inner).clone()
        };
        let place = folder.clone();
        let free = blocking(move || place.free()).await?;
        // What is still to come of the others counts as well
        let expected: u64 = self.uploads().all.values().map(|u| u.missing()).sum();
        let fits = free.saturating_sub(expected).saturating_sub(KEEP_FREE);
        debug!(
            length,
            free,
            expected,
            member = member.name,
            "somebody wants to send a file"
        );
        if length > fits {
            let text = format!("there isn't enough space, only {} MB would fit", fits >> 20);
            return Err(Refusal::new(StatusCode::INSUFFICIENT_STORAGE, text));
        }

        let id = {
            let uploads = &mut *self.uploads();
            uploads.count += 1;
            format!("{:x}-{}", uploads.start, uploads.count)
        };
        let (place, new, wanted) = (folder.clone(), id.clone(), name.clone());
        let file = blocking(move || place.create(&new, &wanted)).await?;
        let upload = Arc::new(Upload {
            id: id.clone(),
            owner: member.clone(),
            name,
            metadata,
            length,
            folder,
            arrived: self.0.arrived.clone(),
            got: AtomicU64::new(0),
            touched: Mutex::new(Instant::now()),
            newest: watch::Sender::new(0),
            state: tokio::sync::Mutex::new(State::Open(File::from_std(file))),
        });
        self.uploads().all.insert(id.clone(), upload.clone());
        debug!(id, "created");

        let mut answer = empty(StatusCode::CREATED);
        let location = HeaderValue::try_from(format!("{PATH}/{id}"));
        let headers = answer.headers_mut();
        headers.insert(LOCATION, location.map_err(io::Error::other)?);
        if length > 0 {
            headers.insert(EXPIRES, expires());
        } else {
            // There is nothing to wait for
            upload.take().await?;
        }
        Ok(answer)
    }
}

async fn look(upload: &Upload) -> Result<Answer, Refusal> {
    let turn = upload.take().await?;
    debug!(
        id = upload.id,
        offset = turn.offset,
        "the sender asks how much is here"
    );
    let mut answer = empty(StatusCode::OK);
    let headers = answer.headers_mut();
    headers.insert(OFFSET, turn.offset.into());
    headers.insert(LENGTH, upload.length.into());
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(metadata) = &upload.metadata {
        headers.insert(METADATA, metadata.clone());
    }
    if turn.offset < upload.length {
        headers.insert(EXPIRES, expires());
    }
    Ok(answer)
}

async fn append(upload: &Upload, request: Request<Incoming>) -> Result<Answer, Refusal> {
    let headers = request.headers();
    if headers.get(CONTENT_TYPE).is_none_or(|t| t != DATA) {
        let text = format!("the content type has to be {DATA}");
        return Err(Refusal::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, text));
    }
    let from = number(headers, OFFSET)?;
    let mut turn = upload.take().await?;
    if from != turn.offset {
        let text = format!("{} bytes are here, not {from}", turn.offset);
        return Err(Refusal::new(StatusCode::CONFLICT, text));
    }
    let State::Open(file) = &mut *turn.state else {
        // It was complete, and there was nothing to add
        return Ok(progress(upload.length, upload.length));
    };
    debug!(id = upload.id, from, length = upload.length, "receiving");
    let mut data = request.into_body();
    let mut offset = from;
    let ended = loop {
        let frame = tokio::select! {
            biased;
            _ = turn.newest.wait_for(|n| *n != turn.number) => break Err(interrupted()),
            frame = timeout(STALL, data.frame()) => frame,
        };
        let frame = match frame {
            Ok(None) => break Ok(()),
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(error))) => {
                // If this still arrives, it means that another try makes sense
                let text = format!("the connection broke: {error}");
                break Err(Refusal::new(StatusCode::REQUEST_TIMEOUT, text));
            }
            Err(_) => {
                let text = "nothing came for too long";
                break Err(Refusal::new(StatusCode::REQUEST_TIMEOUT, text));
            }
        };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        let end = offset + data.len() as u64;
        if end > upload.length {
            let text = "that's more than the size from the start";
            break Err(Refusal::new(StatusCode::PAYLOAD_TOO_LARGE, text));
        }
        let mut written = file.write_all(&data).await;
        if written.is_ok() && offset / SYNC_EVERY != end / SYNC_EVERY {
            written = file.sync_data().await;
        }
        if let Err(error) = written {
            // Nobody knows how much of it is on the disk
            upload.remove(&mut turn.state).await;
            return Err(error.into());
        }
        offset = end;
        upload.got.store(offset, Ordering::Relaxed);
        upload.touch();
    };
    debug!(id = upload.id, from, offset, ?ended, "received");
    if let Err(error) = file.flush().await {
        upload.remove(&mut turn.state).await;
        return Err(error.into());
    }
    if offset == upload.length {
        upload.save(&mut turn.state).await?;
    }
    ended.map(|()| progress(offset, upload.length))
}

fn empty(status: StatusCode) -> Answer {
    let mut answer = Response::new(Full::default());
    *answer.status_mut() = status;
    answer
}

fn progress(offset: u64, length: u64) -> Answer {
    let mut answer = empty(StatusCode::NO_CONTENT);
    answer.headers_mut().insert(OFFSET, offset.into());
    if offset < length {
        answer.headers_mut().insert(EXPIRES, expires());
    }
    answer
}

fn not_allowed() -> Refusal {
    Refusal::new(StatusCode::METHOD_NOT_ALLOWED, "that's not possible here")
}

fn expires() -> HeaderValue {
    let date = httpdate::fmt_http_date(SystemTime::now() + EXPIRY);
    HeaderValue::try_from(date).unwrap_or(HeaderValue::from_static("0"))
}

fn number(headers: &HeaderMap, name: &'static str) -> Result<u64, Refusal> {
    let value = headers
        .get(name)
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let missing = || {
        Refusal::new(
            StatusCode::BAD_REQUEST,
            format!("{name} has to be a number"),
        )
    };
    value.ok_or_else(missing)
}

/// From pairs like `filename cGhvdG8uanBn`, separated by commas
fn filename(metadata: &HeaderValue) -> Option<String> {
    let mut pairs = metadata.to_str().ok()?.split(',');
    let name = pairs.find_map(|pair| pair.trim().strip_prefix("filename "))?;
    let name = BASE64_STANDARD.decode(name.trim()).ok()?;
    Some(String::from_utf8_lossy(&name).into_owned())
}
