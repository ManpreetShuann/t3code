//! In-memory ACP peer for the opt-in synthetic thread. No agent process,
//! configured provider, filesystem access or external services. An isolated
//! callback preview can show only a generated, fixed message.

use std::{future::Future, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader, duplex, empty, sink, split},
    time::{sleep, timeout},
};

use crate::{
    acp_option_update::{LegacyBooleanSupport, OptionValue, prepare_option_update},
    acp_text_session::{AcpTextSession, TextOptionOutcome, TextSessionError, TextTurnOutcome},
    acp_transport::{
        AcpTransport, ClientInfo, FIRST_TYPED_REQUEST_ID, Frame, PlanObserver, PromptStopReason,
        ProtocolGeneration, ReplayAuthor, RequestId, RestoreMode, SessionConfigValue, SessionSetup,
        TransportError, session_setup,
    },
    fixture_acp_permission::{self, FixturePermissionDecision, PendingFixturePermission, SESSION},
};

const MESSAGE: &str = "fixture-text-response";
const CHUNK_PAUSE: Duration = Duration::from_millis(160);
const PROJECT_CHUNK_PAUSE: Duration = Duration::from_millis(650);
const OPTION_TIMEOUT: Duration = Duration::from_secs(5);
const FIXTURE_OPTION: &str = "model";
const MODE_OPTION: &str = "fixture-mode";
const INITIAL_MODE: &str = "fixture-default-mode";
const SELECTED_MODE: &str = "fixture-selected-mode";
const DEFAULT_MODEL: &str = "fixture-default";
const ALT_MODEL: &str = "fixture-alternate";
const SEEDED_HISTORY: &str = "Previously completed fixture introduction.";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FixtureMode {
    #[default]
    Selected,
    Standard,
}

impl FixtureMode {
    pub const fn storage_name(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Standard => "standard",
        }
    }

    pub fn from_storage_name(name: &str) -> Option<Self> {
        match name {
            "selected" => Some(Self::Selected),
            "standard" => Some(Self::Standard),
            _ => None,
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn value(self) -> &'static str {
        match self {
            Self::Selected => SELECTED_MODE,
            Self::Standard => INITIAL_MODE,
        }
    }

    fn initial(self) -> &'static str {
        match self {
            Self::Selected => INITIAL_MODE,
            Self::Standard => SELECTED_MODE,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FixtureModel {
    #[default]
    Alternate,
    Baseline,
}

impl FixtureModel {
    pub const fn id_prefix(self) -> &'static str {
        match self {
            Self::Alternate => "",
            Self::Baseline => "baseline--",
        }
    }

    fn value(self) -> &'static str {
        match self {
            Self::Alternate => ALT_MODEL,
            Self::Baseline => DEFAULT_MODEL,
        }
    }

    fn initial(self) -> &'static str {
        match self {
            Self::Alternate => DEFAULT_MODEL,
            Self::Baseline => ALT_MODEL,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FixtureProfile {
    #[default]
    CurrentNew,
    LegacyLoad,
    CurrentResume,
}

impl FixtureProfile {
    pub const fn id_prefix(self) -> &'static str {
        match self {
            Self::CurrentNew => "",
            Self::LegacyLoad => "legacy-load--",
            Self::CurrentResume => "current-resume--",
        }
    }

    fn reply_prefix(self) -> &'static str {
        match self {
            Self::CurrentNew => "ACP fixture: ",
            Self::LegacyLoad => "ACP legacy load fixture: ",
            Self::CurrentResume => "ACP current resume fixture: ",
        }
    }

    fn generation(self) -> ProtocolGeneration {
        match self {
            Self::LegacyLoad => ProtocolGeneration::V1,
            Self::CurrentNew | Self::CurrentResume => ProtocolGeneration::V2,
        }
    }

    fn setup_method(self) -> &'static str {
        match self {
            Self::CurrentNew => "session/new",
            Self::LegacyLoad => "session/load",
            Self::CurrentResume => "session/resume",
        }
    }

    fn config_options(self, current: &str) -> Value {
        let mut option = json!({
            "name": "Fixture model",
            "category": "model",
            "type": "select",
            "currentValue": current,
            "options": [
                {"value": DEFAULT_MODEL, "name": "Default"},
                {"value": ALT_MODEL, "name": "Alternate"}
            ]
        });
        let key = match self.generation() {
            ProtocolGeneration::V1 => "id",
            ProtocolGeneration::V2 => "configId",
        };
        option[key] = json!(FIXTURE_OPTION);
        json!([option])
    }

    fn text_options(self, model: &str, mode: &str, asks_permission: bool) -> Value {
        let mut options = self.config_options(model);
        if self.generation() == ProtocolGeneration::V2
            && !asks_permission
            && let Some(options) = options.as_array_mut()
        {
            options.push(json!({
                "configId": MODE_OPTION, "name": "Fixture mode", "category": "mode",
                "type": "select", "currentValue": mode, "options": [
                    {"value": INITIAL_MODE, "name": "Default"},
                    {"value": SELECTED_MODE, "name": "Selected"}
                ]
            }));
        }
        options
    }

    fn initialize(self) -> Value {
        match self {
            Self::CurrentNew => json!({
                "protocolVersion": 2,
                "info": {"name": "t3-local-fixture", "version": "1"}
            }),
            Self::LegacyLoad => json!({
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": true},
            }),
            Self::CurrentResume => json!({
                "protocolVersion": 2,
                "info": {"name": "t3-local-fixture", "version": "1"},
                "capabilities": {"session": {}},
            }),
        }
    }
}

/// Exercise the same bounded ACP v2 client and cancellation exchange used by
/// the transport tests. The only output is a fixed prefix and literal text.
pub async fn run_fixture_turn(
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    on_chunk: impl FnMut(&str) + Send,
) -> Result<PromptStopReason, TransportError> {
    run_fixture_profile(FixtureProfile::CurrentNew, text, cancel, on_chunk).await
}

/// Drive the opt-in project preview with the same in-memory peer and enough
/// time between chunks for the native Stop control to be usable.
pub async fn run_project_fixture_turn(
    profile: FixtureProfile,
    model: FixtureModel,
    mode: FixtureMode,
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    on_chunk: impl FnMut(&str) + Send,
) -> Result<PromptStopReason, TransportError> {
    run_fixture_model_with_pause(
        profile,
        (model, mode),
        PROJECT_CHUNK_PAUSE,
        text,
        cancel,
        on_chunk,
        FixtureExtra::None,
    )
    .await
}

/// Drive the generated plan path without enabling any ACP callbacks.
pub(crate) async fn run_project_fixture_plan_turn(
    profile: FixtureProfile,
    model: FixtureModel,
    mode: FixtureMode,
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    on_chunk: impl FnMut(&str) + Send,
    on_plan: PlanObserver<'_>,
) -> Result<PromptStopReason, TransportError> {
    run_fixture_model_with_pause(
        profile,
        (model, mode),
        PROJECT_CHUNK_PAUSE,
        text,
        cancel,
        on_chunk,
        FixtureExtra::Plan(on_plan),
    )
    .await
}

enum FixtureExtra<'a> {
    None,
    Permission(PendingFixturePermission<'a>),
    Plan(PlanObserver<'a>),
}

pub(crate) async fn run_project_fixture_permission_turn(
    profile: FixtureProfile,
    model: FixtureModel,
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    on_chunk: impl FnMut(&str) + Send,
    decision: impl Future<Output = FixturePermissionDecision> + Send,
) -> Result<PromptStopReason, TransportError> {
    if profile != FixtureProfile::CurrentNew {
        return Err(TransportError::InvalidPromptRequest);
    }
    run_fixture_model_with_pause(
        profile,
        (model, FixtureMode::Selected),
        PROJECT_CHUNK_PAUSE,
        text,
        cancel,
        on_chunk,
        FixtureExtra::Permission(std::pin::pin!(decision)),
    )
    .await
}

/// Exercise a fixed session setup against the actual ACP transport. Restored
/// history only exists inside this synthetic peer; no saved app thread, provider
/// configuration, process, or arbitrary session identity is used.
pub async fn run_fixture_profile(
    profile: FixtureProfile,
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    on_chunk: impl FnMut(&str) + Send,
) -> Result<PromptStopReason, TransportError> {
    run_fixture_model(profile, FixtureModel::default(), text, cancel, on_chunk).await
}

pub async fn run_fixture_model(
    profile: FixtureProfile,
    model: FixtureModel,
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    on_chunk: impl FnMut(&str) + Send,
) -> Result<PromptStopReason, TransportError> {
    run_fixture_choice(
        profile,
        model,
        FixtureMode::Selected,
        text,
        cancel,
        on_chunk,
    )
    .await
}

pub(crate) async fn run_fixture_choice(
    profile: FixtureProfile,
    model: FixtureModel,
    mode: FixtureMode,
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    on_chunk: impl FnMut(&str) + Send,
) -> Result<PromptStopReason, TransportError> {
    run_fixture_model_with_pause(
        profile,
        (model, mode),
        CHUNK_PAUSE,
        text,
        cancel,
        on_chunk,
        FixtureExtra::None,
    )
    .await
}

async fn run_fixture_model_with_pause(
    profile: FixtureProfile,
    choice: (FixtureModel, FixtureMode),
    chunk_pause: Duration,
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    mut on_chunk: impl FnMut(&str) + Send,
    extra: FixtureExtra<'_>,
) -> Result<PromptStopReason, TransportError> {
    let (model, mode) = choice;
    let asks_permission = matches!(&extra, FixtureExtra::Permission(_));
    let shows_plan = matches!(&extra, FixtureExtra::Plan(_));
    let (client, peer) = duplex(4096);
    let (read, write) = split(client);
    let mut client = AcpTransport::new(BufReader::new(read), write);
    let next_id = |offset: u64| RequestId::Number((FIRST_TYPED_REQUEST_ID + offset).into());
    let cwd = if cfg!(windows) {
        r"C:\t3-acp-fixture"
    } else {
        "/t3-acp-fixture"
    };
    let client_turn = async {
        let metadata = client
            .initialize(
                next_id(0),
                &ClientInfo {
                    name: "t3-code".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    title: None,
                },
            )
            .await?;
        if metadata.generation != profile.generation() {
            return Err(TransportError::UnsupportedProtocol);
        }
        let (session, replay) = match profile {
            FixtureProfile::CurrentNew => (client.new_session(next_id(1), cwd).await?, None),
            FixtureProfile::LegacyLoad | FixtureProfile::CurrentResume => {
                let mode = if profile == FixtureProfile::LegacyLoad {
                    RestoreMode::Load
                } else {
                    RestoreMode::Resume
                };
                let restored = client
                    .restore_session(next_id(1), SESSION, cwd, mode)
                    .await?;
                if profile == FixtureProfile::LegacyLoad
                    && !matches!(restored.text_chunks.as_slice(), [chunk]
                        if chunk.author == ReplayAuthor::Assistant
                            && chunk.message_id.is_none()
                            && chunk.text == SEEDED_HISTORY)
                {
                    return Err(TransportError::UnexpectedSessionFrame);
                }
                if profile == FixtureProfile::CurrentResume && !restored.text_chunks.is_empty() {
                    return Err(TransportError::UnexpectedSessionFrame);
                }
                (restored.setup.clone(), Some(restored))
            }
        };
        let on_chunk = |chunk: &str, _: Option<&str>| on_chunk(chunk);
        match extra {
            FixtureExtra::Permission(decision) => {
                // Keep the exact generated permission callback on its separate
                // fixture-only path; normal text sessions never answer callbacks.
                let updated = update_permission_fixture_option(
                    &mut client,
                    profile.generation(),
                    &session,
                    next_id(2),
                    FIXTURE_OPTION,
                    OptionValue::Select(model.value()),
                )
                .await?;
                client
                    .prompt_text_fixture_permission(
                        next_id(3),
                        &updated.session_id,
                        text,
                        cancel,
                        on_chunk,
                        decision,
                    )
                    .await
                    .map(|reason| (reason, true))
            }
            other => {
                let mut running = if let Some(restored) = replay.as_ref() {
                    AcpTextSession::adopt_restored(client, profile.generation(), restored, 2)
                } else {
                    AcpTextSession::adopt_setup(client, profile.generation(), session, 2)
                }
                .map_err(map_text_session_error)?;
                let mut cancel = std::pin::pin!(cancel);
                match running
                    .set_advertised_option(
                        FIXTURE_OPTION,
                        OptionValue::Select(model.value()),
                        cancel.as_mut(),
                    )
                    .await
                {
                    Ok(TextOptionOutcome::NotStarted)
                    | Err(TextSessionError::OptionWriteInterrupted) => {
                        return Ok((PromptStopReason::Cancelled, false));
                    }
                    Ok(TextOptionOutcome::Revised) => {}
                    // A model-changing request must be sent in this generated
                    // flow, even though the reusable writer can return Unchanged.
                    Ok(TextOptionOutcome::Unchanged) => {
                        return Err(TransportError::InvalidSessionResult);
                    }
                    Err(error) => return Err(map_text_session_error(error)),
                }
                let options = running
                    .option_snapshot()
                    .ok_or(TransportError::InvalidSessionResult)?;
                validate_fixture_option(
                    options,
                    FIXTURE_OPTION,
                    OptionValue::Select(model.value()),
                )?;
                match running
                    .set_advertised_mode(mode.value(), cancel.as_mut())
                    .await
                {
                    Ok(TextOptionOutcome::NotStarted)
                    | Err(TextSessionError::OptionWriteInterrupted) => {
                        return Ok((PromptStopReason::Cancelled, false));
                    }
                    Ok(TextOptionOutcome::Revised) => {}
                    Ok(TextOptionOutcome::Unchanged) => {
                        return Err(TransportError::InvalidSessionResult);
                    }
                    Err(error) => return Err(map_text_session_error(error)),
                }
                let options = running
                    .option_snapshot()
                    .ok_or(TransportError::InvalidSessionResult)?;
                // A later mode write must not lose the verified model.
                validate_fixture_option(
                    options,
                    FIXTURE_OPTION,
                    OptionValue::Select(model.value()),
                )?;
                validate_fixture_mode(options, profile, mode)?;
                let outcome = if let FixtureExtra::Plan(on_plan) = other {
                    running
                        .run_text_with_plan_updates(text, cancel.as_mut(), on_chunk, on_plan)
                        .await
                } else {
                    running.run_text(text, cancel.as_mut(), on_chunk).await
                };
                match outcome.map_err(map_text_session_error)? {
                    TextTurnOutcome::Finished(reason)
                    | TextTurnOutcome::TerminalAfterStopRequested(reason) => Ok((reason, true)),
                    TextTurnOutcome::StopConfirmed => Ok((PromptStopReason::Cancelled, true)),
                    TextTurnOutcome::NotStarted => Ok((PromptStopReason::Cancelled, false)),
                }
            }
        }
    };

    let (client_result, peer_result) = tokio::join!(
        client_turn,
        fixture_peer(
            peer,
            profile,
            (model, mode),
            cwd,
            chunk_pause,
            (asks_permission, shows_plan)
        )
    );
    let (stop, started) = client_result?;
    if started {
        peer_result?;
    }
    // A pre-prompt Stop may close the fixture stream before the peer finishes
    // its model exchange. There is no prompt to drain or partial answer to save.
    Ok(stop)
}

fn map_text_session_error(error: TextSessionError) -> TransportError {
    match error {
        TextSessionError::Transport(inner) => inner,
        TextSessionError::InvalidText => TransportError::InvalidPromptRequest,
        TextSessionError::InvalidOption(_) | TextSessionError::InvalidMode => {
            TransportError::InvalidSessionRequest
        }
        TextSessionError::OptionMetadataUnavailable | TextSessionError::InvalidOptionSnapshot => {
            TransportError::InvalidSessionResult
        }
        TextSessionError::OptionWriteTimedOut => TransportError::SessionCreationTimedOut,
        TextSessionError::OptionWriteRejected
        | TextSessionError::UnexpectedOptionFrame
        | TextSessionError::OptionWriteLimit => TransportError::UnexpectedSessionFrame,
        _ => TransportError::UnexpectedPromptFrame,
    }
}

// This raw adapter is only for the exact generated permission preview. The
// ordinary fixture path uses the same bounded writer as any text-only session.
async fn update_permission_fixture_option<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    client: &mut AcpTransport<R, W>,
    generation: ProtocolGeneration,
    setup: &SessionSetup,
    id: RequestId,
    config_id: &str,
    value: OptionValue<'_>,
) -> Result<SessionSetup, TransportError> {
    let Some(request) = prepare_option_update(
        generation,
        setup,
        id.clone(),
        config_id,
        value,
        LegacyBooleanSupport::NotAdvertised,
    )
    .map_err(|_| TransportError::InvalidSessionRequest)?
    else {
        return Ok(setup.clone());
    };
    timeout(OPTION_TIMEOUT, async {
        client.write_frame(&request).await?;
        let Some(Frame::Success {
            id: response_id,
            result,
        }) = client.read_frame().await?
        else {
            return Err(TransportError::UnexpectedSessionFrame);
        };
        if response_id != id {
            return Err(TransportError::UnexpectedSessionFrame);
        }
        let config = result
            .get("configOptions")
            .and_then(Value::as_array)
            .filter(|options| options.len() == 1)
            .ok_or(TransportError::InvalidSessionResult)?;
        let mut updated = session_setup(
            json!({"sessionId": setup.session_id, "configOptions": config}),
            generation,
        )?;
        validate_fixture_option(&updated, config_id, value)?;
        updated.legacy_modes.clone_from(&setup.legacy_modes);
        Ok(updated)
    })
    .await
    .unwrap_or(Err(TransportError::SessionCreationTimedOut))
}

fn validate_fixture_option(
    setup: &SessionSetup,
    config_id: &str,
    value: OptionValue<'_>,
) -> Result<(), TransportError> {
    let mut matching = setup
        .config_options
        .iter()
        .filter(|option| option.id == config_id);
    let option = matching
        .next()
        .ok_or(TransportError::InvalidSessionResult)?;
    if setup.session_id != SESSION
        || matching.next().is_some()
        || !matches!(
            (&option.value, value),
            (SessionConfigValue::Select { current, .. }, OptionValue::Select(next))
                if current == next
        )
    {
        return Err(TransportError::InvalidSessionResult);
    }
    Ok(())
}

fn validate_fixture_mode(
    setup: &SessionSetup,
    profile: FixtureProfile,
    mode: FixtureMode,
) -> Result<(), TransportError> {
    match profile.generation() {
        ProtocolGeneration::V2 => {
            validate_fixture_option(setup, MODE_OPTION, OptionValue::Select(mode.value()))
        }
        ProtocolGeneration::V1
            if setup.session_id == SESSION
                && setup
                    .legacy_modes
                    .as_ref()
                    .is_some_and(|modes| modes.current_mode_id == mode.value()) =>
        {
            Ok(())
        }
        ProtocolGeneration::V1 => Err(TransportError::InvalidSessionResult),
    }
}

async fn fixture_peer(
    duplex: impl AsyncRead + AsyncWrite + Unpin,
    profile: FixtureProfile,
    choice: (FixtureModel, FixtureMode),
    cwd: &str,
    chunk_pause: Duration,
    (asks_permission, shows_plan): (bool, bool),
) -> Result<(), TransportError> {
    let (read, write) = split(duplex);
    // Separate peer reader and writer so one read can stay pending across
    // chunk deadlines. Dropping a partially polled transport read poisons it.
    let mut reader = AcpTransport::new(BufReader::new(read), sink());
    let mut writer = AcpTransport::new(BufReader::new(empty()), write);
    let (id, params) = expect_request(&mut reader, "initialize").await?;
    if params.get("protocolVersion") != Some(&json!(2)) {
        return Err(TransportError::UnsupportedProtocol);
    }
    writer
        .write_frame(&Frame::Success {
            id,
            result: profile.initialize(),
        })
        .await?;
    let (id, params) = expect_request(&mut reader, profile.setup_method()).await?;
    let expected_params = if profile == FixtureProfile::CurrentNew {
        json!({"cwd": cwd, "mcpServers": []})
    } else {
        json!({"cwd": cwd, "mcpServers": [], "sessionId": SESSION})
    };
    if params != expected_params {
        return Err(TransportError::InvalidSessionRequest);
    }
    if profile == FixtureProfile::LegacyLoad {
        write_update(
            &mut writer,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type":"text", "text":SEEDED_HISTORY}
            }),
        )
        .await?;
    }
    let (model, mode) = choice;
    let options = |model, mode| profile.text_options(model, mode, asks_permission);
    let mut result = json!({"configOptions": options(model.initial(), mode.initial())});
    if profile.generation() == ProtocolGeneration::V1 && !asks_permission {
        result["modes"] = json!({
            "currentModeId": mode.initial(),
            "availableModes": [
                {"id": INITIAL_MODE, "name": "Default"},
                {"id": SELECTED_MODE, "name": "Selected"}
            ]
        });
    }
    if profile == FixtureProfile::CurrentNew {
        result["sessionId"] = json!(SESSION);
    }
    writer.write_frame(&Frame::Success { id, result }).await?;
    let (id, params) = expect_request(&mut reader, "session/set_config_option").await?;
    let mut expected =
        json!({"sessionId": SESSION, "configId": FIXTURE_OPTION, "value": model.value()});
    if profile.generation() == ProtocolGeneration::V2 {
        expected["type"] = json!("id");
    }
    if params != expected || id != RequestId::Number((FIRST_TYPED_REQUEST_ID + 2).into()) {
        return Err(TransportError::InvalidSessionRequest);
    }
    // The ordinary fixture exercises the provider race in which a pushed
    // configuration arrives before the write's pre-update response snapshot.
    if !asks_permission {
        write_update(
            &mut writer,
            json!({
                "sessionUpdate":"config_option_update",
                "configOptions":options(model.value(), mode.initial()),
            }),
        )
        .await?;
    }
    let response_model = if asks_permission {
        model.value()
    } else {
        model.initial()
    };
    writer
        .write_frame(&Frame::Success {
            id,
            result: json!({"configOptions": options(response_model, mode.initial())}),
        })
        .await?;
    if !asks_permission {
        let (method, expected, update, result) = match profile.generation() {
            ProtocolGeneration::V1 => (
                "session/set_mode",
                json!({"sessionId": SESSION, "modeId": mode.value()}),
                json!({"sessionUpdate": "current_mode_update", "currentModeId": mode.value()}),
                json!({}),
            ),
            ProtocolGeneration::V2 => (
                "session/set_config_option",
                json!({"sessionId": SESSION, "type": "id", "configId": MODE_OPTION, "value": mode.value()}),
                json!({"sessionUpdate": "config_option_update", "configOptions": options(model.value(), mode.value())}),
                json!({"configOptions": options(model.value(), mode.initial())}),
            ),
        };
        let (id, params) = expect_request(&mut reader, method).await?;
        if params != expected || id != RequestId::Number((FIRST_TYPED_REQUEST_ID + 3).into()) {
            return Err(TransportError::InvalidSessionRequest);
        }
        write_update(&mut writer, update).await?;
        writer.write_frame(&Frame::Success { id, result }).await?;
    }
    let (id, params) = expect_request(&mut reader, "session/prompt").await?;
    let prompt_offset = if asks_permission { 3 } else { 4 };
    if id != RequestId::Number((FIRST_TYPED_REQUEST_ID + prompt_offset).into()) {
        return Err(TransportError::UnexpectedPromptFrame);
    }
    let prompt = params["prompt"]
        .as_array()
        .filter(|values| values.len() == 1 && values[0]["type"] == "text")
        .and_then(|values| values[0]["text"].as_str())
        .filter(|_| params["sessionId"] == SESSION)
        .ok_or(TransportError::InvalidPromptRequest)?;
    if profile.generation() == ProtocolGeneration::V2 {
        writer
            .write_frame(&Frame::Success {
                id: id.clone(),
                result: json!({}),
            })
            .await?;
    }
    if shows_plan {
        let entries = json!([
            {"content": "Review the preview request", "status": "completed", "priority": "medium"},
            {"content": "Prepare the preview reply", "status": "in_progress", "priority": "medium"},
            {"content": "Finish the preview run", "status": "pending", "priority": "medium"}
        ]);
        let update = if profile.generation() == ProtocolGeneration::V1 {
            json!({"sessionUpdate": "plan", "entries": entries})
        } else {
            json!({"sessionUpdate": "plan_update", "plan": {
                "type": "items", "planId": "fixture-project-plan", "entries": entries
            }})
        };
        write_update(&mut writer, update).await?;
    }
    let baseline = format!("{}[Baseline] ", profile.reply_prefix());
    let prefix = match model {
        FixtureModel::Alternate => profile.reply_prefix(),
        FixtureModel::Baseline => baseline.as_str(),
    };
    write_chunk(&mut writer, profile, prefix).await?;
    let prompt = if asks_permission {
        writer
            .write_frame(&fixture_acp_permission::request())
            .await?;
        match fixture_acp_permission::parse_response(reader.read_frame().await?) {
            Some(FixturePermissionDecision::AllowOnce) => "Generated preview message.",
            Some(FixturePermissionDecision::Deny) => "Permission denied.",
            Some(FixturePermissionDecision::Cancelled) => {
                return write_update(
                    &mut writer,
                    json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled"}),
                )
                .await;
            }
            None => return Err(TransportError::UnexpectedPromptFrame),
        }
    } else {
        prompt
    };

    let wait_cancel = expect_cancel(&mut reader);
    tokio::pin!(wait_cancel);
    let stop_reason = tokio::select! {
        biased;
        cancelled = wait_cancel.as_mut() => { cancelled?; "cancelled" }
        () = sleep(chunk_pause) => {
            write_chunk(&mut writer, profile, prompt).await?;
            tokio::select! {
                biased;
                cancelled = wait_cancel.as_mut() => { cancelled?; "cancelled" }
                () = sleep(chunk_pause) => "end_turn",
            }
        }
    };
    if profile.generation() == ProtocolGeneration::V1 {
        writer
            .write_frame(&Frame::Success {
                id,
                result: json!({"stopReason": stop_reason}),
            })
            .await
    } else {
        write_update(
            &mut writer,
            json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": stop_reason}),
        )
        .await
    }
}

async fn expect_request<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    peer: &mut AcpTransport<R, W>,
    expected: &str,
) -> Result<(RequestId, Value), TransportError> {
    match peer.read_frame().await? {
        Some(Frame::Request {
            id,
            method,
            params: Some(params),
        }) if method == expected => Ok((id, params)),
        _ => Err(TransportError::UnexpectedPromptFrame),
    }
}

async fn expect_cancel<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    peer: &mut AcpTransport<R, W>,
) -> Result<(), TransportError> {
    match peer.read_frame().await? {
        Some(Frame::Notification {
            method,
            params: Some(params),
        }) if method == "session/cancel" && params["sessionId"] == SESSION => Ok(()),
        _ => Err(TransportError::UnexpectedPromptFrame),
    }
}

async fn write_update<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    peer: &mut AcpTransport<R, W>,
    update: Value,
) -> Result<(), TransportError> {
    peer.write_frame(&Frame::Notification {
        method: "session/update".into(),
        params: Some(json!({"sessionId": SESSION, "update": update})),
    })
    .await
}

async fn write_chunk<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    peer: &mut AcpTransport<R, W>,
    profile: FixtureProfile,
    text: &str,
) -> Result<(), TransportError> {
    let mut update = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": text}
    });
    if profile.generation() == ProtocolGeneration::V2 {
        update["messageId"] = json!(MESSAGE);
    }
    write_update(peer, update).await
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use super::*;

    #[tokio::test]
    async fn streams_two_literal_chunks_and_completes() {
        let mut chunks = Vec::new();
        let text = "नमस्ते\n{not a tool request} ✓";
        let stop = run_fixture_turn(text, pending(), |chunk| chunks.push(chunk.to_owned()))
            .await
            .unwrap();
        assert_eq!(chunks, ["ACP fixture: ", text]);
        assert_eq!(stop, PromptStopReason::EndTurn);
    }

    #[tokio::test]
    async fn fixed_restore_profiles_load_or_resume_before_prompting() {
        for (profile, prefix) in [
            (FixtureProfile::LegacyLoad, "ACP legacy load fixture: "),
            (
                FixtureProfile::CurrentResume,
                "ACP current resume fixture: ",
            ),
        ] {
            let mut chunks = Vec::new();
            let stop = run_fixture_profile(profile, "hi ✓", pending(), |chunk| {
                chunks.push(chunk.to_owned());
            })
            .await
            .unwrap();
            assert_eq!(stop, PromptStopReason::EndTurn);
            // Restored history was validated by the client but not emitted as
            // part of the new answer.
            assert_eq!(chunks, [prefix, "hi ✓"]);
        }
    }

    #[tokio::test]
    async fn generated_project_plan_is_separate_from_reply_in_every_profile() {
        use crate::acp_transport::{PlanContent, PlanIdentity, PlanStepStatus};
        for profile in [
            FixtureProfile::CurrentNew,
            FixtureProfile::LegacyLoad,
            FixtureProfile::CurrentResume,
        ] {
            let mut replies = Vec::new();
            let mut plans = Vec::new();
            let outcome = run_fixture_model_with_pause(
                profile,
                (FixtureModel::Alternate, FixtureMode::Selected),
                Duration::ZERO,
                "unrelated literal user input",
                pending(),
                |chunk| replies.push(chunk.to_owned()),
                FixtureExtra::Plan(&mut |plan| plans.push(plan)),
            )
            .await
            .unwrap();
            assert_eq!(outcome, PromptStopReason::EndTurn);
            assert_eq!(
                replies,
                [profile.reply_prefix(), "unrelated literal user input"]
            );
            assert_eq!(plans.len(), 1);
            let plan = plans.pop().unwrap();
            assert_eq!(
                plan.identity,
                if profile == FixtureProfile::LegacyLoad {
                    PlanIdentity::Legacy
                } else {
                    PlanIdentity::Native("fixture-project-plan".into())
                }
            );
            let PlanContent::Items(steps) = plan.content else {
                panic!("items expected");
            };
            assert_eq!(
                steps
                    .iter()
                    .map(|step| (step.step.as_str(), step.status))
                    .collect::<Vec<_>>(),
                [
                    ("Review the preview request", PlanStepStatus::Completed),
                    ("Prepare the preview reply", PlanStepStatus::InProgress),
                    ("Finish the preview run", PlanStepStatus::Pending)
                ]
            );
        }
    }

    #[tokio::test]
    async fn configured_text_turn_uses_the_pushed_model_and_mode_on_every_setup_path() {
        for profile in [
            FixtureProfile::CurrentNew,
            FixtureProfile::LegacyLoad,
            FixtureProfile::CurrentResume,
        ] {
            for mode in [FixtureMode::Selected, FixtureMode::Standard] {
                let mut chunks = Vec::new();
                let stop = run_fixture_model_with_pause(
                    profile,
                    (FixtureModel::Baseline, mode),
                    Duration::ZERO,
                    "generated answer",
                    pending(),
                    |chunk| chunks.push(chunk.to_owned()),
                    FixtureExtra::None,
                )
                .await
                .unwrap();
                // The peer deliberately returns the old model in the write
                // response. The session must honor the effective pushed model
                // and mode before the ordered prompt. Replay must not leak into chunks.
                assert_eq!(
                    chunks,
                    [
                        format!("{}[Baseline] ", profile.reply_prefix()),
                        "generated answer".to_owned(),
                    ]
                );
                assert_eq!(stop, PromptStopReason::EndTurn);
            }
        }
    }

    #[test]
    fn stale_effective_mode_cannot_satisfy_pre_prompt_check() {
        for profile in [FixtureProfile::CurrentNew, FixtureProfile::CurrentResume] {
            let decode = |mode| {
                session_setup(
                    json!({"sessionId": SESSION, "configOptions": profile.text_options(ALT_MODEL, mode, false)}),
                    profile.generation(),
                )
                .unwrap()
            };
            assert!(matches!(
                validate_fixture_mode(&decode(INITIAL_MODE), profile, FixtureMode::Selected),
                Err(TransportError::InvalidSessionResult)
            ));
            assert!(
                validate_fixture_mode(&decode(SELECTED_MODE), profile, FixtureMode::Selected)
                    .is_ok()
            );
        }
        let profile = FixtureProfile::LegacyLoad;
        let decode = |mode| {
            session_setup(
                json!({"sessionId": SESSION, "modes": {
                    "currentModeId": mode,
                    "availableModes": [
                        {"id": INITIAL_MODE, "name": "Default"},
                        {"id": SELECTED_MODE, "name": "Selected"}
                    ]
                }}),
                profile.generation(),
            )
            .unwrap()
        };
        assert!(matches!(
            validate_fixture_mode(&decode(INITIAL_MODE), profile, FixtureMode::Selected),
            Err(TransportError::InvalidSessionResult)
        ));
        assert!(
            validate_fixture_mode(&decode(SELECTED_MODE), profile, FixtureMode::Selected).is_ok()
        );
    }

    #[tokio::test]
    async fn cancellation_after_first_chunk_receives_terminal_confirmation() {
        for profile in [
            FixtureProfile::CurrentNew,
            FixtureProfile::LegacyLoad,
            FixtureProfile::CurrentResume,
        ] {
            let (send, canceled) = tokio::sync::oneshot::channel();
            let mut send = Some(send);
            let mut chunks = Vec::new();
            let stop = run_fixture_profile(
                profile,
                "must not be emitted",
                async { canceled.await.unwrap() },
                |chunk| {
                    chunks.push(chunk.to_owned());
                    if let Some(send) = send.take() {
                        send.send(()).unwrap();
                    }
                },
            )
            .await
            .unwrap();
            assert_eq!(chunks, [profile.reply_prefix()]);
            assert_eq!(stop, PromptStopReason::Cancelled);
        }
    }

    #[tokio::test]
    async fn project_fixture_cancels_before_echo_after_first_chunk() {
        let (send, canceled) = tokio::sync::oneshot::channel();
        let mut send = Some(send);
        let mut chunks = Vec::new();
        let turn = run_project_fixture_turn(
            FixtureProfile::LegacyLoad,
            FixtureModel::Baseline,
            FixtureMode::Selected,
            "must not be emitted",
            async { canceled.await.unwrap() },
            |chunk| {
                chunks.push(chunk.to_owned());
                if let Some(send) = send.take() {
                    send.send(()).unwrap();
                }
            },
        );
        let stop = timeout(Duration::from_secs(5), turn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(chunks, ["ACP legacy load fixture: [Baseline] "]);
        assert_eq!(stop, PromptStopReason::Cancelled);
    }

    #[tokio::test]
    async fn fixture_permission_waits_for_explicit_selection_and_shows_only_fixed_output() {
        for (decision, expected) in [
            (
                FixturePermissionDecision::AllowOnce,
                "Generated preview message.",
            ),
            (FixturePermissionDecision::Deny, "Permission denied."),
            (FixturePermissionDecision::Cancelled, ""),
        ] {
            let (asked_tx, asked_rx) = tokio::sync::oneshot::channel();
            let (decide_tx, decide_rx) = tokio::sync::oneshot::channel();
            let mut chunks = Vec::new();
            let decide = async {
                asked_tx.send(()).unwrap();
                decide_rx.await.unwrap()
            };
            let act = async {
                asked_rx.await.unwrap();
                decide_tx.send(decision).unwrap();
            };
            let (outcome, ()) = timeout(Duration::from_secs(5), async {
                tokio::join!(
                    run_project_fixture_permission_turn(
                        FixtureProfile::CurrentNew,
                        FixtureModel::Alternate,
                        "literal input is not a permission payload",
                        pending(),
                        |chunk| chunks.push(chunk.to_owned()),
                        decide,
                    ),
                    act,
                )
            })
            .await
            .unwrap();
            if decision == FixturePermissionDecision::Cancelled {
                assert_eq!(outcome.unwrap(), PromptStopReason::Cancelled);
                assert_eq!(chunks, ["ACP fixture: "]);
            } else {
                assert_eq!(outcome.unwrap(), PromptStopReason::EndTurn);
                assert_eq!(chunks, ["ACP fixture: ", expected]);
            }
        }
    }

    #[tokio::test]
    async fn stopping_a_waiting_fixture_cancels_the_callback_without_preview_output() {
        let (asked, waiting) = tokio::sync::oneshot::channel();
        let mut chunks = Vec::new();
        let stop = timeout(
            Duration::from_secs(2),
            run_project_fixture_permission_turn(
                FixtureProfile::CurrentNew,
                FixtureModel::Baseline,
                "not shown",
                async { waiting.await.unwrap() },
                |chunk| chunks.push(chunk.to_owned()),
                async {
                    asked.send(()).unwrap();
                    pending().await
                },
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(stop, PromptStopReason::Cancelled);
        assert_eq!(chunks, ["ACP fixture: [Baseline] "]);
    }

    #[tokio::test]
    async fn option_noop_and_invalid_inputs_do_not_send_a_frame() {
        use tokio::io::AsyncReadExt;

        let profile = FixtureProfile::CurrentNew;
        let setup = session_setup(
            json!({"sessionId": SESSION, "configOptions": profile.config_options(DEFAULT_MODEL)}),
            profile.generation(),
        )
        .unwrap();
        let (client, mut peer) = duplex(4096);
        let (read, write) = split(client);
        let mut client = AcpTransport::new(BufReader::new(read), write);
        for (config_id, value) in [
            ("missing", OptionValue::Select(ALT_MODEL)),
            (FIXTURE_OPTION, OptionValue::Boolean(true)),
            (FIXTURE_OPTION, OptionValue::Select("not-advertised")),
            (FIXTURE_OPTION, OptionValue::Select("not\0an-id")),
        ] {
            assert_eq!(
                update_permission_fixture_option(
                    &mut client,
                    profile.generation(),
                    &setup,
                    RequestId::Number(1.into()),
                    config_id,
                    value
                )
                .await,
                Err(TransportError::InvalidSessionRequest),
            );
        }
        assert_eq!(
            update_permission_fixture_option(
                &mut client,
                profile.generation(),
                &setup,
                RequestId::Number(1.into()),
                FIXTURE_OPTION,
                OptionValue::Select(DEFAULT_MODEL)
            )
            .await,
            Ok(setup),
        );
        drop(client);
        let mut output = Vec::new();
        peer.read_to_end(&mut output).await.unwrap();
        assert!(output.is_empty());
    }

    #[tokio::test]
    async fn option_requires_correlated_response_with_updated_current_value() {
        let profile = FixtureProfile::LegacyLoad;
        let setup = session_setup(
            json!({"sessionId": SESSION, "configOptions": profile.config_options(DEFAULT_MODEL)}),
            profile.generation(),
        )
        .unwrap();
        for (response_id, current, error) in [
            (2, ALT_MODEL, TransportError::UnexpectedSessionFrame),
            (1, DEFAULT_MODEL, TransportError::InvalidSessionResult),
        ] {
            let (client, peer) = duplex(4096);
            let (read, write) = split(client);
            let mut client = AcpTransport::new(BufReader::new(read), write);
            let (read, write) = split(peer);
            let mut peer = AcpTransport::new(BufReader::new(read), write);
            let reply = async {
                let (request_id, _) = expect_request(&mut peer, "session/set_config_option")
                    .await
                    .unwrap();
                assert_eq!(request_id, RequestId::Number(1.into()));
                peer.write_frame(&Frame::Success {
                    id: RequestId::Number(response_id.into()),
                    result: json!({"configOptions": profile.config_options(current)}),
                })
                .await
                .unwrap();
            };
            let (result, ()) = tokio::join!(
                update_permission_fixture_option(
                    &mut client,
                    profile.generation(),
                    &setup,
                    RequestId::Number(1.into()),
                    FIXTURE_OPTION,
                    OptionValue::Select(ALT_MODEL)
                ),
                reply
            );
            assert_eq!(result, Err(error));
        }
    }

    #[tokio::test]
    async fn already_requested_stop_never_dispatches_a_fixture_prompt() {
        let result = run_project_fixture_turn(
            FixtureProfile::CurrentNew,
            FixtureModel::Alternate,
            FixtureMode::Selected,
            "Generated prompt",
            std::future::ready(()),
            |_| panic!("a pre-stopped prompt cannot emit text"),
        )
        .await;
        assert_eq!(result, Ok(PromptStopReason::Cancelled));
    }

    #[tokio::test]
    async fn empty_input_cannot_start_fixture_turn() {
        let result = run_fixture_turn("", pending(), |_| panic!("unexpected text")).await;
        assert_eq!(result, Err(TransportError::InvalidPromptRequest));
    }
}
