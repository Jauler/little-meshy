//! The side of the clipboard's protocol that is called. See [`talk`](super::talk).

use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use meshy_core::config::Node;
use meshy_core::Cause;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tracing::debug;

use super::talk::{
    age, header, nonce, proof, said, text, time, AGE, ANSWER, CLIPBOARD, FROM, HELLO, NONCE, PROOF,
    TEXT,
};
use super::{Copied, Shared};

type Answer = Response<Full<Bytes>>;

/// Why a request isn't carried out. People see the text.
type Refusal = (StatusCode, String);

fn broken(error: impl Into<Cause>) -> Refusal {
    let text = error.into().to_string();
    (StatusCode::INTERNAL_SERVER_ERROR, text)
}

/// The random values of both ends, once they are known
type Nonces = Arc<Mutex<Option<[String; 2]>>>;

pub async fn serve<S>(shared: Shared, stream: S, member: Node)
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let nonces = Nonces::default();
    let service = service_fn(|request| async {
        Ok::<_, Infallible>(answer(&shared, &nonces, request, &member).await)
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        // Also ends connections that wait for another request
        .header_read_timeout(ANSWER)
        .serve_connection(TokioIo::new(stream), service);
    match connection.await {
        Ok(()) => debug!(member = member.name, "disconnected"),
        Err(error) => debug!(member = member.name, %error, "the connection broke"),
    }
}

async fn answer(
    shared: &Shared,
    nonces: &Nonces,
    request: Request<Incoming>,
    member: &Node,
) -> Answer {
    let (method, path) = (request.method().clone(), request.uri().path().to_owned());
    let result = match (&method, path.as_str()) {
        (&Method::POST, HELLO) => hello(shared, nonces, &request, member).await,
        (_, CLIPBOARD) => clipboard(shared, nonces, request, member).await,
        _ => Err((StatusCode::NOT_FOUND, "there is nothing here".into())),
    };
    result.unwrap_or_else(|(status, text)| {
        debug!(%method, path, %status, text, member = member.name, "refused");
        let mut answer = Response::new(Full::from(text));
        *answer.status_mut() = status;
        answer
    })
}

async fn hello(
    shared: &Shared,
    nonces: &Nonces,
    request: &Request<Incoming>,
    member: &Node,
) -> Result<Answer, Refusal> {
    let takes_part = || {
        let all = shared.network.find();
        all.iter().any(|p| p.member.key == member.key)
    };
    if !takes_part() {
        debug!(
            member = member.name,
            "asking the hub whether it takes part now"
        );
        shared.network.refresh().await;
        if !takes_part() {
            let text = "sharing the clipboard isn't turned on for this device";
            return Err((StatusCode::FORBIDDEN, text.into()));
        }
    }
    let caller: Option<String> = header(request.headers(), NONCE);
    let caller = caller.ok_or((StatusCode::BAD_REQUEST, format!("{NONCE} is missing")))?;
    let own = nonce().map_err(broken)?;
    let proof = shared
        .network
        .prove(&member.key, &said(false, &caller, &own));
    let proof = proof.ok_or_else(|| broken("this device isn't in a network any more"))?;
    let mut answer = Response::new(Full::default());
    let headers = answer.headers_mut();
    let value = |text: String| HeaderValue::try_from(text).map_err(broken);
    headers.insert(NONCE, value(own.clone())?);
    headers.insert(PROOF, value(proof.into())?);
    *nonces.lock().unwrap_or_else(PoisonError::into_inner) = Some([caller, own]);
    Ok(answer)
}

async fn clipboard(
    shared: &Shared,
    nonces: &Nonces,
    request: Request<Incoming>,
    member: &Node,
) -> Result<Answer, Refusal> {
    let known = nonces
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let is_proven = known
        .zip(proof(request.headers()))
        .is_some_and(|([caller, own], proof)| {
            let said = said(true, &caller, &own);
            shared.network.is_proven(&member.key, &said, &proof)
        });
    if !is_proven {
        let text = "only little-meshy itself can use this";
        return Err((StatusCode::UNAUTHORIZED, text.into()));
    }
    let mut answer = Response::new(Full::default());
    *answer.status_mut() = StatusCode::NO_CONTENT;
    match *request.method() {
        Method::PUT if !shared.receives => {
            let text = "this device doesn't receive copies automatically";
            Err((StatusCode::FORBIDDEN, text.into()))
        }
        Method::PUT => {
            let (head, body) = request.into_parts();
            let text = timeout(ANSWER, text(&head.headers, body)).await;
            let text = text.map_err(broken)??;
            let at = time(&head.headers);
            let at = at.ok_or((StatusCode::BAD_REQUEST, "its age is missing".into()))?;
            shared.board.put(Copied {
                text: text.into(),
                at,
                from: member.clone(),
            });
            Ok(answer)
        }
        Method::GET => {
            let newest = shared.board.newest();
            debug!(
                member = member.name,
                ?newest,
                "somebody asks for the newest"
            );
            if let Some(newest) = newest {
                let from = HeaderValue::try_from(newest.from.key.to_url());
                *answer.status_mut() = StatusCode::OK;
                let headers = answer.headers_mut();
                headers.insert(CONTENT_TYPE, HeaderValue::from_static(TEXT));
                headers.insert(AGE, age(&newest));
                headers.insert(FROM, from.map_err(broken)?);
                *answer.body_mut() = Full::from(Bytes::copy_from_slice(newest.text.as_bytes()));
            }
            Ok(answer)
        }
        _ => Err((
            StatusCode::METHOD_NOT_ALLOWED,
            "that's not possible here".into(),
        )),
    }
}
