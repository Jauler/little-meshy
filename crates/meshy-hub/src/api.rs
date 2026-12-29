//! The two HTTP interfaces, each on a socket of its own:
//!
//! - [`devices`]: for members and devices that join, public through nginx.
//!   See [`meshy_core::hub`] for what is said. Relay connections start here too.
//! - [`admin`]: for `meshy-hub invite`, `list` and `remove`, on a local socket.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::header::{CONNECTION, LOCATION, UPGRADE, WWW_AUTHENTICATE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use meshy_core::config::{self, Node};
use meshy_core::hub::{authenticate, Invite, InviteSecret, Join, Problem};
use meshy_core::keys::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{debug, error, info};

use crate::relay::{End, Relay};
use crate::store::{OpenInvite, Refused, Store, Time};

/// No request comes close to this size
const MAX_REQUEST: usize = 4096;

pub struct Hub {
    pub key: SecretKey,
    pub url: String,
    /// Where members find the relay
    pub relay_address: config::Relay,
    pub relay: Relay,
    /// In seconds
    pub invite_lifetime: Time,
    pub store: Mutex<Store>,
    pub now: fn() -> Time,
}

type Shared = State<Arc<Hub>>;

impl Hub {
    fn store(&self) -> MutexGuard<'_, Store> {
        // Changes replace the state as a whole, so it's fine whatever happened
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// What the admin interface answers

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberInfo {
    pub name: String,
    pub ip: std::net::Ipv4Addr,
    pub key: PublicKey,
    pub joined_at: Time,
    /// `None` if it didn't ask for anything since the hub started
    pub last_seen: Option<Time>,
    /// Connected to the relay at this moment
    pub on_relay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewInvite {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedInvite {
    #[serde(flatten)]
    pub invite: OpenInvite,
    /// The text form of [`Invite`]. Only shown here, as the hub doesn't keep it.
    pub token: String,
}

/// An error, which is sent as a [`Problem`]
struct Failure {
    status: StatusCode,
    detail: String,
}

impl Failure {
    fn new(status: StatusCode, detail: impl ToString) -> Self {
        let detail = detail.to_string();
        Self { status, detail }
    }

    /// The same for a wrong token and an unknown key, so nobody can find out who is a member
    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "not a member, or a wrong token")
    }
}

impl From<Refused> for Failure {
    fn from(refused: Refused) -> Self {
        let status = match &refused {
            Refused::BadName => StatusCode::BAD_REQUEST,
            Refused::UnknownInvite => StatusCode::FORBIDDEN,
            Refused::NotFound => StatusCode::NOT_FOUND,
            Refused::NameTaken(_) | Refused::NoAddress | Refused::AlreadyMember => {
                StatusCode::CONFLICT
            }
            Refused::InviteOver => StatusCode::GONE,
            Refused::Storage(error) => {
                error!(%error, "can't save a change");
                // The rest is nobody's business outside
                let detail = "the hub can't save the change, see its log";
                return Self::new(StatusCode::INTERNAL_SERVER_ERROR, detail);
            }
        };
        Self::new(status, refused)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        debug!(status = self.status.as_u16(), detail = %self.detail, "request refused");
        let problem = Problem {
            status: self.status.as_u16(),
            title: self.status.canonical_reason().unwrap_or_default().into(),
            detail: self.detail,
        };
        let mut response = (self.status, Json(problem)).into_response();
        let kind = HeaderValue::from_static("application/problem+json");
        response.headers_mut().insert(CONTENT_TYPE, kind);
        if self.status == StatusCode::UNAUTHORIZED {
            let value = HeaderValue::from_static("Bearer");
            response.headers_mut().insert(WWW_AUTHENTICATE, value);
        }
        response
    }
}

/// A member, recognized by its `Authorization` header
struct Caller(PublicKey);

impl FromRequestParts<Arc<Hub>> for Caller {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, hub: &Arc<Hub>) -> Result<Self, Failure> {
        let header = parts.headers.get(AUTHORIZATION);
        let header = header.and_then(|h| h.to_str().ok()).unwrap_or_default();
        let Some(key) = authenticate(header, &hub.key) else {
            debug!("no valid token");
            return Err(Failure::unauthorized());
        };
        let mut store = hub.store();
        if !store.is_member(&key) {
            debug!(%key, "the token is right, but this isn't a member");
            return Err(Failure::unauthorized());
        }
        store.seen(key, (hub.now)());
        Ok(Self(key))
    }
}

fn read<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Failure> {
    let bad = |e: JsonRejection| Failure::new(StatusCode::BAD_REQUEST, e.body_text());
    body.map(|Json(value)| value).map_err(bad)
}

fn read_key(text: &str) -> Result<PublicKey, Failure> {
    PublicKey::from_url(text).map_err(|e| Failure::new(StatusCode::BAD_REQUEST, e))
}

/// Everything both have in common
fn finish(router: Router<Arc<Hub>>, interface: &'static str, hub: Arc<Hub>) -> Router {
    async fn missing() -> Failure {
        Failure::new(StatusCode::NOT_FOUND, "there is nothing here")
    }
    async fn wrong_method() -> Failure {
        let detail = "this can't be done here";
        Failure::new(StatusCode::METHOD_NOT_ALLOWED, detail)
    }
    let log = move |request: Request, next: Next| async move {
        let (method, path) = (request.method().clone(), request.uri().path().to_owned());
        let response = next.run(request).await;
        let status = response.status().as_u16();
        debug!(interface, %method, path, status, "answered");
        response
    };
    router
        .fallback(missing)
        .method_not_allowed_fallback(wrong_method)
        .layer(DefaultBodyLimit::max(MAX_REQUEST))
        .layer(middleware::from_fn(log))
        .with_state(hub)
}

pub fn devices(hub: Arc<Hub>) -> Router {
    let router = Router::new()
        .route("/v1/members", post(join))
        .route("/v1/members/{key}", delete(leave))
        .route("/v1/network", get(network))
        // libtelio always uses this path
        .route("/derp", get(connect_relay));
    finish(router, "devices", hub)
}

async fn join(
    State(hub): Shared,
    body: Result<Json<Join>, JsonRejection>,
) -> Result<impl IntoResponse, Failure> {
    let join = read(body)?;
    if !join.is_proven(&hub.key, &hub.url) {
        // Doesn't use up the invite, or anyone who saw a public key could spoil it
        let detail = "the proof that you have the private key is wrong";
        return Err(Failure::new(StatusCode::FORBIDDEN, detail));
    }
    let member = hub.store().join(&join.secret, join.key, (hub.now)())?;
    info!(name = member.name, ip = %member.ip, key = %member.key, "joined");
    let location = format!("/v1/members/{}", member.key.to_url());
    let node = Node {
        name: member.name,
        ip: member.ip,
        key: member.key,
    };
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(node)))
}

async fn leave(
    State(hub): Shared,
    Caller(caller): Caller,
    Path(key): Path<String>,
) -> Result<StatusCode, Failure> {
    if read_key(&key)? != caller {
        let detail = "a member can only remove itself";
        return Err(Failure::new(StatusCode::FORBIDDEN, detail));
    }
    let member = hub.store().remove(&caller)?;
    hub.relay.disconnect(&caller);
    info!(name = member.name, key = %member.key, "left");
    Ok(StatusCode::NO_CONTENT)
}

async fn network(
    State(hub): Shared,
    Caller(caller): Caller,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let network = hub.store().network(&hub.relay_address);
    // It was a member a moment ago
    let mesh = network.mesh_for(&caller);
    let mesh = mesh.map_err(|_| Failure::unauthorized())?;
    let internal = |e| Failure::new(StatusCode::INTERNAL_SERVER_ERROR, e);
    let body = serde_json::to_vec(&mesh).map_err(internal)?;

    // Made from the content, so it also changes with the relays, and not after a restart
    let digest = Sha256::digest(&body);
    let tag = URL_SAFE_NO_PAD.encode(digest.get(..16).unwrap_or_default());
    let known = headers.get_all(IF_NONE_MATCH).iter();
    let known = known.filter_map(|h| h.to_str().ok()).any(|h| {
        h.split(',').any(|t| {
            // nginx marks it as weak when it compresses the answer
            let t = t.trim();
            t.strip_prefix("W/").unwrap_or(t).trim_matches('"') == tag
        })
    });
    let caching = [
        (ETAG, format!("\"{tag}\"")),
        (CACHE_CONTROL, "private, no-cache".into()),
    ];
    if known {
        return Ok((StatusCode::NOT_MODIFIED, caching).into_response());
    }
    let kind = [(CONTENT_TYPE, "application/json")];
    Ok((caching, kind, body).into_response())
}

pub fn admin(hub: Arc<Hub>) -> Router {
    let router = Router::new()
        .route("/v1/members", get(list_members))
        .route("/v1/members/{key}", delete(remove_member))
        .route("/v1/invites", get(list_invites).post(create_invite))
        .route("/v1/invites/{id}", delete(cancel_invite));
    finish(router, "admin", hub)
}

async fn list_members(State(hub): Shared) -> Json<Vec<MemberInfo>> {
    let store = hub.store();
    let members = store.members().map(|(member, last_seen)| MemberInfo {
        name: member.name.clone(),
        ip: member.ip,
        key: member.key,
        joined_at: member.joined_at,
        last_seen,
        on_relay: hub.relay.is_connected(&member.key),
    });
    Json(members.collect())
}

async fn remove_member(State(hub): Shared, Path(key): Path<String>) -> Result<StatusCode, Failure> {
    let member = hub.store().remove(&read_key(&key)?)?;
    hub.relay.disconnect(&member.key);
    info!(name = member.name, key = %member.key, "removed");
    Ok(StatusCode::NO_CONTENT)
}

async fn list_invites(State(hub): Shared) -> Json<Vec<OpenInvite>> {
    Json(hub.store().invites((hub.now)()))
}

async fn create_invite(
    State(hub): Shared,
    body: Result<Json<NewInvite>, JsonRejection>,
) -> Result<impl IntoResponse, Failure> {
    let NewInvite { name } = read(body)?;
    let internal = |e| Failure::new(StatusCode::INTERNAL_SERVER_ERROR, e);
    let secret = InviteSecret::generate().map_err(internal)?;
    let now = (hub.now)();
    let expires_at = now + hub.invite_lifetime;
    let invite = hub.store().invite(&name, &secret, now, expires_at)?;
    info!(name, ip = %invite.ip, id = invite.id, "invited");
    let token = Invite {
        url: hub.url.clone(),
        hub: hub.key.public(),
        secret,
    }
    .to_string();
    let location = format!("/v1/invites/{}", invite.id);
    let created = Json(CreatedInvite { invite, token });
    Ok((StatusCode::CREATED, [(LOCATION, location)], created))
}

async fn cancel_invite(State(hub): Shared, Path(id): Path<String>) -> Result<StatusCode, Failure> {
    let invite = hub.store().cancel(&id, (hub.now)())?;
    info!(name = invite.name, id, "invite cancelled");
    Ok(StatusCode::NO_CONTENT)
}

/// Becomes a connection to the [`relay`](crate::relay)
async fn connect_relay(State(hub): Shared, mut request: Request) -> Result<Response, Failure> {
    // hyper only adds it if the client asks for an upgrade
    let upgrade = request.extensions_mut().remove::<OnUpgrade>();
    let kind = request.headers().get(UPGRADE).cloned();
    let (Some(upgrade), Some(kind)) = (upgrade, kind) else {
        let detail = "this is only for connections to the relay";
        return Err(Failure::new(StatusCode::BAD_REQUEST, detail));
    };
    let keepalive = relay_keepalive(request.headers());
    tokio::spawn(async move {
        let stream = match upgrade.await {
            Ok(upgraded) => TokioIo::new(upgraded),
            Err(error) => return debug!(%error, "gone before the relay connection was open"),
        };
        let is_member = |key: &PublicKey| {
            let mut store = hub.store();
            let is_member = store.is_member(key);
            if is_member {
                store.seen(*key, (hub.now)());
            }
            is_member
        };
        match hub.relay.serve(stream, keepalive, is_member).await {
            Err(End::NotMember(key)) => {
                info!(%key, "kept someone who isn't a member off the relay")
            }
            Err(end) => debug!(%end, "a client didn't get as far as using the relay"),
            Ok(_) => {}
        }
    });
    let connection = HeaderValue::from_static("Upgrade");
    let headers = [(CONNECTION, connection), (UPGRADE, kind)];
    Ok((StatusCode::SWITCHING_PROTOCOLS, headers).into_response())
}

/// How often the relay may wake the device up when nothing happens. libtelio says it with
/// `Keep-Alive: tcp=15, derp=60`, where the first part is about TCP and not up to us.
fn relay_keepalive(headers: &HeaderMap) -> Duration {
    let header = headers.get("keep-alive").and_then(|h| h.to_str().ok());
    let mut parts = header.unwrap_or_default().split(',');
    let seconds = parts.find_map(|p| p.trim().strip_prefix("derp=")?.parse().ok());
    // nginx has to wait longer than the maximum, see doc/hub.md
    Duration::from_secs(seconds.unwrap_or(60).clamp(15, 1800))
}

#[cfg(test)]
mod tests;
