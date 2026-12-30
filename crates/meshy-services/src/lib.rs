//! What devices can do for each other. How to write one is in `doc/services.md`.

mod echo;

pub use echo::Echo;

#[cfg(test)]
mod tests {
    use meshy_core::manager::Service;
    use meshy_core::services::{Config, Offers};
    use serde::de::DeserializeOwned;
    use serde_json::Value;

    /// Nobody else notices a mistake in these before someone turns the service on
    pub fn defaults_work<C: DeserializeOwned>(service: &impl Service) -> C {
        let offer = service.describe();
        Offers::new(vec![offer.clone()]).check().unwrap();
        let config = offer.complete(&Config::new());
        serde_json::from_value(Value::Object(config)).unwrap()
    }
}
