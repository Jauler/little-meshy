//! The two HTTP interfaces, each on a socket of its own:
//!
//! - [`devices`]: for members and devices that join, public through nginx.
//!   See [`meshy_core::hub`] for what is said. Relay connections start here too.
//! - [`admin`]: for `meshy-hub invite`, `list` and `remove`, on a local socket. The web
//!   page uses the same through [`web`](crate::web).

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::header::{CONNECTION, LOCATION, UPGRADE, USER_AGENT, WWW_AUTHENTICATE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use ipnet::Ipv4Net;
use meshy_core::config::{self, Direct, Node, Route};
use meshy_core::hub::{authenticate, Current, Invite, InviteSecret, Join, Problem, Report};
use meshy_core::keys::{PublicKey, SecretKey};
use meshy_core::services::{
    Config, Offer, Offers, RuleChoice, Run, Service, ServiceName, ServiceState,
};
use meshy_core::settings::{Overrides, Settings};
use meshy_core::traffic::Traffic;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tracing::{debug, error, info};

use crate::links::{Links, Reported};
use crate::qr;
use crate::relay::{End, Relay};
use crate::store::{parse_network, RouteId};
use crate::store::{Entry, History, OpenInvite, PairTraffic, Refused, Store, Time, KEEP_HOURS};

/// Most requests don't come close to this size
const MAX_REQUEST: usize = 4096;
/// Descriptions of options need some room
const MAX_OFFERS: usize = 64 * 1024;
/// Enough for hundreds of peers
const MAX_TRAFFIC: usize = 256 * 1024;

pub struct Hub {
    pub key: SecretKey,
    pub url: String,
    /// Where members find the relay
    pub relay_address: config::Relay,
    pub relay: Relay,
    /// In seconds
    pub invite_lifetime: Time,
    pub store: Mutex<Store>,
    /// What members said last. Not saved, as they say it again.
    pub reports: Mutex<HashMap<PublicKey, Report>>,
    /// How members reached the others when they last said so. Not saved either.
    pub links: Mutex<HashMap<PublicKey, Reported>>,
    /// Which version of little-meshy members use. Not saved either.
    pub versions: Mutex<HashMap<PublicKey, String>>,
    /// Someone joined or left
    pub members_changed: Notify,
    pub now: fn() -> Time,
    pub started_at: Time,
}

type Shared = State<Arc<Hub>>;

impl Hub {
    fn store(&self) -> MutexGuard<'_, Store> {
        // Unfinished changes are rolled back, so it's fine whatever happened
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reports(&self) -> MutexGuard<'_, HashMap<PublicKey, Report>> {
        self.reports.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn links(&self) -> MutexGuard<'_, HashMap<PublicKey, Reported>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn versions(&self) -> MutexGuard<'_, HashMap<PublicKey, String>> {
        self.versions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Everything that has to happen besides taking it off the list
    fn forget(&self, key: &PublicKey) {
        self.relay.disconnect(key);
        self.reports().remove(key);
        self.links().remove(key);
        self.versions().remove(key);
        self.members_changed.notify_one();
    }

    pub fn members(&self) -> Result<HashMap<[u8; 32], Ipv4Addr>, Refused> {
        let members = self.store().members()?.into_iter();
        Ok(members.map(|(m, _)| (*m.key.as_bytes(), m.ip)).collect())
    }
}

// What the admin interface answers

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HubInfo {
    pub version: String,
    pub url: String,
    /// Times are only compared with this one, so that other clocks may be wrong
    #[cfg_attr(test, ts(type = "number"))]
    pub now: Time,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at: Time,
}

/// Whether a member does what it should
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum ServiceUse {
    Off,
    /// Chosen, but it hasn't said anything since the hub started
    Unknown,
    /// It hasn't tried yet, or not with these values
    Waiting,
    Starting,
    Running,
    /// It runs, but with the values from before
    Refused {
        problem: String,
    },
    /// By itself, without an error
    Ended,
    /// Not wanted any more, but it may still run
    Stopping,
    Failed {
        problem: String,
    },
    /// Chosen, but the device doesn't offer it any more
    Gone,
}

/// A service on one device
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MemberService {
    pub name: ServiceName,
    /// `None` if the device doesn't offer it any more
    pub offer: Option<Offer>,
    pub enabled: bool,
    /// Where it differs from the defaults
    #[cfg_attr(test, ts(type = "Record<string, unknown>"))]
    pub config: Config,
    pub rules: RuleChoice,
    /// Names of values that don't fit any more, so the defaults are used
    pub unusable: Vec<String>,
    pub usage: ServiceUse,
    /// Since it was turned on
    pub restarts: u32,
    /// What it says about itself, may be empty
    pub status: String,
}

/// What the admin wants of a service
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ServiceChoice {
    pub enabled: bool,
    /// Options that are missing get their default
    #[cfg_attr(test, ts(type = "Record<string, unknown>"))]
    pub config: Config,
    /// What is missing is up to the service
    #[serde(default)]
    pub rules: RuleChoice,
}

/// Whether a member uses the settings it should
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum SettingsUse {
    /// It hasn't said since the hub started
    Unknown,
    Waiting,
    Applied,
    Refused {
        problem: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MemberInfo {
    pub name: String,
    pub ip: std::net::Ipv4Addr,
    #[cfg_attr(test, ts(type = "string"))]
    pub key: PublicKey,
    #[cfg_attr(test, ts(type = "number"))]
    pub joined_at: Time,
    /// `None` if it didn't ask for anything since the hub started
    #[cfg_attr(test, ts(type = "number | null"))]
    pub last_seen: Option<Time>,
    /// `None` if it didn't ask for anything since the hub started
    pub version: Option<String>,
    /// Connected to the relay at this moment
    pub on_relay: bool,
    #[cfg_attr(test, ts(type = "Partial<Settings>"))]
    pub overrides: Overrides,
    /// When it uses direct paths to others, by their keys. Those that aren't in here do it
    /// while there is traffic. It's always the same at the other end.
    #[cfg_attr(test, ts(type = "Record<string, Direct>"))]
    pub direct: BTreeMap<PublicKey, Direct>,
    /// Counts for `overrides`, `direct` and routes
    pub applied: SettingsUse,
    /// `None` if it hasn't said since the hub started
    pub links: Option<Links>,
    pub services: Vec<MemberService>,
    /// Whether others can reach networks through it
    pub can_route: bool,
}

/// A network behind a device, for the admin
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RouteInfo {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: RouteId,
    #[cfg_attr(test, ts(type = "string"))]
    pub network: Ipv4Net,
    #[cfg_attr(test, ts(type = "string"))]
    pub gateway: PublicKey,
    /// `None` for all, also those that join later
    #[cfg_attr(test, ts(type = "string[] | null"))]
    pub devices: Option<Vec<PublicKey>>,
    /// The gateway has no route to it, except the one to the internet
    pub unknown: bool,
    /// Why the gateway lets nobody through
    pub problem: Option<String>,
    /// Devices that don't use it, as they have routes of their own, by their keys. Those
    /// routes may be for only a part of the network.
    #[cfg_attr(test, ts(type = "Record<string, string[]>"))]
    pub hidden: BTreeMap<PublicKey, Vec<Ipv4Net>>,
}

/// What the admin wants of a route
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RouteChoice {
    /// Or a single address
    pub network: String,
    #[cfg_attr(test, ts(type = "string"))]
    pub gateway: PublicKey,
    /// `None` for all. Not optional, as forgetting it would let everyone in.
    #[serde(deserialize_with = "Option::deserialize")]
    #[cfg_attr(test, ts(type = "string[] | null"))]
    pub devices: Option<Vec<PublicKey>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NewInvite {
    pub name: String,
    /// How long it can be used, at most a week. Without it, as set for the hub.
    pub hours: Option<u32>,
}

/// When two devices use a direct path
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SetDirect {
    pub direct: Direct,
}

/// Settings that someone is editing
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Draft {
    /// Whose they are, or nothing for the ones for all
    #[cfg_attr(test, ts(type = "string | null"))]
    pub member: Option<PublicKey>,
    #[cfg_attr(test, ts(type = "Partial<Settings>"))]
    pub values: Overrides,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Checked {
    /// What has to be corrected, by the name of the value
    #[cfg_attr(test, ts(type = "Partial<Record<keyof Settings, string>>"))]
    pub problems: BTreeMap<String, String>,
    /// What libtelio would get
    #[cfg_attr(test, ts(type = "unknown"))]
    pub features: serde_json::Value,
    /// Whether devices have to start a new tunnel for it
    pub new_tunnel: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CreatedInvite {
    #[serde(flatten)]
    pub invite: OpenInvite,
    /// The text form of [`Invite`]. Only shown here, as the hub doesn't keep it.
    pub token: String,
    pub qr: qr::Drawing,
}

/// An error, which is sent as a [`Problem`]
pub struct Failure {
    status: StatusCode,
    detail: String,
}

impl Failure {
    pub fn new(status: StatusCode, detail: impl ToString) -> Self {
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
            Refused::BadName
            | Refused::BadSettings(_)
            | Refused::SameDevice
            | Refused::BadService(_)
            | Refused::BadRoute(_)
            | Refused::BadTraffic => StatusCode::BAD_REQUEST,
            Refused::UnknownInvite => StatusCode::FORBIDDEN,
            Refused::NotFound | Refused::NoRoute => StatusCode::NOT_FOUND,
            Refused::NameTaken(_)
            | Refused::NoAddress
            | Refused::AlreadyMember
            | Refused::NoGateway(_)
            | Refused::RouteTaken { .. }
            | Refused::NotOffered(_) => StatusCode::CONFLICT,
            Refused::InviteOver => StatusCode::GONE,
            Refused::Storage(error) => {
                error!(%error, "the database doesn't work");
                // The rest is nobody's business outside
                let detail = "the hub has a problem with its database, see its log";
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
        // If this fails, it must not look like the member was removed
        if !store.is_member(&key)? {
            debug!(%key, "the token is right, but this isn't a member");
            return Err(Failure::unauthorized());
        }
        store.seen(key, (hub.now)());
        if let Some(version) = version(&parts.headers) {
            hub.versions().insert(key, version.into());
        }
        Ok(Self(key))
    }
}

/// From a header like `User-Agent: meshy/1.2.3`
fn version(headers: &HeaderMap) -> Option<&str> {
    let agent = headers.get(USER_AGENT)?.to_str().ok()?;
    let version = agent.strip_prefix("meshy/")?.split(' ').next()?;
    let fits = |c: char| c.is_ascii_alphanumeric() || ".+-".contains(c);
    ((1..=40).contains(&version.len()) && version.chars().all(fits)).then_some(version)
}

fn read<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Failure> {
    let bad = |e: JsonRejection| Failure::new(StatusCode::BAD_REQUEST, e.body_text());
    body.map(|Json(value)| value).map_err(bad)
}

fn read_key(text: &str) -> Result<PublicKey, Failure> {
    PublicKey::from_url(text).map_err(|e| Failure::new(StatusCode::BAD_REQUEST, e))
}

/// Everything both have in common
pub fn finish(router: Router<Arc<Hub>>, interface: &'static str, hub: Arc<Hub>) -> Router {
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
        .route("/v1/members/{key}/report", put(report))
        .route(
            "/v1/members/{key}/traffic",
            put(add_traffic).layer(DefaultBodyLimit::max(MAX_TRAFFIC)),
        )
        .route(
            "/v1/members/{key}/services",
            put(set_offers).layer(DefaultBodyLimit::max(MAX_OFFERS)),
        )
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
    hub.members_changed.notify_one();
    info!(name = member.name, ip = %member.ip, key = %member.key, "joined");
    let location = format!("/v1/members/{}", member.key.to_url());
    let node = Node {
        name: member.name,
        ip: member.ip,
        key: member.key,
    };
    Ok((StatusCode::CREATED, [(LOCATION, location)], Json(node)))
}

fn only_itself(caller: &PublicKey, key: &str) -> Result<(), Failure> {
    if read_key(key)? == *caller {
        return Ok(());
    }
    let detail = "a member can only do this for itself";
    Err(Failure::new(StatusCode::FORBIDDEN, detail))
}

async fn report(
    State(hub): Shared,
    Caller(caller): Caller,
    Path(key): Path<String>,
    body: Result<Json<Report>, JsonRejection>,
) -> Result<StatusCode, Failure> {
    only_itself(&caller, &key)?;
    let report = read(body)?;
    debug!(key = %caller, ?report, "a member reported");
    {
        let mut store = hub.store();
        store.set_contacts(&caller, &report.services)?;
        store.set_can_route(&caller, report.networks.gateway.is_some())?;
    }
    let before = hub.reports().insert(caller, report.clone());
    if let Some(problem) = report
        .problem
        .as_ref()
        .filter(|_| before.as_ref() != Some(&report))
    {
        info!(key = %caller, problem, "a member can't use its settings");
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn add_traffic(
    State(hub): Shared,
    Caller(caller): Caller,
    Path(key): Path<String>,
    body: Result<Json<Traffic>, JsonRejection>,
) -> Result<StatusCode, Failure> {
    only_itself(&caller, &key)?;
    let traffic = read(body)?;
    debug!(key = %caller, peers = traffic.peers.len(), "a member reported its traffic");
    let now = (hub.now)();
    hub.store().add_traffic(&caller, &traffic, now)?;
    let mut links = hub.links();
    let before = links.remove(&caller);
    links.insert(caller, Reported::new(traffic, now, before));
    Ok(StatusCode::NO_CONTENT)
}

async fn set_offers(
    State(hub): Shared,
    Caller(caller): Caller,
    Path(key): Path<String>,
    body: Result<Json<Offers>, JsonRejection>,
) -> Result<StatusCode, Failure> {
    only_itself(&caller, &key)?;
    let offers = read(body)?;
    hub.store().set_offers(&caller, &offers)?;
    let services: Vec<_> = offers.services.iter().map(|o| &o.name).collect();
    let services = services.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    info!(key = %caller, ?services, "a member offers services");
    debug!(?offers);
    Ok(StatusCode::NO_CONTENT)
}

fn run(entry: &Entry, offer: &Offer) -> Run {
    let config = offer.complete(&entry.config);
    Run::new(
        entry.name.clone(),
        config,
        entry.rules.complete(offer.rules),
    )
}

/// Everything that members can use, and what `caller` has to run
fn wanted(entries: &[Entry], caller: &PublicKey) -> (Vec<Service>, Vec<Run>) {
    let wanted = entries.iter().filter_map(|e| Some((e, e.wanted()?)));
    let services = wanted.clone().filter_map(|(entry, _)| {
        Some(Service {
            name: entry.name.clone(),
            member: entry.member,
            contact: entry.contact.clone()?,
        })
    });
    let own = wanted.filter(|(entry, _)| entry.member == *caller);
    let run = own.map(|(entry, offer)| run(entry, offer));
    (services.collect(), run.collect())
}

async fn leave(
    State(hub): Shared,
    Caller(caller): Caller,
    Path(key): Path<String>,
) -> Result<StatusCode, Failure> {
    only_itself(&caller, &key)?;
    let member = hub.store().remove(&caller)?;
    hub.forget(&caller);
    info!(name = member.name, key = %member.key, "left");
    Ok(StatusCode::NO_CONTENT)
}

async fn network(
    State(hub): Shared,
    Caller(caller): Caller,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let current = {
        let store = hub.store();
        // It was a member a moment ago
        let member = store.member(&caller)?.ok_or_else(Failure::unauthorized)?;
        let mesh = store.network(&hub.relay_address)?.mesh_for(&caller);
        let mesh = mesh.map_err(|_| Failure::unauthorized())?;
        let settings = store.settings_of(&member)?;
        let (services, run) = wanted(&store.services()?, &caller);
        Current {
            settings_id: settings.id(&mesh),
            mesh,
            settings,
            services,
            run,
            offers_id: store.offers_id(&caller)?,
        }
    };
    let internal = |e| Failure::new(StatusCode::INTERNAL_SERVER_ERROR, e);
    let body = serde_json::to_vec(&current).map_err(internal)?;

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
    finish(admin_routes(""), "admin", hub)
}

pub fn admin_routes(prefix: &str) -> Router<Arc<Hub>> {
    let at = |path: &str| format!("{prefix}/v1/{path}");
    let settings = get(get_settings).put(set_settings);
    Router::new()
        .route(&at("hub"), get(hub_info))
        .route(&at("members"), get(list_members))
        .route(&at("members/{key}"), delete(remove_member))
        .route(&at("members/{key}/settings"), put(set_overrides))
        .route(&at("members/{key}/direct/{other}"), put(set_direct))
        .route(&at("members/{key}/services/{name}"), put(choose_service))
        .route(&at("traffic"), get(traffic))
        .route(&at("traffic/pairs"), get(traffic_of_pairs))
        .route(&at("routes"), get(list_routes).post(add_route))
        .route(&at("routes/{id}"), put(change_route).delete(remove_route))
        .route(&at("settings"), settings)
        .route(&at("settings/check"), post(check_settings))
        .route(&at("invites"), get(list_invites).post(create_invite))
        .route(&at("invites/{id}"), delete(cancel_invite))
}

async fn hub_info(State(hub): Shared) -> Json<HubInfo> {
    Json(HubInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        url: hub.url.clone(),
        now: (hub.now)(),
        started_at: hub.started_at,
    })
}

fn applied(report: Option<&Report>, wanted: &str) -> SettingsUse {
    match report {
        None => SettingsUse::Unknown,
        Some(report) if report.settings != wanted => SettingsUse::Waiting,
        Some(Report { problem: None, .. }) => SettingsUse::Applied,
        Some(Report {
            problem: Some(problem),
            ..
        }) => SettingsUse::Refused {
            problem: problem.clone(),
        },
    }
}

fn member_service(entry: &Entry, report: Option<&Report>) -> MemberService {
    let said = report.and_then(|r| r.services.iter().find(|s| s.name == entry.name));
    let usage = match (&entry.offer, said) {
        (_, Some(_)) if !entry.enabled => ServiceUse::Stopping,
        _ if !entry.enabled => ServiceUse::Off,
        (None, _) => ServiceUse::Gone,
        (Some(_), None) if report.is_none() => ServiceUse::Unknown,
        (Some(_), None) => ServiceUse::Waiting,
        (Some(offer), Some(said)) if said.config_id != run(entry, offer).config_id => {
            ServiceUse::Waiting
        }
        (Some(_), Some(said)) => match (said.state, said.problem.clone()) {
            (ServiceState::Starting, _) => ServiceUse::Starting,
            (ServiceState::Running, None) => ServiceUse::Running,
            (ServiceState::Running, Some(problem)) => ServiceUse::Refused { problem },
            (ServiceState::Stopping, _) => ServiceUse::Waiting,
            (ServiceState::Failed, problem) => ServiceUse::Failed {
                problem: problem.unwrap_or_default(),
            },
            (ServiceState::Ended, _) => ServiceUse::Ended,
        },
    };
    let unusable = entry.offer.as_ref().map(|o| o.unusable(&entry.config));
    MemberService {
        name: entry.name.clone(),
        enabled: entry.enabled,
        unusable: unusable.unwrap_or_default(),
        config: entry.config.clone(),
        rules: entry.rules,
        offer: entry.offer.clone(),
        usage,
        restarts: said.map_or(0, |s| s.restarts),
        status: said.map(|s| s.status.clone()).unwrap_or_default(),
    }
}

async fn choose_service(
    State(hub): Shared,
    Path((key, name)): Path<(String, String)>,
    body: Result<Json<ServiceChoice>, JsonRejection>,
) -> Result<StatusCode, Failure> {
    let name: ServiceName = name
        .parse()
        .map_err(|e| Failure::new(StatusCode::NOT_FOUND, e))?;
    let key = read_key(&key)?;
    let ServiceChoice {
        enabled,
        config,
        rules,
    } = read(body)?;
    let mut store = hub.store();
    for other in store.choose_service(&key, &name, enabled, config, rules)? {
        info!(key = %other, service = %name, "off, as only one device can do this");
    }
    info!(%key, service = %name, enabled, "the admin decided about a service");
    Ok(StatusCode::NO_CONTENT)
}

async fn get_settings(State(hub): Shared) -> Result<Json<Settings>, Failure> {
    Ok(Json(hub.store().settings()?))
}

async fn set_settings(
    State(hub): Shared,
    body: Result<Json<Overrides>, JsonRejection>,
) -> Result<StatusCode, Failure> {
    // Unlike reading them directly, this refuses names that don't exist
    let settings = Settings::default().with(&read(body)?);
    let settings = settings.map_err(|e| Failure::new(StatusCode::BAD_REQUEST, e))?;
    hub.store().set_settings(settings.clone())?;
    info!("new settings for all devices");
    debug!(?settings);
    Ok(StatusCode::NO_CONTENT)
}

async fn set_overrides(
    State(hub): Shared,
    Path(key): Path<String>,
    body: Result<Json<Overrides>, JsonRejection>,
) -> Result<StatusCode, Failure> {
    let member = hub.store().set_overrides(&read_key(&key)?, read(body)?)?;
    let differs: Vec<_> = member.overrides.keys().collect();
    info!(name = member.name, ?differs, "new settings for one device");
    Ok(StatusCode::NO_CONTENT)
}

async fn set_direct(
    State(hub): Shared,
    Path((key, other)): Path<(String, String)>,
    body: Result<Json<SetDirect>, JsonRejection>,
) -> Result<StatusCode, Failure> {
    let devices = [read_key(&key)?, read_key(&other)?];
    let SetDirect { direct } = read(body)?;
    let [one, other] = hub.store().set_direct(devices, direct)?;
    info!(
        one = one.name,
        other = other.name,
        ?direct,
        "new choice for a pair"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Doesn't change anything. The web page asks this while someone is editing, so that it
/// doesn't need rules of its own.
async fn check_settings(
    State(hub): Shared,
    body: Result<Json<Draft>, JsonRejection>,
) -> Result<Json<Checked>, Failure> {
    let draft = read(body)?;
    let store = hub.store();
    let (base, before) = match &draft.member {
        None => (Settings::default(), store.settings()?),
        Some(key) => {
            let member = store.member(key)?.ok_or(Refused::NotFound)?;
            (store.settings()?, store.settings_of(&member)?)
        }
    };
    let bad = |e: serde_json::Error| Failure::new(StatusCode::BAD_REQUEST, e);
    let settings = base.with(&draft.values).map_err(bad)?;
    let problems = settings.problems().into_iter();
    let features = settings.features();
    Ok(Json(Checked {
        problems: problems.map(|(name, p)| (name.into(), p)).collect(),
        new_tunnel: features != before.features(),
        features,
    }))
}

async fn list_members(State(hub): Shared) -> Result<Json<Vec<MemberInfo>>, Failure> {
    let store = hub.store();
    let (reports, links, versions) = (hub.reports(), hub.links(), hub.versions());
    let services = store.services()?;
    let network = store.network(&hub.relay_address)?;
    let members = store.members()?.into_iter().map(|(member, last_seen)| {
        let mesh = network.mesh_for(&member.key);
        let mesh = mesh.map_err(|_| Refused::NotFound)?;
        let wanted = store.settings_of(&member)?.id(&mesh);
        let special = mesh.peers.iter().filter(|p| p.direct != Direct::default());
        let report = reports.get(&member.key);
        let services = services.iter().filter(|e| e.member == member.key);
        // Without an offer, only a choice that waits for it matters
        let services = services.filter(|e| e.offer.is_some() || e.enabled);
        Ok(MemberInfo {
            services: services.map(|e| member_service(e, report)).collect(),
            name: member.name,
            ip: member.ip,
            key: member.key,
            joined_at: member.joined_at,
            last_seen,
            version: versions.get(&member.key).cloned(),
            on_relay: hub.relay.is_connected(&member.key),
            overrides: member.overrides,
            direct: special.map(|p| (p.node.key, p.direct)).collect(),
            applied: applied(report, &wanted),
            links: links.get(&member.key).map(|r| r.links.clone()),
            can_route: store.can_route(&member.key)?,
        })
    });
    let members: Result<_, Failure> = members.collect();
    Ok(Json(members?))
}

fn route_info(hub: &Hub, id: RouteId, route: Route) -> RouteInfo {
    let reports = hub.reports();
    let gateway = reports.get(&route.gateway);
    let gateway = gateway.and_then(|r| r.networks.gateway.as_ref());
    let affected = reports.iter().filter(|(key, _)| route.applies_to(key));
    let hidden = affected.filter_map(|(key, report)| {
        let hidden = report.networks.hidden.iter();
        let by: Vec<_> = hidden
            .filter(|h| h.network == route.network)
            .map(|h| h.by)
            .collect();
        (!by.is_empty()).then_some((*key, by))
    });
    RouteInfo {
        id,
        unknown: gateway.is_some_and(|g| g.unknown.contains(&route.network)),
        problem: gateway.and_then(|g| g.problem.clone()),
        hidden: hidden.collect(),
        network: route.network,
        gateway: route.gateway,
        devices: route.devices,
    }
}

fn read_route(body: Result<Json<RouteChoice>, JsonRejection>) -> Result<Route, Failure> {
    let choice = read(body)?;
    Ok(Route {
        network: parse_network(&choice.network)?,
        gateway: choice.gateway,
        devices: choice.devices,
    })
}

async fn list_routes(State(hub): Shared) -> Result<Json<Vec<RouteInfo>>, Failure> {
    let routes = hub.store().routes()?.into_iter();
    let routes = routes.map(|(id, route)| route_info(&hub, id, route));
    Ok(Json(routes.collect()))
}

async fn add_route(
    State(hub): Shared,
    body: Result<Json<RouteChoice>, JsonRejection>,
) -> Result<impl IntoResponse, Failure> {
    let route = read_route(body)?;
    let (id, route) = hub.store().add_route(route)?;
    let (network, gateway) = (route.network, route.gateway);
    info!(id, %network, %gateway, devices = ?route.devices, "new route");
    let location = format!("/v1/routes/{id}");
    let route = Json(route_info(&hub, id, route));
    Ok((StatusCode::CREATED, [(LOCATION, location)], route))
}

async fn change_route(
    State(hub): Shared,
    Path(id): Path<RouteId>,
    body: Result<Json<RouteChoice>, JsonRejection>,
) -> Result<StatusCode, Failure> {
    let route = read_route(body)?;
    let route = hub.store().change_route(id, route)?;
    let (network, gateway) = (route.network, route.gateway);
    info!(id, %network, %gateway, devices = ?route.devices, "changed a route");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_route(State(hub): Shared, Path(id): Path<RouteId>) -> Result<StatusCode, Failure> {
    let route = hub.store().remove_route(id)?;
    info!(id, network = %route.network, gateway = %route.gateway, "removed a route");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrafficQuery {
    /// At most as long as the hub keeps it
    hours: Time,
    /// Whose view, as in addresses. Without it, everyone's.
    member: Option<String>,
}

async fn traffic(
    State(hub): Shared,
    query: Result<Query<TrafficQuery>, QueryRejection>,
) -> Result<Json<History>, Failure> {
    let Query(TrafficQuery { hours, member }) = query.map_err(bad_query)?;
    check_hours(hours)?;
    let member = member.map(|m| read_key(&m)).transpose()?;
    let history = hub.store().history(member.as_ref(), hours, (hub.now)())?;
    Ok(Json(history))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PairsQuery {
    hours: Time,
}

/// Each member has its own view, so most pairs are there twice
async fn traffic_of_pairs(
    State(hub): Shared,
    query: Result<Query<PairsQuery>, QueryRejection>,
) -> Result<Json<Vec<PairTraffic>>, Failure> {
    let Query(PairsQuery { hours }) = query.map_err(bad_query)?;
    check_hours(hours)?;
    Ok(Json(hub.store().pairs(hours, (hub.now)())?))
}

fn bad_query(rejection: QueryRejection) -> Failure {
    Failure::new(StatusCode::BAD_REQUEST, rejection.body_text())
}

fn check_hours(hours: Time) -> Result<(), Failure> {
    if (1..=KEEP_HOURS).contains(&hours) {
        return Ok(());
    }
    let detail = format!("ask for 1 to {KEEP_HOURS} hours");
    Err(Failure::new(StatusCode::BAD_REQUEST, detail))
}

async fn remove_member(State(hub): Shared, Path(key): Path<String>) -> Result<StatusCode, Failure> {
    let member = hub.store().remove(&read_key(&key)?)?;
    hub.forget(&member.key);
    info!(name = member.name, key = %member.key, "removed");
    Ok(StatusCode::NO_CONTENT)
}

async fn list_invites(State(hub): Shared) -> Result<Json<Vec<OpenInvite>>, Failure> {
    Ok(Json(hub.store().invites((hub.now)())?))
}

async fn create_invite(
    State(hub): Shared,
    body: Result<Json<NewInvite>, JsonRejection>,
) -> Result<impl IntoResponse, Failure> {
    let NewInvite { name, hours } = read(body)?;
    let lifetime = match hours {
        None => hub.invite_lifetime,
        Some(hours @ 1..=168) => Time::from(hours) * 3600,
        Some(_) => {
            let detail = "an invite can be used for 1 to 168 hours";
            return Err(Failure::new(StatusCode::BAD_REQUEST, detail));
        }
    };
    let internal = |e| Failure::new(StatusCode::INTERNAL_SERVER_ERROR, e);
    let internal_qr = |e| Failure::new(StatusCode::INTERNAL_SERVER_ERROR, e);
    let secret = InviteSecret::generate().map_err(internal)?;
    let now = (hub.now)();
    let expires_at = now + lifetime;
    let invite = hub.store().invite(&name, &secret, now, expires_at)?;
    info!(name, ip = %invite.ip, id = invite.id, "invited");
    let token = Invite {
        url: hub.url.clone(),
        hub: hub.key.public(),
        secret,
    }
    .to_string();
    let location = format!("/v1/invites/{}", invite.id);
    let created = Json(CreatedInvite {
        invite,
        qr: qr::draw(&token).map_err(internal_qr)?,
        token,
    });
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
            let is_member = store.is_member(key).map_err(|error| {
                error!(%key, %error, "can't tell whether this is a member, so it can't use the relay");
                io::Error::other(error)
            })?;
            if is_member {
                store.seen(*key, (hub.now)());
            }
            Ok(is_member)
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
