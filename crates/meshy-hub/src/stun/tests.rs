//! Against the real kernel, in networks that belong to the test. See `./dev test`.

use std::process::Command;
use std::sync::mpsc;

use tokio::sync::oneshot;

use super::*;

const PORTS: [u16; 2] = [3479, 3480];
/// A client's own port, on top of the one it asks
const CLIENT_PORT: u16 = 1000;

/// Gives the current thread, and commands it runs, an empty network
fn isolate() {
    nix::sched::unshare(nix::sched::CloneFlags::CLONE_NEWNET)
        .expect("these tests need their own namespace, run them with ./dev test");
}

fn ip(arguments: &str) -> String {
    let output = Command::new("ip").args(arguments.split(' ')).output();
    let output = output.unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "ip {arguments}: {error}");
    String::from_utf8(output.stdout).unwrap()
}

fn key() -> SecretKey {
    SecretKey::generate().unwrap()
}

fn members(list: &[(&SecretKey, u8)]) -> Members {
    let member = |(key, n): &(&SecretKey, u8)| (*key.public().as_bytes(), [100, 64, 1, *n].into());
    list.iter().map(member).collect()
}

async fn try_start(key: &SecretKey) -> Result<Server, Cause> {
    let [port, ping_port] = PORTS;
    let key_and_ports = Stun {
        key: key.public(),
        port,
        ping_port,
    };
    Server::start(key, &key_and_ports).await
}

/// In a network of its own
async fn start(key: &SecretKey) -> Server {
    isolate();
    ip("link set lo up");
    try_start(key).await.unwrap()
}

/// A member with the address 100.64.1.1. WireGuard sends through the network of the server,
/// where it was created, but the member's own packets are in another one.
struct Client {
    requests: mpsc::Sender<([u8; 12], oneshot::Sender<Vec<u8>>)>,
}

impl Client {
    async fn new(key: &SecretKey, server: &SecretKey, port: u16) -> Self {
        ip("link add client type wireguard");
        let server = server.public();
        let endpoint = SocketAddr::from(([127, 0, 0, 1], port));
        let peer = add(server.as_bytes(), &IpAddr::V4(STUN_IP)).endpoint(&endpoint);
        let device = set::Device::from_ifname("client")
            .private_key(key.as_bytes())
            .listen_port(CLIENT_PORT + port)
            .peers(vec![peer]);
        WgSocket::connect().unwrap().set_device(device).unwrap();

        let (requests, received) = mpsc::channel::<([u8; 12], oneshot::Sender<Vec<u8>>)>();
        let (ready, thread) = oneshot::channel();
        let (moved, wait) = mpsc::channel();
        std::thread::spawn(move || {
            isolate();
            ready.send(nix::unistd::gettid()).unwrap();
            wait.recv().unwrap();
            ip("addr add 100.64.1.1/32 dev client");
            ip("link set client up");
            ip("route add 100.64.0.4 dev client");
            let socket = std::net::UdpSocket::bind("100.64.1.1:0").unwrap();
            let timeout = Some(Duration::from_secs(3));
            socket.set_read_timeout(timeout).unwrap();
            for (id, reply) in received {
                socket.send_to(&request(id), (STUN_IP, STUN_PORT)).unwrap();
                let mut buffer = [0; 100];
                let length = socket.recv(&mut buffer).unwrap_or(0);
                let _ = reply.send(buffer[..length].to_vec());
            }
        });
        ip(&format!("link set client netns {}", thread.await.unwrap()));
        moved.send(()).unwrap();
        Self { requests }
    }

    async fn ask(&self, id: [u8; 12]) -> Vec<u8> {
        let (reply, answer) = oneshot::channel();
        self.requests.send((id, reply)).unwrap();
        answer.await.unwrap()
    }
}

fn request(id: [u8; 12]) -> Vec<u8> {
    [&[0, 1, 0, 0][..], &COOKIE, &id].concat()
}

/// Serves until the future is done
async fn during<T>(server: &mut Server, future: impl std::future::Future<Output = T>) -> T {
    tokio::pin!(future);
    loop {
        tokio::select! {
            result = &mut future => return result,
            () = server.serve() => {}
        }
    }
}

fn has_session(tunnel: &Tunnel) -> bool {
    let peers = tunnel.device().unwrap().peers;
    peers[0].last_handshake_time != Duration::ZERO
}

#[tokio::test]
async fn members_learn_where_they_come_from() {
    let (own, client) = (key(), key());
    let mut server = start(&own).await;
    let list = members(&[(&client, 1)]);
    for (tunnel, port) in PORTS.into_iter().enumerate() {
        server.tunnels[tunnel].apply_peers(&list).unwrap();
        let client = Client::new(&client, &own, port).await;
        let id = [tunnel as u8 + 7; 12];
        let answer = during(&mut server, client.ask(id)).await;
        let address = format!("127.0.0.1:{}", CLIENT_PORT + port).parse().unwrap();
        assert_eq!(answer, response(id, address), "tunnel {tunnel}");
    }
}

#[tokio::test]
async fn strangers_get_no_answer() {
    let (own, stranger) = (key(), key());
    let mut server = start(&own).await;
    let list = members(&[(&key(), 1)]);
    server.tunnels[0].apply_peers(&list).unwrap();
    let client = Client::new(&stranger, &own, PORTS[0]).await;
    assert!(during(&mut server, client.ask([1; 12])).await.is_empty());
}

#[tokio::test]
async fn unconfirmed_sessions_are_forgotten() {
    let (own, client) = (key(), key());
    let mut server = start(&own).await;
    server.confirmed_after = Duration::from_millis(500);
    let list = members(&[(&client, 1)]);
    server.tunnels[0].apply_peers(&list).unwrap();
    let client = Client::new(&client, &own, PORTS[0]).await;

    // The client's kernel only confirms after 10 s, when there is nothing else to send
    during(&mut server, client.ask([1; 12])).await;
    assert!(has_session(&server.tunnels[0]));
    let wait = tokio::time::sleep(Duration::from_millis(700));
    during(&mut server, wait).await;
    assert!(!has_session(&server.tunnels[0]));
    assert!(server.tunnels[0].answered.is_empty());
    let left = server.tunnels[0].device().unwrap().peers;
    assert_eq!(mesh_ip(&left[0]), Some([100, 64, 1, 1].into()));
}

#[tokio::test]
async fn confirmed_sessions_stay() {
    let (own, client) = (key(), key());
    let mut server = start(&own).await;
    let list = members(&[(&client, 1)]);
    server.tunnels[0].apply_peers(&list).unwrap();
    let phone = Client::new(&client, &own, PORTS[0]).await;
    during(&mut server, phone.ask([1; 12])).await;
    let before = server.tunnels[0].answered[client.public().as_bytes()].1;
    let tunnel = &mut server.tunnels[0];
    tunnel
        .forget_session(client.public().as_bytes(), before - 1)
        .unwrap();
    assert!(has_session(tunnel));
}

#[tokio::test]
async fn only_peers_that_differ_are_changed() {
    let (a, b, c) = (key(), key(), key());
    let server = start(&key()).await;
    let tunnel = &server.tunnels[0];
    let peers = || {
        let peers = tunnel.device().unwrap().peers.into_iter();
        let peers = peers.map(|p| (*p.public_key, mesh_ip(&p).unwrap()));
        peers.collect::<Members>()
    };
    for list in [
        members(&[(&a, 1), (&b, 2)]),
        members(&[(&a, 1), (&b, 2)]),
        members(&[(&b, 2), (&c, 3)]),
        // The address of one member moves to another
        members(&[(&b, 3), (&c, 2)]),
        members(&[]),
    ] {
        tunnel.apply_peers(&list).unwrap();
        assert_eq!(peers(), list);
    }
}

#[tokio::test]
async fn it_starts_again_after_a_crash() {
    let own = key();
    drop(start(&own).await);
    assert!(ip("link").contains(INTERFACES[1]));
    drop(try_start(&own).await.unwrap());
    let error = try_start(&key()).await.err().unwrap().to_string();
    assert!(error.contains("isn't ours"), "{error}");
}

#[tokio::test]
async fn members_do_not_get_past_the_hub() {
    let server = start(&key()).await;
    let list = members(&[(&key(), 1)]);
    ip("link add name inside type dummy");
    ip("addr add 172.18.0.2/16 dev inside");
    ip("link set inside up");
    // Where the kernel would send a member's packet
    let route = |to: &str, from: &str| {
        let arguments = format!("route get {to} from 100.64.1.1 iif {from}");
        let output = Command::new("ip").args(arguments.split(' ')).output();
        String::from_utf8(output.unwrap().stdout).unwrap()
    };
    for (tunnel, name) in server.tunnels.iter().zip(INTERFACES) {
        tunnel.apply_peers(&list).unwrap();
        assert!(route("100.64.0.4", name).contains("local"), "{name}");
        for other in ["172.18.0.1", "100.64.1.2"] {
            assert_eq!(route(other, name), "", "{name} {other}");
        }
    }
}

#[tokio::test]
async fn a_port_in_use_is_explained() {
    isolate();
    ip("link set lo up");
    let _other = std::net::UdpSocket::bind(("0.0.0.0", PORTS[1])).unwrap();
    let error = try_start(&key()).await.err().unwrap().to_string();
    assert!(error.contains("UDP port 3480"), "{error}");
}

#[test]
fn answers_look_like_in_the_standard() {
    // RFC 5769, section 2.2
    let id = *b"\xb7\xe7\xa7\x01\xbc\x34\xd6\x86\xfa\x87\xdf\xae";
    let answer = response(id, "192.0.2.1:32853".parse().unwrap());
    assert_eq!(answer[20..], *b"\0\x20\0\x08\0\x01\xa1\x47\xe1\x12\xa6\x43");
    assert_eq!(answer[8..20], id);
    assert_eq!(answer.len(), 20 + usize::from(answer[3]));
}

#[test]
fn only_requests_are_answered() {
    assert_eq!(request_id(&request([9; 12])), Some([9; 12]));
    let answer = response([9; 12], "192.0.2.1:1".parse().unwrap());
    let mut incomplete = request([9; 12]);
    incomplete[3] = 4;
    for other in [&answer[..], &incomplete, &request([9; 12])[..19], b""] {
        assert_eq!(request_id(other), None);
    }
}
