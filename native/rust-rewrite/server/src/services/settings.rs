//! Placeholder owned by the settings family worker.

use serde_json::Value;

use super::{Dispatch, ServiceContext};

pub async fn dispatch(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}
