//! `normalizePreviewUrl` from the original `packages/shared/src/preview.ts`, and
//! the `PreviewInvalidUrlError` that `preview.open` reports for a URL it refuses.
//!
//! The original parses with the browser's `URL`, so this port parses with the
//! same WHATWG algorithm (the `url` crate) and returns `URL#href`.

use serde_json::{Value, json};
use url::Url;

/// `PreviewUrlNormalizationError.reason`, which `PreviewInvalidUrlError` repeats.
#[derive(Debug, PartialEq, Eq)]
pub enum Reason {
    Empty,
    Parse,
    UnsupportedProtocol,
}

#[derive(Debug, PartialEq, Eq)]
pub struct InvalidUrl {
    /// `rawUrl.length`, which JavaScript counts in UTF-16 code units.
    pub input_length: usize,
    pub reason: Reason,
    pub protocol: Option<String>,
}

impl Reason {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Parse => "parse",
            Self::UnsupportedProtocol => "unsupported-protocol",
        }
    }
}

impl InvalidUrl {
    fn message(&self) -> String {
        let protocol = match &self.protocol {
            Some(protocol) => format!(": {protocol}"),
            None => String::new(),
        };
        format!(
            "Invalid preview URL ({}{protocol}; input length {}). Use an http(s) URL or a \
             schemeless host such as localhost:5173. With preview_open, omit url when creating a \
             new tab to open a blank tab.",
            self.reason.as_str(),
            self.input_length
        )
    }

    /// The contract's `PreviewInvalidUrlError`. `cause` is a required `Defect`;
    /// the original stores the `PreviewUrlNormalizationError` that it wraps, so
    /// this port stores that error's own message. The class's own `message`
    /// getter is not a schema field, so it is not encoded.
    pub fn to_json(&self) -> Value {
        let mut error = json!({
            "_tag": "PreviewInvalidUrlError",
            "inputLength": self.input_length,
            "reason": self.reason.as_str(),
            "cause": self.message(),
        });
        if let Some(protocol) = &self.protocol {
            error["protocol"] = json!(protocol);
        }
        error
    }
}

/// Schemes the original refuses before parsing, so `mailto:` is never read as
/// bare-host credentials.
const KNOWN_NON_WEB_SCHEMES: &[&str] = &[
    "about:",
    "blob:",
    "chrome:",
    "data:",
    "file:",
    "ftp:",
    "javascript:",
    "mailto:",
    "sms:",
    "ssh:",
    "tel:",
    "view-source:",
    "ws:",
    "wss:",
];

/// `/^([A-Za-z][A-Za-z\d+.-]*):/`, lowercased and with the colon kept.
fn explicit_protocol(raw: &str) -> Option<String> {
    let mut chars = raw.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    for (index, ch) in chars {
        match ch {
            ':' => return Some(raw[..index].to_ascii_lowercase() + ":"),
            c if c.is_ascii_alphanumeric() || c == '+' || c == '.' || c == '-' => {}
            _ => return None,
        }
    }
    None
}

/// `/^(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\])(?::|\/|$)/i`.
fn loopback_prefix(raw: &str) -> bool {
    ["localhost", "127.0.0.1", "0.0.0.0", "[::]", "[::1]"]
        .iter()
        .any(|host| {
            raw.get(..host.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(host))
                && matches!(
                    raw[host.len()..].chars().next(),
                    None | Some(':') | Some('/')
                )
        })
}

/// `/^(?:[a-z][a-z\d+.-]*:\/\/|https?:\/)/i`.
fn scheme_with_authority(raw: &str) -> bool {
    if raw
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http:/"))
    {
        return true;
    }
    if raw
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https:/"))
    {
        return true;
    }
    explicit_protocol(raw).is_some_and(|protocol| raw[protocol.len()..].starts_with("//"))
}

/// `/^[^/?#:@]+:\d+(?:[/?#]|$)/`.
fn bare_host_port(raw: &str) -> bool {
    let Some(colon) = raw.find(':') else {
        return false;
    };
    if colon == 0 || raw[..colon].contains(['/', '?', '#', '@']) {
        return false;
    }
    let rest = &raw[colon + 1..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    !digits.is_empty()
        && matches!(
            rest[digits.len()..].chars().next(),
            None | Some('/') | Some('?') | Some('#')
        )
}

/// The original's `normalizeHostname`: lowercase, brackets off, trailing dots off.
fn normalize_hostname(host: &str) -> String {
    host.to_lowercase()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_owned()
}

/// `isLocalLoopbackHost`: `localhost`, `::1`, or any `127.0.0.0/8` address.
fn local_loopback_host(normalized: &str) -> bool {
    if normalized == "localhost" || normalized == "::1" {
        return true;
    }
    let octets: Vec<&str> = normalized.split('.').collect();
    octets.len() == 4
        && octets
            .iter()
            .all(|part| part.parse::<u8>().is_ok() && !part.is_empty())
        && octets[0] == "127"
}

/// RFC 6761 keeps every `*.localhost` name on loopback, and Chromium resolves
/// it there. `isLocalLoopbackHost || isWildcardHost || *.localhost`, as the
/// original tests the parsed hostname.
fn loopback_hostname(hostname: &str) -> bool {
    let normalized = normalize_hostname(hostname);
    local_loopback_host(&normalized)
        || hostname == "0.0.0.0"
        || hostname == "::"
        || hostname == "[::]"
        || normalized.ends_with(".localhost")
}

fn parse(candidate: &str) -> Option<Url> {
    Url::parse(candidate).ok()
}

/// The original `normalizePreviewUrl`: an http(s) URL, or a schemeless host
/// such as `localhost:5173`, as `URL#href`.
pub fn normalize(raw: &str) -> Result<String, InvalidUrl> {
    let input_length = raw.encode_utf16().count();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(InvalidUrl {
            input_length,
            reason: Reason::Empty,
            protocol: None,
        });
    }
    let protocol = explicit_protocol(trimmed);
    if let Some(protocol) = &protocol
        && KNOWN_NON_WEB_SCHEMES.contains(&protocol.as_str())
    {
        return Err(InvalidUrl {
            input_length,
            reason: Reason::UnsupportedProtocol,
            protocol: Some(protocol.clone()),
        });
    }
    let use_http = loopback_prefix(trimmed);
    let web_protocol = protocol
        .as_deref()
        .is_some_and(|protocol| protocol == "http:" || protocol == "https:");
    let has_explicit_scheme =
        scheme_with_authority(trimmed) || (web_protocol && !bare_host_port(trimmed));
    let candidate = if has_explicit_scheme {
        trimmed.to_owned()
    } else {
        format!("{}://{trimmed}", if use_http { "http" } else { "https" })
    };
    let Some(parsed) = parse(&candidate) else {
        return Err(InvalidUrl {
            input_length,
            reason: Reason::Parse,
            protocol: explicit_protocol(&candidate),
        });
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(InvalidUrl {
            input_length,
            reason: Reason::UnsupportedProtocol,
            protocol: Some(format!("{}:", parsed.scheme())),
        });
    }
    // Re-parse rather than swap the scheme so an explicit :443 survives as a
    // non-default HTTP port.
    if !has_explicit_scheme
        && !use_http
        && loopback_hostname(parsed.host_str().unwrap_or_default())
        && let Some(http) = parse(&format!("http://{trimmed}"))
    {
        return Ok(http.to_string());
    }
    Ok(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(raw: &str) -> String {
        normalize(raw).expect(raw)
    }

    /// Answers taken from the original `normalizePreviewUrl` run over the
    /// same inputs, so a divergence in this port shows up as a failure here.
    #[test]
    fn every_case_matches_the_original_implementation() {
        const CASES: &[(&str, &str)] = &[
            ("localhost:5173", "http://localhost:5173/"),
            ("127.0.0.1:3000/app", "http://127.0.0.1:3000/app"),
            (" localhost:5173 ", "http://localhost:5173/"),
            ("example.com", "https://example.com/"),
            ("example.com:8080/x?y=1", "https://example.com:8080/x?y=1"),
            ("app.localhost:4321", "http://app.localhost:4321/"),
            ("http://example.com", "http://example.com/"),
            ("HTTPS://Example.COM/A", "https://example.com/A"),
            ("localhost:443", "http://localhost:443/"),
            ("https://localhost:443", "https://localhost/"),
            ("0.0.0.0:3000", "http://0.0.0.0:3000/"),
            ("[::1]:8080", "http://[::1]:8080/"),
            ("localhost", "http://localhost/"),
            ("example.com/a b", "https://example.com/a%20b"),
            (
                "http://user:pw@localhost:9000/x",
                "http://user:pw@localhost:9000/x",
            ),
            ("//example.com/x", "https://example.com/x"),
            ("http:/example.com", "http://example.com/"),
            ("https://\u{4f8b}\u{3048}.jp", "https://xn--r8jz45g.jp/"),
            ("127.0.0.1", "http://127.0.0.1/"),
            ("192.168.1.5:3000", "https://192.168.1.5:3000/"),
            ("localhost:5173/#top", "http://localhost:5173/#top"),
            ("nest.localhost", "http://nest.localhost/"),
            ("http://localhost:80", "http://localhost/"),
            ("https://example.com:443/x", "https://example.com/x"),
            (
                "sub.domain.co.uk:1234/p?q=1#f",
                "https://sub.domain.co.uk:1234/p?q=1#f",
            ),
        ];
        for (input, expected) in CASES {
            assert_eq!(&ok(input), expected, "input {input}");
        }
    }

    #[test]
    fn schemeless_loopback_host_and_port_becomes_http() {
        assert_eq!(ok("localhost:5173"), "http://localhost:5173/");
        assert_eq!(ok("127.0.0.1:3000/app"), "http://127.0.0.1:3000/app");
        assert_eq!(ok(" localhost:5173 "), "http://localhost:5173/");
    }

    #[test]
    fn schemeless_public_host_becomes_https() {
        assert_eq!(ok("example.com"), "https://example.com/");
        assert_eq!(
            ok("example.com:8080/x?y=1"),
            "https://example.com:8080/x?y=1"
        );
    }

    #[test]
    fn a_dot_localhost_name_stays_on_http() {
        assert_eq!(ok("app.localhost:4321"), "http://app.localhost:4321/");
    }

    #[test]
    fn an_explicit_scheme_is_kept() {
        assert_eq!(ok("http://example.com"), "http://example.com/");
        assert_eq!(ok("HTTPS://Example.COM/A"), "https://example.com/A");
    }

    /// `localhost:443` is a bare host and port, so it stays HTTP on 443.
    #[test]
    fn an_explicit_port_survives_the_http_rewrite() {
        assert_eq!(ok("localhost:443"), "http://localhost:443/");
        assert_eq!(ok("https://localhost:443"), "https://localhost/");
    }

    #[test]
    fn a_non_web_scheme_is_refused_before_parsing() {
        let error = normalize("mailto:someone@example.com").unwrap_err();
        assert_eq!(error.reason, Reason::UnsupportedProtocol);
        assert_eq!(error.protocol.as_deref(), Some("mailto:"));
        assert_eq!(error.input_length, "mailto:someone@example.com".len());
    }

    #[test]
    fn an_unknown_scheme_is_refused_after_parsing() {
        let error = normalize("gopher://example.com").unwrap_err();
        assert_eq!(error.reason, Reason::UnsupportedProtocol);
        assert_eq!(error.protocol.as_deref(), Some("gopher:"));
    }

    #[test]
    fn blank_input_reports_its_own_reason() {
        assert_eq!(normalize("   ").unwrap_err().reason, Reason::Empty);
        assert_eq!(normalize("   ").unwrap_err().input_length, 3);
    }

    #[test]
    fn an_unparsable_authority_reports_parse() {
        assert_eq!(normalize("http://").unwrap_err().reason, Reason::Parse);
    }

    #[test]
    fn input_length_counts_utf16_code_units() {
        // One astral character is two UTF-16 code units, as `String#length` counts it.
        assert_eq!(normalize("mailto:\u{1f600}").unwrap_err().input_length, 9);
    }

    /// `new URL` punycodes an internationalized host, so this port does too.
    #[test]
    fn an_internationalized_host_is_punycoded() {
        assert_eq!(ok("https://\u{4f8b}\u{3048}.jp"), "https://xn--r8jz45g.jp/");
    }
}
