//! Inert registry and local ACP setup drafts from the pinned Add Provider wizard.
use crate::provider_ui::RegistryAgent;
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Identity,
    Review,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SaveState {
    Ready,
    Saving,
    Saved,
}

pub const MAX_ARGUMENTS: usize = 24;

pub struct Draft {
    pub local: bool,
    pub command: Option<LocalCommand>,
    pub agent_name: String,
    pub agent_id: String,
    pub version: String,
    pub step: Step,
    pub identity: Option<Identity>,
    pub error: Option<&'static str>,
    pub save_state: SaveState,
}

#[derive(Debug, PartialEq, Eq)]
pub struct LocalCommand {
    pub executable: String,
    pub arguments: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    pub label: String,
    pub id: String,
    pub accent_color: Option<String>,
}

impl Draft {
    pub fn from_registry(agent: &RegistryAgent) -> Self {
        Self {
            local: false,
            command: None,
            agent_name: agent.name.clone(),
            agent_id: agent.id.clone(),
            version: agent.version.clone(),
            step: Step::Identity,
            identity: None,
            error: None,
            save_state: SaveState::Ready,
        }
    }

    pub fn from_local() -> Self {
        Self {
            local: true,
            command: None,
            agent_name: "Local ACP".into(),
            agent_id: String::new(),
            version: String::new(),
            step: Step::Identity,
            identity: None,
            error: None,
            save_state: SaveState::Ready,
        }
    }

    pub fn local_default_id(existing: impl IntoIterator<Item = String>) -> String {
        let ids: std::collections::HashSet<_> = existing.into_iter().collect();
        let base = "acpRegistry_local_acp";
        if !ids.contains(base) {
            return base.into();
        }
        (2..=ids.len() + 1)
            .map(|i| format!("{base}_{i}"))
            .find(|id| !ids.contains(id))
            .expect("finite set cannot exhaust IDs")
    }

    pub fn default_id(&self) -> String {
        // `agent_id` comes from the validated offline registry response. The
        // prefix guarantees a leading letter; dots are not valid instance IDs.
        format!("acp-{}", self.agent_id.replace('.', "-"))
            .chars()
            .take(64)
            .collect()
    }

    pub fn review<'a>(
        &mut self,
        label: &str,
        id: &str,
        existing: impl Iterator<Item = &'a str>,
        accent_color: &str,
        local_fields: Option<(&str, Vec<&str>)>,
    ) -> bool {
        let result = (|| {
            let identity = validate_identity(label, id, existing, accent_color, self.local)?;
            let command = if self.local {
                let (executable, arguments) = local_fields.ok_or("Executable is required.")?;
                Some(validate_command(executable, arguments)?)
            } else {
                None
            };
            Ok((identity, command))
        })();
        match result {
            Ok((identity, command)) => {
                self.command = command;
                self.identity = Some(identity);
                self.error = None;
                self.step = Step::Review;
                true
            }
            Err(error) => {
                self.error = Some(error);
                false
            }
        }
    }

    pub fn save_payload(&self) -> Result<Value, &'static str> {
        let identity = self
            .identity
            .as_ref()
            .filter(|_| self.step == Step::Review)
            .ok_or("Review the draft before saving.")?;
        let selection = if self.local {
            let command = self.command.as_ref().ok_or("Executable is required.")?;
            json!({
                "source": "local",
                "commandPath": command.executable,
                "commandArgs": command.arguments,
            })
        } else {
            json!({"source": "registry", "agentId": self.agent_id})
        };
        let mut payload = json!({
            "selection": selection,
            "label": identity.label,
            "instanceIdOverride": identity.id,
        });
        if let Some(color) = &identity.accent_color {
            payload["accentColor"] = json!(color);
        }
        Ok(payload)
    }

    pub fn back(&mut self) {
        self.identity = None;
        self.command = None;
        self.error = None;
        self.step = Step::Identity;
    }
}

pub(crate) fn validate_command(
    executable: &str,
    arguments: Vec<&str>,
) -> Result<LocalCommand, &'static str> {
    let executable = js_trim(executable);
    if executable.is_empty() {
        return Err("Executable is required.");
    }
    let invalid = |value: &str| value.len() > 512 || value.chars().any(char::is_control);
    if invalid(executable) {
        return Err("Executable must be one line and at most 512 bytes.");
    }
    if arguments.len() > MAX_ARGUMENTS || arguments.iter().copied().any(invalid) {
        return Err("Arguments must be one line and at most 512 bytes each.");
    }
    Ok(LocalCommand {
        executable: executable.to_owned(),
        arguments: arguments.into_iter().map(str::to_owned).collect(),
    })
}

fn validate_identity<'a>(
    label: &str,
    id: &str,
    mut existing: impl Iterator<Item = &'a str>,
    accent_color: &str,
    allow_empty_label: bool,
) -> Result<Identity, &'static str> {
    let label = js_trim(label);
    if label.is_empty() && !allow_empty_label {
        return Err("Label is required.");
    }
    if label.len() > 160 || label.chars().any(char::is_control) {
        return Err("Label must be 160 bytes or fewer and cannot contain control characters.");
    }
    if id.is_empty() {
        return Err("Instance ID is required.");
    }
    if id.len() > 64 {
        return Err("Instance ID must be 64 characters or fewer.");
    }
    if !id.as_bytes()[0].is_ascii_alphabetic()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(
            "Instance ID must start with a letter and use only letters, digits, '-', or '_'.",
        );
    }
    if existing.any(|candidate| candidate == id) {
        return Err("That instance ID already exists.");
    }
    Ok(Identity {
        label: label.to_owned(),
        id: id.to_owned(),
        accent_color: normalize_accent_color(accent_color)?.map(str::to_owned),
    })
}

fn js_trim(value: &str) -> &str {
    // ECMAScript trim, shared with the original ACP setup wizard and the
    // server normalizers for disabled draft names, paths, and colors.
    value.trim_matches(|c| {
        matches!(
            c,
            '\u{0009}'..='\u{000D}'
                | '\u{0020}'
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
        )
    })
}

pub fn normalize_accent_color(value: &str) -> Result<Option<&str>, &'static str> {
    let value = js_trim(value);
    match value.as_bytes() {
        [] => Ok(None),
        [b'#', digits @ ..] if digits.len() == 6 && digits.iter().all(u8::is_ascii_hexdigit) => {
            Ok(Some(value))
        }
        _ => Err("Use a six-digit hex color such as #2563eb, or leave it blank."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_pinned_optional_hex_shape_and_whitespace() {
        assert_eq!(normalize_accent_color(""), Ok(None));
        assert_eq!(normalize_accent_color(" \u{feff} "), Ok(None));
        assert_eq!(
            normalize_accent_color("\u{feff}#Abc123\u{3000}"),
            Ok(Some("#Abc123"))
        );
        for invalid in [
            "#123",
            "#1234",
            "#12345678",
            "123456",
            "#12g456",
            "#12 456",
            "#12\u{0000}456",
            "#ｆ12345",
            "\u{0085}#abcdef",
        ] {
            assert!(normalize_accent_color(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn validates_original_instance_id_shape_and_rejects_collisions() {
        let check = |id| validate_identity(" Test ", id, ["acp-used"].into_iter(), "", false);
        assert_eq!(
            check("A_1").unwrap(),
            Identity {
                label: "Test".into(),
                id: "A_1".into(),
                accent_color: None
            }
        );
        for invalid in ["", "3test", "work.dir", "a/b", "work ", "acp-used"] {
            assert!(check(invalid).is_err(), "{invalid}");
        }
        assert!(check(&"a".repeat(65)).is_err());
        assert!(validate_identity("  ", "a", std::iter::empty(), "", false).is_err());
        assert!(validate_identity("a\nb", "a", std::iter::empty(), "", false).is_err());
    }

    #[test]
    fn local_executable_and_label_use_original_ecmascript_whitespace() {
        let arguments = vec!["", "  literal argument  ", "\u{feff}literal"];
        let command = validate_command(" \u{feff}my binary\u{a0}\u{3000}", arguments.clone())
            .expect("normalize the executable only");
        assert_eq!(command.executable, "my binary");
        assert_eq!(command.arguments, arguments);
        assert_eq!(
            validate_command(" \u{feff}\u{3000}", vec![]),
            Err("Executable is required.")
        );
        // NEL is Rust whitespace but not JavaScript whitespace. Keep it
        // for validation instead of silently changing a command or label.
        assert_eq!(
            validate_command("\u{85}my binary", vec![]),
            Err("Executable must be one line and at most 512 bytes.")
        );
        let identity = |label| validate_identity(label, "acp-test", std::iter::empty(), "", false);
        assert_eq!(
            identity(" \u{feff}My Agent\u{3000} ").unwrap().label,
            "My Agent"
        );
        assert_eq!(identity("\u{feff}"), Err("Label is required."));
        assert!(identity("\u{85}My Agent").is_err());

        // Local drafts still support a verified, empty optional label.
        let local =
            validate_identity("\u{feff}", "acp-test", std::iter::empty(), "", true).unwrap();
        assert!(local.label.is_empty());
    }

    #[test]
    fn local_arguments_are_literal_ordered_and_empty_entries_are_retained() {
        let mut draft = Draft::from_local();
        let id = Draft::local_default_id(["acpRegistry_local_acp".into()]);
        assert_eq!(id, "acpRegistry_local_acp_2");
        assert!(!draft.review("", &id, std::iter::empty(), "", Some(("  ", vec![]))));
        assert!(!draft.review("", &id, std::iter::empty(), "", Some(("one\0two", vec![]))));
        let args = vec!["--profile", " literal $(value) ; ", ""];
        assert!(draft.review(
            "",
            &id,
            std::iter::empty(),
            " #aBc123 ",
            Some((" my binary ", args.clone()))
        ));
        assert_eq!(draft.command.as_ref().unwrap().executable, "my binary");
        assert_eq!(draft.command.as_ref().unwrap().arguments, args);
        assert!(draft.identity.as_ref().unwrap().label.is_empty());
        assert_eq!(
            draft.save_payload().unwrap(),
            json!({
                "selection": {
                    "source": "local",
                    "commandPath": "my binary",
                    "commandArgs": args,
                },
                "instanceIdOverride": id,
                "label": "",
                "accentColor": "#aBc123",
            })
        );
        draft.back();
        assert!(draft.command.is_none());
        assert!(draft.identity.is_none());
        assert!(draft.save_payload().is_err());
    }

    #[test]
    fn fixture_seed_validates_then_edit_can_return_to_review() {
        let mut draft = Draft::from_registry(&RegistryAgent {
            id: "atlas.test".into(),
            name: "Atlas (test fixture)".into(),
            version: "1".into(),
            description: String::new(),
        });
        assert_eq!(draft.default_id(), "acp-atlas-test");
        assert!(!draft.review("", "valid", std::iter::empty(), "", None));
        assert!(draft.error.is_some());
        assert!(!draft.review("Atlas", "valid", std::iter::empty(), "#123", None));
        assert!(draft.step == Step::Identity);
        assert!(draft.save_payload().is_err());
        assert!(draft.review(" Atlas ", "valid", std::iter::empty(), "#FEde08", None));
        assert!(draft.step == Step::Review);
        assert_eq!(draft.save_payload().unwrap()["accentColor"], "#FEde08");
        draft.back();
        assert!(draft.step == Step::Identity);
        assert!(draft.identity.is_none());
        assert!(draft.review("Edited", "edited-again", std::iter::empty(), "", None));
        assert_eq!(
            draft.save_payload().unwrap(),
            json!({
                "selection": {"source":"registry","agentId":"atlas.test"},
                "instanceIdOverride": "edited-again",
                "label": "Edited",
            })
        );
    }
}
