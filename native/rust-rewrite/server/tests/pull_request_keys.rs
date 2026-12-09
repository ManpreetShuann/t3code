//! Thread pull request identity against the original's own answers, captured
//! by `tools/capture-pull-request-keys.mjs`.

use serde_json::{Value, json};
use t3_native_server::services::pull_request_keys::{
    self, ChangeRequestLink, KeySource, PullRequestKey,
};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/pull-request-keys.json")).unwrap()
}

fn link_json(link: Option<ChangeRequestLink>) -> Value {
    link.map_or(Value::Null, |link| {
        let mut value = json!({
            "host": link.host, "repository": link.repository, "number": link.number,
        });
        if let Some(authority) = link.authority {
            value["authority"] = json!(authority);
        }
        value
    })
}

fn key_json(key: PullRequestKey) -> Value {
    json!({"host": key.host, "repository": key.repository, "number": key.number})
}

fn text<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

#[test]
fn change_request_urls_parse_as_the_original_registry_reads_them() {
    for case in fixture()["parse"].as_array().unwrap() {
        let url = case["url"].as_str().unwrap();
        assert_eq!(
            link_json(pull_request_keys::parse_change_request_url(url)),
            case["link"],
            "{url}"
        );
    }
}

#[test]
fn repository_keys_canonicalize_as_the_original() {
    for case in fixture()["canonicalRepositoryKey"].as_array().unwrap() {
        let key = case["key"].as_str().unwrap();
        assert_eq!(
            pull_request_keys::canonical_repository_key(key),
            case["canonical"].as_str().unwrap(),
            "{key}"
        );
    }
}

#[test]
fn key_sources_normalize_as_the_original() {
    for case in fixture()["normalize"].as_array().unwrap() {
        let source = &case["source"];
        let key = pull_request_keys::normalize_key(KeySource {
            host: text(source, "host").unwrap(),
            repository: text(source, "repository").unwrap(),
            number: source["number"].as_u64().unwrap(),
            authority: text(source, "authority"),
            url: text(source, "url"),
        });
        assert_eq!(key_json(key), case["key"], "{source}");
    }
}

#[test]
fn legacy_links_key_as_the_original() {
    for case in fixture()["legacy"].as_array().unwrap() {
        let linked = &case["linked"];
        let key = pull_request_keys::legacy_key(
            text(linked, "repository").unwrap(),
            linked["number"].as_u64().unwrap(),
            text(linked, "url").unwrap(),
        );
        assert_eq!(key_json(key), case["key"], "{linked}");
    }
}

#[test]
fn gitcafe_pull_request_urls_take_one_spelling() {
    for case in fixture()["gitcafe"].as_array().unwrap() {
        let url = case["url"].as_str().unwrap();
        assert_eq!(
            pull_request_keys::canonicalize_gitcafe_pull_request_url(url),
            case["canonical"].as_str().unwrap(),
            "{url}"
        );
    }
}
