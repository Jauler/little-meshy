//! Lets other nodes into networks behind this one: forwarding, NAT, and who may do that.
//!
//! The rules are a table of our own in nftables, so nothing else can get mixed up with them.
//! Only Docker needs rules in a chain of its own, as it drops what it doesn't know. See
//! doc/lan-routing.md for the reasons.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs;
use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;

use ipnet::Ipv4Net;
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::{debug, info};

use meshy_core::config::Access;
use meshy_core::Cause;

use super::context;

/// In the family `ip`, as older kernels have no NAT in `inet`
const TABLE: &str = "ip meshyd";
/// The set in our table with the interfaces that only forward because of us
const FORWARDING: &str = "forwarding";
/// Docker leaves this chain to others, and asks it first
const DOCKER: &str = "DOCKER-USER";
/// How our rules in there can be recognized
const MARK: &str = "--comment meshyd ";
/// Another program may hold a lock for a moment
const PATIENCE: Duration = Duration::from_secs(10);

/// What has to be there for others to get into the networks
#[derive(Debug, Default)]
pub struct Wanted<'a> {
    pub access: &'a [Access],
    /// Those that lead to the networks
    pub interfaces: BTreeSet<String>,
}

pub struct Gateway {
    /// The one to the other nodes
    interface: String,
    /// Our table, or nothing if there is none. Unknown at first, as a crash leaves it behind.
    table: Option<Option<Table>>,
    /// Interfaces that only forward because of us
    turned_on: BTreeSet<String>,
}

struct Table {
    /// What it was made with. Not known if it was left behind.
    script: String,
    /// How nft showed it right after that. It looks different from the script, but only changes
    /// when someone changes the table.
    listing: String,
}

impl Gateway {
    pub fn new(interface: &str) -> Self {
        Self {
            interface: interface.into(),
            table: None,
            turned_on: BTreeSet::new(),
        }
    }

    /// Whether anything had to be changed
    pub async fn apply(&mut self, wanted: Wanted<'_>) -> Result<bool, Cause> {
        if self.table.is_none() {
            self.find_leftovers().await?;
        }
        if wanted.access.is_empty() {
            return self.remove().await;
        }
        let missing = self.missing_forwarding(&wanted.interfaces);
        let unused = self.turned_on.difference(&wanted.interfaces).cloned();
        let unused: Vec<_> = unused.collect();
        self.turned_on.retain(|i| wanted.interfaces.contains(i));
        self.turned_on.extend(missing.iter().cloned());

        // Before the forwarding, so that nothing gets through unchecked
        let script = script(&self.interface, wanted.access, &self.turned_on);
        let mut changed = self.apply_table(script).await?;
        for interface in missing.iter().chain([&self.interface]) {
            changed |= set_forwarding(interface, true)?;
        }
        for interface in unused {
            changed |= set_forwarding(&interface, false)?;
        }
        changed |= self.apply_docker(wanted.access).await?;
        Ok(changed)
    }

    /// Removes everything, whether it's from this run or was left behind
    pub async fn remove(&mut self) -> Result<bool, Cause> {
        if self.table.is_none() {
            self.find_leftovers().await?;
        }
        if !matches!(self.table, Some(Some(_))) {
            return Ok(false);
        }
        info!("nobody gets into networks behind this machine any more");
        // Someone else may rely on it by now. The one to the other nodes counts too: what comes
        // in there would go on into our networks, with no rules left to stop it.
        if !forwards_everywhere() {
            for interface in self.turned_on.iter().chain([&self.interface]) {
                set_forwarding(interface, false)?;
            }
        }
        self.apply_docker(&[]).await?;
        // Comes last, as it's the sign that the rest may be there too
        run("nft", &[], Some(&empty_table("delete table"))).await?;
        self.turned_on.clear();
        self.table = Some(None);
        Ok(true)
    }

    async fn find_leftovers(&mut self) -> Result<(), Cause> {
        let arguments = ["-j", "list", "table", "ip", "meshyd"];
        let Some(found) = run("nft", &arguments, None).await.or_else(missing)? else {
            debug!("no firewall rules were left behind");
            self.table = Some(None);
            return Ok(());
        };
        let found: Value = serde_json::from_str(&found)?;
        let parts = found["nftables"].as_array().into_iter().flatten();
        let mut sets = parts.map(|p| &p["set"]);
        let elements = sets.find(|s| s["name"] == FORWARDING).map(|s| &s["elem"]);
        let elements = elements.and_then(Value::as_array).into_iter().flatten();
        let names = elements.filter_map(|e| e.as_str().map(Into::into));
        self.turned_on = names.collect();
        info!(turned_on = ?self.turned_on, "found firewall rules that a crash left behind");
        // Not known what it was made with, so it's made again
        self.table = Some(Some(Table {
            script: String::new(),
            listing: String::new(),
        }));
        Ok(())
    }

    /// Those that don't forward yet. If all interfaces are supposed to, someone else said so,
    /// and none is our concern any more.
    fn missing_forwarding(&mut self, interfaces: &BTreeSet<String>) -> Vec<String> {
        if forwards_everywhere() && !self.turned_on.is_empty() {
            debug!("all interfaces forward now, so none does only because of us");
            self.turned_on.clear();
        }
        let missing = interfaces.iter().filter(|i| forwards(i) == Some(false));
        missing.cloned().collect()
    }

    async fn apply_table(&mut self, script: String) -> Result<bool, Cause> {
        let listing = list().await?;
        if let Some(Some(table)) = &self.table {
            if table.script == script && Some(&table.listing) == listing.as_ref() {
                return Ok(false);
            }
        }
        debug!(script, ?listing, "the firewall rules differ, setting them");
        run("nft", &[], Some(&script)).await?;
        let listing = list().await?.unwrap_or_default();
        self.table = Some(Some(Table { script, listing }));
        Ok(true)
    }

    /// Docker drops everything it doesn't know, which no table of ours can undo. Our table
    /// still decides who gets through.
    async fn apply_docker(&self, access: &[Access]) -> Result<bool, Cause> {
        let interface = &self.interface;
        let rules = |a: &Access| {
            let network = a.network;
            [
                format!("-d {network} -i {interface} -m comment {MARK}-j ACCEPT"),
                format!("-s {network} -o {interface} -m comment {MARK}-j ACCEPT"),
            ]
        };
        let mut wanted: Vec<_> = access.iter().flat_map(rules).collect();
        let Some(listing) = docker_rules().await? else {
            return Ok(false);
        };
        let prefix = format!("-A {DOCKER} ");
        let present = listing.lines().filter_map(|l| l.strip_prefix(&prefix));
        let mut changes = vec![];
        for rule in present.filter(|r| r.contains(MARK)) {
            match wanted.iter().position(|w| w == rule) {
                Some(found) => drop(wanted.swap_remove(found)),
                None => changes.push(("-D", rule.to_owned())),
            }
        }
        changes.extend(wanted.into_iter().map(|rule| ("-I", rule)));
        for (what, rule) in &changes {
            debug!(what, rule, "changing Docker's chain for others");
            let mut arguments = vec!["-w", *what, DOCKER];
            arguments.extend(rule.split(' '));
            run("iptables", &arguments, None).await?;
        }
        Ok(!changes.is_empty())
    }
}

/// Creating it first makes this work whether or not there is one
fn empty_table(then: &str) -> String {
    format!("table {TABLE}\n{then} {TABLE}\n")
}

/// Replaces the table in one step, without a moment in which the old or no rules count
fn script(interface: &str, access: &[Access], turned_on: &BTreeSet<String>) -> String {
    let quoted = turned_on.iter().map(|i| format!("\"{i}\""));
    let elements = quoted.collect::<Vec<_>>().join(", ");
    let elements = if elements.is_empty() {
        elements
    } else {
        format!("elements = {{ {elements} }}")
    };
    let networks = access.iter().map(|a| a.network.to_string());
    let networks: Vec<_> = networks.collect();
    let (mut accept, mut masquerade, mut enter) = (String::new(), String::new(), String::new());
    for Access { network, from } in access.iter().filter(|a| !a.from.is_empty()) {
        let from = from.iter().map(|ip| ip.to_string());
        let from = from.collect::<Vec<_>>().join(", ");
        let who = format!("ip saddr {{ {from} }} ip daddr {network}");
        // Writing to a String can't fail
        let _ = writeln!(accept, "iifname \"{interface}\" {who} accept");
        let _ = writeln!(masquerade, "oifname != \"{interface}\" {who} masquerade");
    }
    for network in networks {
        let _ = writeln!(enter, "oifname \"{interface}\" ip saddr {network} drop");
    }
    let replace = empty_table("delete table");
    // The direction instead of "established", so that taking away an entry also ends
    // connections that are open already
    format!(
        "{replace}table {TABLE} {{
set {FORWARDING} {{
type ifname
{elements}
}}
chain forward {{
type filter hook forward priority 0; policy accept;
ct direction reply iifname \"{interface}\" accept
ct direction reply oifname \"{interface}\" accept
iifname \"{interface}\" ct status dnat accept
{accept}iifname \"{interface}\" drop
{enter}iifname @{FORWARDING} drop
}}
chain postrouting {{
type nat hook postrouting priority 100; policy accept;
{masquerade}}}
}}
"
    )
}

async fn list() -> Result<Option<String>, Cause> {
    let arguments = ["list", "table", "ip", "meshyd"];
    Ok(run("nft", &arguments, None).await.or_else(missing)?)
}

/// Nothing if there is no Docker
async fn docker_rules() -> Result<Option<String>, Failed> {
    match run("iptables", &["-w", "-S", DOCKER], None).await {
        // The one in Debian 12 also says this when there is no such chain
        Err(Failed::Refused(text)) if text.contains("is incompatible") => {
            let arguments = ["list", "chain", "ip", "filter", DOCKER];
            let chain = run("nft", &arguments, None).await.or_else(missing)?;
            chain.map_or(Ok(None), |_| Err(Failed::Refused(text)))
        }
        answer => answer.or_else(missing),
    }
}

#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error("the program {0} is missing, install the package {1}")]
    NoProgram(&'static str, &'static str),
    /// Such as a table or chain that doesn't exist
    #[error("{0}")]
    Refused(String),
    #[error("{0} didn't finish in time")]
    Slow(&'static str),
    #[error("can't run {0}: {1}")]
    Io(&'static str, std::io::Error),
}

/// For questions about something that may not be there
fn missing(failed: Failed) -> Result<Option<String>, Failed> {
    let is_missing = match &failed {
        Failed::NoProgram(..) => true,
        // Both nft and iptables say it like that, with a capital letter or not
        Failed::Refused(text) => {
            text.contains("No such file") || text.contains("No chain/target/match")
        }
        _ => false,
    };
    is_missing.then_some(None).ok_or(failed)
}

/// What the program answers. It's `Some`, to go well with [`missing`].
async fn run(
    program: &'static str,
    arguments: &[&str],
    input: Option<&str>,
) -> Result<Option<String>, Failed> {
    let mut command = Command::new(program);
    command.args(arguments);
    if input.is_some() {
        command.args(["-f", "-"]);
    }
    command
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let io = |e| Failed::Io(program, e);
    let mut child = command.spawn().map_err(|e| match e.kind() {
        ErrorKind::NotFound => Failed::NoProgram(
            program,
            if program == "nft" {
                "nftables"
            } else {
                program
            },
        ),
        _ => io(e),
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        // If it doesn't read all, it says why
        let _ = stdin.write_all(input.unwrap_or_default().as_bytes()).await;
    }
    let output = timeout(PATIENCE, child.wait_with_output()).await;
    let output = output.map_err(|_| Failed::Slow(program))?.map_err(io)?;
    if output.status.success() {
        return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(Failed::Refused(format!("{program}: {}", error.trim())))
}

fn switch(interface: &str) -> String {
    format!("/proc/sys/net/ipv4/conf/{interface}/forwarding")
}

/// Nothing if there is no such interface
fn forwards(interface: &str) -> Option<bool> {
    let text = fs::read_to_string(switch(interface)).ok()?;
    Some(text.trim() != "0")
}

/// Docker, among others, turns it on for all. We don't: it would think that someone else has
/// taken care of the firewall.
fn forwards_everywhere() -> bool {
    forwards("all") == Some(true)
}

fn set_forwarding(interface: &str, on: bool) -> Result<bool, Cause> {
    if forwards(interface).is_none_or(|now| now == on) {
        return Ok(false);
    }
    debug!(interface, on, "changing whether the interface forwards");
    let write = fs::write(switch(interface), if on { "1" } else { "0" });
    write.map_err(context(format!(
        "can't change the forwarding of {interface}"
    )))?;
    Ok(true)
}

/// Which of the networks it leads to, by the routes of the system
pub fn unknown(access: &[Access], routes: &[Ipv4Net]) -> Vec<Ipv4Net> {
    let networks = access.iter().map(|a| a.network);
    let is_known = |n: &Ipv4Net| routes.iter().any(|r| overlap(r, n));
    networks.filter(|n| !is_known(n)).collect()
}

/// Networks either contain each other or have nothing in common
pub fn overlap(a: &Ipv4Net, b: &Ipv4Net) -> bool {
    a.contains(b) || b.contains(a)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::super::tests::{ip, isolate};
    use super::*;

    fn net(text: &str) -> Ipv4Net {
        text.parse().unwrap()
    }

    fn access(network: &str, from: &[u8]) -> Access {
        let from = from.iter().map(|n| Ipv4Addr::new(100, 64, 1, *n));
        Access {
            network: net(network),
            from: from.collect(),
        }
    }

    fn wanted<'a>(access: &'a [Access], interfaces: &[&str]) -> Wanted<'a> {
        Wanted {
            access,
            interfaces: interfaces.iter().map(|i| (*i).into()).collect(),
        }
    }

    async fn program(name: &'static str, arguments: &str) -> String {
        let arguments: Vec<_> = arguments.split(' ').collect();
        let answer = run(name, &arguments, None).await;
        answer.unwrap().unwrap()
    }

    async fn rules() -> String {
        program("nft", "list ruleset").await
    }

    /// A machine with a tunnel and two other networks
    fn machine() -> Gateway {
        isolate();
        for name in ["meshy0", "lan0", "lan1"] {
            ip(&format!("link add {name} type dummy"));
        }
        // A new network gets it from the first one, where Docker may have turned it on
        set_forwarding("all", false).unwrap();
        Gateway::new("meshy0")
    }

    #[tokio::test]
    async fn everything_is_set_up_once_and_removed() {
        let mut gateway = machine();
        let lan = [access("192.168.1.0/24", &[2, 3]), access("10.0.0.0/8", &[])];
        assert!(!gateway.apply(wanted(&[], &[])).await.unwrap());
        assert_eq!(rules().await, "");

        assert!(gateway.apply(wanted(&lan, &["lan0"])).await.unwrap());
        let good = rules().await;
        let who = "ip saddr { 100.64.1.2, 100.64.1.3 } ip daddr 192.168.1.0/24";
        for rule in [
            format!("iifname \"meshy0\" {who} accept"),
            format!("oifname != \"meshy0\" {who} masquerade"),
        ] {
            assert!(good.contains(&rule), "{rule} is missing in {good}");
        }
        assert!(!good.contains("daddr 10.0.0.0/8"), "nobody may: {good}");
        let forwarding = ["meshy0", "lan0", "lan1", "all"].map(|i| forwards(i).unwrap());
        assert_eq!(forwarding, [true, true, false, false]);
        assert!(!gateway.apply(wanted(&lan, &["lan0"])).await.unwrap());
        assert_eq!(rules().await, good);

        // It moved to another network card
        assert!(gateway.apply(wanted(&lan, &["lan1"])).await.unwrap());
        assert_eq!(["lan0", "lan1"].map(forwards), [Some(false), Some(true)]);

        assert!(gateway.apply(wanted(&[], &[])).await.unwrap());
        assert_eq!(rules().await, "");
        assert_eq!(["lan1", "meshy0"].map(forwards), [Some(false); 2]);
        assert!(!gateway.remove().await.unwrap());
    }

    #[tokio::test]
    async fn changes_by_others_are_repaired_and_their_rules_stay() {
        let mut gateway = machine();
        let lan = [access("192.168.1.0/24", &[2])];
        gateway.apply(wanted(&lan, &["lan0"])).await.unwrap();
        let good = rules().await;
        for change in [
            "flush ruleset",
            "delete table ip meshyd",
            "flush chain ip meshyd forward",
            "add rule ip meshyd forward accept",
        ] {
            program("nft", change).await;
            assert_ne!(rules().await, good);
            assert!(gateway.apply(wanted(&lan, &["lan0"])).await.unwrap());
            assert_eq!(rules().await, good, "{change}");
        }
        set_forwarding("lan0", false).unwrap();
        assert!(gateway.apply(wanted(&lan, &["lan0"])).await.unwrap());
        assert_eq!(forwards("lan0"), Some(true));

        program("nft", "add table inet other").await;
        assert!(!gateway.apply(wanted(&lan, &["lan0"])).await.unwrap());
        gateway.remove().await.unwrap();
        assert_eq!(rules().await.trim(), "table inet other {\n}");
    }

    #[tokio::test]
    async fn docker_gets_its_own_rules() {
        let mut gateway = machine();
        let docker = || program("iptables", "-S DOCKER-USER");
        program("iptables", "-N DOCKER-USER").await;
        program("iptables", "-A DOCKER-USER -s 192.0.2.1/32 -j DROP").await;
        let before = docker().await;
        let lan = [access("192.168.1.0/24", &[2]), access("10.0.0.0/8", &[2])];
        gateway.apply(wanted(&lan, &[])).await.unwrap();
        let good = docker().await;
        let ours = |network: &str| {
            let to = format!("-A DOCKER-USER -d {network} -i meshy0 -m comment --comment meshyd");
            good.contains(&to)
        };
        assert!(ours("192.168.1.0/24") && ours("10.0.0.0/8"), "{good}");
        assert_eq!(good.lines().count(), before.lines().count() + 4);
        assert!(good.trim_end().ends_with("-s 192.0.2.1/32 -j DROP"));
        assert!(!gateway.apply(wanted(&lan, &[])).await.unwrap());

        // Docker starts again with an empty chain, then a network isn't wanted any more
        program("iptables", "-F DOCKER-USER").await;
        assert!(gateway.apply(wanted(&lan[..1], &[])).await.unwrap());
        assert_eq!(docker().await.lines().count(), 3);
        program("iptables", "-A DOCKER-USER -s 192.0.2.1/32 -j DROP").await;
        gateway.remove().await.unwrap();
        assert_eq!(docker().await, before);
    }

    #[tokio::test]
    async fn a_chain_for_docker_that_cannot_be_read_is_a_problem() {
        let mut gateway = machine();
        program("iptables", "-N DOCKER-USER").await;
        let rule = "add rule ip filter DOCKER-USER ct direction reply accept";
        program("nft", rule).await;
        let lan = [access("192.168.1.0/24", &[2])];
        let error = gateway.apply(wanted(&lan, &[])).await.unwrap_err();
        assert!(error.to_string().contains("incompatible"), "{error}");
    }

    #[tokio::test]
    async fn what_a_crash_left_behind_is_removed() {
        let mut crashed = machine();
        let lan = [access("192.168.1.0/24", &[2])];
        crashed.apply(wanted(&lan, &["lan0"])).await.unwrap();
        let good = rules().await;
        // Still wanted
        let mut next = Gateway::new("meshy0");
        assert!(next.apply(wanted(&lan, &["lan0"])).await.unwrap());
        assert_eq!(rules().await, good);
        assert_eq!(forwards("lan0"), Some(true));
        // Not any more
        let mut last = Gateway::new("meshy0");
        assert!(last.apply(wanted(&[], &[])).await.unwrap());
        assert_eq!(rules().await, "");
        assert_eq!(["lan0", "meshy0"].map(forwards), [Some(false); 2]);
    }

    #[tokio::test]
    async fn forwarding_that_others_need_stays_on() {
        let mut gateway = machine();
        let lan = [access("192.168.1.0/24", &[2])];
        set_forwarding("lan0", true).unwrap();
        gateway
            .apply(wanted(&lan, &["lan0", "lan1"]))
            .await
            .unwrap();
        let good = rules().await;
        assert!(good.contains("elements = { \"lan1\" }"), "{good}");
        // As Docker does when it starts later
        set_forwarding("all", true).unwrap();
        assert!(gateway
            .apply(wanted(&lan, &["lan0", "lan1"]))
            .await
            .unwrap());
        assert!(
            !rules().await.contains("elements = { \"lan"),
            "no longer ours"
        );
        assert!(!gateway
            .apply(wanted(&lan, &["lan0", "lan1"]))
            .await
            .unwrap());
        gateway.remove().await.unwrap();
        let forwarding = ["lan0", "lan1", "all"].map(forwards);
        assert_eq!(forwarding, [Some(true); 3]);
    }

    #[tokio::test]
    async fn a_missing_program_is_named() {
        let error = run("no-such-program", &[], None).await.unwrap_err();
        assert!(error
            .to_string()
            .contains("install the package no-such-program"));
        assert!(missing(error).unwrap().is_none());
        let error = run("nft", &["nonsense"], None).await.unwrap_err();
        assert!(missing(error).is_err());
    }

    #[test]
    fn networks_without_a_route_are_told() {
        let lans = ["192.168.1.0/24", "10.0.0.0/8", "172.16.0.0/16"].map(|n| access(n, &[]));
        let routes = ["192.168.0.0/16", "10.5.0.0/16"].map(net);
        assert_eq!(unknown(&lans, &routes), [net("172.16.0.0/16")]);
    }
}
