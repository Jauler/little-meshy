use std::sync::Mutex;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Router;
use meshy_core::config::Mesh;
use meshy_core::settings::Settings;
use tokio::net::TcpListener;

use super::*;
use crate::state::tests::membership;

/// What a hub received, and what it answers with next
#[derive(Default)]
struct Server {
    requests: Vec<String>,
    answers: Vec<Response>,
}
type Shared = Arc<Mutex<Server>>;

async fn answer(
    State(server): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> Response {
    let header = |name: &str| headers.get(name).map_or("", |h| h.to_str().unwrap());
    // The hub shows it on its page
    let agent = format!("meshy/{}", env!("CARGO_PKG_VERSION"));
    assert_eq!(header("user-agent"), agent);
    let kind = header("authorization").split_whitespace().next();
    let line = format!(
        "{method} {uri} {} {}",
        kind.unwrap_or("-"),
        header("if-none-match")
    );
    let mut server = server.lock().unwrap();
    server.requests.push(format!("{}{body}", line.trim_end()));
    server.answers.remove(0)
}

async fn serve(answers: Vec<Response>) -> (Shared, String) {
    let server = Arc::new(Mutex::new(Server {
        requests: vec![],
        answers,
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(answer).with_state(server.clone());
    tokio::spawn(async { axum::serve(listener, router).await });
    (server, url)
}

fn key() -> SecretKey {
    "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI="
        .parse()
        .unwrap()
}

fn node() -> Node {
    Node {
        name: "phone".into(),
        ip: [100, 64, 1, 1].into(),
        key: key().public(),
    }
}

fn current() -> Current {
    Current {
        mesh: Mesh {
            node: node(),
            peers: vec![],
            relays: vec![],
            gateway_to: vec![],
        },
        settings: Settings::default(),
        settings_id: "s1".into(),
        services: vec![],
        run: vec![],
        offers_id: None,
    }
}

fn json(status: u16, value: &impl Serialize) -> Response {
    let status = StatusCode::from_u16(status).unwrap();
    let body = serde_json::to_string(value).unwrap();
    (status, [("etag", "\"v1\"")], body).into_response()
}

fn problem(status: u16, detail: &str) -> Response {
    let problem = Problem {
        status,
        title: "Problem".into(),
        detail: detail.into(),
    };
    json(status, &problem)
}

fn empty(status: u16) -> Response {
    StatusCode::from_u16(status).unwrap().into_response()
}

fn invite(url: &str) -> Invite {
    Invite {
        url: url.into(),
        hub: membership(url).hub,
        secret: meshy_core::hub::InviteSecret::generate().unwrap(),
    }
}

#[tokio::test]
async fn a_member_asks_reports_and_leaves() {
    let answers = vec![
        json(200, &current()),
        empty(204),
        empty(204),
        empty(204),
        empty(304),
        empty(204),
    ];
    let (server, url) = serve(answers).await;
    let mut hub = HttpHub::new(&membership(&url), &key()).unwrap();
    let expected = Answer::Changed {
        current: Box::new(current()),
        etag: Some("\"v1\"".into()),
    };
    assert_eq!(hub.network(None).await, Ok(expected));
    let traffic = Traffic {
        run: 5,
        peers: vec![],
    };
    hub.offers(&Offers::new(vec![])).await.unwrap();
    hub.traffic(&traffic).await.unwrap();
    assert!(
        hub.sender.is_some(),
        "the next request needs no new connection"
    );
    let report = Report {
        settings: "s1".into(),
        problem: None,
        services: vec![],
        networks: Default::default(),
    };
    hub.report(&report).await.unwrap();
    assert_eq!(hub.network(Some("\"v1\"")).await, Ok(Answer::Unchanged));
    hub.leave().await.unwrap();
    let own = format!("/v1/members/{}", key().public().to_url());
    assert_eq!(
        server.lock().unwrap().requests,
        [
            "GET /v1/network Bearer".to_owned(),
            format!(
                "PUT {own}/services Bearer{{\"id\":\"{}\",\"services\":[]}}",
                Offers::new(vec![]).id
            ),
            format!("PUT {own}/traffic Bearer{{\"run\":5,\"peers\":[]}}"),
            format!(
                "PUT {own}/report Bearer{{\"settings\":\"s1\",\"problem\":null,\"services\":[],\
                 \"networks\":{{\"hidden\":[],\"gateway\":null}}}}"
            ),
            "GET /v1/network Bearer \"v1\"".into(),
            format!("DELETE {own} Bearer"),
        ]
    );
}

#[tokio::test]
async fn errors_say_what_went_wrong() {
    let html = (StatusCode::BAD_GATEWAY, "<html>").into_response();
    let nonsense = (StatusCode::OK, "{}").into_response();
    let huge = (StatusCode::OK, vec![b' '; MAX_ANSWER + 1]).into_response();
    let answers = vec![problem(500, "no space"), html, nonsense, huge, empty(401)];
    let (_server, url) = serve(answers).await;
    let mut hub = HttpHub::new(&membership(&url), &key()).unwrap();
    for expected in ["no space", "502", "can't understand", "limit"] {
        let error = hub.network(None).await.unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
    assert_eq!(hub.network(None).await, Err(HubError::NotMember));

    let gone = HttpHub::new(&membership("http://127.0.0.1:1"), &key());
    let error = gone.unwrap().network(None).await.unwrap_err();
    assert!(error.to_string().contains("can't reach the hub"), "{error}");
    for bad in ["ftp://hub", "nothing", "https://"] {
        assert!(HttpHub::new(&membership(bad), &key()).is_err(), "{bad}");
    }
}

#[derive(Default)]
struct Counting {
    sockets: Mutex<usize>,
    looked_up: Mutex<Vec<String>>,
}

impl Outside for Counting {
    fn keep_out(&self, _: BorrowedFd<'_>) {
        *self.sockets.lock().unwrap() += 1;
    }
    fn look_up(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        self.looked_up.lock().unwrap().push(host.into());
        Ok(vec![[127, 0, 0, 1].into()])
    }
}

#[tokio::test]
async fn the_hub_is_looked_up_outside_of_the_tunnel() {
    let (_server, url) = serve(vec![empty(304), empty(304)]).await;
    let by_name = url.replace("127.0.0.1", "hub.invalid");
    for (url, expected) in [(url, vec![]), (by_name, vec!["hub.invalid"])] {
        let outside = Arc::new(Counting::default());
        let hub = HttpHub::new(&membership(&url), &key()).unwrap();
        hub.outside(Some(outside.clone()))
            .network(None)
            .await
            .unwrap();
        assert_eq!(*outside.looked_up.lock().unwrap(), expected);
        assert_eq!(*outside.sockets.lock().unwrap(), 1);
    }
}

#[tokio::test]
async fn every_connection_is_kept_out_of_the_tunnel() {
    let (_server, url) = serve(vec![empty(304), empty(204), empty(304)]).await;
    let outside = Arc::new(Counting::default());
    let hub = HttpHub::new(&membership(&url), &key()).unwrap();
    let mut hub = hub.outside(Some(outside.clone()));
    hub.network(None).await.unwrap();
    // Uses the same connection, and closes it
    let report = Report {
        settings: "1".into(),
        problem: None,
        services: vec![],
        networks: Default::default(),
    };
    hub.report(&report).await.unwrap();
    assert_eq!(*outside.sockets.lock().unwrap(), 1);
    hub.network(None).await.unwrap();
    assert_eq!(*outside.sockets.lock().unwrap(), 2);
}

#[tokio::test]
async fn joining_again_after_a_lost_answer_works() {
    let used = || problem(409, "a member already");
    let answers = vec![
        json(201, &node()),
        used(),
        json(200, &current()),
        problem(403, "expired"),
        empty(401),
    ];
    let (server, url) = serve(answers).await;
    for _ in 0..2 {
        let joined = join(invite(&url), &key()).await.unwrap();
        assert_eq!(joined, (membership(&url), node()));
    }
    let error = join(invite(&url), &key()).await.unwrap_err();
    assert_eq!(error.to_string(), "expired");
    let requests = &server.lock().unwrap().requests;
    assert!(requests[0].starts_with("POST /v1/members -{\"secret\""));
}
