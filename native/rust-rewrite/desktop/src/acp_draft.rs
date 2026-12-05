//! Identity step of the pinned Add Provider wizard, scoped to inert registry fixtures.
use crate::provider_ui::RegistryAgent;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Identity,
    Review,
}

pub struct Draft {
    pub agent_name: String,
    pub agent_id: String,
    pub version: String,
    pub step: Step,
    pub identity: Option<Identity>,
    pub error: Option<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    pub label: String,
    pub id: String,
}

impl Draft {
    pub fn from_registry(agent: &RegistryAgent) -> Self {
        Self {
            agent_name: agent.name.clone(),
            agent_id: agent.id.clone(),
            version: agent.version.clone(),
            step: Step::Identity,
            identity: None,
            error: None,
        }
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
    ) -> bool {
        match validate_identity(label, id, existing) {
            Ok(identity) => {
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

    pub fn back(&mut self) {
        self.identity = None;
        self.error = None;
        self.step = Step::Identity;
    }
}

fn validate_identity<'a>(
    label: &str,
    id: &str,
    mut existing: impl Iterator<Item = &'a str>,
) -> Result<Identity, &'static str> {
    let label = label.trim();
    if label.is_empty() {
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
        let check = |id| validate_identity(" Test ", id, ["acp-used"].into_iter());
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
        assert!(validate_identity("  ", "a", std::iter::empty()).is_err());
        assert!(validate_identity("a\nb", "a", std::iter::empty()).is_err());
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
        assert!(!draft.review("", "valid", std::iter::empty()));
        assert!(draft.error.is_some());
        assert!(draft.review(" Atlas ", "valid", std::iter::empty()));
        assert!(draft.step == Step::Review);
        draft.back();
        assert!(draft.step == Step::Identity);
        assert!(draft.identity.is_none());
        assert!(draft.review("Edited", "edited-again", std::iter::empty()));
        assert_eq!(draft.identity.unwrap().label, "Edited");
    }
}
