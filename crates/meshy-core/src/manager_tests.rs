use serde::Deserialize;
use serde_json::json;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::*;
use crate::config::tests::{network, secret};
use crate::services;
use crate::settings::Settings;

/// What the fake service noticed
#[derive(Debug, PartialEq)]
enum Did {
    Start {
        max: u32,
        last: Option<Value>,
    },
    Reload {
        max: u32,
    },
    Stop,
    /// Also when it was ended by force
    End,
}

/// What a test wants it to do
enum Do {
    Ready(u32),
    LongContact,
    Status(&'static str),
    Refuse,
    Finish,
    Fail(&'static str),
    Crash,
}

#[derive(Deserialize)]
struct FakeConfig {
    max: u32,
}

/// Does nothing by itself, so that tests see each step
struct Fake {
    offer: Offer,
    /// Whether it ends when it's asked to
    obeys: bool,
    did: mpsc::UnboundedSender<Did>,
    orders: tokio::sync::Mutex<mpsc::UnboundedReceiver<Do>>,
}

struct End(mpsc::UnboundedSender<Did>);

impl Drop for End {
    fn drop(&mut self) {
        let _ = self.0.send(Did::End);
    }
}

impl Service for Fake {
    fn describe(&self) -> Offer {
        self.offer.clone()
    }

    fn run(&self, mut context: Context) -> Running<'_> {
        Box::pin(async move {
            let _end = End(self.did.clone());
            let mut orders = self.orders.lock().await;
            let max = context.config::<FakeConfig>()?.max;
            let last = context.last_contact().cloned();
            let own = context.manager().member(context.address().into());
            assert_eq!(own.unwrap().key, secret(1).public());
            self.did.send(Did::Start { max, last })?;
            loop {
                tokio::select! {
                    event = context.next() => match event {
                        Event::Reload => {
                            let max = context.config::<FakeConfig>()?.max;
                            self.did.send(Did::Reload { max })?;
                        }
                        Event::Stop => {
                            self.did.send(Did::Stop)?;
                            context.status("nobody listens any more");
                            if self.obeys {
                                return Ok(());
                            }
                            std::future::pending::<()>().await;
                        }
                    },
                    Some(order) = orders.recv() => match order {
                        Do::Ready(port) => context.ready(json!({"port": port})),
                        Do::LongContact => context.ready(json!("a".repeat(MAX_CONTACT))),
                        Do::Status(text) => context.status(text),
                        Do::Refuse => {
                            context.refuse("too much");
                            // The one before is back
                            assert_eq!(context.config::<FakeConfig>()?.max, 1);
                        }
                        Do::Finish => return Ok(()),
                        Do::Fail(why) => return Err(why.into()),
                        Do::Crash => panic!("as the test wants"),
                    },
                }
            }
        })
    }
}

struct Test {
    manager: Manager,
    runner: JoinHandle<()>,
    did: mpsc::UnboundedReceiver<Did>,
    orders: mpsc::UnboundedSender<Do>,
    current: Current,
}

fn name() -> ServiceName {
    "fake".parse().unwrap()
}

fn test_with(change: impl FnOnce(&mut Fake)) -> Test {
    let option = json!({"name": "max", "label": "Max", "kind": "number",
                        "min": 1, "max": 9, "default": 1});
    let offer = json!({"name": "fake", "title": "Fake", "can_reload": true, "options": [option]});
    let (did_sender, did) = mpsc::unbounded_channel();
    let (orders, orders_receiver) = mpsc::unbounded_channel();
    let mut fake = Fake {
        offer: serde_json::from_value(offer).unwrap(),
        obeys: true,
        did: did_sender,
        orders: tokio::sync::Mutex::new(orders_receiver),
    };
    // Offered but never wanted
    let mut idle = fake.offer.clone();
    idle.name = "idle".parse().unwrap();
    let idle = Fake {
        offer: idle,
        obeys: true,
        did: fake.did.clone(),
        orders: tokio::sync::Mutex::new(mpsc::unbounded_channel().1),
    };
    change(&mut fake);
    let (manager, runner) = new(vec![Arc::new(idle), Arc::new(fake)], Contact::default());
    let current = Current {
        mesh: network(&[1, 2]).mesh_for(&secret(1).public()).unwrap(),
        settings: Settings::default(),
        settings_id: "a".into(),
        services: vec![],
        run: vec![],
        offers_id: None,
    };
    Test {
        manager,
        runner: tokio::spawn(runner.run()),
        did,
        orders,
        current,
    }
}

fn test() -> Test {
    test_with(|_| {})
}

fn run_with(max: u32, rules: Rules) -> Run {
    let config = json!({"max": max}).as_object().unwrap().clone();
    Run::new(name(), config, rules)
}

fn started(max: u32) -> Did {
    Did::Start { max, last: None }
}

fn restarted(max: u32) -> Did {
    let last = Some(json!({"port": 7}));
    Did::Start { max, last }
}

impl Test {
    fn want(&mut self, run: Option<Run>) {
        self.current.run = run.into_iter().collect();
        self.manager.apply(&self.current, &secret(1));
    }

    fn enable(&mut self, max: u32) {
        self.want(Some(run_with(max, Rules::default())));
    }

    /// The next thing it does, and how many seconds that took
    async fn next(&mut self) -> (Did, u64) {
        let start = Instant::now();
        let did = self.did.recv().await.unwrap();
        (did, start.elapsed().as_secs())
    }

    async fn expect<const N: usize>(&mut self, all: [Did; N]) {
        for expected in all {
            assert_eq!(self.next().await.0, expected);
        }
    }

    /// Turned on, and working
    async fn up(&mut self) {
        self.enable(1);
        self.expect([started(1)]).await;
        self.tell(Do::Ready(7)).await;
        assert_eq!(self.state(), ServiceState::Running);
    }

    /// Tells the service to do something, and gives the manager time to notice
    async fn tell(&self, order: Do) {
        assert!(self.orders.send(order).is_ok());
        self.settle().await;
    }

    async fn settle(&self) {
        sleep(Duration::from_millis(1)).await;
    }

    fn report(&self) -> ServiceReport {
        self.manager.reports().remove(0)
    }

    fn state(&self) -> ServiceState {
        self.report().state
    }
}

#[tokio::test(start_paused = true)]
async fn runs_what_is_wanted_until_it_is_not() {
    let mut test = test();
    test.settle().await;
    assert_eq!(test.manager.reports(), []);
    assert_eq!(test.manager.offers().services[1].name, name());

    test.enable(1);
    test.expect([started(1)]).await;
    test.settle().await;
    assert_eq!(test.state(), ServiceState::Starting);
    assert_eq!(test.report().contact, None);

    test.tell(Do::Status("fine")).await;
    test.tell(Do::Ready(7)).await;
    let expected = ServiceReport {
        name: name(),
        state: ServiceState::Running,
        config_id: run_with(1, Rules::default()).config_id,
        problem: None,
        contact: Some(json!({"port": 7})),
        restarts: 0,
        status: "fine".into(),
    };
    assert_eq!(test.report(), expected);

    // The same again changes nothing
    test.enable(1);
    test.settle().await;
    test.want(None);
    test.expect([Did::Stop, Did::End]).await;
    test.settle().await;
    assert_eq!(test.manager.reports(), []);
}

#[tokio::test(start_paused = true)]
async fn unknown_services_are_ignored() {
    let mut test = test();
    let mut run = run_with(1, Rules::default());
    run.name = "other".parse().unwrap();
    test.want(Some(run));
    test.settle().await;
    assert_eq!(test.manager.reports(), []);
    assert!(test.did.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn failures_are_retried_after_longer_and_longer_waits() {
    let mut test = test();
    test.enable(1);
    test.expect([started(1)]).await;
    for (restarts, wait) in [
        (0, 10),
        (1, 20),
        (2, 40),
        (3, 80),
        (4, 160),
        (5, 300),
        (6, 300),
    ] {
        test.tell(Do::Fail("no disk")).await;
        test.expect([Did::End]).await;
        let report = test.report();
        assert_eq!(report.state, ServiceState::Failed);
        assert_eq!(report.problem.unwrap(), "no disk");
        assert_eq!(report.restarts, restarts);
        let (did, secs) = test.next().await;
        assert_eq!(did, started(1));
        assert!(secs.abs_diff(wait) <= 1, "{secs} instead of {wait}");
        // It isn't known yet whether this one works
        test.settle().await;
        assert_eq!(test.state(), ServiceState::Failed);
    }
    test.tell(Do::Ready(7)).await;
    let report = test.report();
    assert_eq!(
        (report.state, report.problem),
        (ServiceState::Running, None)
    );
    assert_eq!(report.restarts, 7);

    // After it worked for a while, it starts with the short wait again
    sleep(STABLE).await;
    test.tell(Do::Fail("no disk")).await;
    test.expect([Did::End]).await;
    let (did, secs) = test.next().await;
    assert_eq!(did, restarted(1));
    assert!(secs <= 10, "{secs}");
}

#[tokio::test(start_paused = true)]
async fn a_crash_is_a_failure() {
    let mut test = test();
    test.up().await;
    test.tell(Do::Crash).await;
    test.expect([Did::End]).await;
    test.settle().await;
    assert_eq!(test.report().problem.unwrap(), "it crashed");
    test.expect([restarted(1)]).await;
}

#[tokio::test(start_paused = true)]
async fn the_rules_decide_about_restarts() {
    for (restart, end, starts_again, state) in [
        (Restart::Failure, Do::Finish, false, ServiceState::Ended),
        (Restart::Always, Do::Finish, true, ServiceState::Ended),
        (Restart::Never, Do::Fail("bad"), false, ServiceState::Failed),
        (Restart::Always, Do::Fail("bad"), true, ServiceState::Failed),
    ] {
        let mut test = test();
        let rules = Rules {
            restart,
            ..Rules::default()
        };
        test.want(Some(run_with(1, rules)));
        test.expect([started(1)]).await;
        test.tell(end).await;
        test.expect([Did::End]).await;
        test.settle().await;
        assert_eq!(test.state(), state);
        sleep(Duration::from_secs(3600)).await;
        assert_eq!(test.did.try_recv().is_ok(), starts_again, "{restart:?}");

        if !starts_again {
            // Other rules are used at once, without other values
            let always = Rules {
                restart: Restart::Always,
                ..rules
            };
            test.want(Some(run_with(1, always)));
            test.expect([started(1)]).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn other_values_are_tried_right_after_a_failure() {
    let mut test = test();
    test.enable(1);
    test.expect([started(1)]).await;
    test.tell(Do::Fail("bad value")).await;
    test.expect([Did::End]).await;
    test.enable(2);
    assert_eq!(test.next().await, (started(2), 0));
    test.settle().await;
    assert_eq!((test.report().problem, test.report().restarts), (None, 0));

    test.tell(Do::Fail("bad value")).await;
    test.expect([Did::End]).await;
    test.want(None);
    test.settle().await;
    assert_eq!(test.manager.reports(), []);
}

#[tokio::test(start_paused = true)]
async fn reloads_without_a_restart() {
    let mut test = test();
    test.up().await;
    test.enable(2);
    test.expect([Did::Reload { max: 2 }]).await;
    // One more has to wait for the answer
    test.enable(3);
    test.settle().await;
    assert!(test.did.try_recv().is_err());
    let id = |max| run_with(max, Rules::default()).config_id;
    assert_eq!(test.report().config_id, id(1), "not in use yet");
    test.tell(Do::Ready(7)).await;
    assert_eq!(test.report().config_id, id(2));
    test.expect([Did::Reload { max: 3 }]).await;
    test.tell(Do::Ready(8)).await;
    assert_eq!(test.report().config_id, id(3));
    assert_eq!(test.report().contact, Some(json!({"port": 8})));
}

#[tokio::test(start_paused = true)]
async fn a_refused_config_leaves_the_old_one_in_use() {
    let mut test = test();
    test.up().await;
    test.tell(Do::Refuse).await;
    assert_eq!(test.report().problem, None, "nobody asked");
    test.enable(2);
    test.expect([Did::Reload { max: 2 }]).await;
    test.tell(Do::Refuse).await;
    let report = test.report();
    assert_eq!(report.state, ServiceState::Running);
    assert_eq!(report.problem.unwrap(), "too much");
    let id = |max| run_with(max, Rules::default()).config_id;
    assert_eq!(report.config_id, id(2), "the problem belongs to this one");

    // Not asked again and again
    sleep(Duration::from_secs(3600)).await;
    assert!(test.did.try_recv().is_err());
    test.enable(1);
    test.settle().await;
    assert_eq!(
        (test.report().problem, test.report().config_id),
        (None, id(1))
    );
    test.enable(2);
    test.expect([Did::Reload { max: 2 }]).await;
}

#[tokio::test(start_paused = true)]
async fn restarts_when_it_cannot_reload() {
    let mut test = test_with(|fake| fake.offer.can_reload = false);
    test.up().await;
    test.enable(2);
    test.expect([Did::Stop, Did::End, restarted(2)]).await;
    // Neither while it's still starting
    test.enable(3);
    test.expect([Did::Stop, Did::End, restarted(3)]).await;
    test.settle().await;
    assert_eq!(
        (test.state(), test.report().restarts),
        (ServiceState::Starting, 0)
    );
}

#[tokio::test(start_paused = true)]
async fn another_address_needs_a_restart() {
    let mut test = test();
    test.up().await;
    test.current.mesh.node.ip = "100.64.1.99".parse().unwrap();
    test.enable(1);
    test.expect([Did::Stop, Did::End, restarted(1)]).await;
}

#[tokio::test(start_paused = true)]
async fn slow_starts_and_reloads_are_failures() {
    let mut test = test();
    test.enable(1);
    test.expect([started(1)]).await;
    assert_eq!(test.next().await, (Did::Stop, 60));
    test.expect([Did::End]).await;
    test.settle().await;
    assert_eq!(test.report().problem.unwrap(), "it wasn't ready after 60 s");
    test.expect([started(1)]).await;
    test.tell(Do::Ready(7)).await;

    test.enable(2);
    test.expect([Did::Reload { max: 2 }]).await;
    assert_eq!(test.next().await, (Did::Stop, 60));
    test.expect([Did::End, restarted(2)]).await;
}

#[tokio::test(start_paused = true)]
async fn ends_by_force_what_does_not_stop() {
    let mut test = test_with(|fake| fake.obeys = false);
    test.up().await;
    test.want(None);
    test.expect([Did::Stop]).await;
    test.settle().await;
    assert_eq!(test.state(), ServiceState::Stopping);
    // Only one can run at a time
    test.enable(2);
    let (did, secs) = test.next().await;
    assert_eq!(did, Did::End);
    assert!((9..=10).contains(&secs), "{secs}");
    test.expect([restarted(2)]).await;
}

#[tokio::test(start_paused = true)]
async fn restarts_as_planned() {
    let mut test = test();
    let rules = Rules {
        restart_every_hours: 24,
        ..Rules::default()
    };
    test.want(Some(run_with(1, rules)));
    test.expect([started(1)]).await;
    test.tell(Do::Ready(7)).await;
    let (did, secs) = test.next().await;
    assert_eq!(did, Did::Stop);
    assert!(secs.abs_diff(24 * 3600) <= 1, "{secs}");
    test.expect([Did::End, restarted(1)]).await;
    assert_eq!(test.report().restarts, 0);
}

#[tokio::test(start_paused = true)]
async fn long_answers_are_limited() {
    let mut test = test();
    test.up().await;
    let long: &str = "ą".repeat(300).leak();
    test.tell(Do::Status(long)).await;
    assert_eq!(test.report().status.chars().count(), MAX_STATUS);

    // Sent to every device, but can't just be cut
    test.tell(Do::LongContact).await;
    test.expect([Did::Stop, Did::End]).await;
    test.settle().await;
    let problem = test.report().problem.unwrap();
    assert_eq!(problem, "its contact is longer than 1024 bytes");
}

#[tokio::test(start_paused = true)]
async fn the_hub_hears_early_only_about_what_matters() {
    let mut test = test();
    let mut manager = test.manager.clone();
    let mut news = async || timeout_news(&mut manager).await;
    assert!(!news().await);
    test.enable(1);
    test.expect([started(1)]).await;
    assert!(!news().await, "it isn't known yet whether it works");
    test.tell(Do::Ready(7)).await;
    assert!(news().await);
    test.tell(Do::Status("fine")).await;
    assert!(!news().await);
    test.tell(Do::Fail("bad")).await;
    assert!(news().await);
}

async fn timeout_news(manager: &mut Manager) -> bool {
    let news = tokio::time::timeout(Duration::from_millis(5), manager.news());
    news.await.is_ok()
}

#[tokio::test(start_paused = true)]
async fn knows_who_runs_what() {
    let mut test = test();
    let mut manager = test.manager.clone();
    let (own, other) = (secret(1).public(), secret(2).public());
    let service = |member, port| services::Service {
        name: name(),
        member,
        contact: json!({"port": port}),
    };
    test.current.services = vec![
        service(own, 7),
        service(other, 8),
        service(secret(9).public(), 9),
    ];
    test.enable(1);
    manager.changed().await;
    let found = manager.find(&name());
    let found: Vec<_> = found.iter().map(|p| (p.member.key, &p.contact)).collect();
    assert_eq!(
        found,
        [(own, &json!({"port": 7})), (other, &json!({"port": 8}))]
    );
    assert_eq!(manager.find(&"other".parse().unwrap()), []);
    assert_eq!(manager.providers(), manager.find(&name()));
    let ip = test.current.mesh.peers[0].node.ip;
    assert_eq!(manager.member(ip.into()).unwrap().key, other);
    assert_eq!(manager.member("192.168.1.1".parse().unwrap()), None);
    // After a restart of the device, its last contact comes from the hub
    test.expect([restarted(1)]).await;

    test.manager.forget();
    manager.changed().await;
    assert_eq!(manager.find(&name()), []);
    test.expect([Did::Stop, Did::End]).await;
}

#[tokio::test(start_paused = true)]
async fn ends_after_all_services() {
    let mut test = test();
    test.up().await;
    test.manager.stop();
    test.expect([Did::Stop, Did::End]).await;
    test.runner.await.unwrap();
    while timeout_news(&mut test.manager).await {}
}

#[tokio::test(start_paused = true)]
async fn asks_the_hub_again_but_not_too_often() {
    let contact = Contact::default();
    let (manager, _runner) = new(vec![], contact);
    let start = Instant::now();
    // Nobody answers here
    manager.refresh().await;
    assert_eq!(start.elapsed().as_secs(), 30);
    manager.refresh().await;
    assert_eq!(start.elapsed().as_secs(), 30);
    sleep(REFRESH).await;
    manager.refresh().await;
    assert_eq!(start.elapsed().as_secs(), 120);
}

#[tokio::test(start_paused = true)]
async fn members_can_prove_that_they_said_something() {
    let manager_of = |n: u8| {
        let (manager, _runner) = new(vec![], Contact::default());
        let current = Current {
            mesh: network(&[1, 2]).mesh_for(&secret(n).public()).unwrap(),
            settings: Settings::default(),
            settings_id: "a".into(),
            services: vec![],
            run: vec![],
            offers_id: None,
        };
        manager.apply(&current, &secret(n));
        manager
    };
    let (one, two) = (manager_of(1), manager_of(2));
    let [first, second] = [1, 2].map(|n| secret(n).public());
    let said: &[&[u8]] = &[b"hello", b"7"];
    let proof = one.prove(&name(), &second, said).unwrap();
    assert!(two.is_proven(&name(), &first, said, &proof));

    assert!(!two.is_proven(&name(), &first, &[b"hello7"], &proof));
    let other = "other".parse().unwrap();
    assert!(!two.is_proven(&other, &first, said, &proof));
    let third = secret(3).public();
    assert!(!two.is_proven(&name(), &third, said, &proof));
    // It can't be sent back to where it came from
    assert!(!one.is_proven(&name(), &second, said, &proof));

    one.forget();
    assert_eq!(one.prove(&name(), &second, said), None);
    assert!(!one.is_proven(&name(), &second, said, &proof));
}
