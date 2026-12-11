//! The open source notices manifest and its search, from
//! packages/shared/src/thirdPartyLicenses.ts.
//!
//! The bundled manifest holds the original's custom notices only; package
//! notices come from `node_modules` at web build time and are not available
//! here (see fixtures/gen-licenses.mjs).

use serde_json::Value;

const BUNDLED: &str = include_str!("fixtures/third_party_licenses.json");

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub(crate) bundles: Vec<String>,
    pub(crate) kind: String,
    pub(crate) license: String,
    pub(crate) name: String,
    pub(crate) notice_text: String,
    pub(crate) source_url: Option<String>,
    pub(crate) version: Option<String>,
}

impl Entry {
    /// `thirdPartyLicenseEntryKey` without the URL encoding, which only exists
    /// to travel in a route.
    pub(crate) fn key(&self) -> String {
        serde_json::json!([self.kind, self.name, self.version]).to_string()
    }
}

fn bundle_label(bundle: &str) -> &str {
    match bundle {
        "android" => "Android",
        "assets" => "Assets",
        "desktop" => "Desktop",
        "device-tools" => "Device tools",
        "ios" => "iOS",
        "mobile" => "Mobile",
        "server" => "Server",
        "web" => "Web",
        other => other,
    }
}

pub(crate) fn format_bundles(bundles: &[String]) -> String {
    bundles.iter().map(|bundle| bundle_label(bundle)).collect::<Vec<_>>().join(", ")
}

fn is_http_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

fn decode_entry(value: &Value, index: usize) -> Result<Entry, String> {
    let invalid = || format!("License entry {} has an invalid shape.", index + 1);
    let object = value.as_object().ok_or_else(|| format!("License entry {} is not an object.", index + 1))?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    let bundles: Vec<String> = object
        .get("bundles")
        .and_then(Value::as_array)
        .and_then(|list| list.iter().map(|item| item.as_str().map(str::to_owned)).collect())
        .filter(|list: &Vec<String>| !list.is_empty())
        .ok_or_else(invalid)?;
    let kind = text("kind").filter(|kind| kind == "custom" || kind == "package").ok_or_else(invalid)?;
    let nullable = |key: &str| match object.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(invalid()),
    };
    let source_url = nullable("sourceUrl")?;
    if source_url.as_deref().is_some_and(|url| !is_http_url(url)) {
        return Err(invalid());
    }
    Ok(Entry {
        bundles,
        kind,
        license: text("license").ok_or_else(invalid)?,
        name: text("name").ok_or_else(invalid)?,
        notice_text: text("noticeText").ok_or_else(invalid)?,
        source_url,
        version: nullable("version")?,
    })
}

pub(crate) fn decode(manifest: &Value) -> Result<Vec<Entry>, String> {
    let entries = manifest
        .get("entries")
        .and_then(Value::as_array)
        .filter(|_| manifest.get("schemaVersion").and_then(Value::as_i64) == Some(1))
        .ok_or("The open-source license manifest has an unsupported format.")?;
    let decoded = entries.iter().enumerate().map(|(index, entry)| decode_entry(entry, index)).collect::<Result<Vec<_>, _>>()?;
    let mut seen = std::collections::HashSet::new();
    for entry in &decoded {
        let key = entry.key();
        if !seen.insert(key.clone()) {
            return Err(format!("The open-source license manifest contains a duplicate entry: {key}"));
        }
    }
    Ok(decoded)
}

pub(crate) fn bundled() -> Result<Vec<Entry>, String> {
    let manifest: Value = serde_json::from_str(BUNDLED).map_err(|error| error.to_string())?;
    decode(&manifest)
}

/// Every whitespace separated term must appear in the name, version, license
/// or bundles (raw ids and labels).
pub(crate) fn filter<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let query = query.trim().to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return entries.iter().collect();
    }
    entries
        .iter()
        .filter(|entry| {
            let searchable = [
                entry.name.as_str(),
                entry.version.as_deref().unwrap_or(""),
                entry.license.as_str(),
                &entry.bundles.join(" "),
                &format_bundles(&entry.bundles),
            ]
            .join(" ")
            .to_lowercase();
            terms.iter().all(|term| searchable.contains(term))
        })
        .collect()
}

pub(crate) fn count_label(filtered: usize, total: usize) -> String {
    if filtered == total { format!("{total} notices") } else { format!("{filtered} of {total}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({"schemaVersion": 1, "entries": [{
            "bundles": ["web", "device-tools"], "kind": "package", "license": "MIT",
            "name": "left-pad", "noticeText": "text", "sourceUrl": "https://example.com", "version": "1.0.0"
        }]})
    }

    #[test]
    fn the_bundled_manifest_decodes_and_is_sorted_like_the_generator() {
        let entries = bundled().unwrap();
        assert_eq!(entries.len(), 20);
        let names: Vec<_> = entries.iter().map(|entry| entry.name.to_lowercase()).collect();
        assert!(names.windows(2).all(|pair| pair[0] <= pair[1]), "{names:?}");
        assert!(entries.iter().all(|entry| !entry.notice_text.is_empty()));
        let agent = entries.iter().find(|entry| entry.name == "agent-device").unwrap();
        assert_eq!(agent.version.as_deref(), Some("0.21.41"));
        assert!(agent.notice_text.contains("Copyright (c) 2026 Callstack"));
    }

    #[test]
    fn decoding_rejects_the_shapes_the_original_rejects() {
        assert!(decode(&sample()).is_ok());
        assert_eq!(decode(&json!({"schemaVersion": 2, "entries": []})).unwrap_err(), "The open-source license manifest has an unsupported format.");
        let mut missing_bundles = sample();
        missing_bundles["entries"][0]["bundles"] = json!([]);
        assert_eq!(decode(&missing_bundles).unwrap_err(), "License entry 1 has an invalid shape.");
        let mut bad_url = sample();
        bad_url["entries"][0]["sourceUrl"] = json!("ftp://example.com");
        assert!(decode(&bad_url).is_err());
        let mut null_url = sample();
        null_url["entries"][0]["sourceUrl"] = Value::Null;
        null_url["entries"][0]["version"] = Value::Null;
        assert!(decode(&null_url).is_ok());
        let mut not_object = sample();
        not_object["entries"][0] = json!(3);
        assert_eq!(decode(&not_object).unwrap_err(), "License entry 1 is not an object.");
        let mut twice = sample();
        let entry = twice["entries"][0].clone();
        twice["entries"].as_array_mut().unwrap().push(entry);
        assert!(decode(&twice).unwrap_err().starts_with("The open-source license manifest contains a duplicate entry:"));
    }

    #[test]
    fn bundles_use_the_original_labels() {
        assert_eq!(format_bundles(&["android".into(), "ios".into(), "device-tools".into(), "other".into()]), "Android, iOS, Device tools, other");
    }

    #[test]
    fn search_needs_every_term_to_match() {
        let entries = bundled().unwrap();
        assert_eq!(filter(&entries, "  ").len(), entries.len());
        let cc0 = filter(&entries, "cc0 desktop");
        assert!(!cc0.is_empty() && cc0.iter().all(|entry| entry.license == "CC0-1.0"));
        assert_eq!(filter(&entries, "DEVICE tools").len(), 2);
        assert_eq!(filter(&entries, "0.21.41").len(), 1);
        assert!(filter(&entries, "no-such-package").is_empty());
    }

    #[test]
    fn the_count_reads_like_the_header() {
        assert_eq!(count_label(20, 20), "20 notices");
        assert_eq!(count_label(3, 20), "3 of 20");
    }
}
