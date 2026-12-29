//! The web page for the admin, and the admin interface under the same address.
//!
//! The hub doesn't know users. nginx asks for a password and passes on what is left, so
//! this must only be reachable through it.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request};
use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::http::header::{ETAG, IF_NONE_MATCH, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::Router;
use meshy_core::config::MESH_NET;
use tracing::warn;

use crate::api::{admin_routes, finish, Failure, Hub};

/// Built by `./dev web` before the hub, see `build.rs`
macro_rules! file {
    ($name:literal, $kind:literal) => {
        (
            $name,
            $kind,
            include_bytes!(concat!(env!("WEB"), "/", $name)),
        )
    };
}
type File = (&'static str, &'static str, &'static [u8]);
const PAGE: File = file!("index.html", "text/html; charset=utf-8");
const FILES: [File; 4] = [
    file!("app.js", "text/javascript; charset=utf-8"),
    file!("app.css", "text/css; charset=utf-8"),
    file!("geist.woff2", "font/woff2"),
    file!("geist-mono.woff2", "font/woff2"),
];

/// Only what the page itself brings, and nothing may show it in a frame
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    font-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; \
    form-action 'none'; frame-ancestors 'none'";

pub fn web(hub: Arc<Hub>) -> Router {
    let mut router = admin_routes("/admin")
        .route("/admin", get(|| async { Redirect::permanent("/admin/") }))
        .route("/admin/", serve(PAGE));
    for file in FILES {
        router = router.route(&format!("/admin/{}", file.0), serve(file));
    }
    finish(router, "web", hub).layer(middleware::from_fn(protect))
}

fn serve((_, kind, content): File) -> axum::routing::MethodRouter<Arc<Hub>> {
    // Changes with every version of the page
    let tag = HeaderValue::from_static(concat!("\"", env!("WEB_VERSION"), "\""));
    get(move |headers: HeaderMap| async move {
        let caching = [(ETAG, tag.clone())];
        let current = [(CACHE_CONTROL, HeaderValue::from_static("no-cache"))];
        // nginx marks it as weak when it compresses the answer
        let known = headers.get(IF_NONE_MATCH).and_then(|h| h.to_str().ok());
        let known = known.map(|k| k.trim_start_matches("W/"));
        if known.is_some_and(|k| k.as_bytes() == tag.as_bytes()) {
            return (StatusCode::NOT_MODIFIED, caching, current).into_response();
        }
        (caching, current, [(CONTENT_TYPE, kind)], content).into_response()
    })
}

/// The STUN tunnels end on this machine too, so members could come here without nginx and
/// its password. WireGuard makes sure that they can only use their mesh addresses.
pub async fn not_for_members(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    match peer.ip().to_canonical() {
        IpAddr::V4(ip) if MESH_NET.contains(&ip) => {
            warn!(%peer, "a member tried to open the web page through its tunnel");
            StatusCode::FORBIDDEN.into_response()
        }
        _ => next.run(request).await,
    }
}

/// Browsers send the password for nginx along with requests that other websites cause.
/// They can't add a header to those without asking us first, which we never allow.
async fn protect(request: Request, next: Next) -> Response {
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    let mut response = if reads || request.headers().contains_key("x-meshy") {
        next.run(request).await
    } else {
        let detail = "changes need the header X-Meshy, so that other websites can't make them";
        Failure::new(StatusCode::FORBIDDEN, detail).into_response()
    };
    let headers = response.headers_mut();
    for (name, value) in [
        (CONTENT_SECURITY_POLICY, POLICY),
        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}
