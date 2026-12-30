use super::*;
use std::sync::Arc;
use tokio::io::{duplex, DuplexStream};
use tokio::task::JoinHandle;

const MINUTE: Duration = Duration::from_secs(60);

/// The other end of a connection, like libtelio's
pub struct Device<S>(S);

impl<S: AsyncRead + AsyncWrite + Unpin> Device<S> {
    pub async fn connect(mut stream: S, key: &SecretKey) -> Result<Self, End> {
        let (kind, hello) = read(&mut stream, 100).await?;
        assert_eq!((kind, &hello[HEADER..HEADER + 8]), (SERVER_KEY, MAGIC));
        let server: [u8; KEY] = hello[HEADER + 8..].try_into().unwrap();
        let answer = client_info(key, server.into());
        stream.write_all(&answer).await?;

        let (kind, info) = read(&mut stream, 100).await?;
        assert_eq!(kind, SERVER_INFO);
        let (nonce, sealed) = info[HEADER..].split_at(NONCE);
        let info = cipher(key, server.into()).decrypt(nonce.into(), sealed);
        assert_eq!(info.unwrap(), br#"{"version":2}"#);
        Ok(Self(stream))
    }

    pub async fn send(&mut self, to: &PublicKey, packet: &[u8]) {
        let message = message(SEND_PACKET, &[to.as_bytes(), packet]);
        self.0.write_all(&message).await.unwrap();
    }

    /// The type and content of the next message
    async fn next(&mut self) -> Result<(u8, Vec<u8>), End> {
        let (kind, message) = read(&mut self.0, MAX_MESSAGE).await?;
        Ok((kind, message[HEADER..].to_vec()))
    }

    pub async fn receive(&mut self) -> (PublicKey, Vec<u8>) {
        let (kind, content) = self.next().await.unwrap();
        assert_eq!(kind, RECV_PACKET);
        let (from, packet) = content.split_first_chunk::<KEY>().unwrap();
        ((*from).into(), packet.to_vec())
    }

    pub async fn is_closed(&mut self) -> bool {
        self.next().await.is_err()
    }
}

fn cipher(key: &SecretKey, server: PublicKey) -> SalsaBox {
    SalsaBox::new(
        &crypto_box::PublicKey::from(*server.as_bytes()),
        &crypto_box::SecretKey::from(*key.as_bytes()),
    )
}

fn client_info(key: &SecretKey, server: PublicKey) -> Vec<u8> {
    let sealed = seal(&cipher(key, server), br#"{"version": 2}"#).unwrap();
    message(CLIENT_INFO, &[key.public().as_bytes(), &sealed])
}

fn key() -> SecretKey {
    SecretKey::generate().unwrap()
}

type Serving = JoinHandle<Result<End, End>>;

fn open(relay: &Arc<Relay>, member: bool) -> (DuplexStream, Serving) {
    let (ours, theirs) = duplex(1 << 16);
    let relay = relay.clone();
    let serving = async move { relay.serve(theirs, MINUTE, |_| Ok(member)).await };
    (ours, tokio::spawn(serving))
}

async fn connect(relay: &Arc<Relay>, key: &SecretKey) -> (Device<DuplexStream>, Serving) {
    let (stream, serving) = open(relay, true);
    (Device::connect(stream, key).await.unwrap(), serving)
}

#[tokio::test]
async fn packets_reach_the_right_member() {
    let relay = Arc::default();
    let (a, b, c) = (key(), key(), key());
    let (mut at_a, _) = connect(&relay, &a).await;
    let (mut at_b, _) = connect(&relay, &b).await;
    let (mut at_c, _) = connect(&relay, &c).await;
    let long = vec![7; 64 << 10];
    at_a.send(&b.public(), b"hello").await;
    at_a.send(&key().public(), b"nobody").await;
    at_a.send(&c.public(), b"").await;
    at_b.send(&a.public(), &long).await;
    assert_eq!(at_b.receive().await, (a.public(), b"hello".to_vec()));
    assert_eq!(at_c.receive().await, (a.public(), vec![]));
    assert_eq!(at_a.receive().await, (b.public(), long));
}

#[tokio::test]
async fn pings_are_answered_and_unknown_messages_ignored() {
    let (mut device, _) = connect(&Arc::default(), &key()).await;
    for (kind, content) in [(0x07, "x"), (0x14, "poll"), (0xEE, ""), (PING, "12345678")] {
        let message = message(kind, &[content.as_bytes()]);
        device.0.write_all(&message).await.unwrap();
    }
    assert_eq!(device.next().await.unwrap(), (PONG, b"12345678".to_vec()));
}

#[tokio::test]
async fn only_members_with_their_key_get_in() {
    let relay = Arc::default();
    let stranger = key();
    let (stream, serving) = open(&relay, false);
    assert!(Device::connect(stream, &stranger).await.is_err());
    let end = serving.await.unwrap().unwrap_err();
    assert!(matches!(end, End::NotMember(key) if key == stranger.public()));
    assert!(!relay.is_connected(&stranger.public()));

    // Someone else's public key, and an answer to an earlier connection
    let (mut stream, serving) = open(&relay, true);
    let (_, hello) = read(&mut stream, 100).await.unwrap();
    let server: [u8; KEY] = hello[HEADER + 8..].try_into().unwrap();
    let mut stolen = client_info(&stranger, server.into());
    let recorded = stolen.clone();
    stolen[HEADER..HEADER + KEY].copy_from_slice(key().public().as_bytes());
    stream.write_all(&stolen).await.unwrap();
    assert!(matches!(serving.await.unwrap(), Err(End::Protocol(_))));
    let (mut stream, serving) = open(&relay, true);
    stream.write_all(&recorded).await.unwrap();
    assert!(matches!(serving.await.unwrap(), Err(End::Protocol(_))));
}

#[tokio::test]
async fn nonsense_ends_the_connection() {
    let relay = Arc::default();
    for bad in [
        message(KEEPALIVE, &[]),
        message(CLIENT_INFO, &[&[1; 40]]),
        vec![CLIENT_INFO, 0xFF, 0xFF, 0xFF, 0xFF],
    ] {
        let (mut stream, serving) = open(&relay, true);
        stream.write_all(&bad).await.unwrap();
        assert!(matches!(serving.await.unwrap(), Err(End::Protocol(_))));
    }
    for bad in [
        message(SEND_PACKET, &[&[1; 31]]),
        vec![SEND_PACKET, 0, 2, 0, 0],
    ] {
        let (mut device, serving) = connect(&relay, &key()).await;
        device.0.write_all(&bad).await.unwrap();
        assert!(matches!(serving.await.unwrap(), Ok(End::Protocol(_))));
    }
}

#[tokio::test]
async fn a_new_connection_replaces_the_old_one() {
    let relay = Arc::default();
    let (a, b) = (key(), key());
    let (mut old, serving) = connect(&relay, &a).await;
    let (mut new, _) = connect(&relay, &a).await;
    assert!(old.is_closed().await);
    assert!(matches!(serving.await.unwrap(), Ok(End::Replaced)));
    // The end of the old one doesn't take the new one off the list
    let (mut other, _) = connect(&relay, &b).await;
    other.send(&a.public(), b"hello").await;
    assert_eq!(new.receive().await.1, b"hello");
}

#[tokio::test]
async fn members_can_be_disconnected_and_leave() {
    let relay = Arc::default();
    let key = key();
    let (mut device, _) = connect(&relay, &key).await;
    assert!(relay.is_connected(&key.public()));
    relay.disconnect(&key.public());
    assert!(device.is_closed().await);

    let (device, serving) = connect(&relay, &key).await;
    drop(device);
    assert!(matches!(serving.await.unwrap(), Ok(End::Io(_))));
    assert!(!relay.is_connected(&key.public()));
}

#[tokio::test(start_paused = true)]
async fn a_quiet_connection_shows_that_it_is_alive() {
    // An older device, which never pings, so it isn't asked either
    let (mut device, _) = connect(&Arc::default(), &key()).await;
    let start = Instant::now();
    for minutes in 1..3 {
        assert_eq!(device.next().await.unwrap(), (KEEPALIVE, vec![]));
        assert_eq!(start.elapsed().as_secs(), minutes * 60);
    }
}

#[tokio::test(start_paused = true)]
async fn silent_devices_are_asked_and_then_disconnected() {
    let relay = Arc::default();
    let key = key();
    let (mut device, serving) = connect(&relay, &key).await;
    // From now on it's known to answer
    device.0.write_all(&message(PING, &[])).await.unwrap();
    let start = Instant::now();
    let answers = message(PONG, &[&[0; 8]]);
    for minutes in 1..4 {
        while device.next().await.unwrap().0 != PING {}
        assert_eq!(start.elapsed().as_secs(), minutes * 60);
        device.0.write_all(&answers).await.unwrap();
    }
    // No answer this time. What others send to it doesn't make it look alive.
    let (mut other, _) = connect(&relay, &self::key()).await;
    while !device.is_closed().await {
        sleep(Duration::from_secs(1)).await;
        other.send(&key.public(), b"hello").await;
    }
    // The loop above looks once per second
    assert!((300..=301).contains(&start.elapsed().as_secs()));
    assert!(matches!(serving.await.unwrap(), Ok(End::Silent)));
    assert!(!relay.is_connected(&key.public()));
}

#[tokio::test(start_paused = true)]
async fn slow_clients_do_not_block_others() {
    let relay = Arc::default();
    // Never says who it is
    let (_silent, serving) = open(&relay, true);
    assert!(matches!(serving.await.unwrap(), Err(End::Timeout(_))));

    let (a, slow, b) = (key(), key(), key());
    let (_stuck, serving) = connect(&relay, &slow).await;
    let (mut at_a, _) = connect(&relay, &a).await;
    let (mut at_b, _) = connect(&relay, &b).await;
    for _ in 0..3 * QUEUE {
        at_a.send(&slow.public(), &[0; 1400]).await;
    }
    at_a.send(&b.public(), b"hello").await;
    assert_eq!(at_b.receive().await.1, b"hello");
    assert!(relay.clients().by_key[&slow.public()].dropped > 0);
    assert!(matches!(serving.await.unwrap(), Ok(End::Timeout(_))));
    assert!(!relay.is_connected(&slow.public()));
}
