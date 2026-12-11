//! What `server.getConfig` and `server.getSettings` say, held for the composer,
//! the pickers and the keybinding system.
//!
//! The original keeps this in `serverConfigAtom`; here a GPUI entity loads it
//! once the shell connection is up, and again after every reconnect, and shows
//! the derived provider entries and compiled keybinding rules to whatever
//! observes it. `Snapshot::from_values` is the pure part and is tested.

use gpui::{Context, Entity, Task};
use serde_json::{Value, json};

use crate::app::logic::{
    keybindings::{Rule, merge_with_defaults, rules_from_config},
    model_picker::{ProviderEntry, entries_from_providers, sort_entries},
};

use crate::rpc::StreamEvent;
use super::store::{LiveStore, Status};

#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    pub(crate) providers: Vec<ProviderEntry>,
    pub(crate) settings: Value,
    pub(crate) rules: Vec<Rule>,
}

impl Snapshot {
    pub(super) fn apply(&mut self, event: &Value) -> bool {
        if event["version"] != 1 {
            return false;
        }
        let payload = &event["payload"];
        match event["type"].as_str() {
            Some("snapshot") if event["config"].is_object() => {
                *self = Self::from_values(&event["config"], None);
            }
            Some("settingsUpdated") if payload["settings"].is_object() => {
                self.settings = payload["settings"].clone();
            }
            Some("keybindingsUpdated") if payload["keybindings"].is_array() => {
                self.rules = Self::from_values(payload, None).rules;
            }
            Some("providerStatuses") if payload["providers"].is_array() => {
                self.providers = sort_entries(entries_from_providers(&payload["providers"]));
            }
            _ => return false,
        }
        true
    }

    /// `settings` falls back to the copy `server.getConfig` embeds.
    pub(crate) fn from_values(config: &Value, settings: Option<&Value>) -> Self {
        let settings = settings
            .or_else(|| config.get("settings"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let providers = config
            .get("providers")
            .map(entries_from_providers)
            .map(sort_entries)
            .unwrap_or_default();
        // The server sends the resolved rules, defaults included; a server that sends none gets ours.
        let resolved = config
            .get("keybindings")
            .map(rules_from_config)
            .unwrap_or_default();
        Self {
            providers,
            settings,
            rules: if resolved.is_empty() { merge_with_defaults(Vec::new()) } else { resolved },
        }
    }
}

pub(crate) struct ServerConfig {
    pub(crate) snapshot: Snapshot,
    pub(crate) loaded: bool,
    pub(crate) error: Option<String>,
    store: Entity<LiveStore>,
    was_connected: bool,
    _stream: Option<Task<()>>,
    _load: Option<Task<()>>,
    _subscription: gpui::Subscription,
}

impl ServerConfig {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&store, |this, store, cx| {
            let connected = store.read(cx).status == Status::Connected;
            if connected && !this.was_connected {
                this.reload(cx);
            }
            if !connected {
                this._stream = None;
            }
            this.was_connected = connected;
        });
        let mut config = Self {
            snapshot: Snapshot {
                rules: merge_with_defaults(Vec::new()),
                settings: json!({}),
                providers: Vec::new(),
            },
            loaded: false,
            error: None,
            store,
            was_connected: false,
            _stream: None,
            _load: None,
            _subscription: subscription,
        };
        if config.store.read(cx).status == Status::Connected {
            config.was_connected = true;
            config.reload(cx);
        }
        config
    }

    /// Ask the server again, for instance after a settings change or a
    /// provider refresh.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        self._stream = Some(cx.spawn(async move |this, cx| {
            let stream = client.stream("subscribeServerConfig", json!({}));
            loop {
                match stream.next().await {
                    StreamEvent::Chunk(event) => {
                        if this.update(cx, |this, cx| {
                            if this.snapshot.apply(&event) {
                                this.loaded = true;
                                this.error = None;
                                cx.notify();
                            }
                        }).is_err() {
                            return;
                        }
                    }
                    StreamEvent::End(result) => {
                        let _ = this.update(cx, |this, cx| {
                            this.error = Some(match result {
                                Err(error) => error.message(),
                                Ok(()) => "Configuration stream ended".to_owned(),
                            });
                            cx.notify();
                        });
                        return;
                    }
                }
            }
        }));
    }

    /// Apply the resolved rules immediately, before the next stream update.
    pub(crate) fn edit_keybinding(&mut self, tag: &'static str, payload: Value, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        self._load = Some(cx.spawn(async move |this, cx| {
            let result = client.request(tag, payload).recv().await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(reply) => {
                        this.error = None;
                        if let Some(keybindings) = reply.get("keybindings") {
                            let rules = rules_from_config(keybindings);
                            if !rules.is_empty() {
                                this.snapshot.rules = rules;
                            }
                        }
                    }
                    Err(error) => this.error = Some(error.message()),
                }
                cx.notify();
            });
        }));
    }

    /// Send a patch and let the subscription deliver the result. The original sends
    /// only the changed keys.
    pub(crate) fn update_settings(&mut self, patch: Value, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        self._load = Some(cx.spawn(async move |this, cx| {
            let reply = client.request("server.updateSettings", json!({"patch": patch}));
            let result = reply.recv().await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(_) => { this.error = None; cx.notify(); }
                    Err(error) => {
                        this.error = Some(error.message());
                        cx.notify();
                    }
                }
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_with_no_custom_keybindings_yields_the_defaults() {
        let snapshot = Snapshot::from_values(&json!({}), None);
        assert_eq!(snapshot.rules.len(), merge_with_defaults(Vec::new()).len());
        assert!(snapshot.providers.is_empty());
        assert_eq!(snapshot.settings, json!({}));
    }

    #[test]
    fn settings_prefer_the_dedicated_read_and_fall_back_to_the_embedded_copy() {
        let config = json!({"settings": {"a": 1}});
        assert_eq!(
            Snapshot::from_values(&config, Some(&json!({"b": 2}))).settings,
            json!({"b": 2})
        );
        assert_eq!(Snapshot::from_values(&config, None).settings, json!({"a": 1}));
    }

    #[test]
    fn providers_come_out_sorted_as_picker_entries() {
        let config = json!({"providers": [
            {"instanceId": "codex", "driver": "codex", "enabled": true, "installed": true,
             "status": "ready", "auth": {"status": "authenticated"}, "models": [
                {"slug": "gpt-5", "name": "GPT-5", "isCustom": false}]}
        ]});
        let snapshot = Snapshot::from_values(&config, None);
        assert_eq!(snapshot.providers.len(), 1);
        assert_eq!(snapshot.providers[0].instance_id, "codex");
        assert_eq!(snapshot.providers[0].models[0].slug, "gpt-5");
    }
}
