//! What devices say to each other about the clipboard, and the side that starts.
//!
//! | Request | Headers | Answer |
//! |---|---|---|
//! | `POST /hello` | [`NONCE`] | [`NONCE`] and [`PROOF`] |
//! | `PUT /clipboard` | [`PROOF`], [`AGE`], the text as the body | nothing |
//! | `GET /clipboard` | [`PROOF`] | [`AGE`], [`FROM`] and the text, or 204 if there is none |
//!
//! All in one connection, and `/hello` comes first. Each end chooses a random value, and both
//! prove that they know the other's with [`Network::prove`](super::Network). Without that, any
//! app on a phone could read the clipboard: they all have the phone's mesh address, and can also
//! listen on a port that the service had before.

use std::net::SocketAddr;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Body, Bytes, Incoming};
use hyper::client::conn::http1::{handshake, SendRequest};
use hyper::header::{HeaderMap, HeaderValue, CONTENT_TYPE, HOST};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use meshy_core::hub::{Nonce, Proof};
use meshy_core::keys::PublicKey;
use meshy_core::manager::Provider;
use meshy_core::Cause;
use tokio::net::TcpSocket;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::debug;

use super::{Copied, Shared, MAX_TEXT};

pub const HELLO: &str = "/hello";
pub const CLIPBOARD: &str = "/clipboard";
pub const NONCE: &str = "meshy-nonce";
pub const PROOF: &str = "meshy-proof";
/// How long ago it was copied, in milliseconds
pub const AGE: &str = "meshy-age";
/// The key of the device where it was copied, in the form for URLs
pub const FROM: &str = "meshy-from";
pub const TEXT: &str = "text/plain; charset=utf-8";

/// A phone that sleeps can take a while to answer. Not longer, as somebody may be waiting.
const CONNECT: Duration = Duration::from_secs(15);
/// For one request with its answer. The longest text needs 50 s at 20 KB/s.
pub const ANSWER: Duration = Duration::from_secs(60);
/// Of a text that says what's wrong
const LONGEST_PROBLEM: usize = 1000;

/// What the end that was called has to prove, and then the one that called
pub fn said<'a>(is_caller: bool, caller: &'a str, called: &'a str) -> [&'a [u8]; 3] {
    let who: &[u8] = if is_caller { b"caller" } else { b"called" };
    [who, caller.as_bytes(), called.as_bytes()]
}

pub fn header<T: FromStr>(headers: &HeaderMap, name: &str) -> Option<T> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

pub fn proof(headers: &HeaderMap) -> Option<Proof> {
    header::<String>(headers, PROOF)?.try_into().ok()
}

pub fn nonce() -> Result<String, Cause> {
    Ok(Nonce::generate()?.into())
}

/// When something was copied, by this device's clock
pub fn time(headers: &HeaderMap) -> Option<SystemTime> {
    let age = Duration::from_millis(header(headers, AGE)?);
    Some(SystemTime::now().checked_sub(age).unwrap_or(UNIX_EPOCH))
}

pub fn age(copied: &Copied) -> HeaderValue {
    u64::try_from(copied.age().as_millis())
        .unwrap_or(u64::MAX)
        .into()
}

/// The text of a request or an answer, or what's wrong with it
pub async fn text<B>(headers: &HeaderMap, body: B) -> Result<String, (StatusCode, String)>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Cause>,
{
    if headers.get(CONTENT_TYPE).is_none_or(|t| t != TEXT) {
        let problem = format!("this version only knows {TEXT}");
        return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, problem));
    }
    let body = Limited::new(body, MAX_TEXT).collect().await;
    let body = body.map_err(|e| (StatusCode::BAD_REQUEST, format!("can't read the text: {e}")))?;
    let text = String::from_utf8(body.to_bytes().into());
    let text = text.map_err(|_| (StatusCode::BAD_REQUEST, "that isn't UTF-8".to_owned()))?;
    if text.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "there is no text".into()));
    }
    Ok(text)
}

/// To another device that has proven who it is
pub struct Connection {
    requests: SendRequest<Full<Bytes>>,
    to: SocketAddr,
    proof: HeaderValue,
    provider: Provider,
    shared: Shared,
    /// Drives the connection, and ends with it
    _running: JoinSet<()>,
}

impl Connection {
    pub(super) async fn open(
        shared: &Shared,
        provider: &Provider,
        port: u16,
    ) -> Result<Self, Cause> {
        let to = SocketAddr::from((provider.member.ip, port));
        let name = &provider.member.name;
        debug!(name, %to, "connecting");
        let socket = TcpSocket::new_v4()?;
        // The other end recognizes this device by it
        socket.bind((shared.own.ip, 0).into())?;
        let stream = timeout(CONNECT, socket.connect(to)).await;
        let stream = stream.map_err(|_| "it doesn't answer")??;
        let (requests, connection) = handshake(TokioIo::new(stream)).await?;
        let mut running = JoinSet::new();
        running.spawn(async move {
            if let Err(error) = connection.await {
                debug!(%error, "the connection broke");
            }
        });
        let mut connection = Self {
            requests,
            to,
            proof: HeaderValue::from_static(""),
            provider: provider.clone(),
            shared: shared.clone(),
            _running: running,
        };
        connection.hello().await?;
        Ok(connection)
    }

    async fn hello(&mut self) -> Result<(), Cause> {
        let own = nonce()?;
        let request = Request::builder().method(Method::POST).uri(HELLO);
        let answer = self
            .ask(request.header(NONCE, &own), Bytes::new(), CONNECT)
            .await?;
        let headers = answer.headers();
        let other: String = header(headers, NONCE).unwrap_or_default();
        let (network, key) = (&self.shared.network, &self.provider.member.key);
        let is_proven = proof(headers)
            .is_some_and(|proof| network.is_proven(key, &said(false, &own, &other), &proof));
        if !is_proven {
            return Err("something else than little-meshy answers there".into());
        }
        let proof = network.prove(key, &said(true, &own, &other));
        let proof = proof.ok_or("this device isn't in a network any more")?;
        self.proof = String::from(proof).try_into()?;
        self.proof.set_sensitive(true);
        Ok(())
    }

    pub async fn put(&mut self, copied: &Copied) -> Result<(), Cause> {
        let request = Request::builder().method(Method::PUT).uri(CLIPBOARD);
        let request = request.header(CONTENT_TYPE, TEXT).header(AGE, age(copied));
        let text = Bytes::copy_from_slice(copied.text.as_bytes());
        self.ask(request, text, ANSWER).await?;
        Ok(())
    }

    pub async fn get(&mut self) -> Result<Option<Copied>, Cause> {
        let request = Request::builder().method(Method::GET).uri(CLIPBOARD);
        let answer = self.ask(request, Bytes::new(), ANSWER).await?;
        if answer.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let (head, body) = answer.into_parts();
        let at = time(&head.headers).ok_or("it doesn't say how old its copy is")?;
        let text = timeout(ANSWER, text(&head.headers, body)).await?;
        let text = text.map_err(|(_, problem)| problem)?;
        let from: Option<String> = header(&head.headers, FROM);
        let from = from.and_then(|key| PublicKey::from_url(&key).ok());
        let mut all = self.shared.network.find().into_iter().map(|p| p.member);
        // It may be from one that doesn't take part any more
        let from = all.find(|m| Some(m.key) == from);
        Ok(Some(Copied {
            text: text.into(),
            at,
            from: from.unwrap_or_else(|| self.provider.member.clone()),
        }))
    }

    async fn ask(
        &mut self,
        request: hyper::http::request::Builder,
        body: Bytes,
        limit: Duration,
    ) -> Result<Response<Incoming>, Cause> {
        let request = request.header(HOST, self.to.to_string());
        let request = request.header(PROOF, self.proof.clone());
        let answer = async {
            self.requests.ready().await?;
            self.requests
                .send_request(request.body(Full::from(body))?)
                .await
                .map_err(Cause::from)
        };
        let answer = timeout(limit, answer).await;
        let answer = answer.map_err(|_| "it doesn't answer")??;
        let status = answer.status();
        if status.is_success() {
            return Ok(answer);
        }
        let body = Limited::new(answer.into_body(), LONGEST_PROBLEM).collect();
        let body = timeout(CONNECT, body).await.ok().and_then(Result::ok);
        let text = body.map(|b| String::from_utf8_lossy(&b.to_bytes()).into_owned());
        let text = text.filter(|t| !t.is_empty());
        Err(text
            .unwrap_or_else(|| format!("it answered with {status}"))
            .into())
    }
}
