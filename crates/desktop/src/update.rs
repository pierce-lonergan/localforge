//! What the interface knows about updates.

use serde::Serialize;
use serde_json::{Value, json};

/// Stands in the configuration until there is a key to sign releases with.
pub const NO_KEY: &str = "PUBLIC-KEY-GOES-HERE-UPDATES-ARE-OFF-UNTIL-THEN";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    None,
    Checking,
    Downloading,
    /// Downloaded and checked. A restart installs it.
    Ready,
    Failed,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub state: State,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub percent: Option<u64>,
}

impl From<State> for Status {
    fn from(state: State) -> Self {
        Self { state, version: None, notes: None, percent: None }
    }
}

impl Status {
    /// `notes` come from the internet and are not covered by the signature.
    pub fn found(state: State, version: &str, notes: Option<&str>) -> Self {
        const MAX_NOTES: usize = 10_000;
        let notes = notes.map(|n| localforge::show::safe(&n.chars().take(MAX_NOTES).collect::<String>()));
        Self { version: Some(version.to_owned()), notes, ..state.into() }
    }

    pub fn event(&self) -> Value {
        let mut v = json!(self);
        v["type"] = json!("update");
        v
    }
}

/// How much of a download has arrived.
#[derive(Default)]
pub struct Progress {
    received: u64,
    percent: u64,
}

impl Progress {
    /// The new number in percent, if it has changed. Some servers do not tell the size.
    pub fn add(&mut self, bytes: usize, total: Option<u64>) -> Option<u64> {
        self.received += bytes as u64;
        let percent = (self.received * 100 / total.filter(|t| *t > 0)?).min(100);
        (percent > self.percent).then(|| {
            self.percent = percent;
            percent
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_have_the_shape_of_the_contract() {
        assert_eq!(Status::from(State::Off).event(), json!({"type": "update", "state": "off", "version": null, "notes": null, "percent": null}));
        let ready = Status::found(State::Ready, "0.2.0", Some("- a\u{202e}b"));
        assert_eq!(ready.event(), json!({"type": "update", "state": "ready", "version": "0.2.0", "notes": "- a\u{fffd}b", "percent": null}));
    }

    #[test]
    fn progress_is_told_once_per_percent() {
        let mut p = Progress::default();
        let told: Vec<u64> = (0..1000).filter_map(|_| p.add(10, Some(10_000))).collect();
        assert_eq!(told, (1..=100).collect::<Vec<_>>());
        assert_eq!((p.add(10, Some(10_000)), p.add(10, None), p.add(1, Some(0))), (None, None, None));
    }

    /// A release must not go out while its copies cannot update themselves.
    #[test]
    fn the_configuration_uses_the_placeholder_or_a_real_key() {
        let config: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let key = config["plugins"]["updater"]["pubkey"].as_str().unwrap();
        assert!(key == NO_KEY || key.starts_with("dW50cnVzdGVk"), "{key}");
    }
}
