//! The network file: every node and relay, the same on all machines.

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::net::Ipv4Addr;
use std::ops::Range;

use ipnet::Ipv4Net;
use serde::Deserialize;
use toml::Spanned;

use crate::keys::PublicKey;

/// All mesh addresses are in here
pub const MESH_NET: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10);
/// libtelio's internal peers use the start of this range
const RESERVED_NET: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 24);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub ip: Ipv4Addr,
    pub key: PublicKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relay {
    pub host: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub tls: bool,
    pub key: PublicKey,
}

/// A valid network file
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub nodes: Vec<Node>,
    pub relays: Vec<Relay>,
}

/// The network as one node sees it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mesh {
    pub node: Node,
    pub peers: Vec<Node>,
    pub relays: Vec<Relay>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no node in the network file has this machine's public key, {0}")]
pub struct NotListed(pub PublicKey);

/// One thing wrong with the file
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// Counted from 1
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Everything wrong with the file, so it can be fixed in one go
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", .0.iter().map(Problem::to_string).collect::<Vec<_>>().join("\n"))]
pub struct Problems(pub Vec<Problem>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNetwork {
    #[serde(default)]
    node: Vec<RawNode>,
    #[serde(default)]
    relay: Vec<RawRelay>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNode {
    name: Spanned<String>,
    ip: Spanned<String>,
    key: Spanned<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRelay {
    host: Spanned<String>,
    ip: Spanned<String>,
    port: Spanned<u16>,
    #[serde(default = "yes")]
    tls: bool,
    key: Spanned<String>,
}

fn yes() -> bool {
    true
}

/// Collects problems together with where they are
struct Checker<'a> {
    text: &'a str,
    problems: Vec<Problem>,
}

impl Checker<'_> {
    fn line(&self, span: Range<usize>) -> usize {
        let before = self.text.as_bytes().iter().take(span.start);
        before.filter(|b| **b == b'\n').count() + 1
    }

    fn problem(&mut self, span: Range<usize>, message: impl Into<String>) {
        let line = self.line(span);
        let message = message.into();
        self.problems.push(Problem { line, message });
    }

    fn parse<T: std::str::FromStr>(&mut self, raw: &Spanned<String>, what: &str) -> Option<T> {
        let parsed = raw.get_ref().parse().ok();
        if parsed.is_none() {
            self.problem(raw.span(), format!("\"{}\" is not {what}", raw.get_ref()));
        }
        parsed
    }

    /// Reports values that appear more than once
    fn unique<T: Eq + Hash + fmt::Display>(
        &mut self,
        what: &str,
        values: impl Iterator<Item = (T, Range<usize>)>,
    ) {
        let mut seen = HashMap::new();
        for (value, span) in values {
            if let Some(first) = seen.get(&value) {
                let message = format!("{what} {value} is already used on line {first}");
                self.problem(span, message);
            } else {
                seen.insert(value, self.line(span));
            }
        }
    }

    fn node(&mut self, raw: &RawNode) -> Option<Node> {
        let name = raw.name.get_ref();
        let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if name.is_empty() || name.len() > 63 || !name.chars().all(valid) {
            let message = "a name has 1 to 63 lowercase letters, digits or dashes";
            self.problem(raw.name.span(), message);
        }
        let ip = self.parse::<Ipv4Addr>(&raw.ip, "an IPv4 address");
        if let Some(ip) = ip {
            if !MESH_NET.contains(&ip) {
                self.problem(raw.ip.span(), format!("{ip} is outside {MESH_NET}"));
            } else if RESERVED_NET.contains(&ip) {
                let message = format!("{ip} is in {RESERVED_NET}, which is reserved");
                self.problem(raw.ip.span(), message);
            }
        }
        let key = self.parse(&raw.key, "a public key");
        Some(Node {
            name: name.clone(),
            ip: ip?,
            key: key?,
        })
    }

    fn relay(&mut self, raw: &RawRelay) -> Option<Relay> {
        if raw.host.get_ref().is_empty() {
            self.problem(raw.host.span(), "the relay needs a host name or address");
        }
        if *raw.port.get_ref() == 0 {
            self.problem(raw.port.span(), "0 is not a usable port");
        }
        let ip = self.parse(&raw.ip, "an IPv4 address");
        let key = self.parse(&raw.key, "a public key");
        Some(Relay {
            host: raw.host.get_ref().clone(),
            ip: ip?,
            port: *raw.port.get_ref(),
            tls: raw.tls,
            key: key?,
        })
    }
}

impl Network {
    pub fn parse(text: &str) -> Result<Self, Problems> {
        let mut check = Checker {
            text,
            problems: vec![],
        };
        let raw: RawNetwork = match toml::from_str(text) {
            Ok(raw) => raw,
            Err(e) => {
                check.problem(e.span().unwrap_or_default(), e.message());
                return Err(Problems(check.problems));
            }
        };

        let nodes = raw.node.iter().filter_map(|n| check.node(n)).collect();
        let relays = raw.relay.iter().filter_map(|r| check.relay(r)).collect();
        // Compared as written, so entries with another problem are covered as well
        let nodes_of = |field: fn(&RawNode) -> &Spanned<String>| {
            raw.node
                .iter()
                .map(move |n| (field(n).get_ref().trim().to_owned(), field(n).span()))
        };
        check.unique("the name", nodes_of(|n| &n.name));
        check.unique("the address", nodes_of(|n| &n.ip));
        let relay_keys = raw
            .relay
            .iter()
            .map(|r| (r.key.get_ref().trim().to_owned(), r.key.span()));
        check.unique("the key", nodes_of(|n| &n.key).chain(relay_keys));
        if raw.node.is_empty() {
            check.problem(0..0, "there are no nodes, add a [[node]]");
        }
        if raw.relay.is_empty() {
            check.problem(0..0, "there is no relay, add a [[relay]]");
        }

        if check.problems.is_empty() {
            Ok(Self { nodes, relays })
        } else {
            check.problems.sort_by_key(|p| p.line);
            Err(Problems(check.problems))
        }
    }

    /// The network as the node with this key sees it
    pub fn mesh_for(&self, key: &PublicKey) -> Result<Mesh, NotListed> {
        let (own, peers): (Vec<_>, Vec<_>) =
            self.nodes.iter().cloned().partition(|n| n.key == *key);
        let node = own.into_iter().next().ok_or(NotListed(*key))?;
        Ok(Mesh {
            node,
            peers,
            relays: self.relays.clone(),
        })
    }
}

/// The block that adds a node to the network file
pub fn node_block(name: &str, ip: &str, key: &PublicKey) -> String {
    format!("[[node]]\nname = \"{name}\"\nip = \"{ip}\"\nkey = \"{key}\"\n")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::keys::SecretKey;

    /// A key that is the same in every run
    pub(crate) fn secret(n: u8) -> SecretKey {
        use base64::{engine::general_purpose::STANDARD, Engine};
        STANDARD.encode([n; 32]).parse().unwrap()
    }

    pub(crate) fn relay_block() -> String {
        format!(
            "[[relay]]\nhost = \"relay.lan\"\nip = \"192.0.2.1\"\nport = 443\nkey = \"{}\"\n",
            secret(200).public()
        )
    }

    /// Nodes n1, n2... with the addresses 100.64.1.1, 100.64.1.2...
    pub(crate) fn network(nodes: &[u8]) -> Network {
        let nodes = nodes.iter().map(|n| {
            node_block(
                &format!("n{n}"),
                &format!("100.64.1.{n}"),
                &secret(*n).public(),
            )
        });
        Network::parse(&(nodes.collect::<String>() + &relay_block())).unwrap()
    }

    fn problems(text: &str) -> Vec<String> {
        let Problems(problems) = Network::parse(text).unwrap_err();
        problems.iter().map(Problem::to_string).collect()
    }

    fn with_relay(nodes: &str) -> String {
        format!("{nodes}{}", relay_block())
    }

    #[test]
    fn a_valid_file_is_read() {
        let network = network(&[1, 2]);
        assert_eq!(network.nodes[1].name, "n2");
        assert_eq!(network.nodes[1].ip, Ipv4Addr::new(100, 64, 1, 2));
        assert_eq!(network.nodes[1].key, secret(2).public());
        let relay = &network.relays[0];
        assert_eq!((relay.host.as_str(), relay.port), ("relay.lan", 443));
        assert!(relay.tls, "TLS is on unless turned off");
    }

    #[test]
    fn tls_can_be_turned_off() {
        let text = with_relay(&node_block("a", "100.64.1.1", &secret(1).public()));
        let network = Network::parse(&(text + "tls = false\n")).unwrap();
        assert!(!network.relays[0].tls);
    }

    #[test]
    fn a_node_finds_itself_by_its_key() {
        let mesh = network(&[1, 2, 3]).mesh_for(&secret(2).public()).unwrap();
        assert_eq!(mesh.node.name, "n2");
        let peers: Vec<_> = mesh.peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(peers, ["n1", "n3"]);
        assert_eq!(mesh.relays.len(), 1);
    }

    #[test]
    fn an_unlisted_key_is_reported() {
        let key = secret(9).public();
        let error = network(&[1]).mesh_for(&key).unwrap_err();
        assert_eq!(error, NotListed(key));
        assert!(error.to_string().contains(&key.to_string()));
    }

    #[test]
    fn syntax_errors_name_the_line() {
        let found = problems("[[node]]\nname = \n");
        assert_eq!(found.len(), 1);
        assert!(found[0].starts_with("line 2: "), "{found:?}");
    }

    #[test]
    fn unknown_and_missing_fields_are_errors() {
        let node = node_block("a", "100.64.1.1", &secret(1).public());
        let unknown = problems(&with_relay(&format!("{node}colour = \"red\"\n")));
        assert!(unknown[0].starts_with("line 5: unknown field `colour`"));
        let missing = problems("[[node]]\nname = \"a\"\n");
        assert!(missing[0].contains("missing field `ip`"), "{missing:?}");
    }

    #[test]
    fn an_empty_file_says_what_to_add() {
        assert_eq!(
            problems(""),
            [
                "line 1: there are no nodes, add a [[node]]",
                "line 1: there is no relay, add a [[relay]]"
            ]
        );
    }

    #[test]
    fn all_problems_are_reported_at_once() {
        let text = with_relay(
            "[[node]]\nname = \"My Laptop\"\nip = \"10.0.0.1\"\nkey = \"abc\"\n\
             [[node]]\nname = \"b\"\nip = \"nowhere\"\nkey = \"abc\"\n",
        );
        assert_eq!(
            problems(&text),
            [
                "line 2: a name has 1 to 63 lowercase letters, digits or dashes",
                "line 3: 10.0.0.1 is outside 100.64.0.0/10",
                "line 4: \"abc\" is not a public key",
                "line 7: \"nowhere\" is not an IPv4 address",
                "line 8: \"abc\" is not a public key",
                "line 8: the key abc is already used on line 4",
            ]
        );
    }

    #[test]
    fn duplicates_and_reserved_addresses_are_rejected() {
        let key = secret(1).public();
        let text = node_block("a", "100.64.1.1", &key)
            + &node_block("a", "100.64.1.1", &secret(2).public())
            + &node_block("c", "100.64.0.5", &secret(200).public());
        let found = problems(&with_relay(&text));
        assert_eq!(found[0], "line 6: the name a is already used on line 2");
        assert_eq!(
            found[1],
            "line 7: the address 100.64.1.1 is already used on line 3"
        );
        assert_eq!(
            found[2],
            "line 11: 100.64.0.5 is in 100.64.0.0/24, which is reserved"
        );
        assert!(found[3].contains("already used on line 12"), "{found:?}");
        assert_eq!(found.len(), 4);
    }

    #[test]
    fn relays_are_checked_too() {
        let text = node_block("a", "100.64.1.1", &secret(1).public())
            + "[[relay]]\nhost = \"\"\nip = \"x\"\nport = 0\nkey = \"y\"\n";
        assert_eq!(
            problems(&text),
            [
                "line 6: the relay needs a host name or address",
                "line 7: \"x\" is not an IPv4 address",
                "line 8: 0 is not a usable port",
                "line 9: \"y\" is not a public key",
            ]
        );
    }
}
