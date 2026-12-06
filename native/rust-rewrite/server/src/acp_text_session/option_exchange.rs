//! Explicit option exchange for a prepared text session. No callback or command
//! execution is permitted, and no settings are persisted by this transport.

use std::{collections::HashSet, future::Future, time::Duration};

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite};

use super::{AcpTextSession, TextSessionError, request_id};
use crate::{
    acp_option_update::{LegacyBooleanSupport, OptionValue, prepare_option_update},
    acp_transport::{
        AcpTransport, Frame, ProtocolGeneration, RequestId, SelectChoice, SessionConfigValue,
        SessionSetup, session_setup,
    },
};

const OPTION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OPTION_FRAMES: usize = 16;
const MAX_OPTION_WRITES: u64 = 64;
const MAX_OPTION_COUNT: usize = 128;
const MAX_OPTION_CHOICES: usize = 2048;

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
    if setup.config_options.len() > MAX_OPTION_COUNT {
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
