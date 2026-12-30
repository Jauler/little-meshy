use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

use super::*;
use crate::tests::defaults_work;

type All = Arc<Mutex<Vec<Provider>>>;

/// Knows the devices that take part, which all have the same secret
struct Fake {
    own: PublicKey,
    secret: &'static str,
    all: All,
    /// What the hub says when it's asked
    hub: All,
    refreshed: AtomicUsize,
}

impl Fake {
    fn proof(&self, from: &PublicKey, to: &PublicKey, said: &[&[u8]]) -> Proof {
        let mut hasher = DefaultHasher::new();
        (self.secret, from, to, said).hash(&mut hasher);
        let bytes = hasher.finish().to_be_bytes().repeat(4);
        BASE64_URL_SAFE_NO_PAD.encode(bytes).try_into().unwrap()
    }
}

impl Network for Fake {
    fn find(&self) -> Vec<Provider> {
        self.all.lock().unwrap().clone()
    }
    fn prove(&self, to: &PublicKey, said: &[&[u8]]) -> Option<Proof> {
        Some(self.proof(&self.own, to, said))
    }
    fn is_proven(&self, from: &PublicKey, said: &[&[u8]], proof: &Proof) -> bool {
        self.proof(from, &self.own, said) == *proof
    }
    fn refresh(&self) -> BoxFuture<'_, ()> {
        self.refreshed.fetch_add(1, Ordering::Relaxed);
        let news = self.hub.lock().unwrap().clone();
        *self.all.lock().unwrap() = news;
        async {}.boxed()
    }
}

fn node(n: u8) -> Node {
    let node = json!({"name": format!("device{n}"), "ip": format!("127.0.0.{n}"),
                      "key": PublicKey::from([n; 32])});
    serde_json::from_value(node).unwrap()
}

fn provider(n: u8, contact: serde_json::Value) -> Provider {
    Provider {
        name: NAME,
        member: node(n),
        contact,
    }
}

struct Device {
    shared: Shared,
    network: Arc<Fake>,
    _server: JoinSet<()>,
}

/// Starts one that knows nobody yet
async fn device(n: u8, receives: bool, secret: &'static str) -> (Device, Provider) {
    let network = Arc::new(Fake {
        own: node(n).key,
        secret,
        all: All::default(),
        hub: All::default(),
        refreshed: AtomicUsize::new(0),
    });
    let shared = Shared::new(network.clone(), node(n), receives);
    let listener = TcpListener::bind((node(n).ip, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (mut server, serving) = (JoinSet::new(), shared.clone());
    server.spawn(async move {
        loop {
            let (stream, from) = listener.accept().await.unwrap();
            let IpAddr::V4(from) = from.ip() else {
                unreachable!()
            };
            tokio::spawn(serve::serve(
                serving.clone(),
                stream,
                node(from.octets()[3]),
            ));
        }
    });
    let contact = json!({"port": port, "receive": receives, "ask": true});
    let device = Device {
        shared,
        network,
        _server: server,
    };
    (device, provider(n, contact))
}

/// Devices 2, 3 and 4, where 4 only takes what it asks for
async fn devices() -> [Device; 3] {
    let (two, first) = device(2, true, "a").await;
    let (three, second) = device(3, true, "a").await;
    let (four, third) = device(4, false, "a").await;
    let all = [two, three, four];
    for device in &all {
        let known = vec![first.clone(), second.clone(), third.clone()];
        device.know(known);
    }
    all
}

impl Device {
    fn know(&self, all: Vec<Provider>) {
        *self.network.all.lock().unwrap() = all.clone();
        *self.network.hub.lock().unwrap() = all;
    }

    async fn copy(&self, text: &str) -> Vec<Delivery> {
        self.shared.copied(text.into());
        self.share().await
    }

    async fn share(&self) -> Vec<Delivery> {
        let (tell, told) = oneshot::channel();
        tokio::spawn(self.shared.clone().share(tell));
        told.await.unwrap()
    }

    fn has(&self) -> Option<String> {
        self.shared.board.newest().map(|c| c.text.to_string())
    }
}

fn arrived(n: u8) -> Delivery {
    Delivery {
        to: node(n).name,
        problem: None,
    }
}

#[tokio::test]
async fn a_copy_gets_to_those_who_want_it_and_the_others_can_ask() {
    let [two, three, four] = devices().await;
    assert_eq!(three.shared.clone().ask().await, None);
    assert_eq!(two.copy("ąčę\n1").await, [arrived(3)]);
    assert_eq!(three.has().unwrap(), "ąčę\n1");
    assert_eq!(four.has(), None);

    let asked = four.shared.clone().ask().await.unwrap();
    assert_eq!(&*asked.text, "ąčę\n1");
    // Also when device 3 was the first to answer
    assert_eq!(asked.from, node(2));
    assert!(asked.age() < Duration::from_secs(10));

    // Device 3 takes over
    assert_eq!(three.copy("2").await, [arrived(2)]);
    assert_eq!(two.has().unwrap(), "2");
    // There is nothing of its own left to send
    assert_eq!(two.share().await, [arrived(3)]);
    assert_eq!(three.has().unwrap(), "2");
}

#[tokio::test]
async fn the_newest_copy_wins() {
    let [two, three, _four] = devices().await;
    let old = Copied {
        text: "old".into(),
        at: SystemTime::now() - Duration::from_secs(60),
        from: node(3),
    };
    three.shared.board.put(old.clone());
    two.copy("new").await;
    three.shared.board.put(old);
    assert_eq!(three.has().unwrap(), "new");

    // The same text again is news, as something else may have been copied by hand since
    let mut changes = three.shared.board.0.subscribe();
    two.copy("new").await;
    assert!(changes.has_changed().unwrap());
    changes.mark_unchanged();
    // But not if this device only asked and got the same one
    three.shared.clone().ask().await;
    assert!(!changes.has_changed().unwrap());
}

#[tokio::test]
async fn texts_have_a_limit() {
    let [two, three, _four] = devices().await;
    let longest = "a".repeat(MAX_TEXT);
    assert_eq!(two.copy(&longest).await, [arrived(3)]);
    assert_eq!(three.has().unwrap(), longest);
    assert_eq!(check(&longest), Ok(()));
    let problem = check(&(longest + "a")).unwrap_err();
    assert_eq!(problem, "it's longer than 1000 KB");
    assert!(check("").is_err());
}

#[tokio::test]
async fn a_device_that_has_moved_is_found_again() {
    let [two, three, _four] = devices().await;
    let right = two.network.find();
    let mut wrong = right.clone();
    // Nothing listens there
    let free = TcpListener::bind("127.0.0.3:0").await.unwrap();
    wrong[1].contact["port"] = free.local_addr().unwrap().port().into();
    drop(free);
    *two.network.all.lock().unwrap() = wrong.clone();
    assert_eq!(two.copy("1").await, [arrived(3)]);
    assert_eq!(three.has().unwrap(), "1");
    assert_eq!(two.network.refreshed.load(Ordering::Relaxed), 1);

    // The hub doesn't know better either
    two.know(wrong);
    let [delivery] = &two.copy("2").await[..] else {
        panic!("only one wants it")
    };
    assert!(delivery.problem.is_some());
    // The next one is tried again
    two.know(right);
    assert_eq!(two.copy("3").await, [arrived(3)]);
}

#[tokio::test]
async fn nobody_waits_long_for_a_device_that_does_not_answer() {
    let [two, three, four] = devices().await;
    // It accepts connections, but nothing more
    let silent = TcpListener::bind("127.0.0.6:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let mut all = two.network.find();
    let contact = json!({"port": port, "receive": true, "ask": true});
    all.push(provider(6, contact));
    two.know(all.clone());
    four.know(all);
    let start = Instant::now();
    let deliveries = two.copy("1").await;
    assert_eq!(deliveries[0], arrived(3));
    let problem = deliveries[1].problem.as_deref();
    assert_eq!(problem, Some("it hasn't answered yet, still trying"));
    assert_eq!(three.has().unwrap(), "1");
    assert_eq!(&*four.shared.clone().ask().await.unwrap().text, "1");
    assert!(start.elapsed() < 2 * EXTRA + Duration::from_secs(5));
}

#[tokio::test]
async fn others_that_only_have_the_address_are_refused() {
    let [two, three, _four] = devices().await;
    // Something else listens where device 5 was, and doesn't know the secret
    let (fake, contact) = device(5, true, "wrong").await;
    let mut all = two.network.find();
    all.push(contact);
    two.know(all.clone());
    fake.know(all);
    let mut deliveries = two.copy("secret").await;
    deliveries.sort_by(|a, b| a.to.cmp(&b.to));
    assert_eq!(deliveries[0], arrived(3));
    let problem = deliveries[1].problem.as_deref();
    assert_eq!(
        problem,
        Some("something else than little-meshy answers there")
    );
    assert_eq!(fake.has(), None);

    // It can't ask either
    fake.shared.clone().ask().await;
    assert_eq!(fake.has(), None);
    let port = contact_port(&three);
    let ask = |request: String| async move {
        let mut stream = TcpStream::connect(("127.0.0.3", port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        answer
    };
    let end = "host: a\r\nconnection: close";
    let guess = "a".repeat(43);
    for request in [
        format!("GET /clipboard HTTP/1.1\r\n{end}\r\n\r\n"),
        format!("GET /clipboard HTTP/1.1\r\nmeshy-proof: {guess}\r\n{end}\r\n\r\n"),
    ] {
        let answer = ask(request).await;
        assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
        assert!(!answer.contains("secret"));
    }
    let answer = ask(format!("POST /hello HTTP/1.1\r\n{end}\r\n\r\n")).await;
    assert!(
        answer.starts_with("HTTP/1.1 403"),
        "127.0.0.1 is nobody: {answer}"
    );
    // The hub may have turned it on there just now
    assert!(three.network.refreshed.load(Ordering::Relaxed) >= 2);
}

fn contact_port(device: &Device) -> u16 {
    let all = device.network.find();
    let own = all.iter().find(|p| p.member.key == device.shared.own.key);
    contact(own.unwrap()).unwrap().port
}

#[tokio::test]
async fn copies_stay_out_of_logs() {
    let [two, ..] = devices().await;
    two.copy("secret").await;
    let text = format!("{:?}", two.shared.board.newest().unwrap());
    assert!(text.starts_with("6 bytes from device2"), "{text}");
}

#[test]
fn it_works_with_the_defaults() {
    struct Nowhere;
    impl Place for Nowhere {
        fn is_phone(&self) -> bool {
            false
        }
        fn options(&self) -> Vec<ServiceOption> {
            vec![]
        }
        fn open(&self, _: &Config, _: Desk) -> Result<BoxFuture<'static, Cause>, Cause> {
            Err("there is no clipboard".into())
        }
    }
    let config: Chosen = defaults_work(&Clipboard::new(Nowhere));
    assert!(config.receive);
}
