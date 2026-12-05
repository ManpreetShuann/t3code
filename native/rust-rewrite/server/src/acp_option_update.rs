//! Data-only subset of the pinned ACP session configuration write contract.
//! Does not change session state, negotiate capabilities or send a request.

use serde_json::json;

use crate::acp_transport::{
    Frame, ProtocolGeneration, RequestId, SelectChoice, SessionConfigValue, SessionSetup,
};

const LIMIT_BYTES: usize = 4096;
const MAX_OPTIONS: usize = 128;
const MAX_CHOICES: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OptionValue<'a> {
    Boolean(bool),
    Select(&'a str),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LegacyBooleanSupport {
    NotAdvertised,
    Advertised,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OptionUpdateError {
    InvalidIdentifier,
    InvalidMetadata,
    MetadataLimit,
    UnknownOption,
    TypeMismatch,
    UnlistedValue,
    LegacyBooleanNotAdvertised,
}

/// Mirrors the ordinary upstream update (which skips a matching current
/// value), for explicitly advertised options only. Unlisted/custom models,
/// forced resends, custom value types, and legacy set-mode are not included.
/// A v1 Boolean update requires that the caller actually advertised Boolean
/// configuration support. Nothing in this helper advertises it.
pub fn prepare_option_update(
    generation: ProtocolGeneration,
    setup: &SessionSetup,
    request_id: RequestId,
    config_id: &str,
    next: OptionValue<'_>,
    legacy_boolean: LegacyBooleanSupport,
) -> Result<Option<Frame>, OptionUpdateError> {
    use OptionUpdateError::*;
    if !identifier(&setup.session_id)
        || !identifier(config_id)
        || matches!(&request_id, RequestId::String(value) if !identifier(value))
        || matches!(next, OptionValue::Select(value) if !identifier(value))
    {
        return Err(InvalidIdentifier);
    }
    if setup.config_options.len() > MAX_OPTIONS {
        return Err(MetadataLimit);
    }
    let mut matches = setup
        .config_options
        .iter()
        .filter(|item| item.id == config_id);
    let option = matches.next().ok_or(UnknownOption)?;
    if matches.next().is_some() {
        return Err(InvalidMetadata);
    }
    let params = match (&option.value, next) {
        (SessionConfigValue::Boolean(current), OptionValue::Boolean(value)) => {
            if generation == ProtocolGeneration::V1
                && legacy_boolean != LegacyBooleanSupport::Advertised
            {
                return Err(LegacyBooleanNotAdvertised);
            }
            if *current == value {
                return Ok(None);
            }
            json!({"sessionId":setup.session_id,"configId":config_id,"type":"boolean","value":value})
        }
        (SessionConfigValue::Select { current, choices }, OptionValue::Select(value)) => {
            if !identifier(current) {
                return Err(InvalidMetadata);
            }
            let mut found = false;
            let mut remaining = MAX_CHOICES;
            let mut review = |choice: &str| {
                remaining = remaining.checked_sub(1).ok_or(MetadataLimit)?;
                if !identifier(choice) {
                    return Err(InvalidMetadata);
                }
                found |= choice == value;
                Ok(())
            };
            if choices.len() > MAX_CHOICES {
                return Err(MetadataLimit);
            }
            for choice in choices {
                match choice {
                    SelectChoice::Item(item) => review(&item.value)?,
                    SelectChoice::Group { options, .. } => {
                        for item in options {
                            review(&item.value)?;
                        }
                    }
                }
            }
            if !found {
                return Err(UnlistedValue);
            }
            if current == value {
                return Ok(None);
            }
            match generation {
                ProtocolGeneration::V1 => {
                    json!({"sessionId":setup.session_id,"configId":config_id,"value":value})
                }
                ProtocolGeneration::V2 => {
                    json!({"sessionId":setup.session_id,"configId":config_id,"type":"id","value":value})
                }
            }
        }
        _ => return Err(TypeMismatch),
    };
    Ok(Some(Frame::Request {
        id: request_id,
        method: "session/set_config_option".into(),
        params: Some(params),
    }))
}

fn identifier(value: &str) -> bool {
    value.len() <= LIMIT_BYTES && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_transport::{ChoiceItem, SessionConfigOption, encode_frame};

    fn item(value: &str) -> ChoiceItem {
        ChoiceItem {
            value: value.into(),
            name: "Fixture option".into(),
            description: None,
        }
    }

    fn config(id: &str, value: SessionConfigValue) -> SessionConfigOption {
        SessionConfigOption {
            id: id.into(),
            name: "Fixture configuration".into(),
            description: None,
            category: None,
            value,
        }
    }

    fn setup() -> SessionSetup {
        SessionSetup {
            session_id: "fixture/session-✓".into(),
            legacy_modes: None,
            config_options: vec![
                config(
                    "model",
                    SessionConfigValue::Select {
                        current: "default/test".into(),
                        choices: vec![
                            SelectChoice::Item(item("default/test")),
                            SelectChoice::Group {
                                id: "demo".into(),
                                name: "Other options".into(),
                                options: vec![item("other/test")],
                            },
                        ],
                    },
                ),
                config("toggle", SessionConfigValue::Boolean(false)),
            ],
        }
    }

    fn request_id() -> RequestId {
        RequestId::Number(12.into())
    }

    #[test]
    fn select_type_discriminator_is_generation_specific() {
        for (generation, params) in [
            (
                ProtocolGeneration::V1,
                json!({"sessionId":"fixture/session-✓","configId":"model","value":"other/test"}),
            ),
            (
                ProtocolGeneration::V2,
                json!({"sessionId":"fixture/session-✓","configId":"model","type":"id","value":"other/test"}),
            ),
        ] {
            let frame = prepare_option_update(
                generation,
                &setup(),
                request_id(),
                "model",
                OptionValue::Select("other/test"),
                LegacyBooleanSupport::NotAdvertised,
            )
            .unwrap()
            .unwrap();
            let encoded: serde_json::Value =
                serde_json::from_slice(&encode_frame(&frame).unwrap()).unwrap();
            assert_eq!(
                encoded,
                json!({"jsonrpc":"2.0","id":12,"method":"session/set_config_option","params":params})
            );
        }
    }

    #[test]
    fn boolean_requires_v1_advertisement_and_both_wire_types_match() {
        use LegacyBooleanSupport::*;
        let update = |generation, support| {
            prepare_option_update(
                generation,
                &setup(),
                request_id(),
                "toggle",
                OptionValue::Boolean(true),
                support,
            )
        };
        assert!(matches!(
            update(ProtocolGeneration::V1, NotAdvertised),
            Err(OptionUpdateError::LegacyBooleanNotAdvertised)
        ));
        for (generation, support) in [
            (ProtocolGeneration::V1, Advertised),
            (ProtocolGeneration::V2, NotAdvertised),
        ] {
            assert!(
                matches!(update(generation, support), Ok(Some(Frame::Request { params: Some(params), .. }))
                if params == json!({"sessionId":"fixture/session-✓","configId":"toggle","type":"boolean","value":true}))
            );
        }
    }

    #[test]
    fn skips_current_choice_and_rejects_unlisted_mismatched_or_ambiguous_metadata() {
        use OptionUpdateError::*;
        let mut session = setup();
        let update = |session: &SessionSetup, config_id, value| {
            prepare_option_update(
                ProtocolGeneration::V2,
                session,
                request_id(),
                config_id,
                value,
                LegacyBooleanSupport::NotAdvertised,
            )
        };
        assert!(matches!(
            update(&session, "model", OptionValue::Select("default/test")),
            Ok(None)
        ));
        assert!(matches!(
            update(&session, "model", OptionValue::Select("other/Test")),
            Err(UnlistedValue)
        ));
        assert!(matches!(
            update(&session, "model", OptionValue::Boolean(true)),
            Err(TypeMismatch)
        ));
        assert!(matches!(
            update(&session, "missing", OptionValue::Boolean(true)),
            Err(UnknownOption)
        ));
        assert!(matches!(
            update(&session, "model", OptionValue::Select("other\u{0000}test")),
            Err(InvalidIdentifier)
        ));
        session
            .config_options
            .push(session.config_options[0].clone());
        assert!(matches!(
            update(&session, "model", OptionValue::Select("other/test")),
            Err(InvalidMetadata)
        ));
    }

    #[test]
    fn rejects_metadata_exceeding_scan_budget_even_with_a_known_choice() {
        let mut session = setup();
        let SessionConfigValue::Select { choices, .. } = &mut session.config_options[0].value
        else {
            panic!("fixture setup option unexpectedly not a select");
        };
        choices.push(SelectChoice::Group {
            id: "extra".into(),
            name: "Extra".into(),
            options: vec![item("other/test"); MAX_CHOICES],
        });
        assert!(matches!(
            prepare_option_update(
                ProtocolGeneration::V2,
                &session,
                request_id(),
                "model",
                OptionValue::Select("other/test"),
                LegacyBooleanSupport::NotAdvertised
            ),
            Err(OptionUpdateError::MetadataLimit)
        ));
    }
}
