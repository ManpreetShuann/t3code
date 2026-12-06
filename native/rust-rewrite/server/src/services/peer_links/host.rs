//! The host classification the original's `peerOrigin` uses, ported from
//! `packages/shared/src/hostClassification.ts`: a pairing code and then the
//! link's token travel to a peer, so plain http is accepted only where the
//! network already encrypts.

/// `normalizeHostname`: lower case, square brackets off, trailing dots off.
pub fn normalize(host: &str) -> String {
    host.to_ascii_lowercase()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_owned()
}

fn ipv4(host: &str) -> Option<[u16; 4]> {
    let mut parts = [0u16; 4];
    let mut seen = 0;
    for (index, part) in host.split('.').enumerate() {
        if index >= 4 || part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        parts[index] = part.parse::<u16>().ok().filter(|byte| *byte <= 255)?;
        seen = index + 1;
    }
    (seen == 4).then_some(parts)
}

/// `parseIpv6Address`: the hextets of an address written with at most one `::`.
fn ipv6(host: &str) -> Option<[u16; 8]> {
    if !host.contains(':') {
        return None;
    }
    let halves: Vec<&str> = host.split("::").collect();
    if halves.len() > 2 {
        return None;
    }
    let split = |half: &str| -> Vec<String> {
        if half.is_empty() {
            Vec::new()
        } else {
            half.split(':').map(str::to_owned).collect()
        }
    };
    let head = split(halves[0]);
    let tail = halves.get(1).map(|half| split(half)).unwrap_or_default();
    let hextet = |part: &String| -> Option<u16> {
        (!part.is_empty() && part.len() <= 4 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| u16::from_str_radix(part, 16).ok())
            .flatten()
    };
    if head
        .iter()
        .chain(tail.iter())
        .any(|part| hextet(part).is_none())
    {
        return None;
    }
    let missing = 8isize - head.len() as isize - tail.len() as isize;
    if (halves.len() == 1 && missing != 0) || (halves.len() == 2 && missing < 1) {
        return None;
    }
    let mut address = [0u16; 8];
    for (index, part) in head
        .iter()
        .map(|part| hextet(part).unwrap_or_default())
        .chain(std::iter::repeat_n(0, missing.max(0) as usize))
        .chain(tail.iter().map(|part| hextet(part).unwrap_or_default()))
        .enumerate()
    {
        if index >= 8 {
            return None;
        }
        address[index] = part;
    }
    Some(address)
}

/// Whether a host is this machine's own loopback.
pub fn is_local_loopback(host: &str) -> bool {
    let normalized = normalize(host);
    if normalized == "localhost" || normalized == "::1" {
        return true;
    }
    ipv4(&normalized).is_some_and(|parts| parts[0] == 127)
}

/// MagicDNS or `fd7a:115c:a1e0::/48` identifies Tailscale; a shared
/// `100.64.0.0/10` address alone does not.
pub fn is_tailnet(host: &str) -> bool {
    let normalized = normalize(host);
    if normalized.ends_with(".ts.net") {
        return true;
    }
    ipv6(&normalized)
        .is_some_and(|address| address[0] == 0xfd7a && address[1] == 0x115c && address[2] == 0xa1e0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_covers_the_names_and_the_whole_127_block() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "::1",
            "[::1]",
            "127.0.0.1",
            "127.9.9.9",
        ] {
            assert!(is_local_loopback(host), "{host}");
        }
        for host in ["example.com", "192.168.1.4", "100.64.0.1", "::2", ""] {
            assert!(!is_local_loopback(host), "{host}");
        }
    }

    #[test]
    fn tailnet_covers_magic_dns_and_the_tailscale_ipv6_prefix() {
        for host in [
            "box.tail1234.ts.net",
            "fd7a:115c:a1e0::1",
            "[fd7a:115c:a1e0:ab12::4]",
        ] {
            assert!(is_tailnet(host), "{host}");
        }
        for host in [
            "box.ts.net.example.com",
            "fd7b:115c:a1e0::1",
            "100.64.0.1",
            "localhost",
        ] {
            assert!(!is_tailnet(host), "{host}");
        }
    }
}
