//! Data-only subset of the pinned ACP session configuration write contract.
//! Does not change session state, negotiate capabilities or send a request.

use serde_json::json;

use crate::acp_transport::{
    Frame, ProtocolGeneration, RequestId, SelectChoice, SessionConfigValue, SessionSetup,
};

const LIMIT_BYTES: usize = 4096;
const MAX_OPTIONS: usize = 128;
const MAX_CHOICES: usize = 512;
const MAX_DISPLAY_VALUE_UNITS: usize = 256;
const EMPTY_DISPLAY_VALUE: &str = "_t3/empty";
// Pinned original: "_t3/empty/".padEnd(257, "_"). The longer form
// is reserved and cannot collide with another offered display identifier.
const LITERAL_EMPTY_DISPLAY_VALUE: &str = concat!(
    "_t3/empty/",
    "________________________________________",
    "________________________________________",
    "________________________________________",
    "________________________________________",
    "________________________________________",
    "________________________________________",
    "_______",
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OptionValue<'a> {
    Boolean(bool),
    /// Exact ACP wire value, which may be empty.
    Select(&'a str),
    /// T3 display identifier produced by [display_choice_id], not a wire value.
    DisplaySelect(&'a str),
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
    let next = match next {
        OptionValue::DisplaySelect(value) => OptionValue::Select(match value {
            EMPTY_DISPLAY_VALUE => "",
            LITERAL_EMPTY_DISPLAY_VALUE => EMPTY_DISPLAY_VALUE,
            raw if ordinary_display_choice(raw) => raw,
            _ => return Err(InvalidIdentifier),
        }),
        next => next,
    };
    if !identifier(&setup.session_id)
        || !identifier(config_id)
        || matches!(&request_id, RequestId::String(value) if !identifier(value))
        || matches!(next, OptionValue::Select(value) if !wire_choice(value))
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
            if !wire_choice(current) {
                return Err(InvalidMetadata);
            }
            let mut found = false;
            let mut remaining = MAX_CHOICES;
            let mut review = |choice: &str| {
                remaining = remaining.checked_sub(1).ok_or(MetadataLimit)?;
                if !wire_choice(choice) {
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

/// Map an offered ACP value to a non-empty T3 display choice without
/// collapsing a literal sentinel into an empty wire value. As in the pinned
/// renderer contract, the display size bound counts UTF-16 code units. Control
/// characters remain unsupported by this native writer.
pub fn display_choice_id(value: &str) -> Option<&str> {
    match value {
        "" => Some(EMPTY_DISPLAY_VALUE),
        EMPTY_DISPLAY_VALUE => Some(LITERAL_EMPTY_DISPLAY_VALUE),
        value if ordinary_display_choice(value) => Some(value),
        _ => None,
    }
}

fn ordinary_display_choice(value: &str) -> bool {
    identifier(value)
        && value == value.trim()
        && value.encode_utf16().count() <= MAX_DISPLAY_VALUE_UNITS
}

fn wire_choice(value: &str) -> bool {
    value.is_empty() || identifier(value)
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
    fn advertised_empty_and_literal_sentinel_choices_round_trip_without_collision() {
        assert_eq!(LITERAL_EMPTY_DISPLAY_VALUE.len(), 257);
        assert_eq!(display_choice_id(""), Some("_t3/empty"));
        assert_eq!(
            display_choice_id("_t3/empty"),
            Some(LITERAL_EMPTY_DISPLAY_VALUE)
        );
        assert_eq!(display_choice_id(LITERAL_EMPTY_DISPLAY_VALUE), None);
        assert!(display_choice_id(&"🚀".repeat(128)).is_some());
        assert_eq!(display_choice_id(&"🚀".repeat(129)), None);
        assert_eq!(display_choice_id("  "), None);
        assert_eq!(display_choice_id("alt "), None);

        for (generation, id_key, group_key) in [
            (ProtocolGeneration::V1, "id", "group"),
            (ProtocolGeneration::V2, "configId", "groupId"),
        ] {
            let session = crate::acp_transport::session_setup(
                json!({
                    "sessionId":"fixture/session",
                    "configOptions":[{
                        (id_key):"reasoning",
                        "type":"select",
                        "name":"Reasoning",
                        "currentValue":"medium",
                        "options":[{
                            (group_key):"reasoning-options",
                            "name":"Reasoning options",
                            "options":[
                                {"value":"","name":"Provider default"},
                                {"value":"_t3/empty","name":"Literal sentinel"},
                                {"value":"medium","name":"Medium"}
                            ]
                        }]
                    }]
                }),
                generation,
            )
            .unwrap();
            for value in ["", "_t3/empty", "medium"] {
                let prepare = |next| {
                    prepare_option_update(
                        generation,
                        &session,
                        request_id(),
                        "reasoning",
                        next,
                        LegacyBooleanSupport::NotAdvertised,
                    )
                    .unwrap()
                };
                let raw = prepare(OptionValue::Select(value));
                let from_display = prepare(OptionValue::DisplaySelect(
                    display_choice_id(value).unwrap(),
                ));
                if value == "medium" {
                    assert!(raw.is_none());
                    assert!(from_display.is_none());
                } else {
                    let wire = |frame: Frame| -> serde_json::Value {
                        serde_json::from_slice(&encode_frame(&frame).unwrap()).unwrap()
                    };
                    let raw = wire(raw.unwrap());
                    assert_eq!(raw, wire(from_display.unwrap()));
                    assert_eq!(raw["params"]["value"], value);
                    let kind = raw["params"]
                        .get("type")
                        .and_then(serde_json::Value::as_str);
                    assert_eq!(kind, (generation == ProtocolGeneration::V2).then_some("id"));
                }
            }
        }
    }

    #[test]
    fn unadvertised_empty_is_rejected_and_malformed_nonempty_metadata_still_fails_closed() {
        use OptionUpdateError::*;
        let mut session = setup();
        let prepare = |session: &SessionSetup, next| {
            prepare_option_update(
                ProtocolGeneration::V2,
                session,
                request_id(),
                "model",
                next,
                LegacyBooleanSupport::NotAdvertised,
            )
        };
        assert!(matches!(
            prepare(&session, OptionValue::DisplaySelect("_t3/empty")),
            Err(UnlistedValue)
        ));
        assert!(matches!(
            prepare(&session, OptionValue::DisplaySelect("")),
            Err(InvalidIdentifier)
        ));
        let SessionConfigValue::Select { current, choices } = &mut session.config_options[0].value
        else {
            panic!("fixture setup option unexpectedly not a select");
        };
        *current = String::new();
        choices.push(SelectChoice::Item(item("")));
        assert!(matches!(
            prepare(&session, OptionValue::Select("")),
            Ok(None)
        ));
        let SessionConfigValue::Select { choices, .. } = &mut session.config_options[0].value
        else {
            panic!("fixture setup option unexpectedly not a select");
        };
        choices.push(SelectChoice::Item(item(" ")));
        assert!(matches!(
            prepare(&session, OptionValue::Select("")),
            Err(InvalidMetadata)
        ));
    }

    #[test]
    fn grouped_duplicates_use_one_wire_identity_and_unlisted_current_can_be_replaced() {
        // The pinned descriptor is first-wins for display metadata, but
        // duplicate entries across groups still denote exactly one wire value.
        // The current value itself need not appear among offered choices.
        for (generation, id_key, group_key) in [
            (ProtocolGeneration::V1, "id", "group"),
            (ProtocolGeneration::V2, "configId", "groupId"),
        ] {
            let setup = |current: &str| {
                crate::acp_transport::session_setup(
                    json!({
                        "sessionId":"fixture/session",
                        "configOptions":[{
                            (id_key):"reasoning","type":"select","name":"Reasoning",
                            "currentValue":current,
                            "options":[
                                {(group_key):"default","name":"Defaults","options":[
                                    {"value":"","name":"Provider default"}
                                ]},
                                {(group_key):"duplicate","name":"More","options":[
                                    {"value":"","name":"Alternate display name"},
                                    {"value":LITERAL_EMPTY_DISPLAY_VALUE,"name":"Long literal"},
                                    {"value":EMPTY_DISPLAY_VALUE,"name":"Literal short sentinel"}
                                ]}
                            ]
                        }]
                    }),
                    generation,
                )
                .unwrap()
            };
            let prepare = |setup: &SessionSetup, value| {
                prepare_option_update(
                    generation,
                    setup,
                    request_id(),
                    "reasoning",
                    value,
                    LegacyBooleanSupport::NotAdvertised,
                )
            };
            let unlisted_current = setup("retired-provider-choice");
            for (input, expected) in [
                (OptionValue::Select(""), ""),
                (OptionValue::DisplaySelect(EMPTY_DISPLAY_VALUE), ""),
                (
                    OptionValue::DisplaySelect(LITERAL_EMPTY_DISPLAY_VALUE),
                    EMPTY_DISPLAY_VALUE,
                ),
                (
                    OptionValue::Select(LITERAL_EMPTY_DISPLAY_VALUE),
                    LITERAL_EMPTY_DISPLAY_VALUE,
                ),
            ] {
                let Some(Frame::Request {
                    params: Some(params),
                    ..
                }) = prepare(&unlisted_current, input).unwrap()
                else {
                    panic!("expected exact advertised select update");
                };
                assert_eq!(params["value"], expected);
            }
            assert!(matches!(
                prepare(
                    &unlisted_current,
                    OptionValue::Select("retired-provider-choice")
                ),
                Err(OptionUpdateError::UnlistedValue)
            ));
            assert!(matches!(
                prepare(&setup("bad\ncurrent"), OptionValue::Select("")),
                Err(OptionUpdateError::InvalidMetadata)
            ));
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
