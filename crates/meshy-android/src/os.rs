//! The Android side of the tunnel. `VpnService` can't change a tunnel, only replace it.

use std::net::Ipv4Addr;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex, PoisonError};

use meshy_core::os::{Applied, Networks, Os, OsState};
use meshy_core::Cause;
use meshy_telio::Tunnel;
use tracing::debug;

use crate::{App, Platform, Route, TunnelSettings};

/// The apps that don't use the tunnel. They can change at any time.
#[derive(Clone, Default)]
pub struct LeftOut(Arc<Mutex<Vec<App>>>);

impl LeftOut {
    /// In a fixed order, as another one would look like a change
    pub fn set(&self, mut apps: Vec<App>) {
        apps.sort();
        apps.dedup();
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = apps;
    }

    fn get(&self) -> Vec<App> {
        let apps = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        apps.clone()
    }
}

pub struct Android {
    platform: Arc<dyn Platform>,
    left_out: LeftOut,
    /// What the current tunnel was made with. Android doesn't let anything else change it.
    current: Option<TunnelSettings>,
}

fn settings(wanted: &OsState, left_out: &LeftOut) -> TunnelSettings {
    let route = |net: &ipnet::Ipv4Net| Route {
        address: Ipv4Addr::to_string(&net.network()),
        prefix: net.prefix_len(),
    };
    TunnelSettings {
        address: wanted.address.to_string(),
        // Android always prefers these to its own network, so nothing is ever hidden
        routes: wanted
            .routes
            .iter()
            .chain(&wanted.networks)
            .map(route)
            .collect(),
        mtu: wanted.mtu,
        dns_server: wanted.name_server.as_ref().map(|s| s.ip.to_string()),
        left_out: left_out.get(),
    }
}

impl Android {
    pub fn new(platform: Arc<dyn Platform>, left_out: LeftOut) -> Self {
        Self {
            platform,
            left_out,
            current: None,
        }
    }
}

impl Os for Android {
    type Tunnel = Tunnel;
    /// Each app has one DNS server for everything
    const ALL_LOOKUPS: bool = true;

    async fn open(&mut self, wanted: &OsState) -> Result<Tunnel, Cause> {
        let settings = settings(wanted, &self.left_out);
        debug!(?settings, "asking VpnService for a tunnel");
        self.current = None;
        let tunnel = self.platform.open_tunnel(settings.clone())?;
        self.current = Some(settings);
        // SAFETY: the app detached the descriptor, so nothing else uses or closes it
        Ok(Tunnel::Tun(unsafe { OwnedFd::from_raw_fd(tunnel) }))
    }

    async fn apply(&mut self, wanted: &OsState) -> Result<Applied<Tunnel>, Cause> {
        if self.current.as_ref() == Some(&settings(wanted, &self.left_out)) {
            return Ok(Applied::Unchanged);
        }
        debug!(current = ?self.current, "the tunnel differs, replacing it");
        Ok(Applied::NewTunnel(self.open(wanted).await?))
    }

    async fn close(&mut self) {
        // The tunnel ends when libtelio closes its descriptor
        self.current = None;
    }

    fn describe(&self) -> String {
        "neptun".into()
    }

    /// Only root could let others into networks
    fn networks(&self) -> Networks {
        Networks::default()
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::IntoRawFd;
    use std::sync::Mutex;

    use super::*;
    use crate::MeshError;

    #[derive(Default)]
    struct Fake {
        opened: Mutex<Vec<TunnelSettings>>,
        refuse: Mutex<bool>,
    }
    impl Platform for Fake {
        fn open_tunnel(&self, settings: TunnelSettings) -> Result<i32, MeshError> {
            self.opened.lock().unwrap().push(settings);
            if *self.refuse.lock().unwrap() {
                return Err(MeshError::new("no consent"));
            }
            Ok(std::fs::File::open("/dev/null").unwrap().into_raw_fd())
        }
        fn protect(&self, _: i32) -> bool {
            true
        }

        fn look_up(&self, _: String) -> Result<Vec<String>, MeshError> {
            Ok(vec![])
        }

        fn show_copied(&self, _: String) {}
    }

    fn wanted(last: u8) -> OsState {
        OsState {
            key: [1; 32].into(),
            address: [100, 64, 1, last].into(),
            routes: vec![meshy_core::config::MESH_NET],
            networks: vec![],
            gateway_to: vec![],
            mtu: 1420,
            name_server: None,
        }
    }

    #[tokio::test]
    async fn the_tunnel_is_replaced_only_when_something_differs() {
        let fake = Arc::new(Fake::default());
        let mut android = Android::new(fake.clone(), LeftOut::default());
        android.open(&wanted(1)).await.unwrap();
        let same = android.apply(&wanted(1)).await.unwrap();
        assert!(matches!(same, Applied::Unchanged));
        let other = android.apply(&wanted(2)).await.unwrap();
        assert!(matches!(other, Applied::NewTunnel(_)));

        let with_network = OsState {
            networks: vec!["192.168.50.0/24".parse().unwrap()],
            ..wanted(2)
        };
        let other = android.apply(&with_network).await.unwrap();
        assert!(matches!(other, Applied::NewTunnel(_)));

        let opened = fake.opened.lock().unwrap();
        let addresses: Vec<_> = opened.iter().map(|s| s.address.as_str()).collect();
        assert_eq!(addresses, ["100.64.1.1", "100.64.1.2", "100.64.1.2"]);
        assert_eq!(opened[0].routes[0].address, "100.64.0.0");
        assert_eq!(opened[0].routes[0].prefix, 10);
        assert_eq!(opened[2].routes[1].address, "192.168.50.0");
        assert_eq!(opened[2].routes[1].prefix, 24);
    }

    #[tokio::test]
    async fn other_apps_to_leave_out_need_a_new_tunnel() {
        let app = |&(name, uid): &(&str, i32)| App {
            name: name.into(),
            uid,
        };
        let apps = |all: &[(&str, i32)]| all.iter().map(app).collect::<Vec<_>>();
        let (bank, car) = (("bank", 2), ("car", 1));
        let fake = Arc::new(Fake::default());
        let left_out = LeftOut::default();
        left_out.set(apps(&[car, bank]));
        let mut android = Android::new(fake.clone(), left_out.clone());
        android.open(&wanted(1)).await.unwrap();

        left_out.set(apps(&[bank, car, bank]));
        let same = android.apply(&wanted(1)).await.unwrap();
        assert!(matches!(same, Applied::Unchanged));

        let installed_again = ("bank", 3);
        let others = [apps(&[bank]), apps(&[installed_again]), apps(&[])];
        for other in &others {
            left_out.set(other.clone());
            let applied = android.apply(&wanted(1)).await.unwrap();
            assert!(matches!(applied, Applied::NewTunnel(_)));
            let again = android.apply(&wanted(1)).await.unwrap();
            assert!(matches!(again, Applied::Unchanged));
        }

        let opened = fake.opened.lock().unwrap();
        let lists: Vec<_> = opened.iter().map(|s| s.left_out.clone()).collect();
        assert_eq!(lists[0], apps(&[bank, car]));
        assert_eq!(lists[1..], others);
    }

    #[tokio::test]
    async fn a_refused_tunnel_is_tried_again() {
        let fake = Arc::new(Fake::default());
        let mut android = Android::new(fake.clone(), LeftOut::default());
        android.open(&wanted(1)).await.unwrap();
        *fake.refuse.lock().unwrap() = true;
        let error = android.apply(&wanted(2)).await.unwrap_err();
        assert!(error.to_string().contains("no consent"));
        *fake.refuse.lock().unwrap() = false;
        let applied = android.apply(&wanted(2)).await.unwrap();
        assert!(matches!(applied, Applied::NewTunnel(_)));
    }
}
