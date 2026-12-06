//! Which adapter serves which provider instance.
//!
//! Ported from `ProviderAdapterRegistryV2Shape`
//! (`orchestration-v2/ProviderAdapterRegistry.ts` line 47) to the shape
//! `tasks/RUST-ORCH-PLAN.md` section 2.2 specifies. Provisional with
//! `provider.rs`, pending open decision 6.
//!
//! Dot's code calls [`ProviderRegistry::register`] once at startup and again
//! when provider settings change, from `main.rs`. Nothing in the engine
//! constructs an adapter.
//!
//! The registry is empty until then, which is a working state rather than a
//! broken one: every provider-bound command refuses with the original
//! `ProviderAdapterRegistryLookupError` shape, and the engine's tests register
//! `fake::FakeAdapter`.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use serde_json::{Value, json};

use super::ids::ProviderInstanceId;
use super::provider::{ProviderAdapter, ProviderCapabilities};

/// `ProviderAdapterRegistryLookupError`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LookupError {
    pub instance_id: ProviderInstanceId,
}

impl LookupError {
    pub fn to_wire(&self) -> Value {
        json!({
            "_tag": "ProviderAdapterRegistryLookupError",
            "instanceId": self.instance_id,
        })
    }

    /// The original's `message` getter, which is not on the wire.
    pub fn message(&self) -> String {
        if self.instance_id.as_str() == "grok" {
            return "The legacy Grok Build ACP integration was retired. Choose another provider \
                    to continue."
                .to_owned();
        }
        format!(
            "No orchestration provider adapter is registered for {}.",
            self.instance_id
        )
    }
}

/// `getMetadata`'s answer.
#[derive(Clone, Debug)]
pub struct AdapterMetadata {
    pub driver: String,
    pub continuation_key: String,
    pub enabled: bool,
    pub capabilities: ProviderCapabilities,
}

#[derive(Default)]
pub struct ProviderRegistry {
    adapters: RwLock<BTreeMap<ProviderInstanceId, Arc<dyn ProviderAdapter>>>,
    metadata: RwLock<BTreeMap<ProviderInstanceId, AdapterMetadata>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, id: &ProviderInstanceId) -> Result<Arc<dyn ProviderAdapter>, LookupError> {
        self.adapters
            .read()
            .ok()
            .and_then(|adapters| adapters.get(id).cloned())
            .ok_or_else(|| LookupError {
                instance_id: id.clone(),
            })
    }

    pub fn list(&self) -> Vec<ProviderInstanceId> {
        self.adapters
            .read()
            .map(|adapters| adapters.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn metadata(&self, id: &ProviderInstanceId) -> Option<AdapterMetadata> {
        self.metadata
            .read()
            .ok()
            .and_then(|metadata| metadata.get(id).cloned())
    }

    /// Replaces whatever was registered for this instance, so a settings
    /// change converges on the new adapter however many times it fires.
    pub fn register(&self, adapter: Arc<dyn ProviderAdapter>) {
        let id = adapter.instance_id().clone();
        if let Ok(mut adapters) = self.adapters.write() {
            adapters.insert(id, adapter);
        }
    }

    pub fn set_metadata(&self, id: ProviderInstanceId, metadata: AdapterMetadata) {
        if let Ok(mut stored) = self.metadata.write() {
            stored.insert(id, metadata);
        }
    }

    /// A provider instance that was disabled or removed. Sessions it opened
    /// are dead from here on and must not be reused.
    pub fn retire(&self, id: &ProviderInstanceId) {
        if let Ok(mut adapters) = self.adapters.write() {
            adapters.remove(id);
        }
        if let Ok(mut metadata) = self.metadata.write() {
            metadata.remove(id);
        }
    }
}
