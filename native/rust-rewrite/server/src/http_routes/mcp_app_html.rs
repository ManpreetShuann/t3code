//! The bootstraps an MCP app's document is served with, as
//! packages/shared/src/mcpApp.ts writes them: the theme listener, the cookie
//! shim and the document port, injected in that order so the document port is
//! the page's first script.
//!
//! The scripts are copied byte for byte from the original, because the host
//! side of each bridge is the app's own client.

/// `MCP_APP_MAX_HTML_BYTES` plus the original's 128 KiB of slack for a stored
/// CSP tag.
pub const MAX_HTML_BYTES: usize = 5 * 1024 * 1024 + 128 * 1024;

const THEME_BOOTSTRAP: &str = r#"<script>
(() => {
  try {
    const initial = new URLSearchParams(location.search).get("t3-color-scheme");
    if (initial === "light" || initial === "dark") {
      // A meta tag, unlike an inline style, survives the app's own <html style> attribute.
      const meta = document.createElement("meta");
      meta.name = "color-scheme";
      meta.content = initial;
      document.head.append(meta);
    }
  } catch {}
  window.addEventListener("message", (event) => {
    if (event.source !== window.parent) return;
    const message = event.data;
    if (!message || message.jsonrpc !== "2.0") return;
    const theme = message.method === "ui/notifications/host-context-changed"
      ? message.params?.theme
      : message.id !== undefined && message.method === undefined
        ? message.result?.hostContext?.theme
        : undefined;
    if (theme === "light" || theme === "dark") {
      document.documentElement.style.colorScheme = theme;
    }
  });
})();
</script>"#;

const COOKIE_BOOTSTRAP: &str = r#"<script>(function(){try{void document.cookie;}catch(error){if(error&&error.name==="SecurityError"){Object.defineProperty(document,"cookie",{configurable:true,get:function(){return "";},set:function(){}});}}})();</script>"#;

const DOCUMENT_BOOTSTRAP: &str = r#"<script>(function(){var host=window.parent,port=new MessageChannel(),own=port.port1;own.onmessage=function(event){var data=event.data;if(!data)return;if("alive" in data)own.postMessage({alive:data.alive});else window.dispatchEvent(new MessageEvent("message",{data:data.message,origin:data.origin,source:host}));};host.postMessage({t3:"t3-mcp-app-document"},"*",[port.port2]);})();</script>"#;

/// `/^﻿?\s*<!doctype[^>]*>/i`, as a byte length.
fn doctype_prefix(html: &str) -> Option<usize> {
    let mut rest = html;
    let mut length = 0;
    if let Some(stripped) = rest.strip_prefix('\u{feff}') {
        length += '\u{feff}'.len_utf8();
        rest = stripped;
    }
    let whitespace = rest.len() - rest.trim_start().len();
    length += whitespace;
    rest = &rest[whitespace..];
    if rest.len() < "<!doctype".len()
        || !rest[.."<!doctype".len()].eq_ignore_ascii_case("<!doctype")
    {
        return None;
    }
    // `[^>]*>`: the tag must close.
    rest.find('>').map(|index| length + index + 1)
}

/// `<meta http-equiv="Content-Security-Policy" ...>` right after the doctype,
/// which `injectMcpAppCsp` writes and every later injection preserves.
fn csp_meta_length(rest: &str, exact_attribute_spacing: bool) -> usize {
    let opening = if exact_attribute_spacing {
        "<meta http-equiv=\"Content-Security-Policy\" content=\""
    } else {
        "<meta"
    };
    if rest.len() < opening.len() || !rest[..opening.len()].eq_ignore_ascii_case(opening) {
        return 0;
    }
    if !exact_attribute_spacing {
        // `<meta\s+http-equiv="Content-Security-Policy"[^>]*>`
        let after = &rest[opening.len()..];
        let spaces = after.len() - after.trim_start().len();
        if spaces == 0 {
            return 0;
        }
        let attribute = "http-equiv=\"Content-Security-Policy\"";
        let tail = &after[spaces..];
        if tail.len() < attribute.len() || !tail[..attribute.len()].eq_ignore_ascii_case(attribute)
        {
            return 0;
        }
        return match rest.find('>') {
            Some(index) => index + 1,
            None => 0,
        };
    }
    // `<meta http-equiv="Content-Security-Policy" content="[^"]*">`
    let after = &rest[opening.len()..];
    match after.find('"') {
        Some(index) if after[index + 1..].starts_with('>') => opening.len() + index + 2,
        _ => 0,
    }
}

/// `injectMcpAppThemeBootstrap`: after the doctype and an immediately
/// following CSP meta, else a doctype of its own in front.
fn inject_theme(html: &str) -> String {
    match doctype_prefix(html) {
        Some(length) => {
            let rest = &html[length..];
            let trimmed = rest.len() - rest.trim_start().len();
            let meta = csp_meta_length(&rest[trimmed..], false);
            let prefix = length + if meta == 0 { 0 } else { trimmed + meta };
            format!("{}{THEME_BOOTSTRAP}{}", &html[..prefix], &html[prefix..])
        }
        None => format!("<!doctype html>{THEME_BOOTSTRAP}{html}"),
    }
}

/// The prefix the cookie and document bootstraps keep ahead of themselves:
/// `/^(?:﻿?\s*<!doctype[^>]*>\s*)?(?:<meta http-equiv="Content-Security-Policy" content="[^"]*">)?/i`.
fn script_prefix(html: &str) -> usize {
    let after_doctype = match doctype_prefix(html) {
        Some(length) => {
            let rest = &html[length..];
            length + (rest.len() - rest.trim_start().len())
        }
        None => 0,
    };
    after_doctype + csp_meta_length(&html[after_doctype..], true)
}

fn inject_before_scripts(html: &str, bootstrap: &str) -> String {
    let prefix = script_prefix(html);
    format!("{}{bootstrap}{}", &html[..prefix], &html[prefix..])
}

/// The original's pipeline: theme, then cookie, then the document port last so
/// it runs first.
pub fn with_bootstraps(html: &str) -> String {
    let themed = inject_theme(html);
    let with_cookie = inject_before_scripts(&themed, COOKIE_BOOTSTRAP);
    inject_before_scripts(&with_cookie, DOCUMENT_BOOTSTRAP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_document_port_is_the_first_script_after_the_doctype() {
        let served = with_bootstraps("<!DOCTYPE html>\n<html><body>hi</body></html>");
        assert!(served.starts_with("<!DOCTYPE html>"));
        let scripts: Vec<&str> = served.match_indices("<script>").map(|(_, s)| s).collect();
        assert_eq!(scripts.len(), 3);
        assert!(
            served[.."<!DOCTYPE html>".len() + DOCUMENT_BOOTSTRAP.len()].contains("MessageChannel")
        );
        assert!(served.contains("hi"));
    }

    #[test]
    fn a_stored_csp_meta_stays_ahead_of_every_script() {
        let html = "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>x";
        let served = with_bootstraps(html);
        let meta = served.find("http-equiv").expect("the meta survives");
        let script = served.find("<script>").expect("a bootstrap is injected");
        assert!(meta < script);
    }

    #[test]
    fn a_document_with_no_doctype_gets_one() {
        let served = with_bootstraps("<html><body></body></html>");
        assert!(served.starts_with("<!doctype html>"));
    }
}
