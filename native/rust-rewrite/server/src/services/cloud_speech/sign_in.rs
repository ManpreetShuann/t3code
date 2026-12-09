//! The state of OpenRouter's OAuth PKCE sign-ins, as `make` in
//! apps/server/src/speech/OpenRouterSignIn.ts keeps it: started sign-ins wait
//! for their code for ten minutes, at most sixteen at once, and how each
//! finished one ended is kept as long again.

use std::collections::HashMap;

use base64::Engine as _;
use sha2::{Digest as _, Sha256};

const AUTHORIZE_URL: &str = "https://openrouter.ai/auth";
pub const EXCHANGE_URL: &str = "https://openrouter.ai/api/v1/auth/keys";
pub const LIFETIME_MS: u64 = 10 * 60 * 1000;
const MAX_PENDING: usize = 16;

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

struct Pending {
    state: String,
    verifier: String,
    expires_at: u64,
}

/// How a sign-in ended, as `OpenRouterSignInStatus.status` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    SignedIn,
    Rejected,
    Unavailable,
    Expired,
}

impl Outcome {
    pub fn status(self) -> &'static str {
        match self {
            Outcome::SignedIn => "signed-in",
            Outcome::Rejected => "rejected",
            Outcome::Unavailable => "unavailable",
            Outcome::Expired => "expired",
        }
    }
}

#[derive(Default)]
pub struct SignIns {
    /// In start order, so the oldest is dropped first.
    pending: Vec<Pending>,
    outcomes: HashMap<String, (Outcome, u64)>,
}

impl SignIns {
    /// `start`: the authorization URL and its one-time state.
    pub fn start(
        &mut self,
        callback_url: Option<&str>,
        label: &str,
        now: u64,
        random: &dyn Fn(usize) -> Vec<u8>,
    ) -> (String, String) {
        self.pending.retain(|entry| entry.expires_at > now);
        self.outcomes.retain(|_, (_, expires_at)| *expires_at > now);
        while self.pending.len() >= MAX_PENDING {
            self.pending.remove(0);
        }
        let state = base64url(&random(32));
        let verifier = base64url(&random(64));
        let challenge = base64url(&Sha256::digest(verifier.as_bytes()));
        self.pending.push(Pending {
            state: state.clone(),
            verifier,
            expires_at: now + LIFETIME_MS,
        });
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(callback) = callback_url.filter(|callback| !callback.is_empty()) {
            query.append_pair("callback_url", callback);
        }
        query
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("key_label", label)
            .append_pair("state", &state);
        (format!("{AUTHORIZE_URL}?{}", query.finish()), state)
    }

    /// The first half of `exchange`: takes the sign-in out of the pending set,
    /// returning whether the state was known and, unless it expired, its
    /// verifier.
    pub fn take(&mut self, state: &str, now: u64) -> (bool, Option<String>) {
        let Some(index) = self.pending.iter().position(|entry| entry.state == state) else {
            return (false, None);
        };
        let entry = self.pending.remove(index);
        let verifier = (entry.expires_at > now).then_some(entry.verifier);
        (true, verifier)
    }

    /// Records how a known sign-in ended; a replayed or unknown state never
    /// overwrites the real outcome.
    pub fn finish(&mut self, state: &str, outcome: Outcome, now: u64) {
        self.outcomes
            .insert(state.to_owned(), (outcome, now + LIFETIME_MS));
    }

    /// `status`.
    pub fn status(&self, state: &str, now: u64) -> &'static str {
        if self
            .pending
            .iter()
            .any(|entry| entry.state == state && entry.expires_at > now)
        {
            return "pending";
        }
        match self.outcomes.get(state) {
            Some((outcome, expires_at)) if *expires_at > now => outcome.status(),
            _ => "expired",
        }
    }
}
