//! The pairing screen's copy, from `components/auth/PairingRouteSurface.tsx`.

pub(crate) const TITLE: &str = "Pair with this environment";
pub(crate) const DESCRIPTION: &str = "Enter a pairing token to start a session with this environment.";
pub(crate) const LABEL: &str = "Pairing token";
pub(crate) const PLACEHOLDER: &str = "Paste a one-time token or pairing secret";
pub(crate) const SUBMIT: &str = "Continue";
pub(crate) const SUBMITTING: &str = "Pairing...";
pub(crate) const RELOAD: &str = "Reload app";
pub(crate) const METHODS: &str = "This environment accepts one-time pairing tokens. Pairing links can open this page directly, or you can paste the token here.";

const FIRST_VISIT: &str = "This server needs a pairing link.";

/// The first visit is the description alone; every other reason is an error to show.
pub(crate) fn is_failure(reason: &str) -> bool {
    reason != FIRST_VISIT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_matches_the_original_strings() {
        assert_eq!(TITLE, "Pair with this environment");
        assert_eq!(SUBMIT, "Continue");
        assert_eq!(RELOAD, "Reload app");
        assert!(METHODS.starts_with("This environment accepts one-time pairing tokens."));
    }

    #[test]
    fn a_rejected_attempt_is_an_error_and_a_first_visit_is_not() {
        assert!(is_failure("The server refused that pairing code."));
        assert!(is_failure("Paste the pairing link the server printed, or just its code."));
        assert!(is_failure("The saved pairing is no longer valid (expired). Pair again."));
        assert!(!is_failure("This server needs a pairing link."));
    }
}
