use serde::Deserialize;
use serde_json::Value;
use t3_native_server::settings_client_patch::{ClientSettingsPatch, PatchError};

#[derive(Deserialize)]
struct Cases {
    valid: Vec<Value>,
    invalid: Vec<Value>,
}

#[test]
fn matches_shared_original_client_settings_patch_cases() {
    let cases: Cases =
        serde_json::from_str(include_str!("../fixtures/client-settings-patch.json")).unwrap();
    assert!(!cases.valid.is_empty() && !cases.invalid.is_empty());
    for input in cases.valid {
        let payload = serde_json::to_vec(&input).unwrap();
        let patch = ClientSettingsPatch::decode(&payload).unwrap();
        assert_eq!(patch.required_scope(), "settings:write");
        assert_eq!(serde_json::to_value(patch).unwrap(), input);
    }
    for input in cases.invalid {
        let payload = serde_json::to_vec(&input).unwrap();
        assert_eq!(
            ClientSettingsPatch::decode(&payload),
            Err(PatchError::InvalidOrUnsupported)
        );
    }
}
