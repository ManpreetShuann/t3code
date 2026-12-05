//! Native project launch appearance over the authenticated loopback session.

use serde::{Deserialize, Serialize};

use super::{PreviewResult, Session, http_agent};
use crate::appearance::Appearance;

const PATH: &str = "/api/native-projects/appearance";
const REPLY_LIMIT: u64 = 256;
const INVALID: &str = "The project server returned an invalid appearance preference.";
const UNCONFIRMED: &str = "Could not confirm the saved appearance. Reload before retrying.";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Dark,
    Light,
    System,
}

impl From<Mode> for Appearance {
    fn from(value: Mode) -> Self {
        match value {
            Mode::Dark => Self::Dark,
            Mode::Light => Self::Light,
            Mode::System => Self::System,
        }
    }
}

impl From<Appearance> for Mode {
    fn from(value: Appearance) -> Self {
        match value {
            Appearance::Dark => Self::Dark,
            Appearance::Light => Self::Light,
            Appearance::System => Self::System,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preference {
    #[serde(deserialize_with = "Option::deserialize")]
    appearance: Option<Mode>,
}

#[derive(Serialize)]
struct Persist {
    appearance: Mode,
}

impl Session {
    /// None means no saved preference, not an authorization/transport failure.
    pub fn project_appearance(&self) -> PreviewResult<Option<Appearance>> {
        let origin = self.project_origin()?;
        let mut response = http_agent()
            .get(format!("{origin}{PATH}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(401 | 403) => {
                    "This session cannot read native project appearance."
                }
                _ => "Could not load native project appearance.",
            })?;
        if response.status().as_u16() != 200 {
            return Err(INVALID);
        }
        let saved: Preference = response
            .body_mut()
            .with_config()
            .limit(REPLY_LIMIT)
            .read_json()
            .map_err(|_| INVALID)?;
        Ok(saved.appearance.map(Appearance::from))
    }

    /// Only an explicit UI preference action should call this; never a launch
    /// override or system theme notification. No mutation is retried here.
    pub fn save_project_appearance(&self, appearance: Appearance) -> PreviewResult<()> {
        let origin = self.project_origin()?;
        let body = serde_json::to_vec(&Persist {
            appearance: appearance.into(),
        })
        .map_err(|_| UNCONFIRMED)?;
        let response = http_agent()
            .put(format!("{origin}{PATH}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| match error {
                ureq::Error::StatusCode(401 | 403) => {
                    "This session cannot change native project appearance."
                }
                _ => UNCONFIRMED,
            })?;
        if response.status().as_u16() != 204 {
            return Err(UNCONFIRMED);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn native_appearance_protocol_distinguishes_unset_and_known_modes() {
        let read = |wire: Value| {
            serde_json::from_value::<Preference>(wire)
                .map(|value| value.appearance.map(Appearance::from))
        };
        assert_eq!(read(json!({"appearance": null})).unwrap(), None);
        for (mode, wire) in [
            (Appearance::Dark, "dark"),
            (Appearance::Light, "light"),
            (Appearance::System, "system"),
        ] {
            let encoded = serde_json::to_value(Persist {
                appearance: mode.into(),
            })
            .unwrap();
            assert_eq!(encoded, json!({"appearance": wire}));
            assert_eq!(read(encoded).unwrap(), Some(mode));
        }
        for malformed in [
            json!({}),
            json!({"appearance": "Light"}),
            json!({"appearance": 2}),
            json!({"appearance": "dark", "other": false}),
        ] {
            assert!(read(malformed).is_err());
        }
    }
}
