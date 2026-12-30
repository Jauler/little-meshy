//! The client side of tus. It goes on after a broken connection where the last one stopped.

use std::io::{self, SeekFrom};
use std::net::SocketAddr;
use std::time::Duration;

use base64::prelude::{Engine, BASE64_STANDARD};
use futures::stream;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, Limited, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::client::conn::http1::{handshake, SendRequest};
use hyper::header::{HeaderMap, CONTENT_LENGTH, CONTENT_TYPE, HOST, LOCATION};
use hyper::{http, Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use meshy_core::manager::Provider;
use meshy_core::Cause;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout, Instant};
use tracing::debug;

use super::receive::{DATA, LENGTH, METADATA, OFFSET, RESUMABLE, VERSION};
use super::STALL;

/// A phone that sleeps can take a while to answer
const CONNECT: Duration = Duration::from_secs(30);
/// How long to try before the other device has answered at all
const REACH: Duration = Duration::from_secs(60);
/// How long to try once it has, counted from the last progress
const GIVE_UP: Duration = Duration::from_secs(600);
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
const CHUNK: u64 = 64 << 10;
/// Of a text that says what's wrong
const LONGEST_TEXT: usize = 1000;

type Body = UnsyncBoxBody<Bytes, io::Error>;

/// Where a device takes files
pub fn address(provider: &Provider) -> Result<SocketAddr, Cause> {
    let port = provider.contact["port"].as_u64();
    let port = port.and_then(|p| u16::try_from(p).ok());
    let port = port.ok_or("it doesn't say how to reach it")?;
    Ok((provider.member.ip, port).into())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// Of the current file, in bytes. The last few megabytes may still be on their way.
    pub sent: u64,
    /// Why nothing happens right now. It's trying again.
    pub problem: Option<String>,
}

enum Failure {
    /// Worth another try
    Broken(Cause),
    /// The other device doesn't want the file, or it can't be read here
    Final(Cause),
}

fn broken(error: impl Into<Cause>) -> Failure {
    Failure::Broken(error.into())
}

struct Connection {
    requests: SendRequest<Body>,
    to: SocketAddr,
    /// Drives the connection, and ends with it
    _running: JoinSet<()>,
}

/// How long to go on without getting further
struct Patience {
    furthest: u64,
    last_progress: Instant,
    wait: Duration,
}

impl Patience {
    fn new(now: Instant) -> Self {
        Self {
            furthest: 0,
            last_progress: now,
            wait: FIRST_WAIT,
        }
    }

    /// Returns how long to wait before the next try, or nothing if it's no use any more
    fn failed(&mut self, far: u64, limit: Duration, now: Instant) -> Option<Duration> {
        if far > self.furthest {
            *self = Self {
                furthest: far,
                ..Self::new(now)
            };
        }
        let wait = self.wait;
        self.wait = LONGEST_WAIT.min(wait * 2);
        (now - self.last_progress + wait <= limit).then_some(wait)
    }
}

/// Sends files to one device, one after the other
pub struct Sender<F> {
    find: F,
    progress: watch::Sender<Progress>,
    connection: Option<Connection>,
    /// Where the current file goes, once the other device knows about it
    upload: Option<String>,
    /// Whether the device has ever answered
    reached: bool,
}

impl<F: FnMut() -> Result<SocketAddr, Cause>> Sender<F> {
    /// `find` is asked before each connection, as the port can change
    pub fn new(find: F) -> Self {
        Self {
            find,
            progress: watch::Sender::default(),
            connection: None,
            upload: None,
            reached: false,
        }
    }

    pub fn progress(&self) -> watch::Receiver<Progress> {
        self.progress.subscribe()
    }

    /// Returns once the file is safe on the other device
    pub async fn send(&mut self, name: &str, file: &File) -> Result<(), Cause> {
        self.upload = None;
        self.progress.send_replace(Progress::default());
        let size = file.metadata().await?.len();
        let mut patience = Patience::new(Instant::now());
        loop {
            let mut position = 0;
            let error = match self.attempt(name, file, size, &mut position).await {
                Ok(()) => return Ok(()),
                Err(Failure::Final(error)) => return Err(error),
                Err(Failure::Broken(error)) => error,
            };
            self.connection = None;
            if file.metadata().await?.len() < size {
                return Err("the file has changed while it was sent".into());
            }
            // The other device only confirms what it has once a request ends, and one can take
            // hours. So what was sent counts as well.
            let far = position.max(self.progress.borrow().sent);
            let limit = if self.reached { GIVE_UP } else { REACH };
            let wait = patience.failed(far, limit, Instant::now());
            debug!(%error, position, far, ?wait, reached = self.reached, "the connection failed");
            let Some(wait) = wait else {
                return Err(error);
            };
            let problem = Some(error.to_string());
            self.progress.send_modify(|p| p.problem = problem);
            sleep(wait).await;
        }
    }

    /// Removes what is on the other device of a file whose `send` was dropped
    pub async fn cancel(&mut self) {
        let Some(upload) = self.upload.take() else {
            return;
        };
        // It may be in the middle of the data
        self.connection = None;
        let request = Request::builder().method(Method::DELETE).uri(&upload);
        match self.ask(request, None).await {
            Ok(answer) => debug!(status = %answer.status(), "told the other device"),
            // It removes the file by itself after a while
            Err(Failure::Broken(error) | Failure::Final(error)) => {
                debug!(%error, "can't tell the other device");
            }
        }
    }

    /// `position` is what the other device has confirmed
    async fn attempt(
        &mut self,
        name: &str,
        file: &File,
        size: u64,
        position: &mut u64,
    ) -> Result<(), Failure> {
        let known = match self.upload.clone() {
            Some(upload) => self.look(&upload).await?.map(|offset| (upload, offset)),
            None => None,
        };
        let (upload, offset) = match known {
            Some(known) => known,
            None => (self.create(name, size).await?, 0),
        };
        *position = offset;
        self.progress.send_replace(Progress {
            sent: offset,
            problem: None,
        });
        // An empty file is complete with its creation
        if offset == size {
            return Ok(());
        }
        debug!(upload, offset, size, "sending");
        let request = Request::builder().method(Method::PATCH).uri(&upload);
        let request = request.header(CONTENT_TYPE, DATA).header(OFFSET, offset);
        let request = request.header(CONTENT_LENGTH, size - offset);
        let answer = self.ask(request, Some((file, offset, size))).await?;
        match answer.status() {
            StatusCode::NO_CONTENT => {
                *position = number(answer.headers(), OFFSET)?;
                if *position == size {
                    return Ok(());
                }
                Err(broken("it hasn't taken all of the file"))
            }
            // It forgot the file, for example because it was restarted. Or it has another idea
            // of how much is there.
            StatusCode::NOT_FOUND | StatusCode::CONFLICT | StatusCode::REQUEST_TIMEOUT => {
                Err(broken(text(answer).await))
            }
            _ => Err(Failure::Final(text(answer).await.into())),
        }
    }

    /// Returns where the file goes
    async fn create(&mut self, name: &str, size: u64) -> Result<String, Failure> {
        let request = Request::builder().method(Method::POST).uri("/files");
        let metadata = format!("filename {}", BASE64_STANDARD.encode(name));
        let request = request.header(LENGTH, size).header(METADATA, metadata);
        let answer = self.ask(request.header(CONTENT_LENGTH, 0), None).await?;
        if answer.status() != StatusCode::CREATED {
            return Err(Failure::Final(text(answer).await.into()));
        }
        let place = answer.headers().get(LOCATION);
        let place = place.and_then(|l| l.to_str().ok());
        let place = place.ok_or_else(|| broken("it doesn't say where the file goes"))?;
        self.upload = Some(place.to_owned());
        Ok(place.to_owned())
    }

    /// How much of the file is there, or nothing if it was forgotten
    async fn look(&mut self, upload: &str) -> Result<Option<u64>, Failure> {
        let request = Request::builder().method(Method::HEAD).uri(upload);
        let answer = self.ask(request, None).await?;
        match answer.status() {
            StatusCode::OK | StatusCode::NO_CONTENT => {
                let offset = number(answer.headers(), OFFSET)?;
                debug!(upload, offset, "going on from there");
                Ok(Some(offset))
            }
            StatusCode::NOT_FOUND | StatusCode::GONE => {
                debug!(
                    upload,
                    "the other device has forgotten the file, starting again"
                );
                self.upload = None;
                Ok(None)
            }
            other => Err(broken(format!("it answered with {other}"))),
        }
    }

    /// With a part of the file as the body if there is one
    async fn ask(
        &mut self,
        request: http::request::Builder,
        part: Option<(&File, u64, u64)>,
    ) -> Result<Response<Incoming>, Failure> {
        let usable = self.connection.take().filter(|c| !c.requests.is_closed());
        let connection = match usable {
            Some(connection) => connection,
            None => self.connect().await?,
        };
        let connection = self.connection.insert(connection);
        let mut progress = self.progress.subscribe();
        let body = match part {
            None => Empty::new().map_err(io::Error::other).boxed_unsync(),
            Some((file, from, to)) => {
                let read = read(file, from, to, self.progress.clone()).await;
                read.map_err(|e| Failure::Final(e.into()))?
            }
        };
        let request = request.header(HOST, connection.to.to_string());
        let request = request.header(RESUMABLE, VERSION).body(body);
        let request = request.map_err(|e| Failure::Final(e.into()))?;
        // The last answer may have just ended
        connection.requests.ready().await.map_err(broken)?;
        let answer = connection.requests.send_request(request);
        tokio::pin!(answer);
        loop {
            tokio::select! {
                answer = &mut answer => return answer.map_err(broken),
                changed = timeout(STALL, progress.changed()) => if changed.is_err() {
                    return Err(broken("it hasn't answered for too long"));
                },
            }
        }
    }

    async fn connect(&mut self) -> Result<Connection, Failure> {
        let to = (self.find)().map_err(broken)?;
        debug!(%to, "connecting");
        let stream = timeout(CONNECT, TcpStream::connect(to)).await;
        let stream = stream.map_err(|_| broken("it doesn't answer"))?;
        let stream = stream.map_err(broken)?;
        let (requests, connection) = handshake(TokioIo::new(stream)).await.map_err(broken)?;
        self.reached = true;
        let mut running = JoinSet::new();
        running.spawn(async move {
            if let Err(error) = connection.await {
                debug!(%error, "the connection broke");
            }
        });
        Ok(Connection {
            requests,
            to,
            _running: running,
        })
    }
}

/// Counts what has been read as sent
async fn read(
    file: &File,
    from: u64,
    to: u64,
    progress: watch::Sender<Progress>,
) -> io::Result<Body> {
    let mut file = file.try_clone().await?;
    file.seek(SeekFrom::Start(from)).await?;
    let start = (file, from, progress);
    let chunks = stream::try_unfold(start, move |(mut file, at, progress)| async move {
        if at == to {
            return Ok(None);
        }
        let mut chunk = Vec::with_capacity(CHUNK as usize);
        let mut limited = (&mut file).take(CHUNK.min(to - at));
        if limited.read_buf(&mut chunk).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let at = at + chunk.len() as u64;
        progress.send_modify(|p| p.sent = at);
        Ok(Some((Frame::data(chunk.into()), (file, at, progress))))
    });
    Ok(StreamBody::new(chunks).boxed_unsync())
}

fn number(headers: &HeaderMap, name: &str) -> Result<u64, Failure> {
    let value = headers
        .get(name)
        .and_then(|v| v.to_str().ok()?.parse().ok());
    value.ok_or_else(|| broken(format!("its answer has no {name}")))
}

async fn text(answer: Response<Incoming>) -> String {
    let status = answer.status();
    let body = Limited::new(answer.into_body(), LONGEST_TEXT).collect();
    let body = timeout(CONNECT, body).await.ok().and_then(Result::ok);
    let text = body.map(|b| String::from_utf8_lossy(&b.to_bytes()).into_owned());
    let text = text.filter(|t| !t.is_empty());
    text.unwrap_or_else(|| format!("it answered with {status}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_transfers_have_as_much_patience_as_short_ones() {
        let start = Instant::now();
        let minutes = |n: u64| start + Duration::from_secs(60 * n);
        let mut patience = Patience::new(start);
        assert_eq!(patience.failed(500, GIVE_UP, minutes(60)), Some(FIRST_WAIT));
        // Nothing gets through
        assert_eq!(
            patience.failed(500, GIVE_UP, minutes(61)),
            Some(FIRST_WAIT * 2)
        );
        assert!(patience.failed(500, GIVE_UP, minutes(69)).is_some());
        assert_eq!(patience.failed(500, GIVE_UP, minutes(71)), None);
        assert_eq!(patience.failed(501, GIVE_UP, minutes(72)), Some(FIRST_WAIT));
    }

    #[test]
    fn a_device_that_never_answers_is_given_up_sooner() {
        let start = Instant::now();
        let mut patience = Patience::new(start);
        assert_eq!(patience.failed(0, REACH, start + CONNECT), Some(FIRST_WAIT));
        assert_eq!(patience.failed(0, REACH, start + REACH), None);
    }
}
