use super::*;
use crate::files::tests::Folder;
use crate::relay::tests::Device;
use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::Method;
use meshy_core::hub::authorization;
use meshy_core::services::{Restart, RuleChoice, Rules};
use meshy_core::status::Link;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::net::SocketAddr;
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
            stun: None,
        };
        let hub = Arc::new(Hub {
            key: SecretKey::generate().unwrap(),
            url: URL.into(),
            relay_address,
            relay: Relay::default(),
            invite_lifetime: 3600,
            store: Mutex::new(Store::open(&folder.0.join("hub.db")).unwrap()),
            reports: Mutex::default(),
            links: Mutex::default(),
            versions: Mutex::default(),
            members_changed: Notify::default(),
            now: || 1000,
            started_at: 500,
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

    async fn put(&self, key: &SecretKey, path: &str, body: Value) -> Answer {
        let auth = authorization(key, &self.hub.key.public()).unwrap();
        let headers = [("authorization", auth.as_str())];
        let router = devices(self.hub.clone());
        send(router, Method::PUT, path, &headers, Some(body)).await
    }

    async fn current(&self, key: &SecretKey) -> Current {
        let answer = self.device(Method::GET, "/v1/network", Some(key)).await;
        answer.json()
    }

    async fn members(&self) -> Vec<MemberInfo> {
        self.admin(Method::GET, "/v1/members", None).await.json()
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
    let mesh = answer.json::<Current>().mesh;
    assert_eq!(mesh.node, node);
    assert_eq!(mesh.peers.len(), 1);
    assert_eq!(mesh.peers[0].node.key, phone.public());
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
    assert!(answer.json::<Current>().mesh.peers.is_empty());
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

/// With 401, devices would say that they aren't members any more
#[tokio::test]
async fn a_member_is_not_turned_away_because_of_storage_problems() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    let network = || test.device(Method::GET, "/v1/network", Some(&phone));
    assert_eq!(network().await.status, 200);
    let db = rusqlite::Connection::open(test.folder.0.join("hub.db")).unwrap();
    db.execute("UPDATE members SET ip = 'x'", []).unwrap();
    network().await.failed(500);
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

#[tokio::test]
async fn members_get_their_settings_and_report_back() {
    let test = TestHub::new();
    let (phone, laptop) = (test.member("phone").await, test.member("laptop").await);
    let all = json!({"poll_minutes": 15});
    let answer = test.admin(Method::PUT, "/v1/settings", Some(all)).await;
    assert_eq!(answer.status, 204);
    let own = format!("{}/settings", path(&phone));
    let values = json!({"multicast": true});
    let answer = test.admin(Method::PUT, &own, Some(values)).await;
    assert_eq!(answer.status, 204);

    let settings = |key| {
        let answer = test.device(Method::GET, "/v1/network", Some(key));
        async {
            let current = answer.await.json::<Current>();
            assert_eq!(current.settings_id, current.settings.id(&current.mesh));
            current
        }
    };
    let Current {
        settings: of_phone,
        settings_id: id,
        ..
    } = settings(&phone).await;
    assert_eq!(of_phone.poll_minutes, 15);
    assert_eq!(of_phone.features()["multicast"], true);
    let of_laptop = settings(&laptop).await.settings;
    assert_eq!(of_laptop.features()["multicast"], false);

    let applied = || async {
        let list = test.admin(Method::GET, "/v1/members", None).await;
        let list: Vec<MemberInfo> = list.json();
        assert_eq!(list[0].overrides["multicast"], true);
        list[0].applied.clone()
    };
    let report = |whose: &SecretKey, id: &str, problem: Option<&str>| {
        let auth = authorization(&phone, &test.hub.key.public()).unwrap();
        let (router, path) = (devices(test.hub.clone()), format!("{}/report", path(whose)));
        let body = Some(json!({"settings": id, "problem": problem}));
        async move {
            let headers = [("authorization", auth.as_str())];
            send(router, Method::PUT, &path, &headers, body).await
        }
    };
    assert_eq!(applied().await, SettingsUse::Unknown);
    for (id, problem, expected) in [
        ("older", None, SettingsUse::Waiting),
        (&*id, None, SettingsUse::Applied),
        (
            &*id,
            Some("no"),
            SettingsUse::Refused {
                problem: "no".into(),
            },
        ),
    ] {
        assert_eq!(report(&phone, id, problem).await.status, 204);
        assert_eq!(applied().await, expected);
    }
    report(&laptop, &id, None).await.failed(403);
    test.admin(Method::DELETE, &path(&phone), None).await;
    assert!(test.hub.reports().is_empty());
}

#[tokio::test]
async fn a_choice_for_a_pair_reaches_both_devices() {
    let test = TestHub::new();
    let keys = [
        test.member("phone").await,
        test.member("laptop").await,
        test.member("nas").await,
    ];
    let [phone, laptop, nas] = &keys;
    let set = |one: &SecretKey, other: PublicKey, direct: &str| {
        let path = format!("{}/direct/{}", path(one), other.to_url());
        let (test, body) = (&test, Some(json!({ "direct": direct })));
        async move { test.admin(Method::PUT, &path, body).await }
    };
    let current = |key| {
        let answer = test.device(Method::GET, "/v1/network", Some(key));
        async { answer.await.json::<Current>() }
    };
    let before = [current(phone).await, current(laptop).await];
    let of_nas = current(nas).await;

    assert_eq!(set(laptop, phone.public(), "always").await.status, 204);
    for (own, other, before) in [(phone, laptop, &before[0]), (laptop, phone, &before[1])] {
        let now = current(own).await;
        assert_ne!(now.settings_id, before.settings_id);
        assert_eq!(now.settings, before.settings);
        for peer in now.mesh.peers {
            let is_other = peer.node.key == other.public();
            let expected = if is_other {
                Direct::Always
            } else {
                Direct::Busy
            };
            assert_eq!(peer.direct, expected);
        }
    }
    assert_eq!(current(nas).await, of_nas);

    let list = || async {
        let list = test.admin(Method::GET, "/v1/members", None).await;
        list.json::<Vec<MemberInfo>>()
    };
    let members = list().await;
    assert_eq!(
        members[0].direct,
        [(laptop.public(), Direct::Always)].into()
    );
    assert_eq!(members[1].direct, [(phone.public(), Direct::Always)].into());
    assert!(members[2].direct.is_empty());

    // The one before isn't enough any more
    for (current, expected) in [
        (&before[0], SettingsUse::Waiting),
        (&current(phone).await, SettingsUse::Applied),
    ] {
        let report = Report {
            settings: current.settings_id.clone(),
            problem: None,
            services: vec![],
            networks: Default::default(),
        };
        test.hub.reports().insert(phone.public(), report);
        assert_eq!(list().await[0].applied, expected);
    }

    assert_eq!(set(phone, laptop.public(), "busy").await.status, 204);
    assert_eq!(current(phone).await, before[0]);
    set(phone, phone.public(), "always").await.failed(400);
    set(phone, laptop.public(), "often").await.failed(400);
    set(phone, [9; 32].into(), "always").await.failed(404);
}

#[tokio::test]
async fn a_route_reaches_its_devices_and_its_gateway() {
    let test = TestHub::new();
    let keys = [
        test.member("phone").await,
        test.member("home").await,
        test.member("tv").await,
    ];
    let [phone, home, tv] = &keys;
    let report = |key: &SecretKey, networks: Value| {
        let body = json!({"settings": "", "problem": null, "networks": networks});
        let (path, key) = (format!("{}/report", path(key)), key.clone());
        let test = &test;
        async move { assert_eq!(test.put(&key, &path, body).await.status, 204) }
    };
    let choice = |devices: Value| json!({"network": "192.168.1.9/24", "gateway": home.public(), "devices": devices});
    let add = |body| test.admin(Method::POST, "/v1/routes", Some(body));

    // It hasn't said that it can
    add(choice(json!(null))).await.failed(409);
    let can = json!({"hidden": [], "gateway": {"unknown": [], "problem": null}});
    report(home, can.clone()).await;
    assert!(test.members().await[1].can_route);
    let before = test.current(phone).await;
    let of_tv = test.current(tv).await;

    let answer = add(choice(json!([phone.public()]))).await;
    assert_eq!(answer.status, 201);
    let route: RouteInfo = answer.json();
    let at = format!("/v1/routes/{}", route.id);
    assert_eq!(answer.headers[LOCATION], at.as_str());
    let network: Ipv4Net = "192.168.1.0/24".parse().unwrap();
    assert_eq!(route.network, network);
    assert_eq!(route.devices, Some(vec![phone.public()]));

    let of_phone = test.current(phone).await;
    assert_eq!(of_phone.mesh.peers[0].networks, [network]);
    assert_ne!(of_phone.settings_id, before.settings_id);
    assert_eq!(test.current(tv).await, of_tv, "it doesn't even know");
    let access = &test.current(home).await.mesh.gateway_to[0];
    assert_eq!(
        (access.network, &*access.from),
        (network, &[of_phone.mesh.node.ip][..])
    );

    // What the devices make of it
    let hidden = json!([{"network": network, "by": "192.168.1.0/25"}]);
    report(phone, json!({"hidden": hidden, "gateway": null})).await;
    report(tv, json!({"hidden": hidden, "gateway": null})).await;
    let gateway = json!({"unknown": [network], "problem": "no nft"});
    report(home, json!({"hidden": [], "gateway": gateway})).await;
    let list = || async {
        let list = test.admin(Method::GET, "/v1/routes", None).await;
        list.json::<Vec<RouteInfo>>()
    };
    let expected = RouteInfo {
        unknown: true,
        problem: Some("no nft".into()),
        hidden: [(phone.public(), vec!["192.168.1.0/25".parse().unwrap()])].into(),
        ..route
    };
    assert_eq!(list().await, [expected]);

    add(choice(json!(null))).await.failed(409);
    let change = |body| test.admin(Method::PUT, &at, Some(body));
    assert_eq!(change(choice(json!(null))).await.status, 204);
    assert_eq!(list().await[0].devices, None);
    assert_eq!(test.current(tv).await.mesh.peers[1].networks, [network]);

    change(json!({"network": "192.168.1.0/24", "gateway": home.public()}))
        .await
        .failed(400);
    change(json!({"network": "home", "gateway": home.public(), "devices": null}))
        .await
        .failed(400);
    assert_eq!(test.admin(Method::DELETE, &at, None).await.status, 204);
    test.admin(Method::DELETE, &at, None).await.failed(404);
    assert_eq!(test.current(phone).await, before);
}

#[tokio::test]
async fn members_tell_their_version() {
    let test = TestHub::new();
    let phone = test.member("phone").await;
    let auth = authorization(&phone, &test.hub.key.public()).unwrap();
    let version = || async {
        let list = test.admin(Method::GET, "/v1/members", None).await;
        list.json::<Vec<MemberInfo>>()[0].version.clone()
    };
    let ask = |agent: &str| {
        let router = devices(test.hub.clone());
        let headers = [
            ("authorization", auth.clone()),
            ("user-agent", agent.into()),
        ];
        async move {
            let headers = headers
                .each_ref()
                .map(|(name, value)| (*name, value.as_str()));
            send(router, Method::GET, "/v1/network", &headers, None).await
        }
    };
    assert_eq!(version().await, None);
    let long = format!("meshy/{}", "1".repeat(41));
    for (agent, expected) in [
        ("curl/8.1", None),
        ("meshy/", None),
        ("meshy/<b>", None),
        (&*long, None),
        ("meshy/0.2.1", Some("0.2.1")),
        ("meshy/0.3.0-rc.1+abc (Android)", Some("0.3.0-rc.1+abc")),
        // Something else with the same key says nothing about the device
        ("curl/8.1", Some("0.3.0-rc.1+abc")),
    ] {
        assert_eq!(ask(agent).await.status, 200, "{agent}");
        assert_eq!(version().await.as_deref(), expected, "{agent}");
    }
    test.hub.forget(&phone.public());
    assert_eq!(version().await, None);
}

#[tokio::test]
async fn drafts_of_settings_are_checked() {
    let test = TestHub::new();
    let phone = test.member("phone").await.public();
    let check = |member: Option<PublicKey>, values: Value| {
        let draft = json!({ "member": member, "values": values });
        test.admin(Method::POST, "/v1/settings/check", Some(draft))
    };
    for member in [None, Some(phone)] {
        let same: Checked = check(member, json!({})).await.json();
        assert!(same.problems.is_empty() && !same.new_tunnel);
        // Only libtelio needs a new tunnel
        let poll: Checked = check(member, json!({"poll_minutes": 1})).await.json();
        assert!(!poll.new_tunnel);
        let bad: Checked = check(member, json!({"endpoint_interval_secs": 300}))
            .await
            .json();
        assert!(bad.new_tunnel && bad.problems.contains_key("endpoint_interval_secs"));
        assert_eq!(bad.features["direct"]["endpoint_interval_secs"], 300);
        check(member, json!({"colour": 1})).await.failed(400);
    }
    check(Some([9; 32].into()), json!({})).await.failed(404);
    let bad = Some(json!({"poll_minutes": 0}));
    for bad in [bad.clone(), Some(json!({"colour": 1}))] {
        let answer = test.admin(Method::PUT, "/v1/settings", bad).await;
        answer.failed(400);
    }
    let own = format!("/v1/members/{}/settings", phone.to_url());
    test.admin(Method::PUT, &own, bad).await.failed(400);
    let settings: Settings = test.admin(Method::GET, "/v1/settings", None).await.json();
    assert_eq!(settings, Settings::default());
}

#[tokio::test]
async fn invites_can_last_shorter_or_longer() {
    let test = TestHub::new();
    let invite = |hours: u32| {
        let body = json!({"name": format!("device{hours}"), "hours": hours});
        test.admin(Method::POST, "/v1/invites", Some(body))
    };
    let created: CreatedInvite = invite(168).await.json();
    assert_eq!(created.invite.expires_at, 1000 + 168 * 3600);
    assert_eq!(created.qr, qr::draw(&created.token).unwrap());
    for hours in [0, 169] {
        invite(hours).await.failed(400);
    }
}

#[tokio::test]
async fn the_web_page_cannot_be_used_by_other_websites() {
    let test = TestHub::new();
    let router = || crate::web::web(test.hub.clone());
    let page = send(router(), Method::GET, "/admin/", &[], None).await;
    assert_eq!(page.status, 200);
    assert_eq!(page.headers[CONTENT_TYPE], "text/html; charset=utf-8");
    let policy = page.headers["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("frame-ancestors 'none'"));
    let tag = page.headers[ETAG].to_str().unwrap();
    for known in [tag.to_owned(), format!("W/{tag}")] {
        let headers = [("if-none-match", known.as_str())];
        let page = send(router(), Method::GET, "/admin/app.js", &headers, None).await;
        assert_eq!(page.status, 304);
    }

    let body = || Some(json!({"name": "phone"}));
    let path = "/admin/v1/invites";
    let answer = send(router(), Method::POST, path, &[], body()).await;
    answer.failed(403);
    let ours = [("x-meshy", "1")];
    let answer = send(router(), Method::POST, path, &ours, body()).await;
    assert_eq!(answer.status, 201);
    let info = send(router(), Method::GET, "/admin/v1/hub", &[], None).await;
    let info: HubInfo = info.json();
    assert_eq!(
        (info.now, info.started_at, info.url.as_str()),
        (1000, 500, URL)
    );
    // Devices are served by another router
    test.device(Method::GET, "/admin/", None).await.failed(404);
}

fn offers(id: &str) -> Value {
    let option = json!({"name": "max_gb", "label": "Storage limit", "kind": "number",
                        "min": 1, "max": 100, "default": 10});
    // It's new to the hub, which doesn't know any
    json!({"id": id, "services": [
        {"name": "logs", "title": "Log collector", "is_single": true, "options": [option]},
    ]})
}

#[tokio::test]
async fn an_offered_service_runs_when_the_admin_wants_it() {
    let test = TestHub::new();
    let (server, phone) = (test.member("server").await, test.member("phone").await);
    let offer = format!("{}/services", path(&server));
    let choice = format!("{offer}/logs");
    assert_eq!(test.put(&server, &offer, offers("v1")).await.status, 204);
    let current = test.current(&server).await;
    assert_eq!(current.offers_id.as_deref(), Some("v1"));
    assert_eq!((current.services, current.run), (vec![], vec![]));
    assert_eq!(test.members().await[1].services, []);

    let on = json!({"enabled": true, "config": {"max_gb": 50}});
    let answer = test.admin(Method::PUT, &choice, Some(on)).await;
    assert_eq!(answer.status, 204);
    let own = test.current(&server).await;
    assert_eq!(own.services, [], "nobody knows yet how to reach it");
    let ready = json!({"settings": "s", "problem": null, "services": [
        {"name": "logs", "state": "running", "config_id": own.run[0].config_id,
         "problem": null, "contact": {"port": 41233}}]});
    let report = format!("{}/report", path(&server));
    assert_eq!(test.put(&server, &report, ready).await.status, 204);
    let expected = [Service {
        name: "logs".parse().unwrap(),
        member: server.public(),
        contact: json!({"port": 41233}),
    }];
    let own = test.current(&server).await;
    assert_eq!(own.services, expected);
    assert_eq!(json!(own.run[0].config), json!({"max_gb": 50}));
    assert_eq!(own.run[0].rules, Rules::default());
    let other = test.current(&phone).await;
    assert_eq!(other.services, expected);
    assert_eq!(other.run, [], "nobody else has to know the values");

    let off = json!({"enabled": false, "config": {}});
    test.admin(Method::PUT, &choice, Some(off)).await;
    let own = test.current(&server).await;
    assert_eq!((own.services, own.run), (vec![], vec![]));
}

#[tokio::test]
async fn the_admin_sees_how_a_service_is_doing() {
    let test = TestHub::new();
    let server = test.member("server").await;
    let offer = format!("{}/services", path(&server));
    let choice = format!("{offer}/logs");
    test.put(&server, &offer, offers("v1")).await;
    let usage = || async {
        let service = test.members().await.remove(0).services.remove(0);
        (service.usage, service.status)
    };
    let choose = |enabled: bool| {
        let body = json!({"enabled": enabled, "config": {}});
        test.admin(Method::PUT, &choice, Some(body))
    };
    let report = |services: Value| {
        let body = json!({"settings": "s", "problem": null, "services": services});
        let path = format!("{}/report", path(&server));
        let (test, server) = (&test, &server);
        async move { assert_eq!(test.put(server, &path, body).await.status, 204) }
    };
    let state = |state: &str, id: &str, problem: Option<&str>| {
        json!([{"name": "logs", "state": state, "config_id": id, "problem": problem,
                "contact": null, "restarts": 2, "status": "9 GB free"}])
    };
    let free = || "9 GB free".to_owned();
    let problem = || "no".to_owned();

    assert_eq!(usage().await, (ServiceUse::Off, String::new()));
    choose(true).await;
    assert_eq!(usage().await, (ServiceUse::Unknown, String::new()));
    let id = test.current(&server).await.run.remove(0).config_id;
    report(json!([])).await;
    assert_eq!(usage().await, (ServiceUse::Waiting, String::new()));
    for (said, id, why, expected) in [
        ("failed", "older", Some("no"), ServiceUse::Waiting),
        ("starting", &id, None, ServiceUse::Starting),
        ("running", &id, None, ServiceUse::Running),
        (
            "running",
            &id,
            Some("no"),
            ServiceUse::Refused { problem: problem() },
        ),
        ("stopping", &id, None, ServiceUse::Waiting),
        ("ended", &id, None, ServiceUse::Ended),
        (
            "failed",
            &id,
            Some("no"),
            ServiceUse::Failed { problem: problem() },
        ),
    ] {
        report(state(said, id, why)).await;
        assert_eq!(usage().await, (expected, free()));
    }
    assert_eq!(test.members().await[0].services[0].restarts, 2);

    choose(false).await;
    assert_eq!(usage().await, (ServiceUse::Stopping, free()));
    report(json!([])).await;
    assert_eq!(usage().await, (ServiceUse::Off, String::new()));

    choose(true).await;
    let nothing = json!({"id": "v2", "services": []});
    test.put(&server, &offer, nothing).await;
    assert_eq!(usage().await.0, ServiceUse::Gone);
    choose(false).await;
    assert_eq!(test.members().await[0].services, []);
}

#[tokio::test]
async fn services_that_make_no_sense_are_refused() {
    let test = TestHub::new();
    let (server, phone) = (test.member("server").await, test.member("phone").await);
    let offer = format!("{}/services", path(&server));
    test.put(&phone, &offer, offers("v1")).await.failed(403);
    test.put(&server, &offer, json!({"id": "v1"}))
        .await
        .failed(400);
    let twice = json!({"name": "logs", "title": "Logs"});
    let twice = json!({"id": "v1", "services": [twice, twice]});
    test.put(&server, &offer, twice).await.failed(400);
    test.put(&server, &offer, offers("v1")).await;

    let on = |config: Value| Some(json!({"enabled": true, "config": config}));
    for (whose, service, body, status) in [
        (&server, "files", on(json!({})), 409),
        (&server, "No%20name", on(json!({})), 404),
        (&server, "logs", on(json!({"max_gb": 101})), 400),
        (&server, "logs", Some(json!({"enabled": true})), 400),
        (&phone, "logs", on(json!({})), 409),
        (&SecretKey::generate().unwrap(), "logs", on(json!({})), 404),
    ] {
        let path = format!("{}/services/{service}", path(whose));
        test.admin(Method::PUT, &path, body).await.failed(status);
    }
    assert_eq!(test.current(&phone).await.services, []);

    let rules = |rules: Value| Some(json!({"enabled": true, "config": {}, "rules": rules}));
    let choice = format!("{offer}/logs");
    for bad in [json!({"stop_secs": 0}), json!({"colour": 1})] {
        let answer = test.admin(Method::PUT, &choice, rules(bad)).await;
        answer.failed(400);
    }
    let good = rules(json!({"restart": "always"}));
    assert_eq!(test.admin(Method::PUT, &choice, good).await.status, 204);
    let rules = test.current(&server).await.run[0].rules;
    assert_eq!(rules.restart, Restart::Always);
}

/// The web page is written against these types. Run with `UPDATE_TYPES=1` to write them.
#[test]
fn the_web_page_knows_the_current_types() {
    use crate::links::PeerLink;
    use crate::store::{DeviceTraffic, Paths};
    use meshy_core::services::{Choice, Kind, ServiceOption};
    use meshy_core::settings::{LogLevel, Provider};
    use meshy_core::traffic::Bytes;
    use ts_rs::{Config, TS};
    let config = Config::default();
    let types = [
        Direct::decl(&config),
        Provider::decl(&config),
        LogLevel::decl(&config),
        Settings::decl(&config),
        Link::decl(&config),
        Bytes::decl(&config),
        HubInfo::decl(&config),
        SettingsUse::decl(&config),
        PeerLink::decl(&config),
        Links::decl(&config),
        ServiceName::decl(&config),
        Choice::decl(&config),
        Kind::decl(&config),
        ServiceOption::decl(&config),
        Restart::decl(&config),
        Rules::decl(&config),
        RuleChoice::decl(&config),
        Offer::decl(&config),
        ServiceUse::decl(&config),
        MemberService::decl(&config),
        ServiceChoice::decl(&config),
        MemberInfo::decl(&config),
        Paths::decl(&config),
        DeviceTraffic::decl(&config),
        PairTraffic::decl(&config),
        History::decl(&config),
        SetDirect::decl(&config),
        RouteInfo::decl(&config),
        RouteChoice::decl(&config),
        NewInvite::decl(&config),
        OpenInvite::decl(&config),
        qr::Drawing::decl(&config),
        CreatedInvite::decl(&config),
        Draft::decl(&config),
        Checked::decl(&config),
    ];
    let mut text = "// Generated from the Rust types by ./dev types\n".to_owned();
    for declaration in types {
        text += &format!("\nexport {declaration}\n");
    }
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/src/types.ts");
    if std::env::var_os("UPDATE_TYPES").is_some() {
        std::fs::write(&file, &text).unwrap();
    }
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(current == text, "outdated, run ./dev types");
}

#[tokio::test]
async fn members_cannot_use_the_web_page_through_their_tunnel() {
    let test = TestHub::new();
    for (from, status) in [
        ("172.18.0.1:5000", 200),
        ("127.0.0.1:5000", 200),
        ("100.64.1.1:5000", 403),
        ("[::ffff:100.64.1.1]:5000", 403),
    ] {
        let router = crate::web::web(test.hub.clone());
        let router = router.layer(middleware::from_fn(crate::web::not_for_members));
        let from: SocketAddr = from.parse().unwrap();
        let request = Request::get("/admin/v1/members").extension(ConnectInfo(from));
        let response = router.oneshot(request.body(Body::empty()).unwrap()).await;
        assert_eq!(response.unwrap().status(), status, "{from}");
    }
}

#[tokio::test]
async fn joining_and_leaving_is_announced() {
    let test = TestHub::new();
    let announced = || async {
        let wait = test.hub.members_changed.notified();
        tokio::time::timeout(Duration::ZERO, wait).await.is_ok()
    };
    assert!(!announced().await);
    let key = test.member("phone").await;
    assert!(announced().await);
    assert_eq!(
        test.hub.members().unwrap().get(key.public().as_bytes()),
        Some(&[100, 64, 1, 1].into())
    );
    let path = format!("/v1/members/{}", key.public().to_url());
    test.admin(Method::DELETE, &path, None).await;
    assert!(announced().await);
    assert!(test.hub.members().unwrap().is_empty());
}

#[tokio::test]
async fn members_report_their_traffic() {
    let test = TestHub::new();
    let (phone, laptop) = (test.member("phone").await, test.member("laptop").await);
    let peer = |sent: u64| {
        json!({
            "key": laptop.public(), "link": "direct", "endpoint": "192.0.2.9:1",
            "direct": {"sent": sent, "received": 2}, "relayed": {"sent": 0, "received": 0},
            "peak": {"sent": 0, "received": 0},
        })
    };
    let put = |whose: &SecretKey, by: &SecretKey, body: Value| {
        let path = format!("{}/traffic", path(whose));
        let auth = authorization(by, &test.hub.key.public()).unwrap();
        let router = devices(test.hub.clone());
        async move {
            let headers = [("authorization", auth.as_str())];
            send(router, Method::PUT, &path, &headers, Some(body)).await
        }
    };
    // More than fits in other requests
    let peers = vec![peer(5); 100];
    let answer = put(&phone, &phone, json!({"run": 1, "peers": peers})).await;
    assert_eq!(answer.status, 204);
    let report = |sent| json!({"run": 1, "peers": [peer(sent)]});
    put(&phone, &laptop, report(6)).await.failed(403);
    put(&phone, &phone, report(u64::MAX)).await.failed(400);
    put(&phone, &phone, json!({"run": 1})).await.failed(400);

    let member = format!("member={}", phone.public().to_url());
    for (query, devices) in [("", 1), (member.as_str(), 1)] {
        let path = format!("/v1/traffic?hours=24&{query}");
        let answer = test.admin(Method::GET, &path, None).await;
        let history: History = answer.json();
        assert_eq!(history.steps.len(), 24);
        let sent: Vec<_> = history.steps.iter().map(|s| s.direct.sent).collect();
        assert_eq!(sent.iter().sum::<u64>(), 5);
        assert_eq!(history.devices.len(), devices);
    }
    for bad in [
        "",
        "?hours=0",
        "?hours=99999",
        "?hours=1&member=x",
        "?hours=1&x=1",
    ] {
        for path in ["/v1/traffic", "/v1/traffic/pairs"] {
            let path = format!("{path}{bad}");
            test.admin(Method::GET, &path, None).await.failed(400);
        }
    }
    let query = "/v1/traffic/pairs?hours=24";
    let pairs: Vec<PairTraffic> = test.admin(Method::GET, query, None).await.json();
    assert_eq!(pairs.len(), 1);
    assert_eq!(
        (pairs[0].member, pairs[0].peer.key),
        (phone.public(), laptop.public())
    );

    let links = || async {
        let members = test.admin(Method::GET, "/v1/members", None).await;
        let members: Vec<MemberInfo> = members.json();
        members.into_iter().map(|m| m.links).collect::<Vec<_>>()
    };
    let known = links().await;
    let first = known[0].as_ref().unwrap();
    assert_eq!(
        (first.reported_at, first.peers[0].link),
        (1000, Link::Direct)
    );
    assert_eq!(known[1], None);
    test.device(Method::DELETE, &path(&phone), Some(&phone))
        .await;
    assert_eq!(links().await, [None]);
    assert!(test.hub.links().is_empty());
}
