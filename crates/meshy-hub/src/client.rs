//! Talks to the admin interface of a running hub.

use std::path::Path;

use axum::http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1::handshake;
use hyper_util::rt::TokioIo;
use meshy_core::hub::Problem;
use meshy_core::Cause;
use serde::Serialize;
use tokio::net::UnixStream;

/// Returns the body, or the hub's explanation of what went wrong
pub async fn request<T: Serialize>(
    socket: &Path,
    method: Method,
    path: &str,
    body: Option<&T>,
) -> Result<Bytes, Cause> {
    let stream = UnixStream::connect(socket).await.map_err(|e| {
        let socket = socket.display();
        format!("can't reach the hub on {socket}, is it running? {e}")
    })?;
    let (mut sender, connection) = handshake(TokioIo::new(stream)).await?;
    // Ends with the sender
    tokio::spawn(connection);

    let mut request = Request::builder().method(method).uri(path);
    request = request.header("host", "hub");
    let body = match body {
        Some(body) => {
            request = request.header("content-type", "application/json");
            serde_json::to_vec(body)?
        }
        None => vec![],
    };
    let response = sender.send_request(request.body(Full::<Bytes>::new(body.into()))?);
    let response = response.await?;
    let status = response.status();
    let body = response.into_body().collect().await?.to_bytes();
    if status.is_success() {
        return Ok(body);
    }
    Err(match serde_json::from_slice::<Problem>(&body) {
        Ok(problem) => problem.detail.into(),
        Err(_) => format!("the hub answered with {status}").into(),
    })
}
