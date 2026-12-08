//! Inactive scratch overrides over the existing owner-only loopback transport.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) const LIST: &str = "native.settings.listScratchKeybindings";
pub(super) const UPSERT: &str = "native.settings.upsertScratchKeybinding";
pub(super) const REMOVE: &str = "native.settings.removeScratchKeybinding";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    pub command: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

fn safe(raw: &str, limit: usize) -> bool {
    !raw.is_empty()
        && raw.encode_utf16().count() <= limit
        && !raw.chars().any(|ch| {
            ch.is_control()
                || matches!(
                    ch,
                    '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}' | '\u{feff}'
                )
        })
}

impl Rule {
    fn valid(&self) -> bool {
        safe(&self.command, 128)
            && self
                .command
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && safe(&self.key, 64)
            && self.when.as_deref().is_none_or(|when| safe(when, 256))
    }

    pub fn from_editor(command: &str, key: &str, when: &str) -> Option<Self> {
        let rule = Self {
            command: command.trim().to_owned(),
            key: key.trim().to_owned(),
            when: (!when.trim().is_empty()).then(|| when.trim().to_owned()),
        };
        rule.valid().then_some(rule)
    }

    pub fn upsert(&self, replace: Option<&Self>) -> Option<Value> {
        if !self.valid() || replace.is_some_and(|old| old.command != self.command) {
            return None;
        }
        let mut payload = serde_json::to_value(self).ok()?;
        if let Some(replace) = replace {
            payload["replace"] = json!(replace);
        }
        Some(payload)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    rules: Vec<Rule>,
}

pub(super) fn decode(value: Value) -> Option<Vec<Rule>> {
    let Reply { rules } = serde_json::from_value(value).ok()?;
    if rules.len() > 256
        || rules
            .iter()
            .enumerate()
            .any(|(i, rule)| !rule.valid() || rules[..i].contains(rule))
    {
        return None;
    }
    Some(rules)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Intent {
    Read,
    Save,
    Remove,
}

impl Intent {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Read => LIST,
            Self::Save => UPSERT,
            Self::Remove => REMOVE,
        }
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    pub rules: Option<Vec<Rule>>,
    pub active: Option<(u64, Intent)>,
    pub notice: Option<&'static str>,
    pub error: bool,
    generation: u64,
}

impl Catalog {
    pub fn begin(&mut self, intent: Intent) -> Option<u64> {
        if self.active.is_some() || (intent != Intent::Read && self.rules.is_none()) {
            return None;
        }
        self.generation = self.generation.checked_add(1)?;
        self.active = Some((self.generation, intent));
        self.notice = None;
        self.error = false;
        Some(self.generation)
    }

    /// Returns true only for a current confirmed mutation. The view must
    /// retain the draft otherwise, and refetch after an uncertain outcome.
    pub fn finish(&mut self, generation: u64, reply: Option<Vec<Rule>>) -> bool {
        let Some((expected, intent)) = self.active else {
            return false;
        };
        if expected != generation {
            return false;
        }
        self.active = None;
        let Some(rules) = reply else {
            self.rules = None;
            self.error = true;
            self.notice = Some(if intent == Intent::Read {
                "Scratch keybindings are unavailable. Reload to try again."
            } else {
                "Could not confirm the shortcut change. Reload before retrying."
            });
            return false;
        };
        self.rules = Some(rules);
        self.notice = match intent {
            Intent::Read => None,
            Intent::Save => Some("Saved in scratch. This chord is not active."),
            Intent::Remove => Some("Removed the saved scratch chord."),
        };
        intent != Intent::Read
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keybindings_scratch_state_never_writes_before_confirmed_owner_read() {
        let mut catalog = Catalog::default();
        assert_eq!(catalog.begin(Intent::Save), None);
        let read = catalog.begin(Intent::Read).unwrap();
        assert_eq!(catalog.begin(Intent::Remove), None);
        assert!(!catalog.finish(read + 1, Some(Vec::new())));
        assert_eq!(catalog.active, Some((read, Intent::Read)));
        assert!(!catalog.finish(read, Some(Vec::new())));
        let save = catalog.begin(Intent::Save).unwrap();
        assert!(!catalog.finish(save, None));
        assert_eq!(catalog.begin(Intent::Save), None);
        let reload = catalog.begin(Intent::Read).unwrap();
        assert!(!catalog.finish(reload, Some(Vec::new())));
        assert!(catalog.rules.as_ref().is_some_and(Vec::is_empty));
        let remove = catalog.begin(Intent::Remove).unwrap();
        assert!(catalog.finish(remove, Some(Vec::new())));
        assert!(!catalog.finish(remove, Some(Vec::new())));
    }

    #[test]
    fn keybindings_scratch_wire_checks_fields_and_replaces_exact_saved_row() {
        let old = Rule::from_editor(" sidebar.toggle ", "mod+k", "previewOpen").unwrap();
        let next = Rule::from_editor("sidebar.toggle", "mod+x", "").unwrap();
        assert_eq!(
            next.upsert(Some(&old)),
            Some(json!({
                "command":"sidebar.toggle", "key":"mod+x",
                "replace":{"command":"sidebar.toggle","key":"mod+k","when":"previewOpen"}
            }))
        );
        assert_eq!(decode(json!({"rules":[old]})), Some(vec![old.clone()]));
        assert_eq!(decode(json!({"rules":[old,old]})), None);
        assert_eq!(decode(json!({"rules":[], "path":"/not-returned"})), None);
        assert_eq!(Rule::from_editor("sidebar.toggle", "x\u{202e}", ""), None);
        assert_eq!(
            Rule::from_editor("sidebar.toggle", "x", &"a".repeat(257)),
            None
        );
        assert!(
            Rule::from_editor("file.open", "mod+j", "")
                .unwrap()
                .upsert(Some(&old))
                .is_none()
        );
    }
}
