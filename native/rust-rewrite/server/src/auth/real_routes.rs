//! HTTP routes of the original that sit on the persisted authority: each
//! authenticates through [`RealAuth`] and answers the original's tagged errors,
//! where the older workspace-lane modules read a cookie session directly.
//!
//! The groups mirror the original's route files (`scheduledTasks/webhookRoute.ts`,
//! `speech/http.ts`, `cloud/http.ts`, `device/DeviceHubProxy.ts`). A route whose
//! work needs a service this server does not host (a relay, a local speech
//! engine, a device hub, the guest-share store) answers the way the original
//! does when that service is absent, or is refused with a plain 503; each
//! module says which.

mod connect;
mod device_hub;
mod guest;
mod preview;
mod pull_requests;
mod voice;
mod webhooks;

use axum::{Router, http::HeaderMap, response::Response};

use super::{
    BrowserAuth,
    real::{Failure, Principal},
    real_http,
};

/// A verified session and the authority that vouched for it.
pub(super) struct Caller {
    pub principal: Principal,
}

impl Caller {
    /// `requireEnvironmentScope`.
    pub(super) fn require(&self, permission: &'static str) -> Result<(), Response> {
        if self.principal.holds(permission) {
            Ok(())
        } else {
            Err(real_http::failure_response(
                Failure::ScopeRequired(permission),
                "internal_error",
            ))
        }
    }
}

/// `EnvironmentAuthenticatedAuth`: cookie or bearer, on a local request.
pub(super) fn caller(auth: &BrowserAuth, headers: &HeaderMap) -> Result<Caller, Response> {
    let real = real_http::local(auth, headers)?;
    let principal = real_http::authenticated(&real, headers, "internal_error")?;
    Ok(Caller { principal })
}

/// `authenticateMediaRequest`: `<img>` and WebSocket cannot set headers, so a
/// `wsTicket` minted for the media route stands in for the session credential.
pub(super) fn media_caller(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    ticket: Option<&str>,
    permission: &'static str,
) -> Result<Caller, Response> {
    let real = real_http::local(auth, headers)?;
    let verified = match ticket.map(str::trim).filter(|ticket| !ticket.is_empty()) {
        Some(ticket) => real.verify_ticket(ticket, "media"),
        None => real.authenticate(headers),
    };
    let principal =
        verified.map_err(|failure| real_http::failure_response(failure, "internal_error"))?;
    let caller = Caller { principal };
    caller.require(permission)?;
    Ok(caller)
}

/// The `wsTicket` query parameter.
pub(super) fn ticket_of(query: Option<&str>) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find(|(name, _)| name == "wsTicket")
        .map(|(_, value)| value.into_owned())
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .merge(connect::routes())
        .merge(device_hub::routes())
        .merge(voice::routes())
        .merge(guest::routes())
        .merge(preview::routes())
        .merge(pull_requests::routes())
        .merge(webhooks::routes())
}
