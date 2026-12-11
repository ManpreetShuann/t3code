//! `verifyWebhookSignature`: the HMAC a webhook task's sender signs its body with.

use base64::{Engine as _, alphabet, engine};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::webhook_template::js_trim;

/// `Hex.decode` of effect: even length, hex digits only.
fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    hex::decode(text).ok()
}

/// `Base64.decode` of effect: the standard alphabet, padded, with trailing bits ignored.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    const LENIENT: engine::GeneralPurpose = engine::GeneralPurpose::new(
        &alphabet::STANDARD,
        engine::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(engine::DecodePaddingMode::RequireCanonical),
    );
    LENIENT.decode(text).ok()
}

/// `verifyWebhookSignature`: HMAC-SHA256 of the body under the task's secret.
pub fn verify_signature(
    header_name: &str,
    prefix: &str,
    encoding: &str,
    secret: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> bool {
    let wanted = header_name.to_lowercase();
    let Some((_, received)) = headers.iter().find(|(name, _)| *name == wanted) else {
        return false;
    };
    let value = js_trim(received);
    if !prefix.is_empty() && !value.to_lowercase().starts_with(&prefix.to_lowercase()) {
        return false;
    }
    // `slice(prefix.length)` counts UTF-16 units; a prefix that matches case-insensitively
    // is the same length in both cases for the ASCII prefixes signatures use.
    let candidate: String = value.chars().skip(prefix.chars().count()).collect();
    let tag = if encoding == "hex" {
        decode_hex(&candidate.to_lowercase())
    } else {
        decode_base64(&candidate)
    };
    let Some(tag) = tag else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&tag).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(secret: &str, body: &[u8]) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        mac.finalize().into_bytes().to_vec()
    }

    #[test]
    fn signatures_follow_the_original_encodings() {
        let tag = signed("shh", b"body");
        let hex = hex::encode(&tag);
        let base64 = base64::engine::general_purpose::STANDARD.encode(&tag);
        let header = |value: String| vec![("x-sig".to_owned(), value)];
        let check = |encoding: &str, prefix: &str, value: String| {
            verify_signature("X-Sig", prefix, encoding, "shh", &header(value), b"body")
        };
        assert!(check(
            "hex",
            "sha256=",
            format!("SHA256={}", hex.to_uppercase())
        ));
        assert!(check("hex", "", format!("  {hex} ")));
        assert!(check("base64", "v1,", format!("v1,{base64}")));
        assert!(!check("hex", "sha256=", hex.clone()));
        assert!(!check("hex", "", hex[..hex.len() - 1].to_owned()));
        assert!(!check(
            "base64",
            "",
            base64.trim_end_matches('=').to_owned()
        ));
        assert!(!verify_signature(
            "X-Sig",
            "",
            "hex",
            "other",
            &header(hex),
            b"body"
        ));
        assert!(!verify_signature("X-Sig", "", "hex", "shh", &[], b"body"));
    }
}
