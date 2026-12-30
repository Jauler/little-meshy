use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::*;
use crate::config::tests::{network, secret};
use crate::engine::tests::{spawn, Fake};
use crate::settings::Settings;
use crate::status::Link;

type Reply = Result<Answer, HubError>;

/// Answers what a test prepared, and `Unchanged` after that
#[derive(Clone)]
struct FakeHub {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    calls: mpsc::UnboundedSender<Call>,
    /// What it was told, and whether it takes it
    traffic: Arc<Mutex<Vec<Traffic>>>,
    is_old: Arc<AtomicBool>,
}

#[derive(Debug, PartialEq)]
enum Call {
    Network(Option<String>),
    Report(Report),
}

impl Hub for FakeHub {
    async fn network(&mut self, etag: Option<&str>) -> Reply {
        // The test may not listen any more
        let _ = self.calls.send(Call::Network(etag.map(Into::into)));
        // A real one takes a while, so tests can look in between
        tokio::task::yield_now().await;
        let reply = self.replies.lock().unwrap().pop_front();
        reply.unwrap_or(Ok(Answer::Unchanged))
    }
    async fn traffic(&mut self, traffic: &Traffic) -> Result<(), HubError> {
        self.traffic.lock().unwrap().push(traffic.clone());
        if self.is_old.load(Ordering::Relaxed) {
            return Err(HubError::Other("there is nothing here".into()));
        }
        Ok(())
    }
    async fn report(&mut self, report: &Report) -> Result<(), HubError> {
        let _ = self.calls.send(Call::Report(report.clone()));
        Ok(())
    }
}

struct Test {
    engine: Handle,
    os: Fake,
    contact: Contact,
    hub: FakeHub,
    calls: mpsc::UnboundedReceiver<Call>,
    saved: Arc<Mutex<Vec<Current>>>,
    _tasks: [JoinHandle<()>; 2],
}

/// The same type for all tests, or coverage takes them for separate code
fn saver(store: Arc<Mutex<Vec<Current>>>) -> impl FnMut(&Current) + Send {
    move |current| store.lock().unwrap().push(current.clone())
}

fn start(saved: Option<Current>, replies: impl IntoIterator<Item = Reply>) -> Test {
    let (engine, os, task) = spawn();
    let (sender, calls) = mpsc::unbounded_channel();
    let hub = FakeHub {
        replies: Arc::new(Mutex::new(replies.into_iter().collect())),
        calls: sender,
        traffic: Arc::default(),
        is_old: Arc::default(),
    };
    let contact = Contact::default();
    let store = Arc::new(Mutex::new(vec![]));
    let save = saver(store.clone());
    let (handle, contact2) = (engine.clone(), contact.clone());
    let member = run(hub.clone(), secret(1), saved, handle, contact2, save);
    Test {
        engine,
        os,
        contact,
        hub,
        calls,
        saved: store,
        _tasks: [task, tokio::spawn(member)],
    }
}

impl Test {
    async fn next(&mut self) -> Call {
        self.calls.recv().await.unwrap()
    }

    /// How long it takes until the hub is asked again
    async fn pause(&mut self) -> Duration {
        let start = Instant::now();
        while !matches!(self.next().await, Call::Network(_)) {}
        start.elapsed()
    }
}

fn current(nodes: &[u8], extra: serde_json::Value) -> Current {
    let settings = Settings {
        poll_minutes: 15,
        extra: serde_json::from_value(extra).unwrap(),
        ..Default::default()
    };
    let mesh = network(nodes).mesh_for(&secret(nodes[0]).public()).unwrap();
    Current {
        settings_id: settings.id(&mesh.peers),
        mesh,
        settings,
        services: vec![],
        run: vec![],
        offers_id: None,
    }
}

fn changed(current: &Current) -> Reply {
    Ok(Answer::Changed {
        current: Box::new(current.clone()),
        etag: Some("v1".into()),
    })
}

fn report(current: &Current, problem: Option<&str>) -> Call {
    Call::Report(Report {
        settings: current.settings_id.clone(),
        problem: problem.map(Into::into),
        services: vec![],
    })
}

#[tokio::test(start_paused = true)]
async fn the_network_is_used_saved_and_reported() {
    let wanted = current(&[1, 2], serde_json::json!({}));
    let mut test = start(None, [changed(&wanted)]);
    assert_eq!(test.next().await, Call::Network(None));
    assert_eq!(test.next().await, report(&wanted, None));
    let status = test.engine.status().await.unwrap().unwrap();
    assert_eq!(status.peers[0].name, "n2");
    assert_eq!(*test.saved.lock().unwrap(), std::slice::from_ref(&wanted));

    // The hub decides how often
    assert_eq!(test.pause().await, Duration::from_secs(15 * 60));
    assert_eq!(test.next().await, report(&wanted, None), "said again");
    test.contact.refresh();
    let start = Instant::now();
    assert_eq!(test.next().await, Call::Network(Some("v1".into())));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn the_network_from_last_time_works_without_the_hub() {
    let saved = current(&[1, 2], serde_json::json!({}));
    let down = || Err(HubError::Other("no route".into()));
    let mut test = start(Some(saved.clone()), [down(), down(), down(), down()]);
    assert_eq!(test.next().await, Call::Network(None));
    assert!(test.os.log().contains(&"mesh n2".into()));
    let mut pauses = vec![];
    for _ in 0..3 {
        pauses.push(test.pause().await.as_secs());
        assert_eq!(test.contact.state().problem.as_deref(), Some("no route"));
        assert_eq!(test.contact.state().updated, None);
    }
    assert_eq!(pauses, [10, 20, 40]);

    // It answers again, with what is in use already
    test.hub.replies.lock().unwrap().push_back(changed(&saved));
    test.pause().await;
    assert_eq!(test.next().await, report(&saved, None));
    assert_eq!(test.contact.state().problem, None);
    assert!(test.os.log().is_empty());
    assert!(test.saved.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn it_tells_when_the_hub_was_asked() {
    let wanted = current(&[1, 2], serde_json::json!({}));
    let mut test = start(None, [changed(&wanted)]);
    assert_eq!(test.contact.state(), Contacted::default());
    test.next().await;
    assert!(test.contact.state().asking);
    test.next().await;
    // Lets it get the answer to its report
    tokio::time::sleep(Duration::from_secs(1)).await;
    let state = test.contact.state();
    assert!(!state.asking && state.problem.is_none());
    assert!(state.updated.unwrap() <= SystemTime::now());
}

#[tokio::test(start_paused = true)]
async fn a_saved_network_of_another_key_is_not_used() {
    let mut test = start(Some(current(&[2, 1], serde_json::json!({}))), []);
    test.next().await;
    assert_eq!(test.engine.status().await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn pauses_never_get_longer_than_the_interval() {
    let down = std::iter::repeat_with(|| Err(HubError::NotMember)).take(20);
    let mut test = start(None, down);
    test.next().await;
    for _ in 0..19 {
        assert!(test.pause().await <= Duration::from_secs(300));
    }
    let problem = test.contact.state().problem.unwrap();
    assert!(problem.contains("isn't a member"), "{problem}");
}

#[tokio::test(start_paused = true)]
async fn settings_that_do_not_work_are_reported() {
    let bad = current(&[1, 2], serde_json::json!({"bad": true}));
    let mut test = start(None, [changed(&bad)]);
    test.next().await;
    assert_eq!(test.next().await, report(&bad, Some("bad features")));
}

#[tokio::test(start_paused = true)]
async fn nothing_is_reported_before_the_tunnel_runs() {
    let wanted = current(&[1, 2], serde_json::json!({}));
    let mut test = start(None, [changed(&wanted)]);
    test.os.fail(&["open"]);
    test.next().await;
    sleep(Duration::from_secs(60)).await;
    test.os.fail(&[]);
    assert_eq!(test.next().await, Call::Network(Some("v1".into())));
    assert_eq!(test.next().await, report(&wanted, None));
}

#[tokio::test(start_paused = true)]
async fn traffic_is_told_until_the_hub_takes_it() {
    let wanted = current(&[1, 2], serde_json::json!({}));
    let mut test = start(None, [changed(&wanted)]);
    test.hub.is_old.store(true, Ordering::Relaxed);
    test.os.link(2, Link::Direct);
    test.pause().await;
    let minute = || sleep(Duration::from_secs(60));
    minute().await;
    test.os.carry(2, 1_000_000, 0);
    test.pause().await;
    minute().await;
    test.os.carry(2, 5_000, 0);
    test.pause().await;
    minute().await;
    test.hub.is_old.store(false, Ordering::Relaxed);
    assert_eq!(test.contact.state().problem, None, "nothing else suffers");
    test.pause().await;
    test.pause().await;
    minute().await;

    let told = std::mem::take(&mut *test.hub.traffic.lock().unwrap());
    let told: Vec<_> = told.iter().map(|t| &t.peers[0]).collect();
    assert_eq!(told[0].key, secret(2).public());
    let sent: Vec<_> = told.iter().map(|p| p.direct.sent).collect();
    assert_eq!(sent, [0, 1_000_000, 1_005_000, 1_005_000, 1_005_000]);
    let peaks: Vec<_> = told.iter().map(|p| p.peak.sent).collect();
    assert_eq!(peaks, [0, 100_000, 100_000, 100_000, 0], "told once");
}

#[tokio::test(start_paused = true)]
async fn an_answer_for_another_device_is_not_used() {
    let mut test = start(None, [changed(&current(&[2, 1], serde_json::json!({})))]);
    test.next().await;
    sleep(Duration::from_secs(1)).await;
    assert!(test
        .contact
        .state()
        .problem
        .unwrap()
        .contains("another device"));
    assert_eq!(test.engine.status().await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn it_ends_with_the_engine() {
    for saved in [None, Some(current(&[1, 2], serde_json::json!({})))] {
        let (engine, inbox) = crate::engine::queue();
        drop(inbox);
        let hub = start(None, []).hub;
        let save = saver(Arc::default());
        run(hub, secret(1), saved, engine, Contact::default(), save).await;
    }
}
