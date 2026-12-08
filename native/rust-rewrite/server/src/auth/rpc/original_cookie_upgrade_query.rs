//! Recognizes the pinned browser's exact ticketless RPC request shape.
//! This is not authentication and must not select a route on its own.

use axum::http::Uri;

const PROTOCOL: &str = "orchestrationProtocol=2";
const CAPABILITIES: &str = "clientCapabilities=settingsSecretReferences%2ChttpUsageLimitSources";
const FRAME_PARTS: &str = "frameParts=1";

/// Match the stock browser's origin-form URL. The capability separator is
/// serialized as uppercase `%2C` by the pinned client's URLSearchParams.
pub(in crate::auth) fn is_stock_cookie_upgrade_query(uri: &Uri) -> bool {
    if uri.scheme().is_some() || uri.authority().is_some() || uri.path() != "/ws" {
        return false;
    }
    let Some(query) = uri.query() else {
        return false;
    };
    if query.len() != PROTOCOL.len() + CAPABILITIES.len() + FRAME_PARTS.len() + 2 {
        return false;
    }

    let mut seen = 0;
    for field in query.split('&') {
        let flag = match field {
            PROTOCOL => 1,
            CAPABILITIES => 2,
            FRAME_PARTS => 4,
            _ => return false,
        };
        if seen & flag != 0 {
            return false;
        }
        seen |= flag;
    }
    seen == 7
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(target: &str) -> bool {
        target
            .parse::<Uri>()
            .is_ok_and(|uri| is_stock_cookie_upgrade_query(&uri))
    }

    #[test]
    fn recognizes_every_order_of_the_pinned_query() {
        let fields = [PROTOCOL, CAPABILITIES, FRAME_PARTS];
        for [first, second, third] in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            assert!(matches(&format!(
                "/ws?{}&{}&{}",
                fields[first], fields[second], fields[third]
            )));
        }
        assert!(matches(
            "/ws?orchestrationProtocol=2&clientCapabilities=settingsSecretReferences%2ChttpUsageLimitSources&frameParts=1"
        ));
    }

    #[test]
    fn rejects_other_targets_and_nonstock_query_fields() {
        let query = format!("{PROTOCOL}&{CAPABILITIES}&{FRAME_PARTS}");
        let uri = |query| format!("/ws?{query}");
        for target in [
            "/ws".to_string(),
            format!("http://127.0.0.1:4000/ws?{query}"),
            format!("/ws/?{query}"),
            format!("/%77s?{query}"),
            uri(format!("{PROTOCOL}&{FRAME_PARTS}")),
            uri(query.replace("Protocol=2", "Protocol=1")),
            uri(query.replace("frameParts=1", "frameParts=0")),
            uri(query.replace("settingsSecretReferences", "httpUsageLimitSources")),
            uri(query.replace("%2C", ",")),
            uri(query.replace("%2C", "%2c")),
            uri(query.replace("%2C", "%GG")),
            uri(query.replace("frameParts", "frame%50arts")),
            uri(format!("{query}&{PROTOCOL}")),
            uri(format!("{query}&{CAPABILITIES}")),
            uri(format!("{query}&{FRAME_PARTS}")),
            uri(format!("{query}&")),
            uri(format!("{query}&extra=1")),
            uri(format!("{query}&wsTicket")),
            uri(format!("{query}&wsTicket=")),
            uri(format!("{query}&wsTicket=%GG")),
            uri(format!("{query}&wsTicket={}", "0".repeat(64))),
            uri(format!("{query}&ws%54icket=hidden")),
        ] {
            assert!(!matches(&target), "unexpected match for {target}");
        }
    }
}
