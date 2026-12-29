use super::*;
use crate::files::tests::Folder;
use crate::relay::tests::Device;
use axum::body::{to_bytes, Body};
use axum::http::Method;
use meshy_core::config::Mesh;
use meshy_core::hub::authorization;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tower::ServiceExt;

const URL: &str = "https://mesh.example.com";

struct TestHub {
    hub: Arc<Hub>,
    folder: Folder,
}

struct Answer {
    status: u16,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap()
    }

    /// Checks that it's a complete problem
    fn failed(&self, status: u16) {
        assert_eq!(self.status, status);
        assert_eq!(self.headers[CONTENT_TYPE], "application/problem+json");
        let problem: Problem = self.json();
        assert_eq!(problem.status, status);
        assert!(!problem.title.is_empty() && !problem.detail.is_empty());
    }
}

async fn send(
    router: Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Answer {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = match body {
        Some(json) => {
            request = request.header(CONTENT_TYPE, "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let response = router.oneshot(request.body(body).unwrap()).await.unwrap();
    Answer {
        status: response.status().as_u16(),
        headers: response.headers().clone(),
        body: to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    }
}

impl TestHub {
    fn new() -> Self {
        let folder = Folder::new();
        let relay_address = config::Relay {
            host: "mesh.example.com".into(),
            ip: [192, 0, 2, 1].into(),
            port: 443,
            tls: true,
        };
        let hub = Arc::new(Hub {
            key: SecretKey::generate().unwrap(),
            url: URL.into(),
            relay_address,
            relay: Relay::default(),
            invite_lifetime: 3600,
            store: Mutex::new(Store::open(&folder.0.join("state.json")).unwrap()),
            now: || 1000,
        });
        Self { hub, folder }
    }

    async fn admin(&self, method: Method, path: &str, body: Option<Value>) -> Answer {
        send(admin(self.hub.clone()), method, path, &[], body).await
    }

    async fn device(&self, method: Method, path: &str, key: Option<&SecretKey>) -> Answer {
        let header = key.map(|k| authorization(k, &self.hub.key.public()).unwrap());
        let headers = header.as_ref().map(|h| ("authorization", h.as_str()));
        let headers = headers.as_slice();
        send(devices(self.hub.clone()), method, path, headers, None).await
    }

    async fn invite(&self, name: &str) -> Invite {
        let body = Some(json!({ "name": name }));
        let answer = self.admin(Method::POST, "/v1/invites", body).await;
        assert_eq!(answer.status, 201);
        answer.json::<CreatedInvite>().token.parse().unwrap()
    }

    async fn post_join(&self, join: &Join) -> Answer {
        let body = Some(serde_json::to_value(join).unwrap());
        let router = devices(self.hub.clone());
        send(router, Method::POST, "/v1/members", &[], body).await
    }

    /// Joins a device and returns its key
    async fn member(&self, name: &str) -> SecretKey {
        let key = SecretKey::generate().unwrap();
        let join = Join::new(&self.invite(name).await, &key).unwrap();
        assert_eq!(self.post_join(&join).await.status, 201);
        key
    }
}

fn path(key: &SecretKey) -> String {
    format!("/v1/members/{}", key.public().to_url())
}

#[tokio::test]
async fn a_device_joins_and_sees_the_network() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    let key = SecretKey::generate().unwrap();
    let join = Join::new(&test.invite("laptop").await, &key).unwrap();
    let answer = test.post_join(&join).await;
    assert_eq!(answer.status, 201);
    assert_eq!(answer.headers[LOCATION], path(&key).as_str());
    let node: Node = answer.json();
    assert_eq!((node.name.as_str(), node.key), ("laptop", key.public()));

    let answer = test.device(Method::GET, "/v1/network", Some(&key)).await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.headers[CONTENT_TYPE], "application/json");
    let mesh: Mesh = answer.json();
    assert_eq!(mesh.node, node);
    assert_eq!(mesh.peers.len(), 1);
    assert_eq!(mesh.peers[0].key, phone.public());
    assert_eq!(mesh.relays, std::slice::from_ref(&test.hub.relay_address));
}

#[tokio::test]
async fn an_unchanged_network_is_not_sent_again() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    let get = |tag: String| {
        let router = devices(test.hub.clone());
        let auth = authorization(&phone, &test.hub.key.public()).unwrap();
        async move {
            let headers = [("authorization", auth.as_str()), ("if-none-match", &tag)];
            send(router, Method::GET, "/v1/network", &headers, None).await
        }
    };
    let first = get("\"old\"".into()).await;
    assert_eq!(first.status, 200);
    let tag = first.headers[ETAG].to_str().unwrap().to_owned();
    for known in [tag.clone(), format!("\"old\", W/{tag}")] {
        let answer = get(known).await;
        assert_eq!((answer.status, answer.body.len()), (304, 0));
        assert_eq!(answer.headers[ETAG], tag.as_str());
    }
    test.member("laptop").await;
    assert_eq!(get(tag).await.status, 200);
}

#[tokio::test]
async fn only_members_get_in() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    let stranger = SecretKey::generate().unwrap();
    for key in [None, Some(&stranger)] {
        for (method, path) in [
            (Method::GET, "/v1/network".to_owned()),
            (Method::DELETE, path(&phone)),
            (Method::DELETE, path(&stranger)),
        ] {
            let answer = test.device(method, &path, key).await;
            answer.failed(401);
            assert_eq!(answer.headers[WWW_AUTHENTICATE], "Bearer");
        }
    }
    // The answer doesn't tell whether a key belongs to a member
    let unknown = test.device(Method::GET, "/v1/network", Some(&stranger));
    let unknown = unknown.await.body;
    let (router, url) = (devices(test.hub.clone()), phone.public().to_url());
    let header = authorization(&stranger, &test.hub.key.public()).unwrap();
    let (_, token) = header.split_once('.').unwrap();
    let forged = format!("Bearer {url}.{token}");
    let headers = [("authorization", forged.as_str())];
    let forged = send(router, Method::GET, "/v1/network", &headers, None).await;
    forged.failed(401);
    assert_eq!(forged.body, unknown);
}

#[tokio::test]
async fn a_member_can_only_remove_itself() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    let laptop = test.member("laptop").await;
    let answer = test
        .device(Method::DELETE, &path(&laptop), Some(&phone))
        .await;
    answer.failed(403);
    let answer = test.device(Method::DELETE, "/v1/members/x", Some(&phone));
    answer.await.failed(400);

    let answer = test
        .device(Method::DELETE, &path(&phone), Some(&phone))
        .await;
    assert_eq!(answer.status, 204);
    let answer = test.device(Method::GET, "/v1/network", Some(&phone)).await;
    answer.failed(401);
    let answer = test.device(Method::GET, "/v1/network", Some(&laptop)).await;
    assert!(answer.json::<Mesh>().peers.is_empty());
}

#[tokio::test]
async fn joining_needs_an_invite_and_the_private_key() {
    let test = TestHub::new();
    let invite = test.invite("phone").await;
    let key = SecretKey::generate().unwrap();
    let join = Join::new(&invite, &key).unwrap();

    // With someone else's public key. The invite still works afterwards.
    let mut stolen = join.clone();
    stolen.key = SecretKey::generate().unwrap().public();
    test.post_join(&stolen).await.failed(403);
    let mut unknown = invite.clone();
    unknown.secret = InviteSecret::generate().unwrap();
    let unknown = Join::new(&unknown, &key).unwrap();
    test.post_join(&unknown).await.failed(403);
    assert_eq!(test.post_join(&join).await.status, 201);

    // Sent again because the answer got lost, and by another device
    test.post_join(&join).await.failed(409);
    let other = Join::new(&invite, &SecretKey::generate().unwrap()).unwrap();
    test.post_join(&other).await.failed(410);
}

#[tokio::test]
async fn requests_that_make_no_sense_are_refused() {
    let test = TestHub::new();
    let router = || devices(test.hub.clone());
    for body in [None, Some(json!({})), Some(json!({"secret": "x"}))] {
        let answer = send(router(), Method::POST, "/v1/members", &[], body).await;
        answer.failed(400);
    }
    let long = Some(json!({ "secret": "x".repeat(MAX_REQUEST) }));
    let answer = send(router(), Method::POST, "/v1/members", &[], long).await;
    answer.failed(400);
    test.device(Method::GET, "/hello", None).await.failed(404);
    test.device(Method::PUT, "/v1/network", None)
        .await
        .failed(405);
}

#[tokio::test]
async fn devices_cannot_reach_the_admin_interface() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    for path in ["/v1/invites", "/v1/invites/x"] {
        let answer = test.device(Method::GET, path, Some(&phone)).await;
        answer.failed(404);
    }
    let answer = test.device(Method::GET, "/v1/members", Some(&phone)).await;
    answer.failed(405);
}

#[tokio::test]
async fn the_admin_sees_and_removes_members() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    let list = || test.admin(Method::GET, "/v1/members", None);
    let members: Vec<MemberInfo> = list().await.json();
    assert_eq!(members[0].name, "phone");
    assert_eq!((members[0].joined_at, members[0].last_seen), (1000, None));
    test.device(Method::GET, "/v1/network", Some(&phone)).await;
    let members: Vec<MemberInfo> = list().await.json();
    assert_eq!(members[0].last_seen, Some(1000));

    let answer = test.admin(Method::DELETE, &path(&phone), None).await;
    assert_eq!(answer.status, 204);
    let answer = test.admin(Method::DELETE, &path(&phone), None).await;
    answer.failed(404);
    let answer = test.device(Method::GET, "/v1/network", Some(&phone)).await;
    answer.failed(401);
}

#[tokio::test]
async fn the_admin_manages_invites() {
    let test = TestHub::new();
    let invite = test.invite("phone").await;
    assert_eq!(
        (invite.url.as_str(), invite.hub),
        (URL, test.hub.key.public())
    );
    for (name, status) in [("phone", 409), ("My Phone", 400)] {
        let body = Some(json!({ "name": name }));
        let answer = test.admin(Method::POST, "/v1/invites", body).await;
        answer.failed(status);
    }
    let list = test.admin(Method::GET, "/v1/invites", None).await;
    let secret = String::from(invite.secret.clone());
    assert!(!String::from_utf8_lossy(&list.body).contains(&secret));
    let list: Vec<OpenInvite> = list.json();
    assert_eq!((list[0].name.as_str(), list[0].expires_at), ("phone", 4600));

    let path = format!("/v1/invites/{}", list[0].id);
    let answer = test.admin(Method::DELETE, &path, None).await;
    assert_eq!(answer.status, 204);
    test.admin(Method::DELETE, &path, None).await.failed(404);
    let join = Join::new(&invite, &SecretKey::generate().unwrap()).unwrap();
    test.post_join(&join).await.failed(410);
}

#[tokio::test]
async fn storage_problems_stay_inside() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    std::fs::remove_dir_all(&test.folder.0).unwrap();
    std::fs::write(&test.folder.0, "").unwrap();
    let answer = test.admin(Method::DELETE, &path(&phone), None).await;
    std::fs::remove_file(&test.folder.0).unwrap();
    answer.failed(500);
    assert!(answer.json::<Problem>().detail.contains("see its log"));
}

/// Asks for a relay connection through a real socket, as upgrades need that. Not TCP,
/// because `./dev test` runs without a network.
async fn open_relay(test: &TestHub) -> UnixStream {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let path = test.folder.0.join(format!("relay{number}"));
    let listener = UnixListener::bind(&path).unwrap();
    let router = devices(test.hub.clone());
    tokio::spawn(async { axum::serve(listener, router).await });
    let mut stream = UnixStream::connect(&path).await.unwrap();
    let request = "GET /derp HTTP/1.1\r\nHost: a\r\nConnection: Upgrade\r\n\
        Upgrade: WebSocket\r\n\r\n";
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = vec![];
    while !answer.ends_with(b"\r\n\r\n") {
        answer.push(stream.read_u8().await.unwrap());
    }
    assert!(answer.starts_with(b"HTTP/1.1 101 "));
    stream
}

#[tokio::test]
async fn members_use_the_relay_until_they_are_removed() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    let laptop = test.member("laptop").await;
    let mut at_phone = Device::connect(open_relay(&test).await, &phone).await;
    let at_phone = at_phone.as_mut().unwrap();
    let mut at_laptop = Device::connect(open_relay(&test).await, &laptop).await;
    let at_laptop = at_laptop.as_mut().unwrap();
    at_phone.send(&laptop.public(), b"hello").await;
    let hello = (phone.public(), b"hello".to_vec());
    assert_eq!(at_laptop.receive().await, hello);

    let list = test.admin(Method::GET, "/v1/members", None).await;
    let list: Vec<MemberInfo> = list.json();
    assert!(list.iter().all(|m| m.on_relay && m.last_seen == Some(1000)));

    test.admin(Method::DELETE, &path(&phone), None).await;
    assert!(at_phone.is_closed().await);
    let again = Device::connect(open_relay(&test).await, &phone).await;
    assert!(again.is_err());
    test.device(Method::DELETE, &path(&laptop), Some(&laptop))
        .await;
    assert!(at_laptop.is_closed().await);
}

#[tokio::test]
async fn the_relay_needs_an_upgrade() {
    let test = TestHub::new();
    test.device(Method::GET, "/derp", None).await.failed(400);
}

#[test]
fn devices_choose_how_often_the_relay_wakes_them() {
    for (header, seconds) in [
        ("tcp=15, derp=600", 600),
        ("derp=1", 15),
        ("derp=99999", 1800),
        ("tcp=600", 60),
        ("derp=x", 60),
    ] {
        let headers =
            HeaderMap::from_iter([("keep-alive".parse().unwrap(), header.parse().unwrap())]);
        assert_eq!(relay_keepalive(&headers).as_secs(), seconds, "{header}");
    }
    assert_eq!(relay_keepalive(&HeaderMap::new()).as_secs(), 60);
}
