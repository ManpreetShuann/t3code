//! Headless native RPC acceptance for the opt-in original defaults fixture.
//! This reads only the synthetic config. It never accesses a settings file,
//! runs a command, or installs an input handler.

use std::{
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::rpc::Client;

const WAIT: Duration = Duration::from_secs(4);
const DEFAULT_COUNT: usize = 93;
// Canonical original DEFAULT_RESOLVED_KEYBINDINGS. Object keys are sorted
// recursively, but the evaluation-order array is never sorted.
const ORIGINAL_SHA256: &str = "242b6e5845cbfb0ba5b3ab94383d499c827b7cc84e3dbc6cb85b6024de469d59";

pub(crate) fn check(client: &Client) -> Result<(), &'static str> {
    if !client.scopes().is_read_only_orchestration() {
        return Err("Use a disposable read-only keybindings fixture session.");
    }
    let call = client.request("server.getConfig", json!({}));
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(result) = call.try_recv() {
            return verify(
                result.map_err(|_| "The disposable keybindings fixture refused its read probe.")?,
            );
        }
        if Instant::now() >= deadline {
            return Err("Timed out reading the disposable keybindings fixture.");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn verify(mut config: Value) -> Result<(), &'static str> {
    if !config["issues"].as_array().is_some_and(Vec::is_empty) {
        return Err("The keybindings fixture reported invalid defaults.");
    }
    let mut bindings = config
        .as_object_mut()
        .and_then(|object| object.remove("keybindings"))
        .filter(|value| {
            value
                .as_array()
                .is_some_and(|items| items.len() == DEFAULT_COUNT)
        })
        .ok_or("Expected all 93 ordered bindings from the opt-in defaults fixture.")?;
    bindings.sort_all_objects();
    let canonical = serde_json::to_vec(&bindings)
        .map_err(|_| "The fixture defaults could not be canonicalized.")?;
    if format!("{:x}", Sha256::digest(canonical)) != ORIGINAL_SHA256 {
        return Err("The keybindings fixture did not match the pinned original defaults.");
    }
    Ok(())
}
