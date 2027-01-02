//! The hub over HTTP. What is said is in [`meshy_core::hub`].

use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, ETAG, HOST, IF_NONE_MATCH, USER_AGENT};
use hyper::rt::{Read, Write};
use hyper::{Method, Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use meshy_core::config::Node;
use meshy_core::hub::{authorization, Current, Invite, Join, Membership, Problem, Report};
use meshy_core::keys::SecretKey;
use meshy_core::member::{Answer, Hub, HubError};
use meshy_core::services::Offers;
use meshy_core::traffic::Traffic;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde::Serialize;
use tokio::net::{lookup_host, TcpSocket, TcpStream};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tracing::{debug, trace};

/// For a whole request, including the connection
const TIMEOUT: Duration = Duration::from_secs(20);
/// Far more than a network has
const MAX_ANSWER: usize = 1 << 20;

type Sender = SendRequest<Full<Bytes>>;

/// Keeps the hub reachable without the tunnel. A route may lead to the hub's own address, and
/// without the hub, a device wouldn't hear that the route is gone.
pub trait Outside: Send + Sync {
    fn keep_out(&self, socket: BorrowedFd<'_>);
    /// All addresses of a host. Blocks. Needed where the system sends every lookup into the tunnel.
    fn look_up(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        let found = (host, 0).to_socket_addrs()?;
        Ok(found.map(|address| address.ip()).collect())
    }
}

/// The hub over HTTP or HTTPS
pub struct HttpHub {
    url: Uri,
    host: String,
    tls: Option<TlsConnector>,
    /// `None` until this device joined
    authorization: Option<String>,
    /// The path of this member
    own_path: String,
    /// Kept for the next request, which often follows at once
    sender: Option<Sender>,
    /// `None` when there is no tunnel
    outside: Option<Arc<dyn Outside>>,
}

struct Reply {
    status: StatusCode,
    etag: Option<String>,
    body: Bytes,
}

fn other(e: impl std::fmt::Display) -> HubError {
    HubError::Other(e.to_string())
}

impl HttpHub {
    pub fn new(membership: &Membership, key: &SecretKey) -> Result<Self, HubError> {
        let authorization = authorization(key, &membership.hub);
        let authorization = authorization.ok_or_else(|| other("the hub's key is not usable"))?;
        let mut hub = Self::anonymous(&membership.url, key)?;
        hub.authorization = Some(authorization);
        Ok(hub)
    }

    fn anonymous(url: &str, key: &SecretKey) -> Result<Self, HubError> {
        let bad = |e: &dyn std::fmt::Display| other(format!("the hub's address {url}: {e}"));
        let uri: Uri = url.parse().map_err(|e| bad(&e))?;
        let host = uri.host().ok_or_else(|| bad(&"no host"))?.to_owned();
        let tls = match uri.scheme_str() {
            Some("https") => Some(connector().map_err(|e| bad(&e))?),
            // Only when the hub was set up like that
            Some("http") => None,
            _ => return Err(bad(&"neither https nor http")),
        };
        Ok(Self {
            url: uri,
            host,
            tls,
            authorization: None,
            own_path: format!("/v1/members/{}", key.public().to_url()),
            sender: None,
            outside: None,
        })
    }

    pub fn outside(self, outside: Option<Arc<dyn Outside>>) -> Self {
        Self { outside, ..self }
    }

    async fn connect(&self) -> Result<Sender, HubError> {
        let (host, tls) = (self.host.as_str(), self.tls.as_ref());
        let port = self.url.port_u16();
        let port = port.unwrap_or(if tls.is_some() { 443 } else { 80 });
        // Addresses of version 6 have brackets in a URL
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let failed = |e: &dyn std::fmt::Display| other(format!("can't reach the hub {host}: {e}"));
        debug!(host, port, tls = tls.is_some(), "connecting to the hub");
        let stream = self.open(bare, port).await.map_err(|e| failed(&e))?;
        match tls {
            None => start(TokioIo::new(stream)).await,
            Some(tls) => {
                let name = ServerName::try_from(bare.to_owned()).map_err(|e| failed(&e))?;
                let stream = tls.connect(name, stream).await.map_err(|e| failed(&e))?;
                start(TokioIo::new(stream)).await
            }
        }
    }

    async fn addresses(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let is_name = host.parse::<IpAddr>().is_err();
        let Some(outside) = self.outside.clone().filter(|_| is_name) else {
            return Ok(lookup_host((host, port)).await?.collect());
        };
        let host = host.to_owned();
        let found = spawn_blocking(move || outside.look_up(&host)).await??;
        Ok(found.into_iter().map(|ip| (ip, port).into()).collect())
    }

    /// To the first of its addresses that answers
    async fn open(&self, host: &str, port: u16) -> io::Result<TcpStream> {
        let mut failed = io::Error::other("it has no address");
        for address in self.addresses(host, port).await? {
            let socket = if address.is_ipv4() {
                TcpSocket::new_v4()?
            } else {
                TcpSocket::new_v6()?
            };
            if let Some(outside) = &self.outside {
                outside.keep_out(socket.as_fd());
            }
            match socket.connect(address).await {
                Ok(stream) => return Ok(stream),
                Err(e) => failed = e,
            }
        }
        Err(failed)
    }

    async fn send(
        &mut self,
        method: Method,
        path: &str,
        etag: Option<&str>,
        body: Option<&(impl Serialize + Sync)>,
    ) -> Result<Reply, HubError> {
        let sending = self.send_now(method, path, etag, body);
        let result = timeout(TIMEOUT, sending).await;
        let result = result.unwrap_or_else(|_| Err(other("the hub took too long to answer")));
        if result.is_err() {
            self.sender = None;
        }
        result
    }

    async fn send_now(
        &mut self,
        method: Method,
        path: &str,
        etag: Option<&str>,
        body: Option<&(impl Serialize + Sync)>,
    ) -> Result<Reply, HubError> {
        let host = self.url.authority().map_or("", |a| a.as_str());
        // The hub shows the version on its page
        let agent = concat!("meshy/", env!("CARGO_PKG_VERSION"));
        let request = Request::builder().method(&method).uri(path);
        let mut request = request.header(HOST, host).header(USER_AGENT, agent);
        if let Some(authorization) = &self.authorization {
            request = request.header(AUTHORIZATION, authorization);
        }
        if let Some(etag) = etag {
            request = request.header(IF_NONE_MATCH, etag);
        }
        let mut bytes = vec![];
        if let Some(body) = body {
            request = request.header(CONTENT_TYPE, "application/json");
            bytes = serde_json::to_vec(body).map_err(other)?;
        }
        let request = request.body(Full::new(bytes.into())).map_err(other)?;

        let mut sender = match self.sender.take() {
            Some(sender) if !sender.is_closed() => sender,
            _ => self.connect().await?,
        };
        let answer = sender.send_request(request).await;
        let answer = answer.map_err(|e| other(format!("the hub didn't answer: {e}")))?;
        let status = answer.status();
        let etag = answer.headers().get(ETAG);
        let etag = etag.and_then(|e| e.to_str().ok()).map(Into::into);
        let body = Limited::new(answer.into_body(), MAX_ANSWER);
        let body = body.collect().await.map_err(other)?.to_bytes();
        trace!(%method, path, %status, size = body.len(), "the hub answered");
        self.sender = Some(sender);
        Ok(Reply { status, etag, body })
    }

    /// Takes this device off the list of members
    pub async fn leave(&mut self) -> Result<(), HubError> {
        let path = self.own_path.clone();
        let reply = self.send(Method::DELETE, &path, None, None::<&()>).await?;
        self.done();
        reply.expect(StatusCode::NO_CONTENT)
    }

    /// The next request is minutes away. Until then, an open connection would only wake
    /// the device when the server closes it.
    fn done(&mut self) {
        self.sender = None;
    }
}

impl Reply {
    fn expect(&self, expected: StatusCode) -> Result<(), HubError> {
        if self.status == expected {
            return Ok(());
        }
        if self.status == StatusCode::UNAUTHORIZED {
            return Err(HubError::NotMember);
        }
        Err(match serde_json::from_slice::<Problem>(&self.body) {
            Ok(problem) => other(problem.detail),
            // From nginx, or something else is at this address
            Err(_) => other(format!("the hub answered with {}", self.status)),
        })
    }

    fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, HubError> {
        let bad = |e| other(format!("can't understand the hub's answer: {e}"));
        serde_json::from_slice(&self.body).map_err(bad)
    }
}

fn connector() -> Result<TlsConnector, rustls::Error> {
    // The system's certificates can't be read on Android without going through Java
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider);
    let config = config.with_safe_default_protocol_versions()?;
    let config = config.with_root_certificates(roots).with_no_client_auth();
    Ok(Arc::new(config).into())
}

async fn start<S>(stream: S) -> Result<Sender, HubError>
where
    S: Read + Write + Unpin + Send + 'static,
{
    let (sender, connection) = http1::handshake(stream).await.map_err(other)?;
    // Ends with the sender
    tokio::spawn(connection);
    Ok(sender)
}

/// Joins with an invite that works once. Doing it again with the same key is fine, as the
/// first answer may have got lost.
pub async fn join(invite: Invite, key: &SecretKey) -> Result<(Membership, Node), HubError> {
    let join = Join::new(&invite, key).ok_or_else(|| other("this invite isn't from a hub"))?;
    let membership = Membership::from(invite);
    let mut hub = HttpHub::anonymous(&membership.url, key)?;
    let reply = hub.send(Method::POST, "/v1/members", None, Some(&join));
    let refused = match reply.await? {
        reply if reply.status == StatusCode::CREATED => return Ok((membership, reply.json()?)),
        reply => reply.expect(StatusCode::CREATED),
    };
    let mut hub = HttpHub::new(&membership, key)?;
    if let Ok(Answer::Changed { current, .. }) = hub.network(None).await {
        debug!("the hub refused the invite, but this device is a member already");
        return Ok((membership, current.mesh.node));
    }
    refused.and(Err(other("the hub gave no reason")))
}

impl Hub for HttpHub {
    async fn network(&mut self, etag: Option<&str>) -> Result<Answer, HubError> {
        let reply = self.send(Method::GET, "/v1/network", etag, None::<&()>);
        let reply = reply.await?;
        if reply.status == StatusCode::NOT_MODIFIED {
            return Ok(Answer::Unchanged);
        }
        reply.expect(StatusCode::OK)?;
        let current: Current = reply.json()?;
        Ok(Answer::Changed {
            current: Box::new(current),
            etag: reply.etag,
        })
    }

    async fn traffic(&mut self, traffic: &Traffic) -> Result<(), HubError> {
        let path = format!("{}/traffic", self.own_path);
        let reply = self.send(Method::PUT, &path, None, Some(traffic)).await?;
        reply.expect(StatusCode::NO_CONTENT)
    }

    async fn offers(&mut self, offers: &Offers) -> Result<(), HubError> {
        let path = format!("{}/services", self.own_path);
        let reply = self.send(Method::PUT, &path, None, Some(offers)).await?;
        reply.expect(StatusCode::NO_CONTENT)
    }

    async fn report(&mut self, report: &Report) -> Result<(), HubError> {
        let path = format!("{}/report", self.own_path);
        let reply = self.send(Method::PUT, &path, None, Some(report)).await?;
        self.done();
        reply.expect(StatusCode::NO_CONTENT)
    }
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
