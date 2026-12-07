//! First-turn model eligibility for an already opened ACP session.
//! This does not set a model or authorize any provider or workspace action.

const MAX_MODEL_ID_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundAcpModelPreference<'a> {
    ProviderDefault,
    Exact(&'a str),
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct BoundAcpModelEligibility<'a> {
    confirmed: Option<&'a str>,
}

impl BoundAcpModelEligibility<'_> {
    /// A matching advertised ID, or no effective-model claim when the
    /// caller explicitly allowed the provider default.
    pub fn confirmed_model(&self) -> Option<&str> {
        self.confirmed
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundAcpModelPolicyError {
    ExplicitModelRequired,
    InvalidRequestedModel,
    InvalidAdvertisedModel,
    MissingAdvertisedModel,
    ModelMismatch,
}

/// Compare an app preference with the current value from a validated peer
/// option snapshot. Do not pass an app label or silently convert a malformed
/// snapshot into missing metadata. This is a point-in-time comparison only.
pub fn authorize_first_model<'a>(
    preference: BoundAcpModelPreference<'a>,
    advertised_current: Option<&str>,
    require_effective_model: bool,
) -> Result<BoundAcpModelEligibility<'a>, BoundAcpModelPolicyError> {
    use BoundAcpModelPolicyError::*;

    if advertised_current.is_some_and(|model| !valid(model)) {
        return Err(InvalidAdvertisedModel);
    }
    let confirmed = match preference {
        BoundAcpModelPreference::ProviderDefault if require_effective_model => {
            return Err(ExplicitModelRequired);
        }
        BoundAcpModelPreference::ProviderDefault => None,
        BoundAcpModelPreference::Exact(requested) => {
            if !valid(requested) {
                return Err(InvalidRequestedModel);
            }
            let current = advertised_current.ok_or(MissingAdvertisedModel)?;
            if current != requested {
                return Err(ModelMismatch);
            }
            Some(requested)
        }
    };
    Ok(BoundAcpModelEligibility { confirmed })
}

pub(super) fn valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_MODEL_ID_BYTES
        && value.trim() == value
        && !value.chars().any(|ch| {
            ch.is_control()
                || matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}' | '\u{feff}'
                )
        })
}

#[cfg(test)]
mod tests {
    use super::{BoundAcpModelPolicyError::*, BoundAcpModelPreference::*, authorize_first_model};

    #[test]
    fn only_an_exact_peer_report_can_confirm_a_configured_model() {
        let confirm = |preference, current, required| {
            authorize_first_model(preference, current, required)
                .map(|choice| choice.confirmed_model().map(str::to_owned))
        };
        assert_eq!(confirm(ProviderDefault, None, false), Ok(None));
        assert_eq!(confirm(ProviderDefault, Some("peer"), false), Ok(None));
        assert_eq!(
            confirm(ProviderDefault, Some("peer"), true),
            Err(ExplicitModelRequired)
        );
        assert_eq!(
            confirm(Exact("peer"), Some("peer"), true),
            Ok(Some("peer".to_owned()))
        );
        assert_eq!(
            confirm(Exact("peer"), None, false),
            Err(MissingAdvertisedModel)
        );
        assert_eq!(
            confirm(Exact("peer"), Some("Peer"), false),
            Err(ModelMismatch)
        );
        assert_eq!(confirm(Exact(""), None, false), Err(InvalidRequestedModel));
        assert_eq!(
            confirm(ProviderDefault, Some(" "), false),
            Err(InvalidAdvertisedModel)
        );
    }
}
