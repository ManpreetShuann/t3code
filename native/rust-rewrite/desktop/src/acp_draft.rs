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
        local_fields: Option<(&str, Vec<&str>)>,
    ) -> bool {
        let result = (|| {
            let identity = validate_identity(label, id, existing, self.local)?;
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
        Ok(json!({
            "selection": selection,
            "label": identity.label,
            "instanceIdOverride": identity.id,
        }))
    }

    pub fn back(&mut self) {
        self.identity = None;
        self.command = None;
        self.error = None;
        self.step = Step::Identity;
    }
}

fn validate_command(executable: &str, arguments: Vec<&str>) -> Result<LocalCommand, &'static str> {
    let executable = executable.trim();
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
    allow_empty_label: bool,
) -> Result<Identity, &'static str> {
    let label = label.trim();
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_original_instance_id_shape_and_rejects_collisions() {
        let check = |id| validate_identity(" Test ", id, ["acp-used"].into_iter(), false);
        assert_eq!(
            check("A_1").unwrap(),
            Identity {
                label: "Test".into(),
                id: "A_1".into()
            }
        );
        for invalid in ["", "3test", "work.dir", "a/b", "work ", "acp-used"] {
            assert!(check(invalid).is_err(), "{invalid}");
        }
        assert!(check(&"a".repeat(65)).is_err());
        assert!(validate_identity("  ", "a", std::iter::empty(), false).is_err());
        assert!(validate_identity("a\nb", "a", std::iter::empty(), false).is_err());
    }

    #[test]
    fn local_arguments_are_literal_ordered_and_empty_entries_are_retained() {
        let mut draft = Draft::from_local();
        let id = Draft::local_default_id(["acpRegistry_local_acp".into()]);
        assert_eq!(id, "acpRegistry_local_acp_2");
        assert!(!draft.review("", &id, std::iter::empty(), Some(("  ", vec![]))));
        assert!(!draft.review("", &id, std::iter::empty(), Some(("one\0two", vec![]))));
        let args = vec!["--profile", " literal $(value) ; ", ""];
        assert!(draft.review(
            "",
            &id,
            std::iter::empty(),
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
        assert!(!draft.review("", "valid", std::iter::empty(), None));
        assert!(draft.error.is_some());
        assert!(draft.review(" Atlas ", "valid", std::iter::empty(), None));
        assert!(draft.step == Step::Review);
        draft.back();
        assert!(draft.step == Step::Identity);
        assert!(draft.identity.is_none());
        assert!(draft.review("Edited", "edited-again", std::iter::empty(), None));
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
