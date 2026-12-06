//! The fixed report exchanged by the explicitly selected scripted engine demo.
//! This is not a production chat schema or proof of the sender's identity.

use serde::{Deserialize, Serialize};

pub const SCRIPTED_ENGINE_REPORT_FORMAT: &str = "t3-scripted-engine-v1";
pub const SCRIPTED_ENGINE_REPORT_MAX_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptedEngineReport {
    pub format: String,
    pub replayed_events: usize,
    pub reply: String,
    pub stop_persisted: bool,
}

impl ScriptedEngineReport {
    /// Accept only the observations expected from the canned demo.
    pub fn validate(&self) -> bool {
        self.format == SCRIPTED_ENGINE_REPORT_FORMAT
            && self.replayed_events == 13
            && self.reply == "Hello, fixture."
            && self.stop_persisted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_canned_observations() {
        let report = ScriptedEngineReport {
            format: SCRIPTED_ENGINE_REPORT_FORMAT.into(),
            replayed_events: 13,
            reply: "Hello, fixture.".into(),
            stop_persisted: true,
        };
        assert!(report.validate());

        for invalid in [
            ScriptedEngineReport {
                format: "t3-scripted-engine-v2".into(),
                ..report.clone()
            },
            ScriptedEngineReport {
                replayed_events: 12,
                ..report.clone()
            },
            ScriptedEngineReport {
                reply: "An arbitrary reply".into(),
                ..report.clone()
            },
            ScriptedEngineReport {
                stop_persisted: false,
                ..report
            },
        ] {
            assert!(!invalid.validate());
        }
    }
}
