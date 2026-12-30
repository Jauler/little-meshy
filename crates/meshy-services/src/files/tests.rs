use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{timeout, Instant};

use super::*;

/// A folder that is removed at the end of the test
struct Place {
    path: PathBuf,
    free: AtomicU64,
}

impl Place {
    fn new(name: &str) -> Arc<Self> {
        let name = format!("meshy-files-{}-{name}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(path.join("kept")).unwrap();
        let free = AtomicU64::new(100 << 30);
        Arc::new(Self { path, free })
    }

    /// Files that people can see
    fn kept(&self) -> Vec<String> {
        let files = fs::read_dir(self.path.join("kept")).unwrap();
        let mut names: Vec<_> = files
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn unfinished(&self) -> usize {
        fs::read_dir(&self.path).unwrap().count() - 1
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.path.join("kept").join(name)).unwrap()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

impl Folder for Place {
    fn clean(&self) -> io::Result<()> {
        Ok(())
    }
    fn free(&self) -> io::Result<u64> {
        Ok(self.free.load(Ordering::Relaxed))
    }
    fn create(&self, id: &str, _: &str) -> io::Result<File> {
        File::create_new(self.path.join(id))
    }
    fn keep(&self, id: &str, name: &str) -> io::Result<String> {
        let mut names = (0..).map(|n| numbered(name, n));
        let kept = self.path.join("kept");
        let name = names.find(|n| !kept.join(n).exists()).unwrap();
        fs::rename(self.path.join(id), kept.join(&name))?;
        Ok(name)
    }
    fn tell(&self, _: &str, _: &[String]) {}
    fn remove(&self, id: &str) -> io::Result<()> {
        fs::remove_file(self.path.join(id))
    }
}

fn member(name: &str, key: u8) -> meshy_core::config::Node {
    let key = meshy_core::keys::PublicKey::from([key; 32]);
    serde_json::from_value(json!({"name": name, "ip": "127.0.0.1", "key": key})).unwrap()
}

/// Everyone who connects is the phone
async fn start(place: &Arc<Place>) -> (Receiver, SocketAddr, UnboundedReceiver<Arrived>) {
    let (receiver, arrived) = Receiver::new(place.clone());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = receiver.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(server.clone().serve(stream, member("phone", 1)));
        }
    });
    (receiver, address, arrived)
}

fn data(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i * 7 + i / 251) as u8).collect()
}

async fn source(place: &Place, content: &[u8]) -> tokio::fs::File {
    // Not in the folder itself, where it would look like an unfinished one
    let path = place.path.with_extension("source");
    fs::write(&path, content).unwrap();
    let file = tokio::fs::File::open(&path).await.unwrap();
    fs::remove_file(path).unwrap();
    file
}

/// One request as text, and the answer up to the empty line
async fn ask(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), request: &str) -> String {
    stream.write_all(request.as_bytes()).await.unwrap();
    head(stream).await
}

async fn head(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut reader = BufReader::with_capacity(1, stream);
    let mut answer = String::new();
    while !answer.ends_with("\r\n\r\n") {
        let read = timeout(Duration::from_secs(5), reader.read_line(&mut answer));
        assert_ne!(read.await.unwrap().unwrap(), 0, "no answer: {answer}");
    }
    answer.to_lowercase()
}

/// A single request on a connection of its own
async fn once(to: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(to).await.unwrap();
    ask(&mut stream, &request(method, path, headers, body)).await
}

fn request(method: &str, path: &str, headers: &str, body: &str) -> String {
    let headers = headers.replace('\n', "\r\n");
    let length = body.len();
    let headers = if headers.contains("content-length") {
        headers
    } else {
        format!("content-length: {length}\r\n{headers}")
    };
    format!("{method} {path} HTTP/1.1\r\nhost: x\r\ntus-resumable: 1.0.0\r\n{headers}\r\n{body}")
}

const PART: &str = "content-type: application/offset+octet-stream\n";

/// Creates "a.txt" and returns its path
async fn create(to: SocketAddr, length: usize) -> String {
    let headers = format!("upload-length: {length}\nupload-metadata: x,filename YS50eHQ=\n");
    let answer = once(to, "POST", "/files/", &headers, "").await;
    assert!(answer.starts_with("http/1.1 201"), "{answer}");
    header(&answer, "location")
}

fn header(answer: &str, name: &str) -> String {
    let mut lines = answer.lines();
    let value = lines.find_map(|l| l.strip_prefix(&format!("{name}: ")));
    value
        .unwrap_or_else(|| panic!("no {name} in {answer}"))
        .into()
}

#[tokio::test]
async fn files_arrive_one_after_the_other() {
    let place = Place::new("arrive");
    let (receiver, address, mut arrived) = start(&place).await;
    let mut sender = Sender::new(move || Ok(address));
    let progress = sender.progress();

    let large = data(3_000_000);
    let file = source(&place, &large).await;
    sender.send("ąžuolas.jpg", &file).await.unwrap();
    assert_eq!(progress.borrow().sent, 3_000_000);
    sender.send("ąžuolas.jpg", &file).await.unwrap();
    let empty = source(&place, b"").await;
    sender.send("../empty", &empty).await.unwrap();

    assert_eq!(place.kept(), ["empty", "ąžuolas (1).jpg", "ąžuolas.jpg"]);
    assert!(place.read("ąžuolas (1).jpg") == large);
    assert_eq!(place.read("empty"), b"");
    assert_eq!(place.unfinished(), 0);
    for _ in 0..3 {
        arrived.try_recv().unwrap();
    }
    assert!(arrived.try_recv().is_err(), "each is counted once");
    receiver.remove_unfinished(Duration::ZERO).await;
    assert!(!receiver.has_uploads());
    assert_eq!(place.kept().len(), 3, "only unfinished ones are removed");
}

#[tokio::test]
async fn a_broken_connection_is_continued() {
    let place = Place::new("broken");
    let (_receiver, server, mut arrived) = start(&place).await;
    // Breaks the first connection in the middle, and counts what the others bring
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let rest = tokio::spawn(async move {
        let (first, _) = listener.accept().await.unwrap();
        let mut to = TcpStream::connect(server).await.unwrap();
        let (from, mut answers) = first.into_split();
        let (mut back, mut on) = to.split();
        let _ = tokio::join!(
            async {
                tokio::io::copy(&mut from.take(4_000_000), &mut on)
                    .await
                    .unwrap();
                on.shutdown().await
            },
            tokio::io::copy(&mut back, &mut answers)
        );
        drop((to, answers));
        let (mut second, _) = listener.accept().await.unwrap();
        let mut to = TcpStream::connect(server).await.unwrap();
        tokio::io::copy_bidirectional(&mut second, &mut to)
            .await
            .unwrap()
            .0
    });
    let content = data(10_000_000);
    let file = source(&place, &content).await;
    let mut sender = Sender::new(move || Ok(address));
    sender.send("film.mkv", &file).await.unwrap();
    drop(sender);
    assert!(place.read("film.mkv") == content);
    assert_eq!((place.kept().len(), place.unfinished()), (1, 0));
    let rest = rest.await.unwrap();
    assert!((5_000_000..7_000_000).contains(&rest), "sent {rest} again");
    arrived.try_recv().unwrap();
}

#[tokio::test]
async fn a_full_disk_refuses_files() {
    let place = Place::new("full");
    let (_receiver, address, _arrived) = start(&place).await;
    // 10 MB more than what has to stay free, and 6 of them are promised to another file
    place.free.store((1 << 30) + (10 << 20), Ordering::Relaxed);
    create(address, 6 << 20).await;
    let file = source(&place, &data(5 << 20)).await;
    let mut sender = Sender::new(move || Ok(address));
    let error = sender.send("a", &file).await.unwrap_err().to_string();
    assert!(error.contains("only 4 MB would fit"), "{error}");
    let file = source(&place, &data(4 << 20)).await;
    sender.send("a", &file).await.unwrap();
}

#[tokio::test]
async fn cancelling_removes_the_unfinished_file() {
    let place = Place::new("cancel");
    let (receiver, address, _arrived) = start(&place).await;
    let file = source(&place, b"").await;
    // Takes no space, and far longer than the test
    file.set_len(50 << 30).await.unwrap_err();
    let large = place.path.with_extension("large");
    let writable = File::create(&large).unwrap();
    writable.set_len(50 << 30).unwrap();
    let file = tokio::fs::File::open(&large).await.unwrap();
    fs::remove_file(large).unwrap();

    let mut sender = Sender::new(move || Ok(address));
    let mut progress = sender.progress();
    tokio::select! {
        result = sender.send("large", &file) => panic!("{result:?}"),
        _ = progress.wait_for(|p| p.sent > 5_000_000) => {}
    }
    assert_eq!(place.unfinished(), 1);
    sender.cancel().await;
    assert_eq!((place.unfinished(), receiver.has_uploads()), (0, false));
    assert!(place.kept().is_empty());
}

#[tokio::test]
async fn a_new_request_takes_over_from_one_that_hangs() {
    let place = Place::new("hangs");
    let (_receiver, address, _arrived) = start(&place).await;
    let upload = create(address, 10).await;
    let mut hanging = TcpStream::connect(address).await.unwrap();
    let headers = format!("{PART}upload-offset: 0\ncontent-length: 10\n");
    let start = request("PATCH", &upload, &headers, "01234");
    hanging.write_all(start.as_bytes()).await.unwrap();
    // Until it's stored
    let stored = || fs::metadata(place.path.join(upload.rsplit('/').next().unwrap()));
    while stored().unwrap().len() < 5 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let answer = once(address, "HEAD", &upload, "", "").await;
    assert_eq!(header(&answer, "upload-offset"), "5");
    assert_eq!(header(&answer, "upload-length"), "10");
    assert_eq!(header(&answer, "upload-metadata"), "x,filename ys50ehq=");
    assert_eq!(header(&answer, "cache-control"), "no-store");
    assert!(head(&mut hanging).await.starts_with("http/1.1 409"));

    let rest = format!("{PART}upload-offset: 5\n");
    let answer = once(address, "PATCH", &upload, &rest, "56789").await;
    assert!(answer.starts_with("http/1.1 204"), "{answer}");
    assert_eq!(header(&answer, "upload-offset"), "10");
    assert_eq!(place.read("a.txt"), b"0123456789");
}

#[tokio::test]
async fn a_lost_answer_does_no_harm() {
    let place = Place::new("lost");
    let (_receiver, address, mut arrived) = start(&place).await;
    let upload = create(address, 5).await;
    let mut stream = TcpStream::connect(address).await.unwrap();
    let all = request(
        "PATCH",
        &upload,
        &format!("{PART}upload-offset: 0\n"),
        "hello",
    );
    stream.write_all(all.as_bytes()).await.unwrap();
    let stored = timeout(Duration::from_secs(5), arrived.recv());
    stored.await.unwrap().unwrap();
    // Without reading the answer
    drop(stream);
    for _ in 0..2 {
        let answer = once(address, "HEAD", &upload, "", "").await;
        assert_eq!(header(&answer, "upload-offset"), "5");
    }
    assert_eq!(place.kept(), ["a.txt"]);
    assert!(arrived.try_recv().is_err(), "it's only counted once");
}

#[tokio::test]
async fn the_protocol_is_checked() {
    let place = Place::new("protocol");
    let (receiver, address, _arrived) = start(&place).await;
    let answer = once(address, "OPTIONS", "/files", "", "").await;
    assert!(answer.starts_with("http/1.1 204"), "{answer}");
    assert_eq!(header(&answer, "tus-version"), "1.0.0");
    assert_eq!(
        header(&answer, "tus-extension"),
        "creation,expiration,termination"
    );

    let upload = create(address, 5).await;
    let from = |offset: u32| format!("{PART}upload-offset: {offset}\n");
    for (status, method, path, headers, body) in [
        (
            403,
            "POST",
            "/files",
            "origin: http://x\nupload-length: 5\n",
            "",
        ),
        (403, "OPTIONS", "/files", "origin: http://x\n", ""),
        (400, "POST", "/files", "", ""),
        (404, "POST", "/other", "upload-length: 5\n", ""),
        (404, "HEAD", "/files/other", "", ""),
        (405, "PUT", &upload, "", ""),
        (405, "GET", "/files", "", ""),
        (400, "PATCH", &upload, PART, "hello"),
        (415, "PATCH", &upload, "upload-offset: 0\n", "hello"),
        (409, "PATCH", &upload, &from(3), "hello"),
        (413, "PATCH", &upload, &from(0), "hello, world"),
        // Nothing of all that has changed it
        (
            204,
            "POST",
            &upload,
            &format!("{}x-http-method-override: PATCH\n", from(0)),
            "hel",
        ),
        (204, "DELETE", &upload, "", ""),
        (404, "HEAD", &upload, "", ""),
    ] {
        let answer = once(address, method, path, headers, body).await;
        let what = format!("{method} {path} {headers}: {answer}");
        assert!(answer.starts_with(&format!("http/1.1 {status}")), "{what}");
        assert_eq!(header(&answer, "tus-resumable"), "1.0.0");
    }
    assert!(!receiver.has_uploads());
    assert_eq!((place.unfinished(), place.kept().len()), (0, 0));

    let mut stream = TcpStream::connect(address).await.unwrap();
    let old = "POST /files HTTP/1.1\r\nhost: x\r\ntus-resumable: 0.2.2\r\n\r\n";
    let answer = ask(&mut stream, old).await;
    assert!(answer.starts_with("http/1.1 412"), "{answer}");
    assert_eq!(header(&answer, "tus-version"), "1.0.0");
}

#[tokio::test]
async fn others_cannot_touch_an_upload() {
    let place = Place::new("others");
    let (receiver, address, _arrived) = start(&place).await;
    let upload = create(address, 5).await;
    let (mut laptop, server) = tokio::io::duplex(1000);
    tokio::spawn(receiver.serve(server, member("laptop", 2)));
    let answer = ask(&mut laptop, &request("DELETE", &upload, "", "")).await;
    assert!(answer.starts_with("http/1.1 404"), "{answer}");
    assert_eq!(place.unfinished(), 1);
}

#[tokio::test(start_paused = true)]
async fn silent_connections_end() {
    let place = Place::new("silent");
    let (receiver, _arrived) = Receiver::new(place.clone());
    let (mut client, server) = tokio::io::duplex(1000);
    tokio::spawn(receiver.serve(server, member("phone", 1)));
    ask(&mut client, &request("OPTIONS", "/files", "", "")).await;
    let since = Instant::now();
    client.read_to_end(&mut vec![]).await.unwrap();
    assert!(
        (STALL..STALL * 2).contains(&since.elapsed()),
        "{:?}",
        since.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn it_gives_up_on_a_device_that_never_answers() {
    let place = Place::new("never");
    let file = source(&place, b"hello").await;
    let mut asked = 0;
    let mut sender = Sender::new(|| {
        asked += 1;
        Err("nobody knows where it is".into())
    });
    let since = Instant::now();
    let error = sender.send("a", &file).await.unwrap_err();
    assert_eq!(error.to_string(), "nobody knows where it is");
    drop(sender);
    assert!(since.elapsed() <= Duration::from_secs(60) && asked > 3);
}

#[test]
fn the_person_hears_once_about_many_files() {
    let (phone, laptop) = (member("phone", 1), member("laptop", 2));
    let file = |from: &Node, name: &str| Arrived {
        from: from.key,
        name: name.into(),
    };
    let mut batches = Batches::default();
    batches.connected(&phone);
    batches.connected(&phone);
    batches.connected(&laptop);
    batches.arrived(file(&phone, "a"));
    batches.arrived(file(&laptop, "b"));
    assert_eq!(batches.disconnected(&phone), None, "it's still connected");
    batches.arrived(file(&phone, "c"));
    let names = batches.disconnected(&phone).unwrap();
    assert_eq!(names, ["a", "c"]);
    assert_eq!(batches.disconnected(&laptop).unwrap(), ["b"]);
    batches.connected(&phone);
    assert_eq!(batches.disconnected(&phone), None, "it has only looked");
}
