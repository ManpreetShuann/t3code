//! The fixed request and report exchanged by the explicitly selected scripted engine demo.
//! This is not a production chat schema or proof of the sender's identity.

use serde::{Deserialize, Serialize};

pub const SCRIPTED_ENGINE_REQUEST_FORMAT: &str = "t3-scripted-engine-request-v1";
pub const SCRIPTED_ENGINE_REQUEST_MAX_BYTES: usize = 256;
const SCRIPTED_ENGINE_SAMPLE_PROMPT: &str = "Say hello";

pub const SCRIPTED_ENGINE_REPORT_FORMAT: &str = "t3-scripted-engine-v1";
pub const SCRIPTED_ENGINE_REPORT_MAX_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptedEngineRequest {
    pub format: String,
    pub prompt: String,
}

impl ScriptedEngineRequest {
    /// Construct the only request the interactive fixture accepts.
    pub fn sample() -> Self {
        Self {
            format: SCRIPTED_ENGINE_REQUEST_FORMAT.into(),
            prompt: SCRIPTED_ENGINE_SAMPLE_PROMPT.into(),
        }
    }

    /// Check the decoded fields. Transport code must enforce the frame size.
    pub fn validate(&self) -> bool {
        self.format == SCRIPTED_ENGINE_REQUEST_FORMAT
            && self.prompt == SCRIPTED_ENGINE_SAMPLE_PROMPT
    }
}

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
    fn accepts_only_the_exact_sample_request() {
        let sample = ScriptedEngineRequest::sample();
        assert_eq!(sample.format, SCRIPTED_ENGINE_REQUEST_FORMAT);
        assert_eq!(sample.prompt, "Say hello");
        assert!(sample.validate());

        for format in [
            "",
            "t3-scripted-engine-request-v2",
            SCRIPTED_ENGINE_REPORT_FORMAT,
        ] {
            assert!(
                !ScriptedEngineRequest {
                    format: format.into(),
                    ..sample.clone()
                }
                .validate()
            );
        }
        for prompt in [
            "",
            "say hello",
            "Say hello ",
            "Say hello\n",
            "Arbitrary input",
        ] {
            assert!(
                !ScriptedEngineRequest {
                    prompt: prompt.into(),
                    ..sample.clone()
                }
                .validate()
            );
        }
    }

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
