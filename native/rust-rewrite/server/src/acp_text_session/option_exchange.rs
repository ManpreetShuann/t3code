//! Explicit option exchange for a prepared text session. No callback or command
//! execution is permitted, and no settings are persisted by this transport.

use std::{collections::HashSet, future::Future, time::Duration};

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite};

use super::{AcpTextSession, TextSessionError, request_id};
use crate::{
    acp_option_update::{LegacyBooleanSupport, OptionValue, prepare_option_update},
    acp_transport::{
        AcpTransport, Frame, LegacyModes, ProtocolGeneration, RequestId, SelectChoice,
        SessionConfigValue, SessionSetup, session_setup,
    },
};

const OPTION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OPTION_FRAMES: usize = 16;
const MAX_OPTION_WRITES: u64 = 64;
const MAX_OPTION_COUNT: usize = 128;
const MAX_OPTION_CHOICES: usize = 2048;
const MAX_MODE_ID_BYTES: usize = 256;
const MAX_MODEL_ID_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextOptionOutcome {
    /// Cancellation was ready before anything was written.
    NotStarted,
    /// This value already matched the current advertised snapshot.
    Unchanged,
    /// A correlated success confirmed the exchange; see `option_snapshot()`
    /// for the effective values, which are reported by the peer.
    Revised,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> AcpTextSession<R, W> {
    pub(super) fn retain_option_snapshot(&mut self, setup: SessionSetup) {
        self.setup = bounded_snapshot(&setup).then_some(setup);
    }

    /// The last bounded metadata received during setup or an explicit option
    /// exchange. Text prompts do not project option changes and there is no
    /// idle subscription, so this is not a continuously refreshed snapshot.
    /// Adopted transports without setup metadata cannot send option writes.
    pub fn option_snapshot(&self) -> Option<&SessionSetup> {
        self.transport.as_ref()?;
        self.setup.as_ref()
    }

    /// Read the model explicitly reported by the peer in the last retained
    /// option snapshot. This sends nothing and does not establish that the
    /// model has remained unchanged since that snapshot.
    pub fn confirmed_advertised_model(&self) -> Result<Option<&str>, TextSessionError> {
        self.option_snapshot().map_or(Ok(None), advertised_model)
    }

    /// Set one advertised value explicitly. This client did not advertise
    /// legacy Boolean configuration support, so V1 Boolean writes are refused.
    /// Invalid requests and already-current values never touch the stream.
    /// If cancellation interrupts an exchange or the peer gives invalid
    /// evidence, the stream is closed rather than guessing whether it applied.
    pub async fn set_advertised_option(
        &mut self,
        config_id: &str,
        value: OptionValue<'_>,
        cancel: impl Future<Output = ()>,
    ) -> Result<TextOptionOutcome, TextSessionError> {
        use TextSessionError::*;
        if self.transport.is_none() {
            return Err(Closed);
        }
        let setup = self.setup.as_ref().ok_or(OptionMetadataUnavailable)?;
        let id = request_id(self.next_request_counter);
        let Some(frame) = prepare_option_update(
            self.generation,
            setup,
            id.clone(),
            config_id,
            value,
            LegacyBooleanSupport::NotAdvertised,
        )
        .map_err(InvalidOption)?
        else {
            return Ok(TextOptionOutcome::Unchanged);
        };
        if self.option_writes >= MAX_OPTION_WRITES {
            return Err(OptionWriteLimit);
        }
        let mut cancel = std::pin::pin!(cancel);
        if std::future::poll_fn(|cx| std::task::Poll::Ready(cancel.as_mut().poll(cx).is_ready()))
            .await
        {
            return Ok(TextOptionOutcome::NotStarted);
        }

        // Take ownership before opening the transaction. Dropping the async
        // call or unwinding leaves no potentially misaligned stream to reuse.
        let mut transport = self.transport.take().ok_or(Closed)?;
        self.next_request_counter += 1;
        self.option_writes += 1;
        let next = tokio::select! {
            biased;
            () = cancel.as_mut() => Err(OptionWriteInterrupted),
            result = tokio::time::timeout(
                OPTION_TIMEOUT,
                exchange(&mut transport, setup, self.generation, id, frame),
            ) => result.unwrap_or(Err(OptionWriteTimedOut)),
        }?;
        self.setup = Some(next);
        self.transport = Some(transport);
        Ok(TextOptionOutcome::Revised)
    }
    /// Select an advertised session mode. Prefer the ACP configuration
    /// option on either generation; only V1 agents with legacy mode metadata
    /// can use `session/set_mode`. This never guesses a mode or option ID.
    pub async fn set_advertised_mode(
        &mut self,
        mode_id: &str,
        cancel: impl Future<Output = ()>,
    ) -> Result<TextOptionOutcome, TextSessionError> {
        use TextSessionError::*;
        if self.transport.is_none() {
            return Err(Closed);
        }
        let setup = self.setup.as_ref().ok_or(OptionMetadataUnavailable)?;
        let mut mode_options = setup.config_options.iter().filter(|option| {
            option.category.as_deref() == Some("mode")
                && matches!(option.value, SessionConfigValue::Select { .. })
        });
        if let Some(mode_option) = mode_options.next() {
            if mode_options.next().is_some() {
                return Err(InvalidMode);
            }
            let option_id = mode_option.id.clone();
            return self
                .set_advertised_option(&option_id, OptionValue::Select(mode_id), cancel)
                .await;
        }
        if self.generation != ProtocolGeneration::V1 {
            return Err(OptionMetadataUnavailable);
        }
        let modes = setup
            .legacy_modes
            .as_ref()
            .ok_or(OptionMetadataUnavailable)?;
        if !legacy_mode_advertised(modes, mode_id) {
            return Err(InvalidMode);
        }
        if mode_id == modes.current_mode_id {
            return Ok(TextOptionOutcome::Unchanged);
        }
        if self.option_writes >= MAX_OPTION_WRITES {
            return Err(OptionWriteLimit);
        }
        let mut cancel = std::pin::pin!(cancel);
        if std::future::poll_fn(|cx| std::task::Poll::Ready(cancel.as_mut().poll(cx).is_ready()))
            .await
        {
            return Ok(TextOptionOutcome::NotStarted);
        }

        let mut transport = self.transport.take().ok_or(Closed)?;
        let id = request_id(self.next_request_counter);
        self.next_request_counter += 1;
        self.option_writes += 1;
        let updated = tokio::select! {
            biased;
            () = cancel.as_mut() => Err(OptionWriteInterrupted),
            result = tokio::time::timeout(
                OPTION_TIMEOUT,
                exchange_legacy_mode(&mut transport, setup, modes, id, mode_id),
            ) => result.unwrap_or(Err(OptionWriteTimedOut)),
        }?;
        self.setup = Some(updated);
        self.transport = Some(transport);
        Ok(TextOptionOutcome::Revised)
    }
}

fn advertised_model(setup: &SessionSetup) -> Result<Option<&str>, TextSessionError> {
    let invalid = TextSessionError::InvalidOptionSnapshot;
    let mut model_options = setup
        .config_options
        .iter()
        .filter(|option| option.category.as_deref() == Some("model"));
    let Some(option) = model_options.next() else {
        return Ok(None);
    };
    if model_options.next().is_some() {
        return Err(invalid);
    }
    let SessionConfigValue::Select { current, choices } = &option.value else {
        return Err(invalid);
    };

    let mut values = HashSet::new();
    for choice in choices {
        let items = match choice {
            SelectChoice::Item(item) => std::slice::from_ref(item),
            SelectChoice::Group { options, .. } => options.as_slice(),
        };
        for item in items {
            let value = item.value.as_str();
            if !valid_model_id(value) || !values.insert(value) {
                return Err(invalid);
            }
        }
    }
    if !values.contains(current.as_str()) {
        return Err(invalid);
    }
    Ok(Some(current.as_str()))
}

fn valid_model_id(value: &str) -> bool {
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

async fn exchange<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    transport: &mut AcpTransport<R, W>,
    previous: &SessionSetup,
    generation: ProtocolGeneration,
    id: RequestId,
    request: Frame,
) -> Result<SessionSetup, TextSessionError> {
    use TextSessionError::*;
    transport.write_frame(&request).await?;
    let mut latest_update = None;
    for _ in 0..MAX_OPTION_FRAMES {
        match transport.read_frame().await? {
            Some(Frame::Success { id: reply, result }) if reply == id => {
                let snapshot = decode_snapshot(result, previous, generation)?;
                // A pushed snapshot already seen during the write outranks
                // the response's copy (the original keeps the update count).
                return Ok(latest_update.unwrap_or(snapshot));
            }
            Some(Frame::Failure {
                id: Some(reply), ..
            }) if reply == id => {
                return Err(OptionWriteRejected);
            }
            Some(Frame::Notification {
                method,
                params: Some(mut params),
            }) if method == "session/update"
                && params["sessionId"].as_str() == Some(previous.session_id.as_str())
                && params["update"]["sessionUpdate"].as_str() == Some("config_option_update") =>
            {
                latest_update = Some(decode_snapshot(
                    params["update"].take(),
                    previous,
                    generation,
                )?);
            }
            // Do not answer callbacks or drain unknown notifications that
            // could actually be stale prompt/session activity.
            _ => return Err(UnexpectedOptionFrame),
        }
    }
    Err(UnexpectedOptionFrame)
}

fn legacy_mode_advertised(modes: &LegacyModes, mode_id: &str) -> bool {
    !mode_id.is_empty()
        && mode_id.len() <= MAX_MODE_ID_BYTES
        && !mode_id.chars().any(char::is_control)
        && modes.available_modes.iter().any(|mode| mode.id == mode_id)
}

async fn exchange_legacy_mode<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    transport: &mut AcpTransport<R, W>,
    previous: &SessionSetup,
    modes: &LegacyModes,
    id: RequestId,
    mode_id: &str,
) -> Result<SessionSetup, TextSessionError> {
    use TextSessionError::*;
    transport
        .write_frame(&Frame::Request {
            id: id.clone(),
            method: "session/set_mode".into(),
            params: Some(json!({"sessionId":previous.session_id,"modeId":mode_id})),
        })
        .await?;
    let mut next = previous.clone();
    let mut latest_mode = None;
    for _ in 0..MAX_OPTION_FRAMES {
        match transport.read_frame().await? {
            Some(Frame::Success { id: reply, result }) if reply == id => {
                if !result.is_object()
                    || result
                        .get("_meta")
                        .is_some_and(|meta| !meta.is_null() && !meta.is_object())
                {
                    return Err(InvalidOptionSnapshot);
                }
                let next_modes = next.legacy_modes.as_mut().ok_or(InvalidOptionSnapshot)?;
                // The V1 success response has no mode field. A correlated
                // push supplies effective state; absent that, success
                // acknowledges the requested (advertised) mode.
                next_modes.current_mode_id = latest_mode.unwrap_or_else(|| mode_id.to_owned());
                return Ok(next);
            }
            Some(Frame::Failure {
                id: Some(reply), ..
            }) if reply == id => {
                return Err(OptionWriteRejected);
            }
            Some(Frame::Notification {
                method,
                params: Some(mut params),
            }) if method == "session/update"
                && params["sessionId"].as_str() == Some(previous.session_id.as_str()) =>
            {
                let update = params["update"].take();
                match update["sessionUpdate"].as_str() {
                    Some("current_mode_update") => {
                        let reported = update["currentModeId"]
                            .as_str()
                            .filter(|mode| legacy_mode_advertised(modes, mode))
                            .ok_or(InvalidOptionSnapshot)?;
                        latest_mode = Some(reported.to_owned());
                    }
                    Some("config_option_update") => {
                        next = decode_snapshot(update, previous, ProtocolGeneration::V1)?;
                    }
                    _ => return Err(UnexpectedOptionFrame),
                }
            }
            _ => return Err(UnexpectedOptionFrame),
        }
    }
    Err(UnexpectedOptionFrame)
}

fn decode_snapshot(
    mut value: Value,
    previous: &SessionSetup,
    generation: ProtocolGeneration,
) -> Result<SessionSetup, TextSessionError> {
    let config_options = value
        .as_object_mut()
        .and_then(|object| object.remove("configOptions"))
        .filter(|value| {
            value
                .as_array()
                .is_some_and(|list| list.len() <= MAX_OPTION_COUNT)
        })
        .ok_or(TextSessionError::InvalidOptionSnapshot)?;
    let mut snapshot = session_setup(
        json!({"sessionId":previous.session_id,"configOptions":config_options}),
        generation,
    )
    .map_err(|_| TextSessionError::InvalidOptionSnapshot)?;
    if !bounded_snapshot(&snapshot) {
        return Err(TextSessionError::InvalidOptionSnapshot);
    }
    snapshot.legacy_modes.clone_from(&previous.legacy_modes);
    Ok(snapshot)
}

fn bounded_snapshot(setup: &SessionSetup) -> bool {
    if setup.config_options.len() > MAX_OPTION_COUNT
        || setup.legacy_modes.as_ref().is_some_and(|modes| {
            let mut ids = HashSet::new();
            modes.available_modes.len() > MAX_OPTION_COUNT
                || modes.available_modes.iter().any(|mode| {
                    mode.id.is_empty()
                        || mode.id.len() > MAX_MODE_ID_BYTES
                        || mode.id.chars().any(char::is_control)
                        || !ids.insert(mode.id.as_str())
                })
                || !ids.contains(modes.current_mode_id.as_str())
        })
    {
        return false;
    }
    let mut ids = HashSet::new();
    let mut remaining = MAX_OPTION_CHOICES;
    for option in &setup.config_options {
        if !ids.insert(option.id.as_str()) {
            return false;
        }
        if let SessionConfigValue::Select { choices, .. } = &option.value {
            for choice in choices {
                let count = match choice {
                    SelectChoice::Item(_) => 1,
                    SelectChoice::Group { options, .. } => 1 + options.len(),
                };
                let Some(next) = remaining.checked_sub(count) else {
                    return false;
                };
                remaining = next;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advertised_model_requires_one_select_and_a_unique_listed_current_value() {
        let choice = json!({"value":"wire-model","name":"Wire Model"});
        let model = |current: &str, options: Value| {
            json!({"configId":"engine","name":"Model","category":"model",
                   "type":"select","currentValue":current,"options":options})
        };
        let selected = model("wire-model", json!([choice]));
        let setup = |options: Value| {
            session_setup(
                json!({"sessionId":"wire","configOptions":options}),
                ProtocolGeneration::V2,
            )
            .unwrap()
        };
        let mut mode = selected.clone();
        mode["category"] = json!("mode");
        assert_eq!(advertised_model(&setup(json!([mode]))), Ok(None));
        assert_eq!(
            advertised_model(&setup(json!([selected]))),
            Ok(Some("wire-model"))
        );
        let grouped = model(
            "wire-model",
            json!([{"groupId":"group","name":"Group","options":[choice]}]),
        );
        assert_eq!(
            advertised_model(&setup(json!([grouped]))),
            Ok(Some("wire-model"))
        );

        let mut duplicate = selected.clone();
        duplicate["configId"] = json!("second");
        for config in [
            json!([selected, duplicate]),
            json!([model("unlisted", json!([choice]))]),
            json!([model("", json!([{"value":"","name":"Empty"}]))]),
            json!([model("wire-model", json!([choice, choice]))]),
            json!([{"configId":"engine","name":"Model","category":"model",
                    "type":"boolean","currentValue":true}]),
        ] {
            assert_eq!(
                advertised_model(&setup(config)),
                Err(TextSessionError::InvalidOptionSnapshot)
            );
        }
    }
}
