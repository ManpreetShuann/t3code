//! Refresh mutable fields without changing the authenticated connection descriptor.
use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::super::ConfigSource;
use crate::services::{Dispatch, ServiceContext, provider_snapshots, settings, stream_failure};

async fn read(
    ctx: Arc<ServiceContext>,
    omit: bool,
    previous: Option<Arc<Value>>,
) -> Result<Value, Dispatch> {
    tokio::task::spawn_blocking(move || {
        let settings = match settings::get_settings(&ctx, &json!({})) {
            Dispatch::Success(value) => value,
            error => return Err(error),
        };
        let mut fields = json!({"settings":settings,"keybindings":[],"issues":[]});
        if !omit {
            let bindings = ConfigSource::resolved_keybindings(&ctx.state_dir);
            fields["keybindings"] = json!(bindings.keybindings);
            fields["issues"] = json!(bindings.issues);
        }
        // Placeholder rows get a fresh checkedAt on every read. Reuse them
        // until an instance or project override changes.
        fields["providers"] = match previous {
            Some(old)
                if ["providerInstances", "projectSettingsOverrides"]
                    .iter()
                    .all(|key| old["settings"][*key] == fields["settings"][*key]) =>
            {
                old["providers"].clone()
            }
            _ => json!(provider_snapshots::snapshots(&ctx.state_dir)),
        };
        Ok(fields)
    })
    .await
    .unwrap_or_else(|_| {
        Err(Dispatch::Failure(
            json!({"_tag":"ServerConfigStreamError","message":"Failed to read configuration"}),
        ))
    })
}

fn changes(old: &Value, new: &Value) -> Vec<Value> {
    let mut events = Vec::new();
    if old["settings"] != new["settings"] {
        events.push(
            json!({"version":1,"type":"settingsUpdated","payload":{"settings":new["settings"]}}),
        );
    }
    if old["providers"] != new["providers"] {
        events.push(
            json!({"version":1,"type":"providerStatuses","payload":{"providers":new["providers"]}}),
        );
    }
    if old["keybindings"] != new["keybindings"] || old["issues"] != new["issues"] {
        events.push(json!({"version":1,"type":"keybindingsUpdated","payload":{"keybindings":new["keybindings"],"issues":new["issues"]}}));
    }
    events
}

pub(super) async fn dispatch(
    ctx: Arc<ServiceContext>,
    base: Arc<Value>,
    tag: &str,
    payload: &Value,
) -> Dispatch {
    let stream = tag == "subscribeServerConfig";
    if !payload
        .as_object()
        .is_some_and(|p| p.is_empty() || (stream && p.values().all(Value::is_boolean)))
    {
        return settings::invalid_payload(tag, "Expected configuration options");
    }
    let omit = payload["omitKeybindings"] == true;
    let mut previous = match read(ctx.clone(), omit, None).await {
        Ok(fields) => Arc::new(fields),
        Err(error) => return error,
    };
    let mut config = (*base).clone();
    for (key, value) in previous.as_object().unwrap() {
        config[key] = value.clone();
    }
    if !stream {
        return Dispatch::Success(config);
    }
    let (tx, updates) = mpsc::channel(1);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tx.closed() => return,
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
            let next = match read(ctx.clone(), omit, Some(previous.clone())).await {
                Ok(fields) => Arc::new(fields),
                Err(Dispatch::Failure(error)) => {
                    let _ = tx.send(stream_failure(error)).await;
                    return;
                }
                Err(_) => return,
            };
            let events = changes(&previous, &next);
            previous = next;
            if !events.is_empty() && tx.send(events).await.is_err() {
                return;
            }
        }
    });
    Dispatch::Stream {
        initial: vec![json!({"version":1,"type":"snapshot","config":config})],
        updates,
    }
}
