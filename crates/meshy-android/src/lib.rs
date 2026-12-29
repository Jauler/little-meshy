//! Trial: runs libtelio directly, to find out whether it works on Android at all.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

use telio_core::device::{AdapterType, Device, DeviceConfig};
use telio_core::telio_model::{config::Config, features::*};
use telio_core::telio_sockets::{native::NativeSocket, Protector};
use telio_core::{TelioLogLevel, TelioLoggerCb};

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum TrialError {
    #[error("{0}")]
    Failed(String),
}

fn failed(e: impl std::fmt::Display) -> TrialError {
    TrialError::Failed(e.to_string())
}

#[uniffi::export(with_foreign)]
pub trait Host: Send + Sync {
    fn protect(&self, fd: i32) -> bool;
    fn log(&self, line: String);
}

struct Logger(Arc<dyn Host>);
impl std::fmt::Debug for Logger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Logger")
    }
}
impl TelioLoggerCb for Logger {
    fn log(&self, level: TelioLogLevel, payload: String) -> telio_core::FfiResult<()> {
        self.0.log(format!("{level:?} {payload}"));
        Ok(())
    }
}

/// Keeps libtelio's own sockets out of the tunnel
struct Protect(Arc<dyn Host>);
impl Protector for Protect {
    fn make_external(&self, socket: NativeSocket) -> std::io::Result<()> {
        if self.0.protect(socket) {
            Ok(())
        } else {
            Err(std::io::Error::other("VpnService.protect failed"))
        }
    }
    fn make_internal(&self, _: NativeSocket) -> std::io::Result<()> {
        Ok(())
    }
    fn clean(&self, _: NativeSocket) {}
    fn set_fwmark(&self, _: u32) {}
    fn set_tunnel_interface(&self, _: u64) {}
    fn set_ext_if_filter(&self, _: &[String]) {}
}

#[derive(uniffi::Object)]
pub struct Trial(Mutex<Device>);

#[uniffi::export]
impl Trial {
    #[uniffi::constructor]
    pub fn start(
        tun: i32,
        key: String,
        mesh: String,
        host: Arc<dyn Host>,
    ) -> Result<Arc<Self>, TrialError> {
        telio_core::set_global_logger(TelioLogLevel::Debug, Box::new(Logger(host.clone())));
        let features = Features {
            direct: Some(FeatureDirect {
                providers: Some([EndpointProvider::Local].into()),
                ..Default::default()
            }),
            hide_user_data: false,
            ..Default::default()
        };
        let events = host.clone();
        let mut device = Device::new(
            features,
            move |e| events.log(format!("EVENT {e:?}")),
            Some(Arc::new(Protect(host.clone()))),
        )
        .map_err(failed)?;
        let mesh: Config = serde_json::from_str(&mesh).map_err(failed)?;
        // SAFETY: the app detached the descriptor and doesn't use it any more
        let tun = unsafe { OwnedFd::from_raw_fd(tun) };
        device
            .start(DeviceConfig {
                private_key: key.parse().map_err(|e| failed(format!("{e:?}")))?,
                adapter: AdapterType::NepTUN,
                tun: Some(tun),
                ..Default::default()
            })
            .map_err(failed)?;
        device.set_config(&Some(mesh)).map_err(failed)?;
        Ok(Arc::new(Self(Mutex::new(device))))
    }

    pub fn status(&self) -> String {
        let Ok(device) = self.0.lock() else {
            return "poisoned".into();
        };
        match device.external_nodes() {
            Ok(nodes) => nodes
                .iter()
                .map(|n| {
                    format!(
                        "{:?} {:?} {:?} {:?}\n",
                        n.ip_addresses, n.state, n.path, n.endpoint
                    )
                })
                .collect(),
            Err(e) => e.to_string(),
        }
    }

    pub fn stop(&self) {
        if let Ok(mut device) = self.0.lock() {
            device.stop();
        }
    }
}
