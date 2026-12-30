//! Passes packets between members that have no direct path, using the protocol of
//! Tailscale's `derper` (DERP), which libtelio speaks. Packets are encrypted for the
//! receiver, so the relay can't read them.
//!
//! Every message is a type (1 byte), a length (4 bytes, big endian) and content.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crypto_box::aead::{Aead, AeadCore, OsRng};
use crypto_box::SalsaBox;
use meshy_core::keys::{PublicKey, SecretKey};
use tokio::io::{split, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::io::{BufReader, BufWriter};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep, sleep_until, timeout, Instant};
use tracing::{debug, trace};

const MAGIC: &[u8] = "DERP🔑".as_bytes();
const HEADER: usize = 5;
const KEY: usize = 32;
const NONCE: usize = 24;

const SERVER_KEY: u8 = 0x01;
const CLIENT_INFO: u8 = 0x02;
const SERVER_INFO: u8 = 0x03;
/// Content: the receiver's key and the packet
const SEND_PACKET: u8 = 0x04;
/// Content: the sender's key and the packet
const RECV_PACKET: u8 = 0x05;
const KEEPALIVE: u8 = 0x06;
const PING: u8 = 0x12;
const PONG: u8 = 0x13;

/// The protocol allows packets of 64 KiB
const MAX_MESSAGE: usize = KEY + (64 << 10);
/// The client only sends its version
const MAX_CLIENT_INFO: usize = 1024;
/// Packets waiting for one member. More are dropped, which makes the senders slow down.
const QUEUE: usize = 128;
/// Packets written at once
const BATCH: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A member that takes nothing for this long is gone
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// For a phone that a ping has to wake up first
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// Why a connection ended
#[derive(Debug, thiserror::Error)]
pub enum End {
    #[error("the connection was closed or failed: {0}")]
    Io(#[from] io::Error),
    #[error("it took too long")]
    Timeout(#[from] tokio::time::error::Elapsed),
    #[error("it doesn't follow the protocol: {0}")]
    Protocol(&'static str),
    #[error("{0} isn't a member")]
    NotMember(PublicKey),
    #[error("it didn't answer a ping")]
    Silent,
    #[error("the member was removed, or connected again")]
    Replaced,
}

struct Client {
    /// Tells connections of the same member apart
    id: u64,
    queue: mpsc::Sender<Vec<u8>>,
    dropped: u64,
    /// The connection ends when this goes away
    _open: oneshot::Sender<Infallible>,
}

/// What the relay knows about the other end of a connection
#[derive(Clone, Copy)]
struct Heard {
    last: Instant,
    /// It has sent a ping itself, so it answers them. Older devices don't.
    pings: bool,
}

#[derive(Default)]
struct Clients {
    by_key: HashMap<PublicKey, Client>,
    next_id: u64,
}

#[derive(Default)]
pub struct Relay(Mutex<Clients>);

/// Takes the connection off the list when it ends, however that happens
struct Registration<'a> {
    relay: &'a Relay,
    key: PublicKey,
    id: u64,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut clients = self.relay.clients();
        // The member may have connected again
        if clients
            .by_key
            .get(&self.key)
            .is_some_and(|c| c.id == self.id)
        {
            clients.by_key.remove(&self.key);
        }
    }
}

impl Relay {
    fn clients(&self) -> MutexGuard<'_, Clients> {
        // Every change is a single insert or remove, so nothing can be half done
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_connected(&self, key: &PublicKey) -> bool {
        self.clients().by_key.contains_key(key)
    }

    /// Call it after the member was removed, so that it can't connect again
    pub fn disconnect(&self, key: &PublicKey) {
        if self.clients().by_key.remove(key).is_some() {
            debug!(%key, "closing the relay connection of a removed member");
        }
    }

    /// Serves one connection until it ends, and returns why it ended. It's an error if the
    /// client didn't get in. `keepalive` is how long to be silent before sending a sign of
    /// life, and how long the client may be silent before it has to show one.
    pub async fn serve<S: AsyncRead + AsyncWrite>(
        &self,
        stream: S,
        keepalive: Duration,
        is_member: impl FnOnce(&PublicKey) -> io::Result<bool>,
    ) -> Result<End, End> {
        let (reader, writer) = split(stream);
        let (mut reader, mut writer) = (BufReader::new(reader), BufWriter::new(writer));

        let secret = SecretKey::generate().map_err(|e| io::Error::other(e.to_string()))?;
        let handshake = handshake(&mut reader, &mut writer, &secret);
        let (key, cipher) = timeout(HANDSHAKE_TIMEOUT, handshake).await??;

        let (queue, mut packets) = mpsc::channel(QUEUE);
        let (registration, closed) = self.register(key, queue.clone());
        // Only now. If the member is removed in between, `disconnect` finds the connection.
        if !is_member(&key)? {
            return Err(End::NotMember(key));
        }
        let info = seal(&cipher, br#"{"version":2}"#)?;
        write(&mut writer, &[message(SERVER_INFO, &[&info])]).await?;
        debug!(%key, id = registration.id, ?keepalive, "connected to the relay");

        let last = Instant::now();
        let (heard, hearing) = watch::channel(Heard { last, pings: false });
        let end = tokio::select! {
            end = self.receive(&mut reader, key, &heard) => end,
            () = silence(hearing, &queue, keepalive) => End::Silent,
            end = send(&mut writer, &mut packets, keepalive) => end,
            _ = closed => End::Replaced,
        };
        debug!(%key, id = registration.id, %end, "disconnected from the relay");
        Ok(end)
    }

    fn register(
        &self,
        key: PublicKey,
        queue: mpsc::Sender<Vec<u8>>,
    ) -> (Registration<'_>, oneshot::Receiver<Infallible>) {
        let (open, closed) = oneshot::channel();
        let mut clients = self.clients();
        let id = clients.next_id;
        clients.next_id += 1;
        let client = Client {
            id,
            queue,
            dropped: 0,
            _open: open,
        };
        // The newest wins: after a change of networks, the old one is dead but looks alive
        if let Some(old) = clients.by_key.insert(key, client) {
            debug!(%key, old = old.id, new = id, "connected again, closing the old connection");
        }
        let relay = self;
        (Registration { relay, key, id }, closed)
    }

    /// Reads what a member sends, until something ends it
    async fn receive<R: AsyncRead + Unpin>(
        &self,
        reader: &mut R,
        from: PublicKey,
        heard: &watch::Sender<Heard>,
    ) -> End {
        loop {
            let (kind, mut message) = match read(reader, MAX_MESSAGE).await {
                Ok(message) => message,
                Err(end) => return end,
            };
            heard.send_modify(|h| {
                h.last = Instant::now();
                h.pings |= kind == PING;
            });
            match kind {
                SEND_PACKET => {
                    let Some(to) = message.get_mut(HEADER..HEADER + KEY) else {
                        return End::Protocol("a packet without a receiver");
                    };
                    let mut key = [0; KEY];
                    key.copy_from_slice(to);
                    // Both directions look the same apart from the type and whose key it is
                    to.copy_from_slice(from.as_bytes());
                    self.queue(RECV_PACKET, message, &key.into());
                }
                PING => self.queue(PONG, message, &from),
                // As the protocol says, so clients can be newer than we are
                _ => trace!(kind, "ignored a message"),
            }
        }
    }

    fn queue(&self, kind: u8, mut message: Vec<u8>, to: &PublicKey) {
        if let Some(first) = message.first_mut() {
            *first = kind;
        }
        let size = message.len();
        let mut clients = self.clients();
        let Some(client) = clients.by_key.get_mut(to) else {
            // DERP can tell the sender, but libtelio ignores it and it would wake a phone
            return trace!(%to, size, "dropped, the receiver isn't connected");
        };
        if client.queue.try_send(message).is_ok() {
            return trace!(%to, size, "passed on");
        }
        client.dropped += 1;
        trace!(%to, size, "dropped, the receiver is too slow");
        // Once for each doubling, so that a slow member shows up without flooding the log
        if client.dropped.is_power_of_two() {
            debug!(%to, dropped = client.dropped, "the receiver is too slow");
        }
    }
}

/// Finds out who is connecting. The server's key is new each time, so the answer proves
/// that the client has its private key now, and can't be a recorded one.
async fn handshake<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R,
    writer: &mut W,
    secret: &SecretKey,
) -> Result<(PublicKey, SalsaBox), End> {
    let hello = message(SERVER_KEY, &[MAGIC, secret.public().as_bytes()]);
    write(writer, &[hello]).await?;

    let (kind, message) = read(reader, MAX_CLIENT_INFO).await?;
    if kind != CLIENT_INFO {
        return Err(End::Protocol("expected the client's key"));
    }
    let content = message.get(HEADER..).unwrap_or_default();
    let parts = content.split_first_chunk::<KEY>();
    let parts = parts.and_then(|(key, rest)| Some((key, rest.split_first_chunk::<NONCE>()?)));
    let Some((key, (nonce, sealed))) = parts else {
        return Err(End::Protocol("the client's key is too short"));
    };
    let key = PublicKey::from(*key);
    let cipher = SalsaBox::new(
        &crypto_box::PublicKey::from(*key.as_bytes()),
        &crypto_box::SecretKey::from(*secret.as_bytes()),
    );
    // Holds the version and what the client can do, nothing we need
    let opened = cipher.decrypt(nonce.into(), sealed);
    opened.map_err(|_| End::Protocol("the client doesn't have the private key"))?;
    Ok((key, cipher))
}

fn seal(cipher: &SalsaBox, text: &[u8]) -> Result<Vec<u8>, End> {
    let nonce = SalsaBox::generate_nonce(&mut OsRng);
    let sealed = cipher.encrypt(&nonce, text);
    let sealed = sealed.map_err(|_| End::Protocol("can't encrypt"))?;
    Ok([nonce.as_slice(), &sealed].concat())
}

/// Returns when a client is gone without having closed the connection. Silence alone doesn't
/// show that, as phones sleep, so it's asked first. TCP can't tell either: behind nginx, our
/// connection only goes that far.
async fn silence(
    mut hearing: watch::Receiver<Heard>,
    queue: &mpsc::Sender<Vec<u8>>,
    allowed: Duration,
) {
    loop {
        let Heard { last, pings } = *hearing.borrow_and_update();
        if last.elapsed() < allowed {
            sleep_until(last + allowed).await;
            continue;
        }
        if pings {
            trace!("silent for a while, asking whether it's still there");
            // When the queue is full, the packets in it show the same
            let _ = queue.try_send(message(PING, &[&[0; 8]]));
            if timeout(ANSWER_TIMEOUT, hearing.changed()).await.is_err() {
                return;
            }
        } else {
            let _ = hearing.changed().await;
        }
    }
}

/// Writes what the others sent to this member, until something ends it
async fn send<W: AsyncWrite + Unpin>(
    writer: &mut W,
    packets: &mut mpsc::Receiver<Vec<u8>>,
    keepalive: Duration,
) -> End {
    let mut batch = Vec::with_capacity(BATCH);
    loop {
        batch.clear();
        tokio::select! {
            count = packets.recv_many(&mut batch, BATCH) => if count == 0 {
                return End::Replaced;
            },
            _ = sleep(keepalive) => {
                trace!("nothing to send, showing that we're still here");
                batch.push(message(KEEPALIVE, &[]));
            }
        }
        match timeout(WRITE_TIMEOUT, write(writer, &batch)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return error.into(),
            Err(late) => return late.into(),
        }
    }
}

async fn write<W: AsyncWrite + Unpin>(writer: &mut W, messages: &[Vec<u8>]) -> io::Result<()> {
    for message in messages {
        writer.write_all(message).await?;
    }
    writer.flush().await
}

fn message(kind: u8, content: &[&[u8]]) -> Vec<u8> {
    let content = content.concat();
    // Our own messages are tiny
    let length = u32::try_from(content.len()).unwrap_or(u32::MAX);
    [&[kind], length.to_be_bytes().as_slice(), &content].concat()
}

/// Returns the type, and the message including its header
async fn read<R: AsyncRead + Unpin>(reader: &mut R, max: usize) -> Result<(u8, Vec<u8>), End> {
    let mut header = [0; HEADER];
    reader.read_exact(&mut header).await?;
    let [kind, length @ ..] = header;
    let length = usize::try_from(u32::from_be_bytes(length)).unwrap_or(usize::MAX);
    if length > max {
        return Err(End::Protocol("the message is too long"));
    }
    let mut message = vec![0; HEADER + length];
    let (start, content) = message.split_at_mut(HEADER);
    start.copy_from_slice(&header);
    reader.read_exact(content).await?;
    Ok((kind, message))
}

#[cfg(test)]
pub mod tests;
