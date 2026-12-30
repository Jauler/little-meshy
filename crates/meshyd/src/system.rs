//! What a report tells about this computer.

use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};

/// A bad network card or cable explains a lot that looks like our fault
pub fn describe() -> Value {
    let read = |path| {
        fs::read_to_string(path)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    json!({
        "kernel": read("/proc/sys/kernel/osrelease"),
        "uptime_and_idle_secs": read("/proc/uptime"),
        "network_cards": network_cards(Path::new("/sys/class/net")),
    })
}

/// The state of each, and all counters of errors that aren't zero
fn network_cards(folder: &Path) -> Value {
    let mut cards = Map::new();
    for card in fs::read_dir(folder).into_iter().flatten().flatten() {
        let mut data = Map::new();
        for name in ["operstate", "speed", "mtu", "carrier_changes"] {
            // Not all of them have a speed
            if let Ok(value) = fs::read_to_string(card.path().join(name)) {
                data.insert(name.into(), value.trim().into());
            }
        }
        let counters = fs::read_dir(card.path().join("statistics"));
        for counter in counters.into_iter().flatten().flatten() {
            let name = counter.file_name().to_string_lossy().into_owned();
            let value = fs::read_to_string(counter.path()).unwrap_or_default();
            let value: u64 = value.trim().parse().unwrap_or_default();
            if value > 0 && (name.contains("error") || name.contains("dropped")) {
                data.insert(name, value.into());
            }
        }
        cards.insert(card.file_name().to_string_lossy().into_owned(), data.into());
    }
    cards.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_cards_are_told_with_their_errors() {
        let folder = std::env::temp_dir().join(format!("meshyd-{}-cards", std::process::id()));
        let card = folder.join("eth0");
        fs::create_dir_all(card.join("statistics")).unwrap();
        for (name, value) in [
            ("operstate", "up\n"),
            ("statistics/rx_errors", "5\n"),
            ("statistics/tx_errors", "0\n"),
            ("statistics/rx_bytes", "9\n"),
        ] {
            fs::write(card.join(name), value).unwrap();
        }
        let cards = network_cards(&folder);
        assert_eq!(cards, json!({"eth0": {"operstate": "up", "rx_errors": 5}}));
        assert_eq!(network_cards(&folder.join("missing")), json!({}));
        fs::remove_dir_all(folder).unwrap();
        assert!(!describe()["kernel"].as_str().unwrap().is_empty());
    }
}
