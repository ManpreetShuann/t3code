mod acp_draft;
mod app;
mod appearance;
mod bound_acp_project_attempt;
mod bound_acp_project_client;
mod bound_acp_project_handoff;
mod bound_acp_project_wire;
mod bound_acp_stop2_check;
mod composer;
mod copied_project_workspace;
mod event_shell_launch;
mod event_shell_window;
mod files_dock_width;
mod files_panel;
mod fixture_acp_ui;
mod fixture_keybindings_data;
mod live;
mod original_new_thread_dialog;
mod project_app;
mod project_chat_data;
mod project_data;
mod project_draft_lifecycle_check;
mod project_drafts_check;
mod project_lifecycle_check;
mod project_picker;
mod project_run_check;
mod provider_ui;
mod quick_switch;
mod retained_acp_client;
mod retained_acp_window;
mod retained_preview_viewer;
mod rpc;
mod sample_attachment_data;
mod scripted_engine_fixture;
mod scripted_stop_fixture;
mod search_fixture_diagnostic;
mod search_fixture_display_check;
mod search_fixture_view;
mod search_stream_view_state;
mod sidebar;
mod terminal_fixture_output;
mod thread;
mod thread_find;
mod thread_find_ui;
mod transcript_actions;
mod transcript_markup;
mod workspace_app;

use std::{
    cell::Cell,
    collections::HashMap,
    io::{self, Write},
    net::SocketAddr,
    thread as os_thread,
    time::{Duration, Instant},
};

use appearance::{Appearance, LAYOUT, Palette};
use clap::{CommandFactory, FromArgMatches, Parser, parser::ValueSource};
use gpui::{
    App, Application, Bounds, Context, Entity, FocusHandle, KeyDownEvent, ScrollHandle, Task,
    Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, rgba, size,
};
use t3_native_protocol::{ENVIRONMENT_PATH, EnvironmentDescriptor};

#[derive(Parser)]
#[command(version, about = "Experimental GPUI client for the T3 Rust server")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:43831", value_parser = loopback)]
    server: SocketAddr,
    /// Check the disposable streaming Find transport without opening a window.
    #[arg(long)]
    check_search_stream_fixture: bool,
    /// Check only the bundled terminal output, without a process or network.
    #[arg(long)]
    check_sample_terminal: bool,
    /// Check only the bundled attachment metadata, without a network or file.
    #[arg(long, conflicts_with = "check_sample_terminal")]
    check_sample_attachments: bool,
    /// Check the synthetic native Find state and navigation without a window.
    #[arg(long, conflicts_with_all = ["check_search_stream_fixture", "run_search_stream_fixture"])]
    check_search_stream_display: bool,
    /// Open a window for the isolated native Find rehearsal on seeded content.
    #[arg(long, conflicts_with = "check_search_stream_fixture")]
    run_search_stream_fixture: bool,
    /// Open the standalone native app-owned project and thread browser.
    #[arg(long, conflicts_with_all = ["check_native_projects", "check_appearance", "local_workspace", "check_local_workspace", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    native_projects: bool,
    /// Receive one explicitly provisioned bound ACP capability on anonymous stdin.
    #[arg(long, hide = true, requires = "native_projects", conflicts_with_all = ["approved_files_server", "project_git_index", "project_git_head"])]
    private_bound_acp_handoff_stdin: bool,
    /// Verify the native metadata client without opening a window or printing records.
    #[arg(long, conflicts_with_all = ["check_appearance", "local_workspace", "check_local_workspace", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    check_native_projects: bool,
    /// Exercise streaming, Stop, and fixture permissions on a fresh project server.
    #[arg(long, conflicts_with_all = ["native_projects", "check_native_projects", "check_appearance", "local_workspace", "check_local_workspace", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    check_native_project_run: bool,
    /// Read back the exact disposable native synthetic run fixture after a restart.
    #[arg(long)]
    check_native_project_run_reopen: bool,
    /// Exercise first-turn Send, Stop and history against the isolated ACP wire peer.
    #[arg(long, conflicts_with_all = ["native_projects", "check_native_projects", "check_native_project_run", "app", "check_appearance", "local_workspace", "check_local_workspace", "approved_files_server", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    check_native_project_wire_run: bool,
    /// Exercise two-turn Send, Stop and history against the separately enabled ACP wire peer.
    #[arg(long, conflicts_with_all = ["native_projects", "check_native_projects", "check_native_project_run", "check_native_project_wire_run", "app", "check_appearance", "local_workspace", "check_local_workspace", "approved_files_server", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    check_native_project_wire_two_run: bool,
    /// Explicit opt-in to the generated wire-two composer and separately approved Files.
    #[arg(long, hide = true, requires = "approved_files_server", conflicts_with_all = ["check_native_project_wire_two_run", "private_bound_acp_handoff_stdin", "approved_files_project", "approved_files_git_compare", "project_git_index", "project_git_head"])]
    private_native_wire_two_approved_files: bool,
    /// Check both isolated services without showing a window or printing file data.
    #[arg(
        long,
        requires = "private_native_wire_two_approved_files",
        conflicts_with = "native_projects"
    )]
    check_native_project_wire_two_approved_files: bool,
    /// Verify provisional text and exact Stop against the disposable ACP streaming composer.
    #[arg(long, conflicts_with_all = ["check_native_project_wire_two_run", "native_projects", "check_native_projects", "check_native_project_run", "check_native_project_wire_run", "app", "check_appearance", "local_workspace", "check_local_workspace", "approved_files_server", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    check_native_project_wire_stream: bool,
    /// Verify typed plan revisions and settlement on the launcher-owned staged ACP peer.
    #[arg(long, conflicts_with_all = ["check_native_project_wire_stream", "check_native_project_wire_two_run", "check_native_project_lifecycle", "check_native_project_draft_lifecycle", "appearance", "native_projects", "check_native_projects", "check_native_project_run", "check_native_project_wire_run", "app", "check_appearance", "local_workspace", "check_local_workspace", "approved_files_server", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    check_native_project_wire_plan: bool,
    /// Verify catalog mutations using only the launcher-owned disposable metadata server.
    #[arg(long, conflicts_with_all = ["native_projects", "check_native_projects", "check_native_project_run", "check_native_project_wire_run", "check_native_project_wire_two_run", "app", "appearance", "check_appearance", "local_workspace", "check_local_workspace", "approved_files_server", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    check_native_project_lifecycle: bool,
    /// Verify unsent drafts on the launcher-owned disposable synthetic catalog.
    #[arg(long, conflicts_with_all = ["check_native_project_lifecycle", "native_projects", "check_native_projects", "check_native_project_run", "check_native_project_wire_run", "check_native_project_wire_two_run", "app", "appearance", "check_appearance", "local_workspace", "check_local_workspace", "approved_files_server", "check_approved_files_chat", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    check_native_project_draft_lifecycle: bool,
    /// Check persisted synthetic history for an existing native thread without printing text.
    #[arg(long, value_name = "THREAD_ID", requires = "check_native_projects")]
    check_native_project_chat: Option<String>,
    /// Check exactly three disposable project history pages using the native reducer.
    #[arg(long, value_name = "THREAD_UUID", value_parser = native_files_project_id, requires = "check_native_projects")]
    check_native_project_older_history: Option<String>,
    /// Verify stored disabled local ACP drafts using fresh generated state.
    #[arg(
        long,
        requires = "check_native_projects",
        conflicts_with_all = ["check_native_project_chat", "approved_files_server"]
    )]
    check_native_project_acp_drafts: bool,
    /// Show the read-only Git index control in the projects window.
    #[arg(long, requires = "native_projects")]
    project_git_index: bool,
    /// Allow explicitly reading Git HEAD inside the opt-in Git Index pane.
    #[arg(long, requires_all = ["native_projects", "project_git_index"])]
    project_git_head: bool,
    /// Read a generated linked project's HEAD without printing its value.
    #[arg(long, value_name = "PROJECT_UUID", value_parser = native_files_project_id, requires = "check_native_projects", conflicts_with_all = ["check_native_project_composer_preferences", "check_native_project_appearance", "check_native_project_composer_draft", "check_native_project_transcript_search", "check_native_project_chat", "check_native_project_acp_drafts", "check_native_project_git_index", "approved_files_server"])]
    check_native_project_git_head: Option<String>,
    /// Read the linked project's index without opening a window or printing names.
    #[arg(long, value_name = "PROJECT_UUID", value_parser = native_files_project_id, requires = "check_native_projects", conflicts_with_all = ["check_native_project_chat", "check_native_project_acp_drafts", "approved_files_server"])]
    check_native_project_git_index: Option<String>,
    /// Report the project launch appearance without opening a window or saving.
    #[arg(
        long,
        requires = "check_native_projects",
        conflicts_with_all = [
            "check_native_project_chat",
            "check_native_project_acp_drafts",
            "check_native_project_git_index",
            "approved_files_server"
        ]
    )]
    check_native_project_appearance: bool,
    /// Read a Preview thread's saved chooser settings without opening a window.
    #[arg(long, value_name = "THREAD_UUID", value_parser = native_files_project_id, requires = "check_native_projects", conflicts_with_all = ["check_native_project_appearance", "check_native_project_chat", "check_native_project_acp_drafts", "check_native_project_git_index", "approved_files_server"])]
    check_native_project_composer_preferences: Option<String>,
    /// Check an explicitly saved preview draft without printing it.
    #[arg(long, value_name = "THREAD_UUID", value_parser = native_files_project_id, requires = "check_native_projects", conflicts_with_all = ["check_native_project_composer_preferences", "check_native_project_appearance", "check_native_project_chat", "check_native_project_acp_drafts", "check_native_project_git_index", "approved_files_server"])]
    check_native_project_composer_draft: Option<String>,
    /// Verify a literal search of completed Preview messages without printing matches.
    #[arg(long, value_name = "GENERATED_QUERY", requires = "check_native_projects", conflicts_with_all = ["check_native_project_composer_preferences", "check_native_project_appearance", "check_native_project_composer_draft", "check_native_project_chat", "check_native_project_acp_drafts", "check_native_project_git_index", "approved_files_server"])]
    check_native_project_transcript_search: Option<String>,
    /// Verify persisted thread pins without printing identities or writing.
    #[arg(long, requires = "check_native_projects", conflicts_with_all = ["check_native_project_composer_preferences", "check_native_project_appearance", "check_native_project_composer_draft", "check_native_project_transcript_search", "check_native_project_chat", "check_native_project_acp_drafts", "check_native_project_git_index", "check_native_project_git_head", "approved_files_server"])]
    check_native_thread_pins: bool,
    /// Override the native theme for this launch without saving.
    #[arg(long, value_enum)]
    appearance: Option<Appearance>,
    /// Check the selected native appearance without opening a window.
    #[arg(long)]
    check_appearance: bool,
    /// Open the read-only local workspace viewer instead of the sample app.
    #[arg(long, conflicts_with_all = ["check_local_workspace", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "test_acp_chat", "check_test_acp_chat", "send_test_message"])]
    local_workspace: bool,
    /// Verify local manifest and first approved file without opening a window or printing content.
    #[arg(long, conflicts_with_all = ["test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "test_acp_chat", "check_test_acp_chat", "send_test_message"])]
    check_local_workspace: bool,
    /// Use a separate read-only approved Files server alongside native projects or test chat.
    #[arg(long, value_parser = workspace_origin, conflicts_with_all = ["local_workspace", "check_local_workspace", "check_appearance", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "check_test_thread_find_history", "check_test_acp_chat", "send_test_message"])]
    approved_files_server: Option<SocketAddr>,
    /// Restrict launch-approved Files to one existing catalog project and its threads.
    #[arg(long, value_name = "PROJECT_UUID", value_parser = native_files_project_id, requires = "approved_files_server", conflicts_with_all = ["test_thread", "check_approved_files_chat", "check_native_project_run", "check_native_project_chat"])]
    approved_files_project: Option<String>,
    /// Show a literal-byte comparison for approved files in a separately enabled workspace.
    #[arg(long, requires = "approved_files_server", conflicts_with_all = ["test_thread", "check_approved_files_chat"])]
    approved_files_git_compare: bool,
    /// Headless check of exactly one explicitly approved comparison path.
    #[arg(long, value_name = "RELATIVE_APPROVED_FILE", requires_all = ["check_native_projects", "approved_files_git_compare"], conflicts_with_all = ["check_native_project_git_index", "check_native_project_appearance", "check_native_project_chat", "check_native_project_acp_drafts"])]
    check_native_approved_git_compare: Option<String>,
    /// Verify approved Files alongside the fixture test chat without printing data.
    #[arg(
        long,
        requires = "approved_files_server",
        conflicts_with = "test_thread"
    )]
    check_approved_files_chat: bool,
    /// Load the synthetic test transcript in the native window.
    #[arg(long, conflicts_with_all = ["print_test_thread", "watch_test_message", "check_test_history"])]
    test_thread: bool,
    /// Exercise the same test transcript client without starting GPUI.
    #[arg(long)]
    print_test_thread: bool,
    /// Verify a live fixture update without starting GPUI.
    #[arg(long, conflicts_with = "print_test_thread")]
    watch_test_message: Option<String>,
    /// Verify bounded and older test history around a synthetic send.
    #[arg(long, conflicts_with_all = ["print_test_thread", "watch_test_message"])]
    check_test_history: bool,
    /// Print the authenticated fixture sidebar for a headless smoke test.
    #[arg(long, conflicts_with_all = ["test_thread", "print_test_thread", "watch_test_message", "check_test_history"])]
    print_test_sidebar: bool,
    /// Print sanitized test provider metadata without opening GPUI.
    #[arg(long, conflicts_with_all = ["test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar"])]
    print_test_providers: bool,
    /// Search the local fixture registry without opening GPUI. Use an empty query to browse.
    #[arg(long, conflicts_with_all = ["test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers"])]
    search_test_registry: Option<String>,
    /// Check temporary ACP draft save/list through the same client, without GPUI.
    #[arg(long, conflicts_with_all = ["test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry"])]
    check_test_acp_drafts: bool,
    /// Verify fixture Files metadata, content and diff without opening a window.
    #[arg(long, conflicts_with_all = ["test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_acp_chat"])]
    check_test_files: bool,
    /// Verify find on a disposable loaded transcript without opening a window.
    #[arg(long, conflicts_with_all = ["local_workspace", "check_local_workspace", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "test_acp_chat", "check_test_acp_chat", "send_test_message"])]
    check_test_thread_find: bool,
    /// Verify that a marker in earlier stored history becomes findable after loading.
    #[arg(long, conflicts_with_all = ["local_workspace", "check_local_workspace", "test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts", "check_test_files", "check_test_thread_find", "test_acp_chat", "check_test_acp_chat", "send_test_message"])]
    check_test_thread_find_history: bool,
    /// Use the temporary synthetic ACP stream in the fixture composer.
    #[arg(long, requires = "test_thread", conflicts_with = "check_test_acp_chat")]
    test_acp_chat: bool,
    /// Verify a completed synthetic ACP turn and a confirmed stop without opening GPUI.
    #[arg(long, conflicts_with_all = ["test_thread", "print_test_thread", "watch_test_message", "check_test_history", "print_test_sidebar", "print_test_providers", "search_test_registry", "check_test_acp_drafts"])]
    check_test_acp_chat: bool,
    /// Send synthetic plain text before printing the updated transcript.
    #[arg(long, requires = "print_test_thread")]
    send_test_message: Option<String>,
    /// Open the native app shell.
    #[arg(long, conflicts_with_all = ["native_projects", "local_workspace", "test_thread", "print_test_thread"])]
    app: bool,
    /// Enable the disposable sample-thread screen on a read-only fixture.
    #[arg(long, requires = "app")]
    app_fixture: bool,
    /// Edit inactive keybindings only on an explicitly enabled scratch owner server.
    #[arg(long, requires = "app", conflicts_with_all = ["app_fixture", "check_app"])]
    app_keybindings_scratch: bool,
    /// Check the read-only shell fixture without opening a window.
    #[arg(long, requires = "app", conflicts_with_all = ["check_appearance", "check_native_projects", "check_native_project_run", "check_local_workspace", "check_approved_files_chat", "check_test_acp_chat"])]
    check_app: bool,
    /// Open the app straight on one screen. See tasks/UI-APP-CONTRACT.md.
    #[arg(long, value_name = "SCREEN_ID", requires = "app")]
    app_screen: Option<String>,
    /// Connect to a server at this http URL instead of --server.
    #[arg(
        long,
        value_name = "URL",
        requires = "app",
        conflicts_with = "spawn_server"
    )]
    server_url: Option<String>,
    /// The pairingUrl the server printed, or its code. Saved once spent.
    #[arg(long, value_name = "LINK_OR_CODE", requires = "app")]
    pairing_link: Option<String>,
    /// Start this t3-native-server as a child on --server, and pair with it.
    #[arg(long, value_name = "PATH", requires = "app")]
    spawn_server: Option<std::path::PathBuf>,
    /// The spawned server's state directory (default: inside the client config directory).
    #[arg(long, value_name = "DIR", requires = "spawn_server")]
    state_dir: Option<std::path::PathBuf>,
    /// The spawned server's workspace root (default: the current directory).
    #[arg(long, value_name = "DIR", requires = "spawn_server")]
    workspace_dir: Option<std::path::PathBuf>,
}

fn loopback(raw: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = raw
        .parse()
        .map_err(|e: std::net::AddrParseError| e.to_string())?;
    if addr.ip().is_loopback() && addr.port() != 0 {
        Ok(addr)
    } else {
        Err("use a loopback socket with a nonzero port".into())
    }
}

fn workspace_origin(raw: &str) -> Result<SocketAddr, &'static str> {
    const INVALID: &str = "Use an exact numeric http:// loopback origin with a nonzero port.";
    let addr = loopback(raw.strip_prefix("http://").ok_or(INVALID)?).map_err(|_| INVALID)?;
    if raw != format!("http://{addr}") {
        return Err(INVALID);
    }
    Ok(addr)
}

#[derive(Clone)]
enum FilesSource {
    Sample(Box<thread::Session>),
    Approved(thread::LocalWorkspace),
}

impl FilesSource {
    fn entries(&self) -> Result<Vec<thread::WorkspaceEntry>, &'static str> {
        match self {
            Self::Sample(session) => session.workspace_entries(),
            Self::Approved(client) => client.workspace_entries(),
        }
    }

    fn preview(&self, path: &str) -> Result<thread::WorkspacePreview, &'static str> {
        match self {
            Self::Sample(session) => session.workspace_preview(path),
            Self::Approved(client) => client.workspace_preview(path),
        }
    }
}

#[derive(Default)]
enum Connection {
    #[default]
    Connecting,
    Online(EnvironmentDescriptor),
    Offline,
}

struct Preview {
    server: SocketAddr,
    connection: Connection,
    test_thread: TestThread,
    composer: Entity<composer::Composer>,
    quick_switch_open: bool,
    quick_switch: quick_switch::State,
    quick_switch_query: Entity<composer::Composer>,
    quick_switch_return_focus: Option<FocusHandle>,
    _quick_switch_open_trigger: gpui::Subscription,
    thread_find_open: bool,
    thread_find: thread_find::State,
    thread_find_input: Entity<composer::Composer>,
    thread_find_controls: [FocusHandle; 4],
    thread_find_history_pending: bool,
    thread_find_history_error: Option<&'static str>,
    thread_find_history_expanded: bool,
    thread_find_open_focus: FocusHandle,
    thread_find_return_focus: Option<FocusHandle>,
    approved_files: Option<thread::LocalWorkspace>,
    files_open: bool,
    files_request: u64,
    files_toggle_focus: FocusHandle,
    files_resize_focus: FocusHandle,
    files_preferred_width: f32,
    files_panel: Entity<files_panel::Panel>,
    transcript_scroll: ScrollHandle,
    transcript_copy_focus: HashMap<String, FocusHandle>,
    transcript_copy_feedback: transcript_actions::CopyFeedback,
    transcript_copy_task: Option<Task<()>>,
    live_task: Option<Task<()>>,
    live_status: LiveStatus,
    pending: Option<thread::Draft>,
    sending: bool,
    send_error: Option<&'static str>,
    acp_chat: bool,
    acp_chat_enabled: bool,
    acp_profile: thread::AcpFixtureProfile,
    acp_profile_focus: [FocusHandle; 3],
    acp_model: thread::AcpFixtureModel,
    acp_model_focus: [FocusHandle; 2],
    acp_turn: Option<thread::AcpTurnSnapshot>,
    acp_stop: fixture_acp_ui::Stop,
    acp_stop_focus: FocusHandle,
    history_pending: bool,
    history_error: Option<&'static str>,
    sidebar: Option<Result<sidebar::Sidebar, &'static str>>,
    sidebar_visible: bool,
    sidebar_focus: FocusHandle,
    sidebar_toggle_focus: FocusHandle,
    project_expanded: bool,
    project_focus: FocusHandle,
    sidebar_thread_focus: FocusHandle,
    transcript_focus: FocusHandle,
    provider_screen: ProviderScreen,
    provider_selected: usize,
    provider_request: u64,
    providers_focus: FocusHandle,
    appearance_focus: [FocusHandle; 3],
    back_focus: FocusHandle,
    provider_row_focus: Vec<FocusHandle>,
    registry_screen: RegistryScreen,
    registry_query: Entity<composer::Composer>,
    registry_link_focus: FocusHandle,
    registry_back_focus: FocusHandle,
    registry_search_focus: FocusHandle,
    registry_request: u64,
    registry_row_focus: Vec<FocusHandle>,
    acp_draft: Option<acp_draft::Draft>,
    acp_saved: Option<Result<Vec<thread::SavedAcpDraft>, &'static str>>,
    acp_save_request: u64,
    acp_save_focus: FocusHandle,
    acp_remove_candidate: Option<String>,
    acp_remove_pending: bool,
    acp_remove_error: Option<&'static str>,
    acp_remove_row_focus: HashMap<String, FocusHandle>,
    acp_remove_cancel_focus: FocusHandle,
    acp_remove_confirm_focus: FocusHandle,
    acp_rename_target: Option<(String, String)>,
    acp_rename_pending: bool,
    acp_rename_error: Option<&'static str>,
    acp_rename_row_focus: HashMap<String, FocusHandle>,
    acp_rename_cancel_focus: FocusHandle,
    acp_rename_save_focus: FocusHandle,
    acp_rename_input: Entity<composer::Composer>,
    acp_origin_row: Option<usize>,
    acp_local_focus: FocusHandle,
    acp_add_argument_focus: FocusHandle,
    acp_executable: Entity<composer::Composer>,
    acp_arguments: Vec<(usize, Entity<composer::Composer>, FocusHandle)>,
    acp_next_argument: usize,
    acp_label: Entity<composer::Composer>,
    acp_id: Entity<composer::Composer>,
    acp_accent: Entity<composer::Composer>,
    acp_clear_accent_focus: FocusHandle,
    acp_back_focus: FocusHandle,
    acp_cancel_focus: FocusHandle,
    acp_next_focus: FocusHandle,
}

#[derive(Default, PartialEq, Eq)]
enum LiveStatus {
    #[default]
    Connecting,
    Connected,
    Reconnecting,
    Disconnected,
}

enum TestThread {
    Disabled,
    Loading,
    Ready(thread::Session, thread::Transcript),
    Unavailable(&'static str),
}

enum ProviderScreen {
    Closed,
    Loading,
    Ready(Vec<provider_ui::Provider>),
    Unavailable(&'static str),
}

enum RegistryScreen {
    Closed,
    Loading,
    Disabled,
    Ready(Vec<provider_ui::RegistryAgent>),
    Unavailable(&'static str),
}

fn test_session(server: SocketAddr) -> Result<thread::Session, &'static str> {
    let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
        .map_err(|_| "Set a fresh test bootstrap credential before opening the preview.")?;
    thread::Session::login(server, &nonce)
}

struct FilesResizeDrag {
    owner: gpui::EntityId,
    request: u64,
    start_offset: Cell<Option<f32>>,
}

struct FilesResizeVisual {
    hint: bool,
}

impl Render for FilesResizeVisual {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().when(self.hint, |tip| {
            let palette = appearance::current(cx);
            tip.rounded_md()
                .px_2()
                .py_1()
                .text_xs()
                .bg(rgb(palette.composer_surface))
                .text_color(rgb(palette.foreground))
                .child("Resize Files")
        })
    }
}

impl Preview {
    fn load_test_thread(&mut self, cx: &mut Context<Self>) {
        self.test_thread = TestThread::Loading;
        let server = self.server;
        let acp_chat = self.acp_chat;
        let request = cx.background_executor().spawn(async move {
            let session = test_session(server)?;
            let snapshot = session.transcript()?;
            let sidebar = session.sidebar();
            let acp_chat_enabled = acp_chat && session.fixture_acp_enabled();
            Ok((session, snapshot, sidebar, acp_chat_enabled))
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                view.test_thread = match result {
                    Ok((session, snapshot, sidebar, acp_chat_enabled)) => {
                        view.acp_chat_enabled = acp_chat_enabled;
                        view.sidebar = Some(sidebar);
                        view.scroll_thread_to_end();
                        TestThread::Ready(session, snapshot)
                    }
                    Err(error) => TestThread::Unavailable(error),
                };
                view.start_live(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_live(&mut self, cx: &mut Context<Self>) {
        let TestThread::Ready(session, transcript) = &self.test_thread else {
            return;
        };
        self.live_status = LiveStatus::Connecting;
        match session.watch(transcript.clone()) {
            Ok(updates) => {
                self.live_task = Some(cx.spawn(async move |view, cx| {
                    while let Ok(update) = updates.recv().await {
                        if view
                            .update(cx, |view, cx| {
                                match update {
                                    thread::LiveUpdate::Connected(transcript) => {
                                        view.live_status = LiveStatus::Connected;
                                        view.adopt_transcript(transcript);
                                    }
                                    thread::LiveUpdate::Changed(transcript) => {
                                        view.adopt_transcript(transcript)
                                    }
                                    thread::LiveUpdate::Reconnecting => {
                                        view.live_status = LiveStatus::Reconnecting
                                    }
                                    thread::LiveUpdate::Disconnected => {
                                        view.live_status = LiveStatus::Disconnected
                                    }
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
            }
            Err(_) => self.live_status = LiveStatus::Disconnected,
        }
        cx.notify();
    }

    fn adopt_transcript(&mut self, next: thread::Transcript) {
        if let TestThread::Ready(_, current) = &mut self.test_thread
            && current.read_if_current(next)
        {
            self.scroll_thread_to_end();
        }
    }

    fn sync_transcript_copy_focus(&mut self, cx: &mut Context<Self>) {
        let TestThread::Ready(_, transcript) = &self.test_thread else {
            self.transcript_copy_focus.clear();
            return;
        };
        let mut old = std::mem::take(&mut self.transcript_copy_focus);
        self.transcript_copy_focus = transcript
            .messages
            .iter()
            .filter(|message| transcript_actions::CopyFeedback::can_copy(&message.text))
            .map(|message| {
                let id = message.id();
                let handle = old.remove(id).unwrap_or_else(|| cx.focus_handle());
                (id.to_owned(), handle)
            })
            .collect();
    }

    fn copy_transcript_message(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.transcript_copy_feedback.is_active(id) {
            return;
        }
        let TestThread::Ready(_, transcript) = &self.test_thread else {
            return;
        };
        let Some(payload) = transcript
            .messages
            .iter()
            .find(|message| message.id() == id)
            .and_then(|message| transcript_actions::CopyFeedback::payload(&message.text))
        else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(payload.to_owned()));
        let generation = self.transcript_copy_feedback.mark(id);
        let timer = cx.background_executor().timer(Duration::from_secs(1));
        self.transcript_copy_task = Some(cx.spawn(async move |view, cx| {
            timer.await;
            let _ = view.update(cx, |view, cx| {
                if view.transcript_copy_feedback.expire(generation) {
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn render_transcript_copy(
        &self,
        message: &thread::TranscriptMessage,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let palette = appearance::current(cx);
        let id = message.id();
        let focus = self.transcript_copy_focus.get(id)?;
        let click_id = id.to_owned();
        let key_id = id.to_owned();
        let copied = self.transcript_copy_feedback.is_active(id);
        Some(
            Self::registry_control(
                palette,
                gpui::SharedString::from(format!("copy-transcript-message-{id}")),
                if copied { "Copied" } else { "Copy message" },
                focus,
                window,
            )
            .text_xs()
            .text_color(rgb(if copied {
                palette.action
            } else {
                palette.muted
            }))
            .on_click(
                cx.listener(move |view, _, _, cx| view.copy_transcript_message(&click_id, cx)),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                if activation_key(event) && event.keystroke.modifiers.number_of_modifiers() == 0 {
                    view.copy_transcript_message(&key_id, cx);
                    cx.stop_propagation();
                }
            }))
            .into_any_element(),
        )
    }

    fn load_older(&mut self, cx: &mut Context<Self>) {
        let TestThread::Ready(session, transcript) = &self.test_thread else {
            return;
        };
        let Some(cursor) = transcript.history_cursor.clone() else {
            return;
        };
        if self.history_pending {
            return;
        }
        self.history_pending = true;
        self.history_error = None;
        let session = session.clone();
        let request = cx.background_executor().spawn(async move {
            let result = session.older_history(&cursor);
            (cursor, result)
        });
        cx.notify();
        cx.spawn(async move |view, cx| {
            let (cursor, result) = request.await;
            let _ = view.update(cx, |view, cx| {
                if let TestThread::Ready(_, transcript) = &mut view.test_thread {
                    match result {
                        Ok(page) => {
                            transcript.prepend_history(&cursor, page);
                        }
                        Err(error) => view.history_error = Some(error),
                    }
                }
                view.history_pending = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn send_draft(&mut self, cx: &mut Context<Self>) {
        let TestThread::Ready(session, _) = &self.test_thread else {
            return;
        };
        if self.sending
            || !self.can_send_test_message(session)
            || !self.composer.read(cx).can_send()
        {
            return;
        }
        let text = self.composer.read(cx).draft();
        let draft = match self.pending.take() {
            Some(draft)
                if draft.text == text
                    && (!self.acp_chat
                        || (draft.acp_profile() == self.acp_profile
                            && draft.acp_model() == self.acp_model)) =>
            {
                draft
            }
            _ => match if self.acp_chat {
                thread::Draft::for_acp_choice(text.to_owned(), self.acp_profile, self.acp_model)
            } else {
                thread::Draft::new(text.to_owned())
            } {
                Ok(draft) => draft,
                Err(error) => {
                    self.send_error = Some(error);
                    cx.notify();
                    return;
                }
            },
        };
        self.pending = Some(draft.clone());
        self.sending = true;
        self.send_error = None;
        self.composer
            .update(cx, |input, cx| input.set_pending(true, false, cx));
        let session = session.clone();
        if self.acp_chat {
            self.start_acp_turn(session, draft, cx);
            return;
        }
        let request = cx
            .background_executor()
            .spawn(async move { session.send_and_read(&draft) });
        cx.notify();
        cx.spawn(async move |view, cx| {
            let response = request.await;
            let _ = view.update(cx, |view, cx| {
                let success = response.is_ok();
                match response {
                    Ok(transcript) => {
                        view.adopt_transcript(transcript);
                        view.pending = None;
                    }
                    Err(error) => view.send_error = Some(error),
                }
                view.sending = false;
                view.composer
                    .update(cx, |input, cx| input.set_pending(false, success, cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn can_send_test_message(&self, session: &thread::Session) -> bool {
        if self.acp_chat {
            self.acp_chat_enabled
        } else {
            session.can_send()
        }
    }

    fn start_acp_turn(
        &mut self,
        session: thread::Session,
        draft: thread::Draft,
        cx: &mut Context<Self>,
    ) {
        self.acp_turn = None;
        self.acp_stop = fixture_acp_ui::Stop::None;
        cx.notify();
        let background = cx.background_executor().clone();
        cx.spawn(async move |view, cx| {
            let mut operation = fixture_acp_ui::Operation::Start;
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let handle = session.clone();
                let turn = draft.clone();
                let response = background.spawn(async move { operation.execute(&handle, &turn) }).await;
                let now = Instant::now();
                let state = view.update(cx, |view, cx| {
                    use fixture_acp_ui::{Operation, Stop};
                    use thread::AcpTurnStatus;
                    match response {
                        Ok(snapshot) => {
                            let status = snapshot.status;
                            let refresh_saved = status == AcpTurnStatus::Completed
                                && matches!(&view.test_thread, TestThread::Ready(_, transcript)
                                    if !transcript.has_acp_reply(snapshot.id()));
                            view.acp_turn = Some(snapshot);
                            if status != AcpTurnStatus::Running {
                                view.pending = None;
                                view.sending = false;
                                view.send_error = None;
                                view.acp_stop = Stop::None;
                                let confirmed = matches!(status, AcpTurnStatus::Completed | AcpTurnStatus::Cancelled);
                                view.composer.update(cx, |input, cx| input.set_pending(false, confirmed, cx));
                                if refresh_saved {
                                    view.refresh_saved_acp_reply(session.clone(), cx);
                                }
                                view.scroll_thread_to_end();
                                cx.notify();
                                return None;
                            }
                            if operation == Operation::Stop {
                                view.acp_stop = Stop::AwaitingConfirmation;
                            }
                        }
                        Err(error) if operation == Operation::Stop => {
                            // The reply may have been lost; only a terminal
                            // snapshot confirms that the turn actually stopped.
                            view.send_error = Some(error);
                            view.acp_stop = Stop::None;
                        }
                        Err(error) => {
                            view.send_error = Some(error);
                            view.sending = false;
                            view.acp_stop = Stop::None;
                            view.composer.update(cx, |input, cx| input.set_pending(false, false, cx));
                            cx.notify();
                            return None;
                        }
                    }
                    if now >= deadline {
                        view.send_error = Some("The ACP test turn did not confirm its outcome. Send the same text to reconnect.");
                        view.sending = false;
                        view.acp_stop = Stop::None;
                        view.composer.update(cx, |input, cx| input.set_pending(false, false, cx));
                        cx.notify();
                        return None;
                    }
                    view.scroll_thread_to_end();
                    cx.notify();
                    if view.acp_stop == Stop::Requested {
                        view.acp_stop = Stop::AwaitingConfirmation;
                        Some(Operation::Stop)
                    } else {
                        Some(Operation::Read)
                    }
                });
                match state {
                    Ok(Some(next)) => {
                        operation = next;
                        if operation == fixture_acp_ui::Operation::Read {
                            background.timer(Duration::from_millis(80)).await;
                            // A click while waiting takes precedence over the next read.
                            match view.update(cx, |view, _| {
                                if view.acp_stop == fixture_acp_ui::Stop::Requested {
                                    view.acp_stop = fixture_acp_ui::Stop::AwaitingConfirmation;
                                    true
                                } else {
                                    false
                                }
                            }) {
                                Ok(true) => operation = fixture_acp_ui::Operation::Stop,
                                Ok(false) => (),
                                Err(_) => break,
                            }
                        }
                    }
                    _ => break,
                }
            }
        }).detach();
    }

    fn refresh_saved_acp_reply(&mut self, session: thread::Session, cx: &mut Context<Self>) {
        let request = cx
            .background_executor()
            .spawn(async move { session.transcript() });
        cx.spawn(async move |view, cx| {
            if let Ok(transcript) = request.await {
                let _ = view.update(cx, |view, cx| {
                    view.adopt_transcript(transcript);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn choose_acp_profile(&mut self, profile: thread::AcpFixtureProfile, cx: &mut Context<Self>) {
        if self.acp_chat_enabled && !self.sending && self.acp_profile != profile {
            self.acp_profile = profile;
            // A changed choice deliberately starts a fresh operation, even
            // when the user edits nothing in the prompt.
            self.pending = None;
            self.send_error = None;
            cx.notify();
        }
    }

    fn choose_acp_model(&mut self, model: thread::AcpFixtureModel, cx: &mut Context<Self>) {
        if self.acp_chat_enabled && !self.sending && self.acp_model != model {
            self.acp_model = model;
            self.pending = None;
            self.send_error = None;
            cx.notify();
        }
    }

    fn render_acp_profiles(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = appearance::current(cx);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Fixed test profiles only. Load and Resume use a seeded session."),
            )
            .child(div().flex().flex_wrap().gap_2().children(
                fixture_acp_ui::PROFILES.into_iter().enumerate().map(
                    |(index, (profile, name, _))| {
                        let active = self.acp_profile == profile;
                        if self.sending {
                            return div()
                                .px_2()
                                .py_1()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child(if active {
                                    format!("{name} (selected)")
                                } else {
                                    name.into()
                                })
                                .into_any_element();
                        }
                        Self::registry_control(
                            palette,
                            ("acp-fixture-profile", index),
                            name,
                            &self.acp_profile_focus[index],
                            window,
                        )
                        .bg(rgb(if active {
                            palette.action
                        } else {
                            palette.composer_surface
                        }))
                        .text_color(rgb(if active {
                            palette.action_foreground
                        } else {
                            palette.muted
                        }))
                        .flex()
                        .items_center()
                        .gap_1()
                        .children(active.then(|| div().child("(selected)")))
                        .on_click(
                            cx.listener(move |view, _, _, cx| view.choose_acp_profile(profile, cx)),
                        )
                        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                            if activation_key(event) {
                                view.choose_acp_profile(profile, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .into_any_element()
                    },
                ),
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Fixture model"),
            )
            .child(
                div().flex().flex_wrap().gap_2().children(
                    fixture_acp_ui::MODELS.into_iter().enumerate().map(
                        |(index, (model, name, _))| {
                            let active = self.acp_model == model;
                            if self.sending {
                                return div()
                                    .px_2()
                                    .py_1()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child(if active {
                                        format!("{name} (selected)")
                                    } else {
                                        name.into()
                                    })
                                    .into_any_element();
                            }
                            Self::registry_control(
                                palette,
                                ("acp-fixture-model", index),
                                name,
                                &self.acp_model_focus[index],
                                window,
                            )
                            .bg(rgb(if active {
                                palette.action
                            } else {
                                palette.composer_surface
                            }))
                            .text_color(rgb(if active {
                                palette.action_foreground
                            } else {
                                palette.muted
                            }))
                            .flex()
                            .items_center()
                            .gap_1()
                            .children(active.then(|| div().child("(selected)")))
                            .on_click(
                                cx.listener(move |view, _, _, cx| view.choose_acp_model(model, cx)),
                            )
                            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                                if activation_key(event) {
                                    view.choose_acp_model(model, cx);
                                    cx.stop_propagation();
                                }
                            }))
                            .into_any_element()
                        },
                    ),
                ),
            )
    }

    fn request_acp_stop(&mut self, cx: &mut Context<Self>) {
        if self.acp_chat && self.sending && self.acp_stop == fixture_acp_ui::Stop::None {
            self.acp_stop = fixture_acp_ui::Stop::Requested;
            self.send_error = None;
            cx.notify();
        }
    }

    fn files_source(&self) -> Option<FilesSource> {
        let TestThread::Ready(session, _) = &self.test_thread else {
            return None;
        };
        Some(match &self.approved_files {
            Some(client) => FilesSource::Approved(client.clone()),
            None => FilesSource::Sample(Box::new(session.clone())),
        })
    }

    fn toggle_files_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.files_open {
            self.close_files_panel(window, cx);
            return;
        }
        let Some(source) = self.files_source() else {
            return;
        };
        if self.quick_switch_open
            || self.acp_draft.is_some()
            || !matches!(self.registry_screen, RegistryScreen::Closed)
            || !matches!(self.provider_screen, ProviderScreen::Closed)
            || self.composer.read(cx).is_composing()
        {
            return;
        }
        self.files_open = true;
        self.files_request = self.files_request.wrapping_add(1);
        let generation = self.files_request;
        self.files_panel
            .update(cx, |panel, cx| panel.set_loading(cx));
        self.files_panel.read(cx).focus(window);
        let task = cx
            .background_executor()
            .spawn(async move { source.entries() });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.files_open && view.files_request == generation {
                    view.files_panel
                        .update(cx, |panel, cx| panel.set_result(result, cx));
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn load_workspace_preview(
        &mut self,
        event: &files_panel::PreviewRequested,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.files_source() else {
            return;
        };
        if !self.files_open {
            return;
        }
        let path = event.path.clone();
        let request_id = event.request_id;
        let generation = self.files_request;
        let task = cx
            .background_executor()
            .spawn(async move { source.preview(&path) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.files_open && view.files_request == generation {
                    view.files_panel.update(cx, |panel, cx| {
                        panel.set_preview_result(request_id, result, cx)
                    });
                }
            });
        })
        .detach();
    }

    fn close_files_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.files_open {
            return;
        }
        self.files_open = false;
        self.files_request = self.files_request.wrapping_add(1);
        self.files_toggle_focus.focus(window);
        cx.notify();
    }

    fn sidebar_width(viewport: f32) -> f32 {
        (viewport * 0.32).clamp(100., LAYOUT.sidebar_default)
    }

    fn files_dock_bounds(&self, viewport: f32) -> Option<files_dock_width::Bounds> {
        let sidebar = if self.sidebar_visible {
            Self::sidebar_width(viewport)
        } else {
            0.
        };
        files_dock_width::Bounds::for_viewport(viewport, sidebar)
    }

    fn render_files_resize_handle(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let palette = appearance::current(cx);
        let focused = self.files_resize_focus.is_focused(window);
        div()
            .id("resize-fixture-files")
            .track_focus(&self.files_resize_focus)
            .tab_stop(true)
            .w(px(7.))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(rgba(palette.border_rgba))
            .when(focused, |handle| handle.bg(rgba(palette.selection_rgba)))
            .hover(|handle| handle.bg(rgba(palette.selection_rgba)))
            .cursor_ew_resize()
            .tooltip(|_, cx| cx.new(|_| FilesResizeVisual { hint: true }).into())
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !view.files_open
                    || !view.files_resize_focus.is_focused(window)
                    || event.keystroke.modifiers.number_of_modifiers() != 0
                {
                    return;
                }
                if event.keystroke.key == "escape" {
                    if !event.is_held {
                        view.close_files_panel(window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                let viewport = f32::from(window.viewport_size().width);
                let Some(bounds) = view.files_dock_bounds(viewport) else {
                    return;
                };
                if let Some(width) =
                    bounds.for_key(&event.keystroke.key, view.files_preferred_width)
                {
                    if width != bounds.clamp(view.files_preferred_width) {
                        view.files_preferred_width = width;
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
            }))
            .on_drag(
                FilesResizeDrag {
                    owner: cx.entity_id(),
                    request: self.files_request,
                    start_offset: Cell::new(None),
                },
                |drag, offset, _, cx| {
                    drag.start_offset.set(Some(f32::from(offset.x)));
                    cx.new(|_| FilesResizeVisual { hint: false })
                },
            )
            .on_drag_move(cx.listener(
                |view, event: &gpui::DragMoveEvent<FilesResizeDrag>, window, cx| {
                    let drag = event.drag(cx);
                    if !view.files_open
                        || drag.owner != cx.entity_id()
                        || drag.request != view.files_request
                    {
                        return;
                    }
                    let viewport = f32::from(window.viewport_size().width);
                    let width = view.files_dock_bounds(viewport).and_then(|bounds| {
                        let width = bounds.for_pointer(
                            viewport,
                            f32::from(event.event.position.x),
                            drag.start_offset.get()?,
                        )?;
                        (width != bounds.clamp(view.files_preferred_width)).then_some(width)
                    });
                    if let Some(width) = width {
                        view.files_preferred_width = width;
                        cx.notify();
                    }
                    // This listener runs during capture; allow the platform's
                    // own drag cleanup and release handlers to run afterward.
                },
            ))
            .into_any_element()
    }

    fn render_files_toggle(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = appearance::current(cx);
        Self::registry_control(
            palette,
            "toggle-test-files",
            "Files",
            &self.files_toggle_focus,
            window,
        )
        .flex_shrink_0()
        .bg(rgb(if self.files_open {
            palette.action
        } else {
            palette.composer_surface
        }))
        .text_color(rgb(if self.files_open {
            palette.action_foreground
        } else {
            palette.muted
        }))
        .on_click(cx.listener(|view, _, window, cx| view.toggle_files_panel(window, cx)))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if activation_key(event) {
                view.toggle_files_panel(window, cx);
                cx.stop_propagation();
            }
        }))
        .into_any_element()
    }

    fn open_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let TestThread::Ready(session, _) = &self.test_thread else {
            return;
        };
        let session = session.clone();
        self.close_files_panel(window, cx);
        self.provider_request = self.provider_request.wrapping_add(1);
        let epoch = self.provider_request;
        let draft_epoch = self.acp_save_request;
        self.provider_selected = 0;
        self.provider_screen = ProviderScreen::Loading;
        self.back_focus.focus(window);
        self.set_saved_acp_drafts(None, cx);
        let request = cx.background_executor().spawn(async move {
            let providers = session.providers();
            let saved = session
                .can_save_acp_drafts()
                .then(|| session.list_acp_drafts());
            (providers, saved)
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.provider_request != epoch
                    || !matches!(view.provider_screen, ProviderScreen::Loading)
                {
                    return;
                }
                view.provider_row_focus.clear();
                let (providers, saved) = result;
                if view.acp_save_request == draft_epoch {
                    view.set_saved_acp_drafts(saved, cx);
                }
                view.provider_screen = match providers {
                    Ok(entries) => {
                        view.provider_row_focus =
                            (0..entries.len()).map(|_| cx.focus_handle()).collect();
                        ProviderScreen::Ready(entries)
                    }
                    Err(error) => ProviderScreen::Unavailable(error),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn can_save_acp_drafts(&self) -> bool {
        matches!(&self.test_thread, TestThread::Ready(session, _) if session.can_save_acp_drafts())
    }

    fn saved_acp_ids(&self) -> impl Iterator<Item = &str> {
        self.acp_saved
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .into_iter()
            .flatten()
            .map(|draft| draft.instance_id.as_str())
    }

    fn set_saved_acp_drafts(
        &mut self,
        saved: Option<Result<Vec<thread::SavedAcpDraft>, &'static str>>,
        cx: &mut Context<Self>,
    ) {
        self.acp_saved = saved;
        self.acp_remove_row_focus = self
            .saved_acp_ids()
            .map(|id| (id.to_owned(), cx.focus_handle()))
            .collect();
        self.acp_rename_row_focus = self
            .saved_acp_ids()
            .map(|id| (id.to_owned(), cx.focus_handle()))
            .collect();
    }

    fn choose_acp_draft_rename(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_save_acp_drafts()
            || self.acp_remove_candidate.is_some()
            || self.acp_rename_target.is_some()
            || self.acp_draft.is_some()
        {
            return;
        }
        let Some(row) = self.acp_saved.as_ref().and_then(|saved| {
            saved
                .as_ref()
                .ok()?
                .iter()
                .find(|row| row.instance_id == id && row.is_disabled())
        }) else {
            return;
        };
        self.acp_rename_target = Some((row.instance_id.clone(), row.revision.clone()));
        self.acp_remove_error = None;
        self.acp_rename_error = None;
        self.acp_rename_input.update(cx, |input, cx| {
            input.set_draft(row.display_name.as_deref().unwrap_or_default(), cx);
        });
        self.acp_rename_input.read(cx).focus(window);
        cx.notify();
    }

    fn cancel_acp_draft_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.acp_rename_pending || self.acp_rename_input.read(cx).is_composing() {
            return;
        }
        if let Some((id, _)) = self.acp_rename_target.take() {
            self.acp_rename_error = None;
            self.acp_rename_input
                .update(cx, |input, cx| input.set_pending(false, true, cx));
            self.acp_rename_row_focus
                .get(&id)
                .unwrap_or(&self.back_focus)
                .focus(window);
            cx.notify();
        }
    }

    fn rename_acp_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let TestThread::Ready(session, _) = &self.test_thread else {
            return;
        };
        let Some((id, revision)) = self.acp_rename_target.clone() else {
            return;
        };
        let field = self.acp_rename_input.read(cx);
        if self.acp_rename_pending || !session.can_save_acp_drafts() || !field.can_send() {
            return;
        }
        let name = thread::trim_acp_display_name(field.draft());
        if name.len() > 256 || name.chars().any(char::is_control) {
            self.acp_rename_error = Some("Use up to 256 bytes of plain text for the display name.");
            cx.notify();
            return;
        }
        let name = (!name.is_empty()).then(|| name.to_owned());
        self.acp_rename_pending = true;
        self.acp_rename_error = None;
        self.acp_save_request = self.acp_save_request.wrapping_add(1);
        let epoch = self.acp_save_request;
        self.back_focus.focus(window);
        self.acp_rename_input
            .update(cx, |input, cx| input.set_pending(true, false, cx));
        let session = session.clone();
        let request = cx.background_executor().spawn(async move {
            let renamed = session.rename_acp_draft(&id, &revision, name.as_deref());
            // A request can succeed even if the response is lost. Reload
            // authoritative state instead of retrying a write automatically.
            (id, renamed, session.list_acp_drafts())
        });
        cx.spawn_in(window, async move |view, cx| {
            let (id, renamed, saved) = request.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.acp_save_request != epoch {
                    return;
                }
                view.acp_rename_pending = false;
                view.acp_rename_target = None;
                view.acp_rename_error = renamed.err();
                view.acp_rename_input
                    .update(cx, |input, cx| input.set_pending(false, true, cx));
                view.set_saved_acp_drafts(Some(saved), cx);
                if view.back_focus.is_focused(window) {
                    view.acp_rename_row_focus
                        .get(&id)
                        .unwrap_or(&view.back_focus)
                        .focus(window);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_acp_draft_actions(
        &self,
        row: &thread::SavedAcpDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let palette = appearance::current(cx);
        if !row.is_disabled() || !self.can_save_acp_drafts() {
            return None;
        }
        if let Some((id, _)) = &self.acp_rename_target {
            if id != &row.instance_id {
                return None;
            }
            if self.acp_rename_pending {
                return Some(
                    provider_ui::muted(palette, "Saving display name…").into_any_element(),
                );
            }
            let cancel = Self::registry_control(
                palette,
                "cancel-acp-draft-rename",
                "Cancel",
                &self.acp_rename_cancel_focus,
                window,
            )
            .on_click(cx.listener(|view, _, window, cx| view.cancel_acp_draft_rename(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if activation_key(event) {
                    view.cancel_acp_draft_rename(window, cx);
                    cx.stop_propagation();
                }
            }));
            let save = Self::registry_control(
                palette,
                "save-acp-draft-rename",
                "Save",
                &self.acp_rename_save_focus,
                window,
            )
            .on_click(cx.listener(|view, _, window, cx| view.rename_acp_draft(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if activation_key(event) {
                    view.rename_acp_draft(window, cx);
                    cx.stop_propagation();
                }
            }));
            return Some(
                div()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child("Display name")
                    .child(self.acp_rename_input.clone())
                    .child(provider_ui::muted(
                        palette,
                        "Leave blank to use the instance ID.",
                    ))
                    .child(div().flex().gap_2().child(cancel).child(save))
                    .into_any_element(),
            );
        }
        let removal = self.render_acp_draft_removal(row, window, cx);
        if self.acp_remove_candidate.is_some() {
            return removal;
        }
        let row_focus = self.acp_rename_row_focus.get(&row.instance_id)?;
        let id = row.instance_id.clone();
        let click_id = id.clone();
        let rename = Self::registry_control(
            palette,
            gpui::SharedString::from(format!("rename-acp-draft-{id}")),
            "Edit name…",
            row_focus,
            window,
        )
        .on_click(cx.listener(move |view, _, window, cx| {
            view.choose_acp_draft_rename(&click_id, window, cx);
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if activation_key(event) {
                view.choose_acp_draft_rename(&id, window, cx);
                cx.stop_propagation();
            }
        }));
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(rename)
                .children(removal)
                .into_any_element(),
        )
    }

    fn choose_acp_draft_removal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_save_acp_drafts()
            || self.acp_remove_candidate.is_some()
            || self.acp_remove_pending
            || self.acp_rename_target.is_some()
            || !self.saved_acp_ids().any(|known| known == id)
        {
            return;
        }
        self.acp_remove_candidate = Some(id.to_owned());
        self.acp_remove_error = None;
        self.acp_rename_error = None;
        self.acp_remove_cancel_focus.focus(window);
        cx.notify();
    }

    fn cancel_acp_draft_removal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.acp_remove_pending {
            return;
        }
        if let Some(id) = self.acp_remove_candidate.take() {
            self.acp_remove_row_focus
                .get(&id)
                .unwrap_or(&self.back_focus)
                .focus(window);
            cx.notify();
        }
    }

    fn remove_acp_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let TestThread::Ready(session, _) = &self.test_thread else {
            return;
        };
        let Some(id) = self.acp_remove_candidate.clone() else {
            return;
        };
        if self.acp_remove_pending
            || !session.can_save_acp_drafts()
            || !self.saved_acp_ids().any(|known| known == id)
        {
            return;
        }
        self.acp_remove_pending = true;
        self.acp_remove_error = None;
        self.acp_save_request = self.acp_save_request.wrapping_add(1);
        let epoch = self.acp_save_request;
        self.back_focus.focus(window);
        let session = session.clone();
        let request = cx.background_executor().spawn(async move {
            let removed = session.remove_acp_draft(&id);
            // An ambiguous response can mean the server removed the row.
            // Refresh instead of retrying that destructive action automatically.
            (removed, session.list_acp_drafts())
        });
        cx.spawn(async move |view, cx| {
            let (removed, saved) = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.acp_save_request != epoch {
                    return;
                }
                view.acp_remove_pending = false;
                view.acp_remove_candidate = None;
                view.acp_remove_error = removed.err();
                view.set_saved_acp_drafts(Some(saved), cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_acp_draft_removal(
        &self,
        row: &thread::SavedAcpDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let palette = appearance::current(cx);
        if !row.is_disabled() || !self.can_save_acp_drafts() {
            return None;
        }
        match self.acp_remove_candidate.as_deref() {
            Some(id) if id != row.instance_id => return None,
            Some(_) if self.acp_remove_pending => {
                return Some(
                    provider_ui::muted(palette, "Removing temporary draft…").into_any_element(),
                );
            }
            Some(_) => {
                let name = row.display_name.as_deref().unwrap_or(&row.instance_id);
                let cancel = Self::registry_control(
                    palette,
                    "cancel-acp-draft-removal",
                    "Cancel",
                    &self.acp_remove_cancel_focus,
                    window,
                )
                .on_click(
                    cx.listener(|view, _, window, cx| view.cancel_acp_draft_removal(window, cx)),
                )
                .on_key_down(cx.listener(
                    |view, event: &KeyDownEvent, window, cx| {
                        if activation_key(event) {
                            view.cancel_acp_draft_removal(window, cx);
                            cx.stop_propagation();
                        }
                    },
                ));
                let confirm = Self::registry_control(
                    palette,
                    "confirm-acp-draft-removal",
                    "Remove temporary draft",
                    &self.acp_remove_confirm_focus,
                    window,
                )
                .text_color(rgb(palette.error))
                .on_click(cx.listener(|view, _, window, cx| view.remove_acp_draft(window, cx)))
                .on_key_down(cx.listener(
                    |view, event: &KeyDownEvent, window, cx| {
                        if activation_key(event) {
                            view.remove_acp_draft(window, cx);
                            cx.stop_propagation();
                        }
                    },
                ));
                return Some(
                    div()
                        .py_2()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(format!("Remove the {name} provider draft?"))
                        .child(provider_ui::muted(
                            palette,
                            "Only the disabled test draft is removed. No provider is uninstalled.",
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(cancel)
                                .child(confirm),
                        )
                        .into_any_element(),
                );
            }
            None => {}
        }
        let id = row.instance_id.clone();
        let key = gpui::SharedString::from(format!("remove-acp-draft-{id}"));
        let click_id = id.clone();
        let focus = self.acp_remove_row_focus.get(&id)?;
        Some(
            Self::registry_control(palette, key, "Remove…", focus, window)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose_acp_draft_removal(&click_id, window, cx)
                }))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                    if activation_key(event) {
                        view.choose_acp_draft_removal(&id, window, cx);
                        cx.stop_propagation();
                    }
                }))
                .into_any_element(),
        )
    }

    fn close_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.acp_rename_target.is_some() {
            self.cancel_acp_draft_rename(window, cx);
            return;
        }
        self.acp_rename_error = None;
        if self.acp_remove_candidate.is_some() {
            self.cancel_acp_draft_removal(window, cx);
            return;
        }
        self.acp_remove_error = None;
        self.provider_screen = ProviderScreen::Closed;
        self.provider_row_focus.clear();
        self.providers_focus.focus(window);
        cx.notify();
    }

    fn provider_link(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let palette = appearance::current(cx);
        div()
            .id("providers-settings-link")
            .track_focus(&self.providers_focus)
            .tab_stop(true)
            .px_2()
            .py_1()
            .text_sm()
            .rounded_md()
            .border_1()
            .border_color(if self.providers_focus.is_focused(window) {
                rgb(palette.action)
            } else {
                rgba(0)
            })
            .cursor_pointer()
            .child("Providers")
            .on_click(cx.listener(|view, _, window, cx| view.open_providers(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if activation_key(event) {
                    view.open_providers(window, cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn open_registry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.acp_remove_candidate.is_some() || self.acp_rename_target.is_some() {
            return;
        }
        self.registry_screen = RegistryScreen::Ready(Vec::new());
        self.registry_query.read(cx).focus(window);
        self.search_registry(cx);
    }

    fn close_registry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.registry_screen = RegistryScreen::Closed;
        self.registry_row_focus.clear();
        self.registry_query
            .update(cx, |input, cx| input.set_pending(false, false, cx));
        self.registry_link_focus.focus(window);
        cx.notify();
    }

    fn search_registry(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.registry_screen,
            RegistryScreen::Closed | RegistryScreen::Loading
        ) {
            return;
        }
        let TestThread::Ready(session, _) = &self.test_thread else {
            return;
        };
        let input = self.registry_query.read(cx);
        if !input.can_send() {
            return;
        }
        let query = input.draft().to_owned();
        self.registry_request = self.registry_request.wrapping_add(1);
        let epoch = self.registry_request;
        self.registry_screen = RegistryScreen::Loading;
        self.registry_query
            .update(cx, |input, cx| input.set_pending(true, false, cx));
        let session = session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.search_registry(&query) });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.registry_request != epoch
                    || !matches!(view.registry_screen, RegistryScreen::Loading)
                {
                    return;
                }
                view.registry_screen = match result {
                    Ok(provider_ui::RegistryResults::Available(entries)) => {
                        view.registry_row_focus =
                            (0..entries.len()).map(|_| cx.focus_handle()).collect();
                        RegistryScreen::Ready(entries)
                    }
                    Ok(provider_ui::RegistryResults::Disabled) => RegistryScreen::Disabled,
                    Err(error) => RegistryScreen::Unavailable(error),
                };
                view.registry_query
                    .update(cx, |input, cx| input.set_pending(false, false, cx));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn registry_control(
        palette: Palette,
        id: impl Into<gpui::ElementId>,
        label: &'static str,
        focus: &FocusHandle,
        window: &Window,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .track_focus(focus)
            .tab_stop(true)
            .px_2()
            .py_1()
            .text_sm()
            .rounded_md()
            .border_1()
            .border_color(if focus.is_focused(window) {
                rgb(palette.action)
            } else {
                rgba(0)
            })
            .cursor_pointer()
            .child(label)
    }

    fn open_acp_draft(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let RegistryScreen::Ready(entries) = &self.registry_screen else {
            return;
        };
        let Some(agent) = entries.get(row) else {
            return;
        };
        let draft = acp_draft::Draft::from_registry(agent);
        let id = draft.default_id();
        self.acp_label
            .update(cx, |input, cx| input.set_draft(&draft.agent_name, cx));
        self.acp_id.update(cx, |input, cx| input.set_draft(&id, cx));
        self.acp_accent
            .update(cx, |input, cx| input.set_draft("", cx));
        self.acp_origin_row = Some(row);
        self.acp_draft = Some(draft);
        self.acp_label.read(cx).focus(window);
        cx.notify();
    }

    fn open_local_acp_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.acp_remove_candidate.is_some() || self.acp_rename_target.is_some() {
            return;
        }
        let draft = acp_draft::Draft::from_local();
        let known = match &self.provider_screen {
            ProviderScreen::Ready(rows) => rows.as_slice(),
            _ => &[],
        };
        let id = acp_draft::Draft::local_default_id(
            known
                .iter()
                .map(provider_ui::Provider::id)
                .chain(self.saved_acp_ids())
                .map(str::to_owned),
        );
        self.acp_label
            .update(cx, |input, cx| input.set_draft(&draft.agent_name, cx));
        self.acp_id.update(cx, |input, cx| input.set_draft(&id, cx));
        self.acp_accent
            .update(cx, |input, cx| input.set_draft("", cx));
        self.acp_origin_row = None;
        self.acp_draft = Some(draft);
        self.acp_executable.read(cx).focus(window);
        cx.notify();
    }

    fn add_acp_argument(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.acp_arguments.len() >= acp_draft::MAX_ARGUMENTS {
            return;
        }
        let field = cx.new(|cx| composer::Composer::with_placeholder("Literal argument", true, cx));
        let id = self.acp_next_argument;
        self.acp_next_argument += 1;
        field.read(cx).focus(window);
        self.acp_arguments.push((id, field, cx.focus_handle()));
        cx.notify();
    }

    fn remove_acp_argument(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.acp_arguments
            .retain(|(candidate, ..)| *candidate != id);
        self.acp_add_argument_focus.focus(window);
        cx.notify();
    }

    fn cancel_acp_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .acp_draft
            .as_ref()
            .is_some_and(|draft| draft.save_state == acp_draft::SaveState::Saving)
        {
            return;
        }
        self.acp_draft = None;
        self.acp_save_request = self.acp_save_request.wrapping_add(1);
        self.acp_executable
            .update(cx, |input, cx| input.set_pending(false, true, cx));
        self.acp_arguments.clear();
        self.acp_next_argument = 0;
        self.acp_label
            .update(cx, |input, cx| input.set_pending(false, true, cx));
        self.acp_id
            .update(cx, |input, cx| input.set_pending(false, true, cx));
        self.acp_accent
            .update(cx, |input, cx| input.set_pending(false, true, cx));
        match self.acp_origin_row {
            Some(row) => {
                if let Some(focus) = self.registry_row_focus.get(row) {
                    focus.focus(window);
                } else {
                    self.registry_query.read(cx).focus(window);
                }
            }
            None => self.acp_local_focus.focus(window),
        }
        cx.notify();
    }

    fn back_acp_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.acp_draft.as_ref().map(|draft| draft.save_state) {
            Some(acp_draft::SaveState::Saving) => return,
            Some(acp_draft::SaveState::Saved) => {
                self.finish_saved_acp_draft(window, cx);
                return;
            }
            _ => {}
        }
        if let Some(draft) = self.acp_draft.as_mut()
            && draft.step == acp_draft::Step::Review
        {
            draft.back();
            self.acp_label.read(cx).focus(window);
            cx.notify();
        } else {
            self.cancel_acp_draft(window, cx);
        }
    }

    fn review_acp_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.acp_draft.as_mut() else {
            return;
        };
        if draft.step != acp_draft::Step::Identity
            || !self.acp_label.read(cx).can_send()
            || !self.acp_id.read(cx).can_send()
            || !self.acp_accent.read(cx).can_send()
            || (draft.local
                && (!self.acp_executable.read(cx).can_send()
                    || self
                        .acp_arguments
                        .iter()
                        .any(|(_, field, _)| !field.read(cx).can_send())))
        {
            return;
        }
        // Validate against the last provider and scratch draft snapshots;
        // the server still decides collisions when writing.
        let known = match &self.provider_screen {
            ProviderScreen::Ready(entries) => entries.as_slice(),
            _ => &[],
        };
        if draft.review(
            self.acp_label.read(cx).draft(),
            self.acp_id.read(cx).draft(),
            known.iter().map(provider_ui::Provider::id).chain(
                self.acp_saved
                    .as_ref()
                    .and_then(|result| result.as_ref().ok())
                    .into_iter()
                    .flatten()
                    .map(|row| row.instance_id.as_str()),
            ),
            self.acp_accent.read(cx).draft(),
            draft.local.then(|| {
                (
                    self.acp_executable.read(cx).draft(),
                    self.acp_arguments
                        .iter()
                        .map(|(_, field, _)| field.read(cx).draft())
                        .collect(),
                )
            }),
        ) {
            if self.can_save_acp_drafts() {
                self.acp_save_focus.focus(window);
            } else {
                self.acp_back_focus.focus(window);
            }
        }
        cx.notify();
    }

    fn save_acp_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.acp_draft.as_mut() else {
            return;
        };
        if draft.save_state == acp_draft::SaveState::Saved {
            self.finish_saved_acp_draft(window, cx);
            return;
        }
        if draft.save_state == acp_draft::SaveState::Saving {
            return;
        }
        let TestThread::Ready(session, _) = &self.test_thread else {
            return;
        };
        if !session.can_save_acp_drafts() {
            return;
        }
        let payload = match draft.save_payload() {
            Ok(payload) => payload,
            Err(error) => {
                draft.error = Some(error);
                cx.notify();
                return;
            }
        };
        draft.save_state = acp_draft::SaveState::Saving;
        draft.error = None;
        self.acp_save_request = self.acp_save_request.wrapping_add(1);
        let epoch = self.acp_save_request;
        let session = session.clone();
        let request = cx.background_executor().spawn(async move {
            session.save_acp_draft(payload)?;
            Ok(session.list_acp_drafts())
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.acp_save_request != epoch {
                    return;
                }
                let Some(draft) = view
                    .acp_draft
                    .as_mut()
                    .filter(|draft| draft.save_state == acp_draft::SaveState::Saving)
                else {
                    return;
                };
                match result {
                    Ok(saved) => {
                        draft.save_state = acp_draft::SaveState::Saved;
                        view.set_saved_acp_drafts(Some(saved), cx);
                    }
                    Err(error) => {
                        draft.save_state = acp_draft::SaveState::Ready;
                        draft.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_saved_acp_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.acp_origin_row = None;
        self.registry_request = self.registry_request.wrapping_add(1);
        self.registry_screen = RegistryScreen::Closed;
        self.registry_row_focus.clear();
        self.cancel_acp_draft(window, cx);
    }

    fn render_acp_local_fields(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = appearance::current(cx);
        let add = (self.acp_arguments.len() < acp_draft::MAX_ARGUMENTS).then(|| {
            Self::registry_control(
                palette,
                "acp-add-arg",
                "Add argument",
                &self.acp_add_argument_focus,
                window,
            )
            .on_click(cx.listener(|view, _, window, cx| view.add_acp_argument(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if activation_key(event) {
                    view.add_acp_argument(window, cx);
                    cx.stop_propagation();
                }
            }))
        });
        let args =
            self.acp_arguments
                .iter()
                .enumerate()
                .map(|(index, (id, field, focus))| {
                    let id = *id;
                    let remove = Self::registry_control(
                        palette,
                        ("acp-remove-arg", id),
                        "Remove",
                        focus,
                        window,
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.remove_acp_argument(id, window, cx)
                    }))
                    .on_key_down(cx.listener(
                        move |view, event: &KeyDownEvent, window, cx| {
                            if activation_key(event) {
                                view.remove_acp_argument(id, window, cx);
                                cx.stop_propagation();
                            }
                        },
                    ));
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(provider_ui::muted(
                            palette,
                            format!("Argument {}", index + 1),
                        ))
                        .child(div().min_w_0().flex_1().flex().child(field.clone()))
                        .child(remove)
                });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Executable"),
            )
            .child(div().flex().child(self.acp_executable.clone()))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Arguments"),
            )
            .child(provider_ui::muted(
                palette,
                "One literal argument per row, in launch order.",
            ))
            .children(args)
            .children(add)
    }

    fn clear_acp_accent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .acp_draft
            .as_ref()
            .is_some_and(|draft| draft.step == acp_draft::Step::Identity)
            || !self.acp_accent.read(cx).can_send()
        {
            return;
        }
        self.acp_accent
            .update(cx, |input, cx| input.set_draft("", cx));
        self.acp_accent.read(cx).focus(window);
        cx.notify();
    }

    fn acp_accent_swatch(palette: Palette, value: &str) -> Option<gpui::Div> {
        let value = acp_draft::normalize_accent_color(value).ok().flatten()?;
        let color = u32::from_str_radix(value.strip_prefix('#')?, 16).ok()?;
        Some(
            div()
                .size(px(14.))
                .flex_shrink_0()
                .rounded_full()
                .border_1()
                .border_color(rgba(palette.border_rgba))
                .bg(rgb(color)),
        )
    }

    fn render_acp_accent(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = appearance::current(cx);
        let value = self.acp_accent.read(cx).draft();
        let swatch = Self::acp_accent_swatch(palette, value);
        let clear = (!value.is_empty()).then(|| {
            Self::registry_control(
                palette,
                "acp-draft-clear-accent",
                "Clear color",
                &self.acp_clear_accent_focus,
                window,
            )
            .flex_shrink_0()
            .on_click(cx.listener(|view, _, window, cx| view.clear_acp_accent(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if activation_key(event) {
                    view.clear_acp_accent(window, cx);
                    cx.stop_propagation();
                }
            }))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Accent color"),
            )
            .child(provider_ui::muted(
                palette,
                "Optional. Enter a six-digit hex color for this draft.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(swatch)
                    .child(self.acp_accent.clone())
                    .children(clear),
            )
    }

    fn render_acp_draft(
        &self,
        draft: &acp_draft::Draft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let palette = appearance::current(cx);
        let review = draft.step == acp_draft::Step::Review;
        let can_save = self.can_save_acp_drafts();
        let saving = draft.save_state == acp_draft::SaveState::Saving;
        let saved = draft.save_state == acp_draft::SaveState::Saved;
        let back = Self::registry_control(
            palette,
            "acp-draft-back",
            if saved {
                "‹ Back to Providers"
            } else if review {
                "‹ Back"
            } else if draft.local {
                "‹ Back to Providers"
            } else {
                "‹ Back to ACP Registry"
            },
            &self.acp_back_focus,
            window,
        )
        .on_click(cx.listener(|view, _, window, cx| view.back_acp_draft(window, cx)))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if activation_key(event) {
                view.back_acp_draft(window, cx);
                cx.stop_propagation();
            }
        }));
        let cancel = Self::registry_control(
            palette,
            "acp-draft-cancel",
            "Cancel",
            &self.acp_cancel_focus,
            window,
        )
        .on_click(cx.listener(|view, _, window, cx| view.cancel_acp_draft(window, cx)))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if activation_key(event) {
                view.cancel_acp_draft(window, cx);
                cx.stop_propagation();
            }
        }));
        let next = (!review).then(|| {
            Self::registry_control(
                palette,
                "acp-draft-review",
                "Next",
                &self.acp_next_focus,
                window,
            )
            .bg(rgb(palette.composer_surface))
            .on_click(cx.listener(|view, _, window, cx| view.review_acp_draft(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if activation_key(event) {
                    view.review_acp_draft(window, cx);
                    cx.stop_propagation();
                }
            }))
        });
        let save = (review && can_save).then(|| {
            if saving {
                div()
                    .id("acp-draft-save")
                    .track_focus(&self.acp_save_focus)
                    .px_2()
                    .py_1()
                    .child(provider_ui::muted(palette, "Saving draft…"))
                    .into_any_element()
            } else {
                Self::registry_control(
                    palette,
                    "acp-draft-save",
                    if saved { "Done" } else { "Save draft" },
                    &self.acp_save_focus,
                    window,
                )
                .bg(rgb(palette.composer_surface))
                .on_click(cx.listener(|view, _, window, cx| view.save_acp_draft(window, cx)))
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if activation_key(event) {
                        view.save_acp_draft(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .into_any_element()
            }
        });
        let fields = match &draft.identity {
            Some(identity) => provider_ui::group(palette)
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Review draft"),
                )
                .child(provider_ui::muted(palette, format!(
                    "Label: {}",
                    if identity.label.is_empty() {
                        "(default)"
                    } else {
                        &identity.label
                    }
                )))
                .children(
                    draft
                        .command
                        .as_ref()
                        .map(|command| provider_ui::review_local_command(palette, command)),
                )
                .child(provider_ui::muted(palette, format!("Instance ID: {}", identity.id)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .children(
                            identity
                                .accent_color
                                .as_deref()
                                .and_then(|value| Self::acp_accent_swatch(palette, value)),
                        )
                        .child(provider_ui::muted(
                            palette,
                            format!("Accent color: {}", identity.accent_color.as_deref().unwrap_or("None")),
                        )),
                )
                .child(provider_ui::muted(palette, if saved {
                    "Draft saved. It is disabled and will be cleared when the test server exits."
                } else if can_save {
                    "Save keeps a disabled test draft. It will not install or launch an agent."
                } else {
                    "Saving is unavailable. Back edits this draft and Cancel discards it."
                }))
                .children(
                    draft
                        .error
                        .map(|error| div().text_sm().text_color(rgb(palette.error)).child(error)),
                ),
            None => provider_ui::group(palette)
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Label"),
                )
                .child(provider_ui::muted(palette, "Shown in the provider list."))
                .child(div().flex().child(self.acp_label.clone()))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Instance ID"),
                )
                .child(provider_ui::muted(palette, "Letters, digits, '-', or '_'."))
                .child(div().flex().child(self.acp_id.clone()))
                .child(self.render_acp_accent(window, cx))
                .children(
                    draft
                        .local
                        .then(|| self.render_acp_local_fields(window, cx)),
                )
                .children(
                    draft
                        .error
                        .map(|error| div().text_sm().text_color(rgb(palette.error)).child(error)),
                ),
        };
        div()
            .size_full()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !event.is_held && event.keystroke.key == "escape" {
                    view.back_acp_draft(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .h(px(LAYOUT.topbar_height))
                    .border_b_1()
                    .border_color(rgba(palette.border_rgba))
                    .child(back)
                    .child(provider_ui::muted(
                        palette,
                        if draft.local {
                            "Settings / Providers / Local ACP"
                        } else {
                            "Settings / Providers / ACP Registry"
                        },
                    )),
            )
            .child(
                div()
                    .id("acp-draft-scroll")
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .p(px(24.))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Add provider"),
                    )
                    .child(provider_ui::muted(
                        palette,
                        if can_save {
                            "Temporary test drafts only. Do not enter credentials or secrets."
                        } else {
                            "Draft preview only. Saving, installation, and sign-in are unavailable."
                        },
                    ))
                    .child(
                        provider_ui::group(palette)
                            .p_4()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(draft.agent_name.clone()),
                            )
                            .child(provider_ui::muted(
                                palette,
                                if draft.local {
                                    "Custom local ACP command".to_owned()
                                } else {
                                    format!(
                                        "Registry agent · {} · {}",
                                        draft.agent_id, draft.version
                                    )
                                },
                            )),
                    )
                    .child(fields)
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .children((!saving && !saved).then_some(cancel))
                            .children(next)
                            .children(save),
                    ),
            )
    }

    fn render_registry(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = appearance::current(cx);
        let back = Self::registry_control(
            palette,
            "registry-back",
            "‹ Back to Providers",
            &self.registry_back_focus,
            window,
        )
        .on_click(cx.listener(|view, _, window, cx| view.close_registry(window, cx)))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if activation_key(event) {
                view.close_registry(window, cx);
                cx.stop_propagation();
            }
        }));
        let pending = matches!(self.registry_screen, RegistryScreen::Loading);
        let search = Self::registry_control(
            palette,
            "registry-search",
            if pending { "Searching…" } else { "Search" },
            &self.registry_search_focus,
            window,
        )
        .bg(rgb(palette.composer_surface))
        .on_click(cx.listener(|view, _, _, cx| view.search_registry(cx)))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
            if activation_key(event) {
                view.search_registry(cx);
                cx.stop_propagation();
            }
        }));
        let body = match &self.registry_screen {
            RegistryScreen::Closed => div(),
            RegistryScreen::Loading => provider_ui::group(palette).p_5().child(provider_ui::muted(palette, "Searching the local test registry…")),
            RegistryScreen::Disabled => provider_ui::group(palette).p_5()
                .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child("Registry fixture disabled"))
                .child(provider_ui::muted(palette, "This server is not exposing a test catalog. No external registry was contacted.")),
            RegistryScreen::Unavailable(error) => provider_ui::group(palette).p_5().child(provider_ui::muted(palette, *error)),
            RegistryScreen::Ready(rows) if rows.is_empty() => provider_ui::group(palette).p_5()
                .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child("No matching test agents"))
                .child(provider_ui::muted(palette, "Try a broader search, or leave it blank to browse.")),
            RegistryScreen::Ready(rows) => provider_ui::group(palette).children(rows.iter().zip(&self.registry_row_focus).enumerate().map(|(i, (row, focus))| {
                let open = Self::registry_control(palette, ("configure-acp-draft", i), "Configure draft", focus, window)
                    .on_click(cx.listener(move |view, _, window, cx| view.open_acp_draft(i, window, cx)))
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                        if activation_key(event) {
                            view.open_acp_draft(i, window, cx);
                            cx.stop_propagation();
                        }
                    }));
                div().px_4().py_3().border_b_1().border_color(rgba(palette.border_rgba))
                    .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(row.name.clone()))
                    .child(provider_ui::muted(palette, format!("{} · {}", row.id, row.version)))
                    .child(provider_ui::muted(palette, row.description.clone()))
                    .child(div().flex().justify_end().child(open))
            })),
        };
        div().size_full().bg(rgb(palette.canvas)).text_color(rgb(palette.foreground)).flex().flex_col()
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !event.is_held && event.keystroke.key == "escape" {
                    view.close_registry(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(div().flex().items_center().gap_3().px_3().h(px(LAYOUT.topbar_height))
                .border_b_1().border_color(rgba(palette.border_rgba)).child(back)
                .child(provider_ui::muted(palette, "Settings / Providers / ACP Registry")))
            .child(div().id("registry-scroll").overflow_y_scroll().flex_1().min_h_0()
                .p(px(24.)).flex().flex_col().gap_4()
                .child(div().text_xl().font_weight(gpui::FontWeight::SEMIBOLD).child("ACP Registry"))
                .child(provider_ui::muted(palette, "Local test entries only. There are no install or account actions and no external network requests."))
                .child(div().flex().items_center().gap_2().child(self.registry_query.clone()).child(search))
                .child(body))
    }

    fn render_providers(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = appearance::current(cx);
        // Mirrors the original Providers section: permission banner above a
        // responsive list/detail group. Configuration controls are deliberately absent.
        let split = window.viewport_size().width >= px(768.);
        let back = div()
            .id("providers-back")
            .track_focus(&self.back_focus)
            .tab_stop(true)
            .px_2()
            .py_1()
            .text_sm()
            .rounded_md()
            .border_1()
            .border_color(if self.back_focus.is_focused(window) {
                rgb(palette.action)
            } else {
                rgba(0)
            })
            .cursor_pointer()
            .child("‹ Back to chat")
            .on_click(cx.listener(|view, _, window, cx| view.close_providers(window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if activation_key(event) {
                    view.close_providers(window, cx);
                    cx.stop_propagation();
                }
            }));
        let registry = Self::registry_control(
            palette,
            "browse-test-registry",
            "Browse ACP Registry",
            &self.registry_link_focus,
            window,
        )
        .on_click(cx.listener(|view, _, window, cx| view.open_registry(window, cx)))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if activation_key(event) {
                view.open_registry(window, cx);
                cx.stop_propagation();
            }
        }));
        let local = Self::registry_control(
            palette,
            "configure-local-acp",
            "Configure local ACP",
            &self.acp_local_focus,
            window,
        )
        .on_click(cx.listener(|view, _, window, cx| view.open_local_acp_draft(window, cx)))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if activation_key(event) {
                view.open_local_acp_draft(window, cx);
                cx.stop_propagation();
            }
        }));
        let body =
            match &self.provider_screen {
                ProviderScreen::Loading => provider_ui::group(palette)
                    .p_6()
                    .child(provider_ui::muted(palette, "Loading provider metadata…")),
                ProviderScreen::Unavailable(error) => provider_ui::group(palette)
                    .p_6()
                    .child(provider_ui::muted(palette, *error)),
                ProviderScreen::Closed => div(),
                ProviderScreen::Ready(entries) => {
                    let group = provider_ui::group(palette).flex();
                    let group = if split { group } else { group.flex_col() };
                    let rows = div()
                        .bg(rgb(palette.composer_surface))
                        .flex_shrink_0()
                        .border_color(rgba(palette.border_rgba));
                    let rows = if split {
                        rows.w(px(272.)).border_r_1()
                    } else {
                        rows.border_b_1()
                    };
                    let list = rows.children(
                        entries
                            .iter()
                            .zip(&self.provider_row_focus)
                            .enumerate()
                            .map(|(i, (entry, focus))| {
                                let selected = self.provider_selected == i;
                                div()
                                    .id(("provider-row", i))
                                    .track_focus(focus)
                                    .tab_stop(true)
                                    .px_3()
                                    .py_2()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(if focus.is_focused(window) {
                                        rgb(palette.action)
                                    } else {
                                        rgba(0)
                                    })
                                    .bg(rgb(if selected {
                                        palette.sidebar_active
                                    } else {
                                        palette.composer_surface
                                    }))
                                    .child(div().text_sm().child(entry.name().to_owned()))
                                    .child(provider_ui::muted(palette, entry.state_label()))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.provider_selected = i;
                                        cx.notify();
                                    }))
                                    .on_key_down(cx.listener(
                                        move |view, event: &KeyDownEvent, _, cx| {
                                            if activation_key(event) {
                                                view.provider_selected = i;
                                                cx.stop_propagation();
                                                cx.notify();
                                            }
                                        },
                                    ))
                            }),
                    );
                    group.children((!entries.is_empty()).then_some(list)).child(
                        provider_ui::detail(palette, entries.get(self.provider_selected)),
                    )
                }
            };
        div().size_full().bg(rgb(palette.canvas)).text_color(rgb(palette.foreground))
            .flex().flex_col()
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !event.is_held && event.keystroke.key == "escape" {
                    view.close_providers(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(div().flex().items_center().gap_3().px_3().h(px(LAYOUT.topbar_height))
                .border_b_1().border_color(rgba(palette.border_rgba)).child(back)
                .child(provider_ui::muted(palette, "Settings / Providers")))
            .child(div().id("provider-settings-scroll").overflow_y_scroll().flex_1().min_h_0()
                .p(px(24.)).flex().flex_col().gap_4()
                .child(div().text_xl().font_weight(gpui::FontWeight::SEMIBOLD).child("Providers"))
                .child(provider_ui::group(palette).p_4()
                    .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child("Limited permissions"))
                    .child(provider_ui::muted(palette, if self.can_save_acp_drafts() {
                        "Temporary test draft storage is enabled. Real provider settings are not changed."
                    } else {
                        "This Rust preview can display local provider metadata but cannot change settings."
                    })))
                .child(div().flex().flex_wrap().gap_2().child(registry).child(local))
                .child(body)
                .children(self.acp_remove_error.map(|error| div().text_color(rgb(palette.error)).child(error)))
                .children(self.acp_rename_error.map(|error| div().text_color(rgb(palette.error)).child(error)))
                .children(self.acp_saved.as_ref().map(|saved| {
                    provider_ui::saved_acp_drafts(palette, saved, |row| self.render_acp_draft_actions(row, window, cx))
                })))
    }

    fn refresh_sidebar(&mut self, cx: &mut Context<Self>) {
        let TestThread::Ready(session, _) = &self.test_thread else {
            return;
        };
        let session = session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.sidebar() });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                // Avoid discarding a working sidebar on a transient refresh failure.
                if result.is_ok() || !matches!(view.sidebar, Some(Ok(_))) {
                    view.sidebar = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.test_thread, TestThread::Ready(_, _))
            || self.quick_switch_open
            || self.acp_draft.is_some()
            || !matches!(self.registry_screen, RegistryScreen::Closed)
            || !matches!(self.provider_screen, ProviderScreen::Closed)
            || self.composer.read(cx).is_composing()
            || self.thread_find_input.read(cx).is_composing()
        {
            return false;
        }
        if self.sidebar_visible && self.sidebar_focus.contains_focused(window, cx) {
            self.sidebar_toggle_focus.focus(window);
        }
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
        true
    }

    fn render_sidebar_toggle(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = appearance::current(cx);
        #[cfg(target_os = "macos")]
        const SHORTCUT: &str = "⌘B";
        #[cfg(not(target_os = "macos"))]
        const SHORTCUT: &str = "Ctrl+B";
        Self::registry_control(
            palette,
            "native-sidebar-toggle",
            if self.sidebar_visible {
                "Hide sidebar"
            } else {
                "Show sidebar"
            },
            &self.sidebar_toggle_focus,
            window,
        )
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(SHORTCUT),
        )
        .on_click(cx.listener(|view, _, window, cx| {
            view.toggle_sidebar(window, cx);
        }))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if activation_key(event) && view.toggle_sidebar(window, cx) {
                cx.stop_propagation();
            }
        }))
        .into_any_element()
    }

    fn render_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let palette = appearance::current(cx);
        let width = Self::sidebar_width(f32::from(window.viewport_size().width));
        let root = div()
            .track_focus(&self.sidebar_focus)
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(palette.sidebar))
            .text_color(rgb(palette.sidebar_foreground))
            .border_r_1()
            .border_color(rgba(palette.border_rgba))
            .px(px(LAYOUT.sidebar_inset))
            .py_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(rgb(palette.sidebar_muted))
                    .child("Projects"),
            );
        let root = root
            .child(self.provider_link(window, cx))
            .child(appearance::selector(cx, window, &self.appearance_focus));
        let Some(result) = &self.sidebar else {
            return root.child(div().text_xs().child("Loading projects…"));
        };
        let data = match result {
            Ok(data) => data,
            Err(error) => {
                return root.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.sidebar_muted))
                        .child(*error),
                );
            }
        };
        let expanded = self.project_expanded;
        let project_outline = if self.project_focus.is_focused(window) {
            rgb(palette.action)
        } else {
            rgba(0)
        };
        let project = div()
            .id("fixture-project")
            .track_focus(&self.project_focus)
            .tab_stop(true)
            .flex()
            .items_center()
            .w_full()
            .gap_2()
            .px(px(LAYOUT.sidebar_row_inset))
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(project_outline)
            .cursor_pointer()
            .text_sm()
            .child(if expanded { "▾" } else { "▸" })
            .child(div().min_w_0().truncate().child(data.project_title.clone()))
            .on_click(cx.listener(|view, _, _, cx| {
                view.project_expanded = !view.project_expanded;
                cx.notify();
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if activation_key(event) {
                    view.project_expanded = !view.project_expanded;
                    cx.stop_propagation();
                    cx.notify();
                }
            }));
        let thread = data.thread_title.clone().filter(|_| expanded).map(|title| {
            let active_outline = if self.sidebar_thread_focus.is_focused(window) {
                rgb(palette.action)
            } else {
                rgba(0)
            };
            div()
                .id("fixture-thread")
                .track_focus(&self.sidebar_thread_focus)
                .tab_stop(true)
                .ml_2()
                .min_w_0()
                .px(px(LAYOUT.sidebar_row_inset))
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(active_outline)
                .bg(rgb(palette.sidebar_active))
                .cursor_pointer()
                .text_sm()
                .truncate()
                .child(title)
                // There is exactly one verified fixture thread. Selecting it
                // moves keyboard focus to the existing chat rather than re-login.
                .on_click(cx.listener(|view, _, window, _| view.transcript_focus.focus(window)))
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if activation_key(event) {
                        view.transcript_focus.focus(window);
                        cx.stop_propagation();
                    }
                }))
        });
        let empty = data.thread_title.is_none() && expanded;
        root.child(project)
            .children(thread)
            .children(empty.then(|| {
                div()
                    .px_2()
                    .text_xs()
                    .text_color(rgb(palette.sidebar_muted))
                    .child("No active test thread")
            }))
    }

    fn open_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.test_thread, TestThread::Ready(_, _))
            || self.quick_switch_open
            || self.files_open
            || self.acp_draft.is_some()
            || !matches!(self.registry_screen, RegistryScreen::Closed)
            || !matches!(self.provider_screen, ProviderScreen::Closed)
            || self.composer.read(cx).is_composing()
            || self.thread_find_input.read(cx).is_composing()
        {
            return false;
        }
        if !self.thread_find_open {
            self.thread_find_return_focus = window.focused(cx);
            self.thread_find_open = true;
        }
        self.thread_find_input
            .update(cx, |input, cx| input.select_for_find(cx));
        self.thread_find_input.read(cx).focus(window);
        cx.notify();
        true
    }

    fn render_thread_find_toggle(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let palette = appearance::current(cx);
        Self::registry_control(
            palette,
            "open-native-thread-find",
            "Find",
            &self.thread_find_open_focus,
            window,
        )
        .flex_shrink_0()
        .bg(rgb(palette.composer_surface))
        .on_click(cx.listener(|view, _, window, cx| {
            view.open_thread_find(window, cx);
        }))
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if activation_key(event)
                && event.keystroke.modifiers.number_of_modifiers() == 0
                && view.open_thread_find(window, cx)
            {
                cx.stop_propagation();
            }
        }))
        .into_any_element()
    }

    fn close_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.thread_find_open || self.thread_find_input.read(cx).is_composing() {
            return;
        }
        self.thread_find_open = false;
        self.thread_find = thread_find::State::default();
        self.thread_find_input
            .update(cx, |input, cx| input.set_draft("", cx));
        self.thread_find_return_focus
            .take()
            .unwrap_or_else(|| self.transcript_focus.clone())
            .focus(window);
        cx.notify();
    }

    fn step_thread_find(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.thread_find_open
            && !self.thread_find_input.read(cx).is_composing()
            && self.thread_find.step(backwards)
        {
            self.reveal_find_hit();
            cx.notify();
        }
    }

    fn update_thread_find(&mut self, cx: &Context<Self>) {
        if !self.thread_find_open || self.thread_find_input.read(cx).is_composing() {
            return;
        }
        let TestThread::Ready(_, transcript) = &self.test_thread else {
            return;
        };
        let query = self.thread_find_input.read(cx).draft();
        let rows = transcript
            .messages
            .iter()
            .map(|message| (message.id(), message.text.as_str()));
        if self.thread_find.refresh(query, rows) {
            self.reveal_find_hit();
        }
    }

    fn expand_find_history(&mut self, cx: &mut Context<Self>) {
        let TestThread::Ready(session, transcript) = &self.test_thread else {
            return;
        };
        let Some(cursor) = transcript.history_cursor.clone() else {
            return;
        };
        if !self.thread_find_open
            || self.history_pending
            || self.thread_find_input.read(cx).is_composing()
        {
            return;
        }
        self.history_pending = true;
        self.thread_find_history_pending = true;
        self.thread_find_history_error = None;
        self.history_error = None;
        let session = session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.load_all_older(&cursor) });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                view.history_pending = false;
                view.thread_find_history_pending = false;
                if let TestThread::Ready(_, transcript) = &mut view.test_thread {
                    match result {
                        Ok(batch) => {
                            if transcript.prepend_history_batch(batch) {
                                view.thread_find_history_expanded = true;
                            } else {
                                view.thread_find_history_error =
                                    Some("The loaded history changed. Try including older messages again.");
                            }
                        }
                        Err(error) => view.thread_find_history_error = Some(error),
                    }
                }
                view.update_thread_find(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn find_history_state(&self) -> thread_find_ui::HistoryState {
        use thread_find_ui::HistoryState;
        if self.thread_find_history_pending {
            return HistoryState::Loading;
        }
        if let TestThread::Ready(_, transcript) = &self.test_thread {
            if transcript.history_cursor.is_some() {
                if self.history_pending {
                    return HistoryState::Loading;
                }
                if let Some(error) = self.thread_find_history_error {
                    return HistoryState::Failed(error);
                }
                return HistoryState::Available;
            }
            if self.thread_find_history_expanded {
                return HistoryState::Complete;
            }
        }
        HistoryState::Loaded
    }

    fn reveal_find_hit(&self) {
        if let Some(hit) = self.thread_find.current() {
            // The status note is the first child of the scroll handle.
            self.transcript_scroll.scroll_to_item(hit.row_index + 1);
        }
    }

    fn scroll_thread_to_end(&self) {
        if !self.thread_find_open {
            self.transcript_scroll.scroll_to_bottom();
        }
    }

    fn quick_switch_thread_title(&self) -> Option<&str> {
        match &self.test_thread {
            TestThread::Ready(_, transcript) => Some(&transcript.title),
            _ => None,
        }
    }

    fn open_quick_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.quick_switch_open
            || self.quick_switch_thread_title().is_none()
            || self.acp_draft.is_some()
            || self.acp_remove_candidate.is_some()
            || self.acp_remove_pending
            || self.acp_rename_target.is_some()
            || !matches!(self.registry_screen, RegistryScreen::Closed)
            || self.composer.read(cx).is_composing()
        {
            return false;
        }
        self.quick_switch_return_focus = window.focused(cx);
        self.quick_switch_open = true;
        self.quick_switch.reset();
        self.quick_switch_query
            .update(cx, |query, cx| query.set_draft("", cx));
        self.quick_switch_query.read(cx).focus(window);
        cx.notify();
        true
    }

    fn close_quick_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_switch_open = false;
        self.quick_switch.reset();
        if let Some(focus) = self.quick_switch_return_focus.take() {
            focus.focus(window);
        } else {
            window.blur();
        }
        cx.notify();
    }

    fn choose_quick_switch(
        &mut self,
        requested: Option<quick_switch::Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quick_switch_open || !self.quick_switch_query.read(cx).can_send() {
            return;
        }
        let query = self.quick_switch_query.read(cx).draft();
        let title = self.quick_switch_thread_title();
        let selected = match requested {
            Some(item) => quick_switch::State::matching(query, title)
                .contains(&item)
                .then_some(item),
            None => self.quick_switch.selection(query, title),
        };
        let Some(selected) = selected else {
            return;
        };
        self.close_quick_switch(window, cx);
        match selected {
            quick_switch::Item::Thread => {
                self.close_files_panel(window, cx);
                if !matches!(self.provider_screen, ProviderScreen::Closed) {
                    self.close_providers(window, cx);
                }
                self.project_expanded = true;
                self.transcript_focus.focus(window);
                cx.notify();
            }
            quick_switch::Item::Providers => {
                if matches!(self.provider_screen, ProviderScreen::Closed) {
                    self.open_providers(window, cx);
                } else {
                    self.back_focus.focus(window);
                }
            }
        }
    }

    fn quick_switch_shell(&self, body: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .size_full()
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let modifiers = event.keystroke.modifiers;
                let toggle = !event.is_held && quick_switch_chord(&event.keystroke);
                if !view.quick_switch_open {
                    return;
                }
                if view.quick_switch_query.read(cx).is_composing() {
                    // Leave candidate navigation and cancellation to the IME.
                    return;
                }
                if toggle || (key == "escape" && !event.is_held && !modifiers.modified()) {
                    view.close_quick_switch(window, cx);
                    cx.stop_propagation();
                } else if !modifiers.modified() && matches!(key, "up" | "down") {
                    let direction = if key == "up" {
                        quick_switch::Direction::Up
                    } else {
                        quick_switch::Direction::Down
                    };
                    let title = view.quick_switch_thread_title().map(str::to_owned);
                    let query = view.quick_switch_query.read(cx).draft();
                    view.quick_switch
                        .move_selection(query, title.as_deref(), direction);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(body)
    }

    fn render_quick_switch(&self, cx: &mut Context<Self>) -> gpui::Div {
        let palette = appearance::current(cx);
        let query = self.quick_switch_query.read(cx).draft();
        let title = self.quick_switch_thread_title();
        let matches = quick_switch::State::matching(query, title);
        let selected = self.quick_switch.selection(query, title);
        let empty = matches.is_empty();
        let results = matches.into_iter().enumerate().map(|(index, item)| {
            let chosen = Some(item) == selected;
            div()
                .id(("quick-switch-result", index))
                .px_3()
                .py_2()
                .rounded_md()
                .cursor_pointer()
                .text_color(rgb(if chosen {
                    palette.action_foreground
                } else {
                    palette.foreground
                }))
                .bg(rgb(if chosen {
                    palette.action
                } else {
                    palette.composer_surface
                }))
                .child(item.label(title).to_owned())
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose_quick_switch(Some(item), window, cx);
                }))
        });
        // Render only the picker while open. Hidden chat controls never
        // receive Tab, mouse, or keyboard actions during this switch.
        div()
            .size_full()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .flex()
            .justify_center()
            .items_start()
            .pt_12()
            .px_4()
            .child(
                div()
                    .w_full()
                    .max_w(px(520.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_lg()
                    .p_4()
                    .border_1()
                    .border_color(rgba(palette.border_rgba))
                    .bg(rgb(palette.sidebar))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Quick Switch"),
                    )
                    .child(self.quick_switch_query.clone())
                    .children(results)
                    .children(
                        empty.then(|| provider_ui::muted(palette, "No matching destinations.")),
                    )
                    .child(provider_ui::muted(
                        palette,
                        "↑ ↓ Select   Enter Open   Esc Close",
                    )),
            )
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.connection = Connection::Connecting;
        cx.notify();
        let server = self.server;
        let probe = cx
            .background_executor()
            .spawn(async move { read_environment(server) });
        cx.spawn(async move |view, cx| {
            let connection = match probe.await {
                Ok(descriptor) => Connection::Online(descriptor),
                Err(error) => {
                    eprintln!("Environment check failed: {error}");
                    Connection::Offline
                }
            };
            let _ = view.update(cx, |view, cx| {
                view.connection = connection;
                cx.notify();
            });
        })
        .detach();
    }
}

fn thread_find_chord(keystroke: &gpui::Keystroke) -> bool {
    keystroke.key == "f"
        && keystroke.modifiers.secondary()
        && keystroke.modifiers.number_of_modifiers() == 1
}

fn quick_switch_chord(keystroke: &gpui::Keystroke) -> bool {
    keystroke.key == "k"
        && keystroke.modifiers.secondary()
        && keystroke.modifiers.number_of_modifiers() == 1
}

fn sidebar_toggle_chord(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.key == "b"
        && event.keystroke.modifiers.secondary()
        && event.keystroke.modifiers.number_of_modifiers() == 1
}

fn activation_key(event: &KeyDownEvent) -> bool {
    !event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space")
}

const GENERATED_PROJECT_COMPOSER_LABEL: &str = "T3 generated project composer";
const WIRE_PROJECT_COMPOSER_LABEL: &str = "T3 ACP wire project composer";
const WIRE_TWO_PROJECT_COMPOSER_LABEL: &str = "T3 ACP wire two-turn project composer";
const WIRE_PLAN_PROJECT_COMPOSER_LABEL: &str = "T3 ACP wire plan project composer";
const WIRE_STREAM_PROJECT_COMPOSER_LABEL: &str = "T3 ACP wire streaming project composer";

fn project_wire_mode(
    isolated: bool,
    label: Option<&str>,
) -> Result<project_app::WirePreview, &'static str> {
    use project_app::WirePreview;
    if !isolated {
        return Ok(WirePreview::None);
    }
    match label {
        Some(GENERATED_PROJECT_COMPOSER_LABEL) => Ok(WirePreview::None),
        Some(WIRE_PROJECT_COMPOSER_LABEL) => Ok(WirePreview::OneTurn),
        Some(
            WIRE_TWO_PROJECT_COMPOSER_LABEL
            | WIRE_STREAM_PROJECT_COMPOSER_LABEL
            | WIRE_PLAN_PROJECT_COMPOSER_LABEL,
        ) => Ok(WirePreview::TwoTurn),
        _ => Err("The isolated project composer did not identify a recognized launch mode."),
    }
}

fn combined_native_launch_allowed(
    args: &Args,
    command: &clap::Command,
    matches: &clap::ArgMatches,
) -> bool {
    args.native_projects != args.check_native_project_wire_two_approved_files
        && args
            .approved_files_server
            .is_some_and(|files| files != args.server)
        && matches.value_source("server") == Some(ValueSource::CommandLine)
        && command.get_arguments().all(|argument| {
            let id = argument.get_id().as_str();
            matches!(
                id,
                "private_native_wire_two_approved_files"
                    | "check_native_project_wire_two_approved_files"
                    | "native_projects"
                    | "server"
                    | "approved_files_server"
                    | "appearance"
            ) || matches.value_source(id) != Some(ValueSource::CommandLine)
        })
}

fn combined_wire_two_scope(
    generated: bool,
    editable: bool,
    drafts: bool,
    label: Option<&str>,
) -> bool {
    generated && !editable && !drafts && label == Some(WIRE_TWO_PROJECT_COMPOSER_LABEL)
}

fn read_environment(server: SocketAddr) -> Result<EnvironmentDescriptor, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    agent
        .get(&format!("http://{server}{ENVIRONMENT_PATH}"))
        .call()?
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_json()
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        if self.quick_switch_open {
            let content = self.render_quick_switch(cx);
            return self.quick_switch_shell(content, cx);
        }
        if let Some(draft) = &self.acp_draft {
            return self.render_acp_draft(draft, window, cx);
        }
        if !matches!(self.registry_screen, RegistryScreen::Closed) {
            return self.render_registry(window, cx);
        }
        if !matches!(self.provider_screen, ProviderScreen::Closed) {
            let content = self.render_providers(window, cx);
            return self.quick_switch_shell(content, cx);
        }
        let wide = window.viewport_size().width >= px(LAYOUT.wide_breakpoint);
        let lane_gutter = if wide {
            LAYOUT.lane_gutter_wide
        } else {
            LAYOUT.lane_gutter
        };
        let header_gutter = if wide {
            LAYOUT.header_gutter_wide
        } else {
            LAYOUT.header_gutter
        };
        let fixture_title = match &self.test_thread {
            TestThread::Ready(_, thread) => Some(thread.title.clone()),
            _ => None,
        };
        let (status, color, detail) = match &self.connection {
            Connection::Connecting => (
                "Checking server",
                palette.warning,
                "Connecting to the loopback server.".into(),
            ),
            Connection::Online(env) => (
                "Server reachable",
                palette.positive,
                format!(
                    "{} · {} / {} · {}",
                    env.label, env.platform.os, env.platform.arch, env.server_version
                ),
            ),
            Connection::Offline => (
                "Server unavailable",
                palette.error,
                "Start t3-native-server, then try again.".into(),
            ),
        };
        self.sync_transcript_copy_focus(cx);
        self.update_thread_find(cx);
        let find_bar = self.thread_find_open.then(|| {
            thread_find_ui::bar(
                self.thread_find_input.clone(),
                self.thread_find.label(),
                self.thread_find.has_matches(),
                self.find_history_state(),
                &self.thread_find_controls,
                window,
                cx,
            )
        });
        let thread_panel = match &self.test_thread {
            TestThread::Disabled => div()
                .child("Connection preview only. Agent sessions are not wired up.")
                .into_any_element(),
            TestThread::Loading => div().child("Loading test transcript…").into_any_element(),
            TestThread::Unavailable(error) => div().child(*error).into_any_element(),
            TestThread::Ready(session, thread) => div()
                .id("synthetic-thread")
                .track_focus(&self.transcript_focus)
                .tab_stop(true)
                .overflow_y_scroll()
                .track_scroll(&self.transcript_scroll)
                .flex_1()
                .min_h_0()
                .px(px(lane_gutter))
                .flex().flex_col().gap_3().py_3()
                .child(
                    div().w_full().max_w(px(LAYOUT.lane_max)).mx_auto()
                    .text_xs().text_color(rgb(palette.muted)).child(
                            if self.acp_chat && self.acp_chat_enabled {
                                "Synthetic ACP chat. Completed test replies are saved; stopped replies are temporary."
                            } else if self.acp_chat {
                                "Synthetic ACP chat is unavailable. Enable the test mode on the server; no fallback is used."
                            } else if session.can_send() {
                                "Synthetic chat. Test replies only, no provider is running."
                            } else {
                                "Read-only synthetic transcript. No provider is running."
                            },
                        )
                )
                .children(thread.messages.iter().cloned().map(|message| {
                            let user = message.author == "You";
                            let find_active = self.thread_find_open && self.thread_find.current()
                                .is_some_and(|hit| hit.message_id == message.id());
                            let copy = self.render_transcript_copy(&message, window, cx);
                            let message_body = div()
                                .min_w_0()
                                .max_w_full()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(palette.muted))
                                        .child(message.author),
                                )
                                .child(if user {
                                    div().child(message.text).into_any_element()
                                } else {
                                    transcript_markup::render(&message.text, palette)
                                })
                                .children(copy.map(|button| div().flex().pt_1().child(button)));
                            let row = div().flex().w_full().flex_shrink_0().max_w(px(LAYOUT.lane_max)).mx_auto()
                                .rounded_lg().border_1().border_color(if find_active {
                                    rgb(palette.action)
                                } else {
                                    rgba(0)
                                });
                            if user {
                                row.justify_end().child(
                                    message_body
                                        .max_w(gpui::relative(0.8))
                                        .rounded_lg()
                                        .px_3()
                                        .py_2()
                                        .bg(rgb(palette.user_message)),
                                )
                            } else {
                                row.child(message_body.py_2())
                            }
                        }))
                .children(self.acp_chat.then(|| {
                    fixture_acp_ui::turn(palette, self.acp_turn.as_ref(), thread, self.sending)
                        .map(|turn| div().w_full().flex_shrink_0().max_w(px(LAYOUT.lane_max)).mx_auto().child(turn))
                }).flatten())
                .into_any_element(),
        };
        let live_panel = matches!(self.test_thread, TestThread::Ready(_, _)).then(|| {
            let (label, color) = match self.live_status {
                LiveStatus::Connecting => ("Connecting live updates…", palette.warning),
                LiveStatus::Connected => ("Live updates connected", palette.positive),
                LiveStatus::Reconnecting => {
                    ("Live updates disconnected. Reconnecting…", palette.warning)
                }
                LiveStatus::Disconnected => (
                    "Live updates disconnected. A server restart needs a fresh bootstrap.",
                    palette.error,
                ),
            };
            div()
                .text_xs()
                .text_color(rgb(color))
                .child(label)
                .children((self.live_status == LiveStatus::Disconnected).then(|| {
                    div()
                        .id("reconnect-live")
                        .cursor_pointer()
                        .text_color(rgb(palette.foreground))
                        .on_click(cx.listener(|view, _, _, cx| view.start_live(cx)))
                        .child("Reconnect live updates")
                }))
        });
        let history_panel = match &self.test_thread {
            TestThread::Ready(_, transcript) if transcript.history_cursor.is_some() => Some(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .child(
                        div()
                            .id("load-older-messages")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(palette.composer_surface))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| view.load_older(cx)))
                            .child(if self.history_pending {
                                "Loading older messages…"
                            } else {
                                "Load older messages"
                            }),
                    )
                    .children(
                        self.history_error
                            .map(|error| div().text_color(rgb(palette.error)).child(error)),
                    ),
            ),
            _ => None,
        };
        let composer_panel = match &self.test_thread {
            TestThread::Ready(session, _) if self.can_send_test_message(session) => {
                let enabled = !self.sending && self.composer.read(cx).can_send();
                let stop = (self.acp_chat && self.sending).then(|| {
                    let has_requested = self.acp_stop != fixture_acp_ui::Stop::None;
                    Self::registry_control(
                        palette,
                        "stop-test-acp",
                        if has_requested { "Stopping…" } else { "Stop" },
                        &self.acp_stop_focus,
                        window,
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.request_acp_stop(cx)))
                    .on_key_down(cx.listener(
                        |view, event: &KeyDownEvent, _, cx| {
                            if activation_key(event) {
                                view.request_acp_stop(cx);
                                cx.stop_propagation();
                            }
                        },
                    ))
                });
                Some(
                    div().px(px(lane_gutter)).pb_3().child(
                        div()
                            .w_full()
                            .max_w(px(LAYOUT.lane_max))
                            .mx_auto()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .children(self.acp_chat.then(|| self.render_acp_profiles(window, cx)))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .items_center()
                                    .child(self.composer.clone())
                                    .child(
                                        div()
                                            .id("send-test-message")
                                            .px_4()
                                            .py_2()
                                            .rounded_md()
                                            .bg(rgb(if enabled {
                                                palette.action
                                            } else {
                                                palette.composer_surface
                                            }))
                                            .text_color(rgb(if enabled {
                                                palette.action_foreground
                                            } else {
                                                palette.muted
                                            }))
                                            .on_click(
                                                cx.listener(|view, _, _, cx| view.send_draft(cx)),
                                            )
                                            .child(if self.sending {
                                                "Sending…"
                                            } else {
                                                "Send"
                                            }),
                                    )
                                    .children(stop),
                            )
                            .children(self.send_error.map(|error| {
                                div().text_sm().text_color(rgb(palette.error)).child(error)
                            })),
                    ),
                )
            }
            _ => None,
        };
        let can_refresh = !matches!(self.connection, Connection::Connecting);
        let refresh = div()
            .id("refresh")
            .px_3()
            .py_1()
            .text_sm()
            .rounded_md()
            .bg(rgb(palette.composer_surface))
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                if can_refresh && !matches!(view.connection, Connection::Connecting) {
                    view.refresh(cx);
                    view.refresh_sidebar(cx);
                }
            }))
            .child("Refresh connection");
        let root = div()
            .size_full()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .flex()
            .flex_col();
        let content = if let Some(title) = fixture_title {
            // A compact window uses the chat column for the side pane until
            // dismissed. The composer entity and live subscription stay intact.
            let dock_files = self.files_dock_bounds(f32::from(window.viewport_size().width));
            let show_chat = !self.files_open || dock_files.is_some();
            let transcript = div()
                .min_w_0()
                .min_h_0()
                .h_full()
                .flex_1()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px(px(lane_gutter))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(live_panel)
                        .children(history_panel),
                )
                .children(find_bar)
                .child(thread_panel)
                .children(composer_panel);
            let files = self.files_open.then(|| {
                let pane = div().min_w_0().min_h_0().h_full().flex();
                if let Some(bounds) = dock_files {
                    pane.w(px(bounds.clamp(self.files_preferred_width)))
                        .flex_shrink_0()
                        .child(self.render_files_resize_handle(window, cx))
                        .child(
                            div()
                                .min_w_0()
                                .min_h_0()
                                .h_full()
                                .flex_1()
                                .child(self.files_panel.clone()),
                        )
                } else {
                    pane.flex_1()
                        .flex_col()
                        .border_l_1()
                        .border_color(rgba(palette.border_rgba))
                        .child(self.files_panel.clone())
                }
            });
            let chat = root
                .id("native-chat-view")
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if !view.thread_find_open
                        || view.files_open
                        || event.is_held
                        || view.thread_find_input.read(cx).is_composing()
                    {
                        return;
                    }
                    let key = &event.keystroke;
                    if key.key == "escape" && key.modifiers.number_of_modifiers() == 0 {
                        view.close_thread_find(window, cx);
                        cx.stop_propagation();
                    } else if key.key == "enter"
                        && key.modifiers.shift
                        && key.modifiers.number_of_modifiers() == 1
                        && view.thread_find_input.read(cx).is_focused(window)
                    {
                        view.step_thread_find(true, cx);
                        cx.stop_propagation();
                    }
                }))
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .h(px(LAYOUT.topbar_height))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px(px(header_gutter))
                        .border_b_1()
                        .border_color(rgba(palette.border_rgba))
                        .child(self.render_sidebar_toggle(window, cx))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .truncate()
                                .child(title),
                        )
                        .children(
                            (!self.files_open).then(|| self.render_thread_find_toggle(window, cx)),
                        )
                        .child(self.render_files_toggle(window, cx))
                        .child(refresh),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .children(show_chat.then_some(transcript))
                        .children(files),
                );
            div()
                .size_full()
                .flex()
                .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    // Find and Files have their own input roles. A future
                    // registered rich-editor keybinding also runs before
                    // this unbound-key handler in GPUI.
                    if !view.thread_find_open
                        && !view.files_open
                        && sidebar_toggle_chord(event)
                        && view.toggle_sidebar(window, cx)
                    {
                        cx.stop_propagation();
                    }
                }))
                .children(
                    self.sidebar_visible
                        .then(|| self.render_sidebar(window, cx)),
                )
                .child(chat)
        } else {
            root.gap_4()
                .p_8()
                .child(div().text_xl().child("T3 Rust Preview"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_lg()
                        .p_4()
                        .bg(rgb(palette.composer_surface))
                        .child(div().text_color(rgb(color)).child(status))
                        .child(detail)
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child(format!("http://{}", self.server)),
                        ),
                )
                .child(appearance::selector(cx, window, &self.appearance_focus))
                .child(refresh)
                .child(thread_panel)
        };
        self.quick_switch_shell(content, cx)
    }
}

fn headless_watch(server: SocketAddr, text: String) -> Result<(), &'static str> {
    let session = test_session(server)?;
    let initial = session.transcript()?;
    let updates = session.watch(initial.clone())?;
    let initial = match wait_watch(&updates)? {
        thread::LiveUpdate::Connected(transcript) => transcript,
        _ => return Err("The live subscription did not connect."),
    };
    print_watch("connected", &initial)?;
    let draft = thread::Draft::new(text)?;
    let snapshot = session.send_and_read(&draft)?;
    let mut combined = snapshot.clone();
    let before = combined.messages.len();
    let live = loop {
        let thread::LiveUpdate::Changed(transcript) = wait_watch(&updates)? else {
            return Err("No live reply was received.");
        };
        // The UI may see the snapshot completion before the live reply; either order must be safe.
        combined.read_if_current(transcript.clone());
        if transcript.sequence >= snapshot.sequence {
            break transcript;
        }
    };
    combined.read_if_current(snapshot);
    if combined.messages.len() != before
        || live.sequence != initial.sequence + 2
        || live != combined
    {
        return Err("Live delivery disagreed with the committed transcript.");
    }
    print_watch("live", &live)?;

    // Simulate a disconnected subscriber and resume from the last visible event.
    drop(updates);
    let missed = thread::Draft::new("Queued while disconnected".into())?;
    let latest = session.send_and_read(&missed)?;
    let resumed = session.watch(live.clone())?;
    let thread::LiveUpdate::Connected(replayed) = wait_watch(&resumed)? else {
        return Err("The live subscription did not resume.");
    };
    if replayed != latest || replayed.sequence != live.sequence + 2 {
        return Err("Reconnect catch-up disagreed with the stored transcript.");
    }
    print_watch("resumed", &replayed)
}

fn wait_watch(
    updates: &async_channel::Receiver<thread::LiveUpdate>,
) -> Result<thread::LiveUpdate, &'static str> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match updates.try_recv() {
            Ok(value) => return Ok(value),
            Err(async_channel::TryRecvError::Closed) => {
                return Err("The live test subscription ended.");
            }
            Err(async_channel::TryRecvError::Empty) if Instant::now() < until => {
                os_thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return Err("Timed out waiting for a live test update."),
        }
    }
}

fn print_watch(event: &str, transcript: &thread::Transcript) -> Result<(), &'static str> {
    let messages: Vec<_> = transcript
        .messages
        .iter()
        .map(|message| &message.text)
        .collect();
    let line =
        serde_json::json!({"event":event, "sequence":transcript.sequence, "messages":messages});
    writeln!(io::stdout().lock(), "{line}").map_err(|_| "Could not print the live transcript.")
}

fn headless_history(server: SocketAddr) -> Result<(), &'static str> {
    let session = test_session(server)?;
    let mut transcript = session.transcript()?;
    print_watch("recent", &transcript)?;
    let mut page_count = 0;
    while let Some(cursor) = transcript.history_cursor.clone() {
        if page_count >= 8 {
            return Err("The test history returned too many pages.");
        }
        let older = session.older_history(&cursor)?;
        transcript.prepend_history(&cursor, older);
        page_count += 1;
    }
    print_watch("older-loaded", &transcript)?;
    let updates = session.watch(transcript.clone())?;
    let thread::LiveUpdate::Connected(initial) = wait_watch(&updates)? else {
        return Err("The history check did not subscribe.");
    };
    let draft = thread::Draft::new("History check live turn".into())?;
    let newest = session.send_and_read(&draft)?;
    transcript.read_if_current(newest.clone());
    loop {
        let thread::LiveUpdate::Changed(live) = wait_watch(&updates)? else {
            return Err("The history check did not receive a live turn.");
        };
        transcript.read_if_current(live.clone());
        if live.sequence >= newest.sequence {
            break;
        }
    }
    if transcript.messages.len() != initial.messages.len() + 2
        || transcript.history_cursor.is_some()
    {
        return Err("A live update discarded history or duplicated a message.");
    }
    drop(updates);
    let reconnect = session.watch(transcript.clone())?;
    let thread::LiveUpdate::Connected(replayed) = wait_watch(&reconnect)? else {
        return Err("The history check did not reconnect.");
    };
    if transcript != replayed {
        return Err("A reconnect changed the loaded history.");
    }
    print_watch("older-preserved", &replayed)
}

fn headless_acp_drafts(server: SocketAddr) -> Result<(), &'static str> {
    let session = test_session(server)?;
    if !session.can_save_acp_drafts() {
        return Err("The server did not enable temporary ACP draft saving.");
    }
    if !session.list_acp_drafts()?.is_empty() {
        return Err("Use a fresh test server to check ACP draft saving.");
    }
    let mut local = acp_draft::Draft::from_local();
    let mut registry = acp_draft::Draft::from_registry(&provider_ui::RegistryAgent {
        id: "test-agent".into(),
        name: "Registry test".into(),
        version: "fixture".into(),
        description: String::new(),
    });
    if !local.review(
        "Local test",
        "acptest_local",
        std::iter::empty(),
        " #8b5Cf6 ",
        Some(("a fixture executable", vec!["literal value", ""])),
    ) || !registry.review(
        "Registry test",
        "acptest_registry",
        std::iter::empty(),
        "",
        None,
    ) {
        return Err("Could not construct the synthetic ACP drafts.");
    }
    let local_wire = local.save_payload()?;
    let registry_wire = registry.save_payload()?;
    if local_wire
        .get("accentColor")
        .and_then(serde_json::Value::as_str)
        != Some("#8b5Cf6")
        || registry_wire.get("accentColor").is_some()
    {
        return Err("The native draft did not preserve or omit the expected accent color.");
    }
    if session.save_acp_draft(local_wire.clone())? != "acptest_local"
        || session.save_acp_draft(registry_wire)? != "acptest_registry"
        || session.save_acp_draft(local_wire).is_ok()
    {
        return Err("The test server did not preserve the draft identities.");
    }
    let rows = session.list_acp_drafts()?;
    if rows.len() != 2
        || !rows.iter().any(|draft| {
            draft.instance_id == "acptest_local"
                && draft.display_name.as_deref() == Some("Local test")
                && matches!(draft.source, thread::AcpDraftSource::Local)
        })
        || !rows.iter().any(|draft| {
            draft.instance_id == "acptest_registry"
                && draft.display_name.as_deref() == Some("Registry test")
                && matches!(draft.source, thread::AcpDraftSource::Registry)
        })
    {
        return Err("The test server did not list the two saved drafts.");
    }
    let local = rows
        .iter()
        .find(|draft| draft.instance_id == "acptest_local")
        .ok_or("The test server did not return a local draft.")?;
    let peer = rows
        .iter()
        .find(|draft| draft.instance_id == "acptest_registry")
        .ok_or("The test server did not return a registry draft.")?;
    session.rename_acp_draft(&local.instance_id, &local.revision, Some("Laptop ACP"))?;
    let fresh = session.list_acp_drafts()?;
    let renamed = fresh
        .iter()
        .find(|draft| draft.instance_id == local.instance_id)
        .ok_or("Could not reload the renamed test draft.")?;
    if renamed.revision == local.revision
        || renamed.display_name.as_deref() != Some("Laptop ACP")
        || !renamed.is_disabled()
        || !fresh.iter().any(|draft| {
            draft.instance_id == peer.instance_id
                && draft.revision == peer.revision
                && draft.display_name == peer.display_name
        })
        || session.rename_acp_draft(&local.instance_id, &local.revision, Some("Stale"))
            != Err("This test ACP draft changed. Refresh before renaming it again.")
    {
        return Err("Renaming a test draft did not preserve the peer or reject a stale edit.");
    }
    session.rename_acp_draft(&renamed.instance_id, &renamed.revision, None)?;
    if !session.list_acp_drafts()?.iter().any(|draft| {
        draft.instance_id == local.instance_id
            && draft.display_name.is_none()
            && draft.revision != renamed.revision
            && draft.is_disabled()
    }) {
        return Err("Clearing the test ACP display name did not restore the fallback.");
    }
    if session.remove_acp_draft("missing_fixture")
        != Err("This test ACP draft is no longer available.")
        || session.remove_acp_draft("../outside") != Err("The ACP test draft ID is invalid.")
    {
        return Err("The test server accepted an invalid removal.");
    }
    session.remove_acp_draft("acptest_local")?;
    let remaining = session.list_acp_drafts()?;
    if remaining.len() != 1
        || remaining[0].instance_id != "acptest_registry"
        || session.remove_acp_draft("acptest_local")
            != Err("This test ACP draft is no longer available.")
    {
        return Err("Draft removal did not preserve the other disabled draft.");
    }
    println!("Created two disabled test ACP drafts, removed one, and verified the other remains.");
    Ok(())
}

fn headless_thread_find(server: SocketAddr) -> Result<(), &'static str> {
    let session = test_session(server)?;
    let transcript = session.transcript()?;
    let mut state = thread_find::State::default();
    let rows = || {
        transcript
            .messages
            .iter()
            .map(|message| (message.id(), message.text.as_str()))
    };
    state.refresh("RELEASE", rows());
    if state.label() != "1/2"
        || state.current().map(|hit| hit.row_index) != Some(0)
        || !state.step(false)
        || state.label() != "2/2"
        || state.current().map(|hit| hit.row_index) != Some(1)
        || !state.step(false)
        || state.label() != "1/2"
    {
        return Err("The test transcript did not return the expected find matches.");
    }
    state.refresh("unmatched synthetic lookup", rows());
    if state.label() != "0/0" || state.has_matches() {
        return Err("The test transcript did not return the expected empty find result.");
    }
    println!("Native thread find verified loaded-message matches and navigation.");
    Ok(())
}

fn headless_thread_find_history(server: SocketAddr) -> Result<(), &'static str> {
    fn refresh(state: &mut thread_find::State, transcript: &thread::Transcript) {
        state.refresh(
            "early-history-search-marker",
            transcript
                .messages
                .iter()
                .map(|message| (message.id(), message.text.as_str())),
        );
    }
    let session = test_session(server)?;
    let mut transcript = session.transcript()?;
    let mut state = thread_find::State::default();
    refresh(&mut state, &transcript);
    if state.has_matches() {
        return Err("The earlier marker is already visible in the bounded transcript.");
    }
    let cursor = transcript
        .history_cursor
        .as_deref()
        .ok_or("The fixture contains no older page.")?;
    let batch = session.load_all_older(cursor)?;
    let sequence = transcript.sequence;
    let before_len = transcript.messages.len();
    if !transcript.prepend_history_batch(batch)
        || transcript.history_cursor.is_some()
        || transcript.sequence != sequence
        || transcript.messages.len() <= before_len
    {
        return Err("The earlier pages did not merge without changing the live sequence.");
    }
    refresh(&mut state, &transcript);
    if state.label() != "1/2" || !state.step(false) || state.label() != "2/2" {
        return Err("The complete test transcript did not contain the expected earlier matches.");
    }
    println!("Native thread find verified earlier stored messages beyond the loaded page.");
    Ok(())
}

fn headless_files(server: SocketAddr) -> Result<(), &'static str> {
    let session = test_session(server)?;
    let rows = session.workspace_entries()?;
    use thread::WorkspaceEntryKind::{Directory, File};
    let expected = [
        ("src", Directory, false),
        ("src/lib.rs", File, false),
        ("src/main.rs", File, false),
        ("target", Directory, true),
        ("target/demo.txt", File, true),
        ("tests", Directory, false),
        ("tests/preview.rs", File, false),
        ("Cargo.toml", File, false),
        ("README.md", File, false),
    ];
    if !rows
        .iter()
        .map(|row| (row.path.as_str(), row.kind, row.ignored))
        .eq(expected)
    {
        return Err("The fixture did not return the expected Files metadata.");
    }
    let preview = session.workspace_preview("README.md")?;
    let unchanged = session.workspace_preview("src/lib.rs")?;
    if preview.path != "README.md"
        || preview.text != "# Sample project\n\nPreview workspace for native T3 Code.\n"
        || preview.diff.as_deref()
            != Some(concat!(
                "diff --git a/README.md b/README.md\n",
                "--- a/README.md\n+++ b/README.md\n",
                "@@ -1 +1,3 @@\n # Sample project\n+\n",
                "+Preview workspace for native T3 Code.\n",
            ))
        || unchanged.path != "src/lib.rs"
        || unchanged.text.is_empty()
        || unchanged.diff.is_some()
        || session.workspace_preview("../outside").is_ok()
    {
        return Err("The fixture did not return the expected file content and diff.");
    }
    println!("Read fixture Files metadata through the native client.");
    println!("Verified fixture file content and a unified diff through the native client.");
    Ok(())
}

fn native_files_project_id(value: &str) -> Result<String, &'static str> {
    let Ok(id) = uuid::Uuid::try_parse(value) else {
        return Err("Use a canonical project UUIDv4.");
    };
    if id.get_variant() != uuid::Variant::RFC4122
        || id.get_version() != Some(uuid::Version::Random)
        || id.hyphenated().to_string() != value
    {
        return Err("Use a canonical project UUIDv4.");
    }
    Ok(id.hyphenated().to_string())
}

fn approved_files_client(
    chat_server: SocketAddr,
    files_server: SocketAddr,
    chat_nonce: &str,
    files_token: &str,
) -> Result<thread::LocalWorkspace, &'static str> {
    if chat_server == files_server {
        return Err("Use separate listeners for the preview and approved Files.");
    }
    if chat_nonce == files_token {
        return Err("Use a separate credential for approved Files.");
    }
    thread::LocalWorkspace::new(files_server, files_token)
}

fn verify_approved_files(client: &thread::LocalWorkspace) -> Result<(), &'static str> {
    // The same separate client as the UI, with no synthetic-file fallback.
    // Neither paths nor contents are returned to the project or chat caller.
    let rows = client.workspace_entries()?;
    let mut found = false;
    for row in rows
        .iter()
        .filter(|row| row.kind == thread::WorkspaceEntryKind::File)
    {
        client.workspace_preview(&row.path)?;
        found = true;
    }
    if !found {
        return Err("The approved workspace did not return any files.");
    }
    Ok(())
}

fn verify_combined_approved_file(
    client: &thread::LocalWorkspace,
    verify_content: bool,
) -> Result<(), &'static str> {
    let rows = client.workspace_entries()?;
    let mut files = rows
        .iter()
        .filter(|row| row.kind == thread::WorkspaceEntryKind::File);
    let file = files
        .next()
        .filter(|_| files.next().is_none())
        .ok_or("The combined preview requires exactly one approved file.")?;
    if verify_content {
        client.workspace_preview(&file.path)?;
    }
    Ok(())
}

fn headless_approved_files_chat(
    server: SocketAddr,
    client: thread::LocalWorkspace,
) -> Result<(), &'static str> {
    test_session(server)?.transcript()?;
    verify_approved_files(&client)?;
    println!("Read approved local workspace files alongside the native test chat.");
    Ok(())
}

fn resolve_project_appearance(
    explicit: Option<Appearance>,
    read_saved: impl FnOnce() -> Result<Option<Appearance>, &'static str>,
) -> Result<Appearance, &'static str> {
    match explicit {
        Some(appearance) => Ok(appearance),
        None => read_saved().map(Option::unwrap_or_default),
    }
}

fn appearance_name(mode: Appearance) -> &'static str {
    match mode {
        Appearance::Dark => "dark",
        Appearance::Light => "light",
        Appearance::System => "system",
    }
}

const SCRIPTED_ENGINE_FIXTURE_FLAG: &str = "--scripted-engine-fixture";
const INTERACTIVE_SCRIPTED_ENGINE_FIXTURE_FLAG: &str = "--interactive-scripted-engine-fixture";
const INTERACTIVE_STOP_SCRIPTED_ENGINE_FIXTURE_FLAG: &str =
    "--interactive-stop-scripted-engine-fixture";

#[derive(Debug, PartialEq, Eq)]
enum ScriptedEngineLaunch {
    ReadOnly { headless: bool },
    Interactive { headless: bool },
    InteractiveStop { headless: bool },
}

/// Fixture modes have fixed grammars. Never fall through to the normal
/// address, workspace, or provider options when one was requested.
fn parse_scripted_engine_fixture(
    args: &[std::ffi::OsString],
) -> Result<Option<ScriptedEngineLaunch>, ()> {
    let Some(index) = args.iter().position(|arg| {
        arg == SCRIPTED_ENGINE_FIXTURE_FLAG
            || arg == INTERACTIVE_SCRIPTED_ENGINE_FIXTURE_FLAG
            || arg == INTERACTIVE_STOP_SCRIPTED_ENGINE_FIXTURE_FLAG
    }) else {
        return Ok(None);
    };
    let headless = match (index, args) {
        (0, [_]) => false,
        (0, [_, flag]) if flag == "--headless" => true,
        _ => return Err(()),
    };
    Ok(Some(
        if args[0] == INTERACTIVE_STOP_SCRIPTED_ENGINE_FIXTURE_FLAG {
            ScriptedEngineLaunch::InteractiveStop { headless }
        } else if args[0] == INTERACTIVE_SCRIPTED_ENGINE_FIXTURE_FLAG {
            ScriptedEngineLaunch::Interactive { headless }
        } else {
            ScriptedEngineLaunch::ReadOnly { headless }
        },
    ))
}

const SELECTED_TWO_WINDOW: &str = "--private-selected-two-window-stdin";

const SELECTED_SECOND_STOP_WINDOW: &str = "--private-selected-second-stop-window-stdin";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedWindow {
    NaturalOnly,
    SecondStop,
}

fn selected_window(args: &[std::ffi::OsString]) -> Result<Option<SelectedWindow>, ()> {
    if !args.iter().any(|arg| {
        let bytes = arg.as_encoded_bytes();
        [SELECTED_TWO_WINDOW, SELECTED_SECOND_STOP_WINDOW]
            .iter()
            .any(|flag| {
                let flag = flag.as_bytes();
                bytes == flag
                    || bytes
                        .strip_prefix(flag)
                        .is_some_and(|suffix| suffix.starts_with(b"="))
            })
    }) {
        return Ok(None);
    }
    match args {
        [only] if only == SELECTED_TWO_WINDOW => Ok(Some(SelectedWindow::NaturalOnly)),
        [only] if only == SELECTED_SECOND_STOP_WINDOW => Ok(Some(SelectedWindow::SecondStop)),
        _ => Err(()),
    }
}

#[test]
fn selected_window_flags_require_exact_standalone_arguments() {
    let parse = |args: &[&str]| {
        selected_window(
            &args
                .iter()
                .copied()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(parse(&[]), Ok(None));
    assert_eq!(parse(&["--private-selected-two-check-stdin"]), Ok(None));
    assert_eq!(
        parse(&[SELECTED_TWO_WINDOW]),
        Ok(Some(SelectedWindow::NaturalOnly))
    );
    assert_eq!(parse(&[SELECTED_TWO_WINDOW, "--native-projects"]), Err(()));
    assert_eq!(parse(&[SELECTED_TWO_WINDOW, SELECTED_TWO_WINDOW]), Err(()));
    assert_eq!(parse(&["--private-selected-two-window-stdin=1"]), Err(()));
    assert_eq!(
        parse(&[SELECTED_SECOND_STOP_WINDOW]),
        Ok(Some(SelectedWindow::SecondStop))
    );
    assert_eq!(
        parse(&[SELECTED_TWO_WINDOW, SELECTED_SECOND_STOP_WINDOW]),
        Err(())
    );
    assert_eq!(
        parse(&[SELECTED_SECOND_STOP_WINDOW, "--native-projects"]),
        Err(())
    );
    assert_eq!(
        parse(&["--private-selected-second-stop-window-stdin=1"]),
        Err(())
    );
}

fn run_selected_window(mode: SelectedWindow) -> Result<(), &'static str> {
    let access = bound_acp_project_handoff::BoundAcpProjectHandoff::load_stdin()?;
    let handoff = project_app::BoundComposerHandoff::new(
        access.project,
        access.thread,
        &access.command,
        access.client,
    )
    .and_then(|handoff| match mode {
        SelectedWindow::NaturalOnly => {
            handoff.with_selected_natural_followup(access.second_command, access.allow_second_stop)
        }
        SelectedWindow::SecondStop => {
            handoff.with_selected_second_stop(access.second_command, access.allow_second_stop)
        }
    })
    .ok_or("The selected ACP window handoff was invalid.")?;
    handoff.verify_selected_preview_catalog()?;
    project_app::run(
        thread::Session::disabled_for_bound_composer(),
        Appearance::default(),
        None,
        None,
        false,
        false,
        project_app::WirePreview::None,
        Some(handoff),
    );
    Ok(())
}

const APPROVED_COPY_BUNDLE: &str = "--approved-copy-bundle-stdin";
const APPROVED_COPY_PROJECT: &str = "--approved-copy-project-id";
const APPROVED_COPY_THREAD: &str = "--approved-copy-thread-id";
const APPROVED_COPY_USAGE: &str = "Use --native-projects --approved-copy-bundle-stdin with one exact project ID and one to four distinct ordered thread IDs.";
const APPROVED_COPY_INVALID: &str = "The approved copied project could not be opened.";

// Copy the display-only PersistedNavigationCatalog ingress grammar. Unlike
// live project selectors, detached original IDs are not necessarily UUIDs.
fn approved_copy_id(value: &str) -> Option<String> {
    const JS_TRIM: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\
        \u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
    (!value.is_empty()
        && value.len() <= 256
        && value.trim_matches(|ch| JS_TRIM.contains(ch)) == value
        && !value.chars().any(char::is_control))
    .then(|| value.to_owned())
}

#[derive(Debug, PartialEq, Eq)]
struct ApprovedCopyLaunch {
    project: String,
    threads: Vec<String>,
}

fn approved_copy_launch(
    args: &[std::ffi::OsString],
) -> Result<Option<ApprovedCopyLaunch>, &'static str> {
    if !args.iter().any(|arg| {
        let bytes = arg.as_encoded_bytes();
        [
            APPROVED_COPY_BUNDLE,
            APPROVED_COPY_PROJECT,
            APPROVED_COPY_THREAD,
        ]
        .into_iter()
        .any(|flag| {
            bytes == flag.as_bytes()
                || bytes
                    .strip_prefix(flag.as_bytes())
                    .is_some_and(|tail| tail.starts_with(b"="))
        })
    }) {
        return Ok(None);
    }
    let mut native = false;
    let mut bundle = false;
    let mut project = None;
    let mut threads = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--native-projects") if !native => native = true,
            Some(APPROVED_COPY_BUNDLE) if !bundle => bundle = true,
            Some(APPROVED_COPY_PROJECT) if project.is_none() => {
                let id = args
                    .next()
                    .and_then(|value| value.to_str())
                    .ok_or(APPROVED_COPY_USAGE)?;
                project = Some(approved_copy_id(id).ok_or(APPROVED_COPY_USAGE)?);
            }
            Some(APPROVED_COPY_THREAD)
                if threads.len() < t3_native_protocol::copied_bundle::MAX_BUNDLE_TRANSCRIPTS =>
            {
                let id = args
                    .next()
                    .and_then(|value| value.to_str())
                    .ok_or(APPROVED_COPY_USAGE)?;
                let id = approved_copy_id(id).ok_or(APPROVED_COPY_USAGE)?;
                if threads.contains(&id) {
                    return Err(APPROVED_COPY_USAGE);
                }
                threads.push(id);
            }
            _ => return Err(APPROVED_COPY_USAGE),
        }
    }
    let project = project.ok_or(APPROVED_COPY_USAGE)?;
    if !native || !bundle || threads.is_empty() {
        return Err(APPROVED_COPY_USAGE);
    }
    Ok(Some(ApprovedCopyLaunch { project, threads }))
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn read_approved_copy_stdin(
    launch: ApprovedCopyLaunch,
) -> Result<crate::copied_project_workspace::CopiedWorkspaceInput, &'static str> {
    use std::{
        fs::{self, OpenOptions},
        io::{ErrorKind, Read},
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    };
    use t3_native_protocol::copied_bundle::MAX_BUNDLE_BYTES;

    const FD: &str = "/proc/self/fd/0";
    const O_NONBLOCK: i32 = 0o4000;
    let deadline = Instant::now() + Duration::from_secs(2);
    let link = fs::read_link(FD).map_err(|_| APPROVED_COPY_INVALID)?;
    let inode = link
        .to_str()
        .and_then(|name| name.strip_prefix("pipe:["))
        .and_then(|name| name.strip_suffix(']'))
        .and_then(|digits| digits.parse::<u64>().ok())
        .ok_or(APPROVED_COPY_INVALID)?;
    let mut pipe = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(FD)
        .map_err(|_| APPROVED_COPY_INVALID)?;
    let metadata = pipe.metadata().map_err(|_| APPROVED_COPY_INVALID)?;
    if !metadata.file_type().is_fifo() || metadata.ino() != inode {
        return Err(APPROVED_COPY_INVALID);
    }

    let mut input = vec![0; MAX_BUNDLE_BYTES + 1];
    let mut length = 0;
    let result = loop {
        if Instant::now() >= deadline {
            break Err(APPROVED_COPY_INVALID);
        }
        match pipe.read(&mut input[length..]) {
            Ok(0) => {
                break crate::copied_project_workspace::CopiedWorkspaceInput::read_approved_bundle(
                    &input[..length],
                    &launch.project,
                    &launch.threads,
                )
                .map_err(|_| APPROVED_COPY_INVALID);
            }
            Ok(count) => {
                length += count;
                if length > MAX_BUNDLE_BYTES {
                    break Err(APPROVED_COPY_INVALID);
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => os_thread::sleep(
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
            ),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => break Err(APPROVED_COPY_INVALID),
        }
    };
    input.fill(0);
    result
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn read_approved_copy_stdin(
    _: ApprovedCopyLaunch,
) -> Result<crate::copied_project_workspace::CopiedWorkspaceInput, &'static str> {
    Err("The approved copied project requires an anonymous stdin pipe on supported Linux.")
}

#[cfg(test)]
mod approved_copy_launch_tests {
    use super::*;

    const PROJECT: &str = "generated copied-project";
    const FIRST: &str = "generated-first";
    const SECOND: &str = "generated-second";

    fn parse(args: &[&str]) -> Result<Option<ApprovedCopyLaunch>, &'static str> {
        approved_copy_launch(
            &args
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn copied_project_requires_exact_opt_in_and_preserves_roster_order() {
        assert_eq!(parse(&["--native-projects"]), Ok(None));
        assert_eq!(
            parse(&[
                "--native-projects",
                APPROVED_COPY_BUNDLE,
                APPROVED_COPY_PROJECT,
                PROJECT,
                APPROVED_COPY_THREAD,
                SECOND,
                APPROVED_COPY_THREAD,
                FIRST,
            ]),
            Ok(Some(ApprovedCopyLaunch {
                project: PROJECT.into(),
                threads: vec![SECOND.into(), FIRST.into()],
            })),
        );
        for args in [
            vec![APPROVED_COPY_BUNDLE],
            vec![
                APPROVED_COPY_BUNDLE,
                "--native-projects",
                APPROVED_COPY_PROJECT,
                PROJECT,
            ],
            vec![APPROVED_COPY_PROJECT, PROJECT],
            vec!["--approved-copy-bundle-stdin=true"],
            vec!["--approved-copy-thread-id=example"],
        ] {
            assert_eq!(parse(&args), Err(APPROVED_COPY_USAGE));
        }
        let initial = [
            "--native-projects",
            APPROVED_COPY_BUNDLE,
            APPROVED_COPY_PROJECT,
            PROJECT,
            APPROVED_COPY_THREAD,
            FIRST,
        ];
        for extra in [
            vec![APPROVED_COPY_THREAD, FIRST],
            vec![APPROVED_COPY_PROJECT, PROJECT],
            vec![APPROVED_COPY_THREAD, "bad "],
            vec![APPROVED_COPY_THREAD, "\u{feff}bad"],
            vec![APPROVED_COPY_THREAD, "bad\ncontrol"],
            vec![APPROVED_COPY_THREAD, ""],
            vec![
                APPROVED_COPY_THREAD,
                SECOND,
                APPROVED_COPY_THREAD,
                "third",
                APPROVED_COPY_THREAD,
                "fourth",
                APPROVED_COPY_THREAD,
                "fifth",
            ],
            vec!["--server", "127.0.0.1:9999"],
            vec!["--private-bound-acp-handoff-stdin"],
            vec!["--"],
        ] {
            let mut args = initial.to_vec();
            args.extend(extra);
            assert_eq!(parse(&args), Err(APPROVED_COPY_USAGE));
        }
    }
}

fn main() {
    let args = std::env::args_os().collect::<Vec<_>>();
    match approved_copy_launch(args.get(1..).unwrap_or_default()) {
        Ok(Some(launch)) => {
            match read_approved_copy_stdin(launch) {
                Ok(input) => project_app::run_with_copy(
                    thread::Session::disabled_for_bound_composer(),
                    Appearance::default(),
                    None,
                    None,
                    false,
                    false,
                    project_app::WirePreview::None,
                    None,
                    Some(input),
                ),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    }
    let private_args = args.get(1..).unwrap_or_default();
    match selected_window(private_args) {
        Ok(Some(mode)) => {
            if let Err(error) = run_selected_window(mode) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return;
        }
        Err(()) => {
            eprintln!("Use the private selected ACP window flag by itself.");
            std::process::exit(2);
        }
        Ok(None) => {}
    }
    const ARCHIVE_CHECK: &str = "--private-preview-archive-check-stdin";
    const ARCHIVE_VIEW: &str = "--private-preview-archive-stdin";
    if private_args.iter().any(|arg| {
        let bytes = arg.as_encoded_bytes();
        [ARCHIVE_CHECK, ARCHIVE_VIEW].iter().any(|flag| {
            bytes == flag.as_bytes()
                || bytes
                    .strip_prefix(flag.as_bytes())
                    .is_some_and(|suffix| suffix.starts_with(b"="))
        })
    }) {
        let check = match private_args {
            [flag] if flag == ARCHIVE_CHECK => true,
            [flag] if flag == ARCHIVE_VIEW => false,
            _ => {
                eprintln!("Use one private saved preview flag by itself.");
                std::process::exit(2);
            }
        };
        match retained_preview_viewer::load_stdin() {
            Ok(_) if check => println!("Native offline preview transcript accepted."),
            Ok(transcript) => retained_acp_window::run_saved_preview(transcript),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    match event_shell_launch::selected(args.get(1..).unwrap_or_default()) {
        Ok(Some(mode)) => {
            if let Err(error) = event_shell_launch::run(mode) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return;
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
        Ok(None) => {}
    }
    match bound_acp_stop2_check::same_store_selected(args.get(1..).unwrap_or_default()) {
        Ok(Some(mode)) => {
            use bound_acp_stop2_check::SameStoreCheck::{SelectedSecondStop, SelectedTwo};
            match bound_acp_stop2_check::run_same_store(mode) {
                Ok(None) => {
                    let receipt = match mode {
                        SelectedTwo => bound_acp_stop2_check::SELECTED_TWO_SUCCESS,
                        SelectedSecondStop => bound_acp_stop2_check::SELECTED_SECOND_STOP_SUCCESS,
                        _ => bound_acp_stop2_check::SAME_STORE_SUCCESS,
                    };
                    println!("{receipt}");
                    return;
                }
                Ok(Some(archive)) => {
                    if bound_acp_stop2_check::write_archive(&archive, io::stdout().lock()).is_ok() {
                        return;
                    }
                }
                Err(()) => {}
            }
            let error = if matches!(mode, SelectedTwo | SelectedSecondStop) {
                bound_acp_stop2_check::SELECTED_TWO_FAILED
            } else {
                bound_acp_stop2_check::SAME_STORE_FAILED
            };
            eprintln!("{error}");
            std::process::exit(1);
        }
        Err(()) => {
            eprintln!("{}", bound_acp_stop2_check::SAME_STORE_FAILED);
            std::process::exit(2);
        }
        Ok(None) => {}
    }
    match bound_acp_stop2_check::startup_selected(args.get(1..).unwrap_or_default()) {
        Ok(true) => {
            if bound_acp_stop2_check::run().is_ok() {
                println!("{}", bound_acp_stop2_check::SUCCESS);
                return;
            }
            eprintln!("{}", bound_acp_stop2_check::FAILED);
            std::process::exit(1);
        }
        Err(()) => {
            eprintln!("{}", bound_acp_stop2_check::FAILED);
            std::process::exit(2);
        }
        Ok(false) => {}
    }
    match original_new_thread_dialog::startup_selected(args.get(1..).unwrap_or_default()) {
        Ok(true) => {
            original_new_thread_dialog::run();
            return;
        }
        Ok(false) => {}
        Err(()) => {
            eprintln!("Use the original new thread dialog flag by itself.");
            std::process::exit(2);
        }
    }
    match retained_acp_client::original_check_selected(args.get(1..).unwrap_or_default()) {
        Ok(true) => {
            match retained_acp_client::verify_original_saved_reply() {
                Ok(()) => println!("{}", retained_acp_client::ORIGINAL_CHECK_OK),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Ok(false) => {}
        Err(()) => {
            eprintln!("Use --private-original-reopened-viewer-check-stdin by itself.");
            std::process::exit(2);
        }
    }
    match retained_acp_client::startup_selected(args.get(1..).unwrap_or_default()) {
        Ok(true) => {
            match retained_acp_client::RetainedHandoff::load_stdin() {
                Ok(handoff) => retained_acp_window::run(handoff),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
            return;
        }
        Ok(false) => {}
        Err(()) => {
            eprintln!("Use --retained-bound-acp-stdin by itself.");
            std::process::exit(2);
        }
    }
    match parse_scripted_engine_fixture(args.get(1..).unwrap_or_default()) {
        Ok(Some(launch)) => {
            let status = match launch {
                ScriptedEngineLaunch::ReadOnly { headless } => {
                    scripted_engine_fixture::run(headless)
                }
                ScriptedEngineLaunch::Interactive { headless } => {
                    scripted_engine_fixture::run_interactive(headless)
                }
                ScriptedEngineLaunch::InteractiveStop { headless } => {
                    scripted_stop_fixture::run(headless)
                }
            };
            std::process::exit(if status == std::process::ExitCode::SUCCESS {
                0
            } else if status == std::process::ExitCode::from(2) {
                2
            } else {
                1
            });
        }
        Ok(None) => {}
        Err(()) => {
            eprintln!("Use one scripted engine fixture mode with optional --headless only.");
            std::process::exit(2);
        }
    }
    let mut command = Args::command();
    let arg_matches = command
        .try_get_matches_from_mut(args)
        .unwrap_or_else(|error| error.exit());
    let args = Args::from_arg_matches(&arg_matches).unwrap_or_else(|error| error.exit());
    if args.private_native_wire_two_approved_files
        && !combined_native_launch_allowed(&args, &command, &arg_matches)
    {
        eprintln!(
            "Use the combined native preview with one explicit mode and two separate loopback listeners."
        );
        std::process::exit(2);
    }
    if args.check_sample_attachments {
        if command.get_arguments().any(|argument| {
            let id = argument.get_id().as_str();
            id != "check_sample_attachments"
                && arg_matches.value_source(id) == Some(ValueSource::CommandLine)
        }) {
            eprintln!("Use --check-sample-attachments by itself.");
            std::process::exit(2);
        }
        if let Err(error) = app::sample_attachment_fixture_check::check() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        println!("Native attachment sample preserved its exact bundled metadata.");
        return;
    }
    if args.check_sample_terminal {
        if command.get_arguments().any(|argument| {
            let id = argument.get_id().as_str();
            id != "check_sample_terminal"
                && arg_matches.value_source(id) == Some(ValueSource::CommandLine)
        }) {
            eprintln!("Use --check-sample-terminal by itself.");
            std::process::exit(2);
        }
        if let Err(error) = app::sample_terminal_fixture_check::check() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        println!("Native terminal sample preserved its exact bundled text and color.");
        return;
    }
    if args.check_search_stream_fixture
        || args.check_search_stream_display
        || args.run_search_stream_fixture
    {
        if command.get_arguments().any(|argument| {
            let id = argument.get_id().as_str();
            !matches!(
                id,
                "server"
                    | "check_search_stream_fixture"
                    | "check_search_stream_display"
                    | "run_search_stream_fixture"
            ) && !(id == "appearance" && args.run_search_stream_fixture)
                && arg_matches.value_source(id) == Some(ValueSource::CommandLine)
        }) {
            if args.check_search_stream_fixture {
                eprintln!("Use --check-search-stream-fixture with --server only.");
            } else {
                eprintln!(
                    "Use the selected Find fixture mode with --server only (or --appearance for its window)."
                );
            }
            std::process::exit(2);
        }
        let credential = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP").unwrap_or_default();
        if args.run_search_stream_fixture {
            let client =
                search_fixture_diagnostic::SearchFixtureClient::login(args.server, &credential)
                    .unwrap_or_else(|error| {
                        eprintln!("{error}");
                        std::process::exit(1)
                    });
            search_fixture_view::run(client, args.appearance.unwrap_or_default());
        } else {
            let (result, message) = if args.check_search_stream_display {
                (
                    search_fixture_display_check::check(args.server, &credential),
                    "Native streaming Find selection and navigation passed against the disposable fixture.",
                )
            } else {
                (
                    search_fixture_diagnostic::check(args.server, &credential),
                    "Native streaming Find transport passed against the disposable fixture.",
                )
            };
            if let Err(error) = result {
                eprintln!("{error}");
                std::process::exit(1);
            }
            println!("{message}");
        }
        return;
    }
    if let Some(thread_id) = args.check_native_project_older_history.as_deref() {
        if command.get_arguments().any(|argument| {
            let id = argument.get_id().as_str();
            !matches!(
                id,
                "check_native_projects" | "check_native_project_older_history" | "server"
            ) && arg_matches.value_source(id) == Some(ValueSource::CommandLine)
        }) || arg_matches.value_source("server") != Some(ValueSource::CommandLine)
            || !args.server.ip().is_loopback()
            || args.server.port() == 0
        {
            eprintln!(
                "Use the older-history check with --check-native-projects and an explicit loopback --server only."
            );
            std::process::exit(2);
        }
        let result = (|| {
            let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
                .map_err(|_| "The disposable older-history check requires a fresh credential.")?;
            if nonce.len() != 64
                || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
                || !std::env::var("T3_NATIVE_OLDER_HISTORY_LIFECYCLE")
                    .is_ok_and(|lease| lease == nonce)
            {
                return Err("Start this check with the disposable native older-history smoke.");
            }
            if !read_environment(args.server)
                .is_ok_and(|descriptor| descriptor.label == "T3 native project metadata")
            {
                return Err("The older-history check requires an isolated native metadata server.");
            }
            let session = thread::Session::login(args.server, &nonce)
                .map_err(|_| "Could not sign in for the disposable older-history check.")?;
            project_app::check_older_history(&session, thread_id)
        })();
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.check_native_project_run_reopen {
        if command.get_arguments().any(|argument| {
            let id = argument.get_id().as_str();
            !matches!(id, "check_native_project_run_reopen" | "server")
                && arg_matches.value_source(id) == Some(ValueSource::CommandLine)
        }) || arg_matches.value_source("server") != Some(ValueSource::CommandLine)
            || !args.server.ip().is_loopback()
            || args.server.port() == 0
        {
            eprintln!(
                "Use --check-native-project-run-reopen with only an explicit loopback --server."
            );
            std::process::exit(2);
        }
        let result = (|| {
            let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP").map_err(
                |_| "The disposable reopen check requires a fresh bootstrap credential.",
            )?;
            if nonce.len() != 64
                || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
                || !std::env::var("T3_NATIVE_REOPEN_LIFECYCLE").is_ok_and(|lease| lease == nonce)
            {
                return Err("Use the disposable native reopen smoke to start this check.");
            }
            if !read_environment(args.server)
                .is_ok_and(|descriptor| descriptor.label == "T3 native project metadata")
            {
                return Err("The reopen check requires an isolated native metadata server.");
            }
            let session = thread::Session::login(args.server, &nonce)
                .map_err(|_| "Could not sign in for the disposable native reopen check.")?;
            project_run_check::check_reopened(&session)
        })();
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    let legacy_appearance = args.appearance.unwrap_or_default();
    if args.app {
        let screen = args
            .app_screen
            .unwrap_or_else(|| app::DEFAULT_SCREEN.to_owned());
        if !app::screen_ids().contains(&screen.as_str()) {
            eprintln!(
                "No screen is registered as {screen}. Registered: {}.",
                app::screen_ids().join(", ")
            );
            std::process::exit(1);
        }
        if screen == app::SAMPLE_THREAD_SCREEN && !args.app_fixture {
            eprintln!("The sample thread is only available in the disposable app fixture.");
            std::process::exit(2);
        }
        let credential = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP").unwrap_or_default();
        if args.check_app {
            if screen == app::SAMPLE_ATTACHMENTS_SCREEN {
                eprintln!("Use --check-sample-attachments for the offline attachment display.");
                std::process::exit(2);
            }
            if screen == app::SAMPLE_TERMINAL_SCREEN {
                eprintln!("Use --check-sample-terminal for the offline terminal display.");
                std::process::exit(2);
            }
            let verify_keybindings = screen == app::KEYBINDINGS_SCREEN;
            if verify_keybindings && !args.app_fixture {
                eprintln!("The keybindings wire check requires the disposable app fixture.");
                std::process::exit(2);
            }
            if let Err(error) = app::check_read_only_fixture(
                args.server,
                &credential,
                args.app_fixture,
                verify_keybindings,
                screen == app::WORKTREES_SCREEN,
            ) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            if verify_keybindings {
                println!("Native app shell verified all 93 pinned keybinding defaults.");
            } else if screen == app::WORKTREES_SCREEN {
                println!("Native Worktrees settings decoded the live read-only server response.");
            } else if args.app_fixture {
                println!(
                    "Native app shell fixture passed: read-only settings, empty titles, and sample transcript."
                );
            } else {
                println!(
                    "Native app shell fixture passed: read-only settings and empty title probes."
                );
            }
            return;
        }
        let explicit_live =
            args.server_url.is_some() || args.pairing_link.is_some() || args.spawn_server.is_some();
        let live = if !args.app_fixture
            && !args.app_keybindings_scratch
            && (explicit_live || credential.is_empty())
        {
            let Some(config) = live::config::ConfigStore::default_location() else {
                eprintln!("No per-user config directory; set T3_NATIVE_DESKTOP_CONFIG_DIR.");
                std::process::exit(1);
            };
            match app::LaunchPlan::from_request(
                live::store::LaunchRequest {
                    address: Some(args.server),
                    server_url: args.server_url.clone(),
                    pairing_link: args.pairing_link.clone(),
                    spawn_binary: args.spawn_server.clone(),
                    state_dir: args.state_dir.clone(),
                    workspace_dir: args.workspace_dir.clone(),
                },
                config,
            ) {
                Ok(plan) => Some(plan),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(2);
                }
            }
        } else {
            None
        };
        app::run(
            args.server,
            &credential,
            legacy_appearance,
            screen,
            args.app_fixture,
            args.app_keybindings_scratch,
            live,
        );
        return;
    }
    if args.private_bound_acp_handoff_stdin {
        let result =
            bound_acp_project_handoff::BoundAcpProjectHandoff::load_stdin().and_then(|access| {
                let bound_acp_project_handoff::BoundAcpProjectHandoff {
                    project,
                    thread,
                    command,
                    second_command,
                    allow_second_stop,
                    client,
                } = access;
                project_app::BoundComposerHandoff::new(project, thread, &command, client)
                    .and_then(|handoff| {
                        handoff.with_second_command(second_command, allow_second_stop)
                    })
                    .ok_or("The bound ACP handoff was invalid.")
            });
        match result {
            Ok(handoff) => project_app::run(
                thread::Session::disabled_for_bound_composer(),
                args.appearance.unwrap_or(legacy_appearance),
                None,
                None,
                false,
                false,
                project_app::WirePreview::None,
                Some(handoff),
            ),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.native_projects
        || args.check_native_projects
        || args.check_native_project_run
        || args.check_native_project_wire_run
        || args.check_native_project_wire_two_run
        || args.check_native_project_wire_two_approved_files
        || args.check_native_project_wire_stream
        || args.check_native_project_wire_plan
        || args.check_native_project_lifecycle
        || args.check_native_project_draft_lifecycle
    {
        let project_session = || {
            let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
                .map_err(|_| "Native projects require a fresh bootstrap credential.")?;
            if args.check_native_project_wire_stream
                && !read_environment(args.server)
                    .is_ok_and(|d| d.label == WIRE_STREAM_PROJECT_COMPOSER_LABEL)
            {
                return Err(
                    "This check requires the isolated ACP wire streaming project composer.",
                );
            }
            if args.check_native_project_wire_plan {
                if !std::env::var("T3_NATIVE_WIRE_PLAN_LIFECYCLE")
                    .is_ok_and(|lease| lease == nonce && nonce.len() == 64)
                {
                    return Err(
                        "Use the disposable ACP wire plan composer launcher for this check.",
                    );
                }
                if !read_environment(args.server)
                    .is_ok_and(|d| d.label == WIRE_PLAN_PROJECT_COMPOSER_LABEL)
                {
                    return Err("This check requires the isolated ACP wire plan project composer.");
                }
            }
            if args.check_native_project_lifecycle || args.check_native_project_draft_lifecycle {
                let key = if args.check_native_project_draft_lifecycle {
                    "T3_NATIVE_DRAFT_LIFECYCLE"
                } else {
                    "T3_NATIVE_CATALOG_LIFECYCLE"
                };
                let owned_launch =
                    std::env::var(key).is_ok_and(|lease| lease == nonce && nonce.len() == 64);
                if !owned_launch {
                    return Err("Use the disposable catalog lifecycle launcher for this check.");
                }
                let descriptor = read_environment(args.server)
                    .map_err(|_| "Could not verify the isolated metadata server.")?;
                if descriptor.label != "T3 native project metadata" {
                    return Err("The catalog lifecycle check requires plain native metadata.");
                }
            }
            let session = thread::Session::login(args.server, &nonce)
                .map_err(|_| "Could not sign in to the native projects server.")?;
            if !session.can_read_projects() {
                return Err("The server did not enable native project metadata.");
            }
            if args.private_native_wire_two_approved_files
                && !combined_wire_two_scope(
                    session.is_generated_project_composer(),
                    session.can_edit_projects(),
                    session.can_manage_project_drafts(),
                    read_environment(args.server)
                        .ok()
                        .as_ref()
                        .map(|d| d.label.as_str()),
                )
            {
                return Err("The combined preview requires the isolated two-turn ACP composer.");
            }
            if session.is_generated_project_composer()
                && ((args.approved_files_server.is_some()
                    && !args.private_native_wire_two_approved_files)
                    || args.project_git_index
                    || args.project_git_head)
            {
                return Err("Generated composer cannot be combined with local Files or Git.");
            }
            let approved_files = args
                .approved_files_server
                .map(|files_server| {
                    let token = std::env::var("T3_NATIVE_WORKSPACE_TOKEN")
                        .map_err(|_| "A local workspace token is required.")?;
                    approved_files_client(args.server, files_server, &nonce, &token).map(|client| {
                        if args.approved_files_git_compare {
                            client.with_git_compare()
                        } else {
                            client
                        }
                    })
                })
                .transpose()?;
            if args.private_native_wire_two_approved_files
                && !args.check_native_project_wire_two_approved_files
            {
                // Authenticate the independent read-only manifest without reading its files.
                verify_combined_approved_file(
                    approved_files
                        .as_ref()
                        .ok_or("The approved Files listener is required.")?,
                    false,
                )?;
            }
            if let Some(project) = &args.approved_files_project
                && !session
                    .project_snapshot()?
                    .projects
                    .iter()
                    .any(|row| row.id == *project)
            {
                return Err("The Files binding does not name an existing project in this catalog.");
            }
            Ok((session, approved_files))
        };
        let result = project_session().and_then(|(session, approved_files)| {
            if let Some(path) = args.check_native_approved_git_compare.as_deref() {
                session.project_snapshot()?;
                let client = approved_files
                    .as_ref()
                    .ok_or("Approved comparison is not available.")?;
                client.compare_approved_git_index(path)?;
                println!("Compared one approved file with its Git index entry.");
                return Ok(());
            }
            let isolated_mode = || {
                if args.private_native_wire_two_approved_files {
                    // The authenticated admission above already required the exact label.
                    return Ok(project_app::WirePreview::TwoTurn);
                }
                let isolated = session.is_generated_project_composer();
                let descriptor = isolated
                    .then(|| read_environment(args.server).ok())
                    .flatten();
                project_wire_mode(isolated, descriptor.as_ref().map(|d| d.label.as_str()))
            };
            if args.check_native_project_wire_two_approved_files {
                let client = approved_files
                    .as_ref()
                    .ok_or("The approved Files listener is required.")?;
                // Admit Files before any generated writes; never return its data to chat.
                verify_combined_approved_file(client, true)?;
                project_run_check::check_wire_two(&session)?;
                println!("Read launch-approved Files alongside native projects.");
                println!("Native combined composer and approved Files verified.");
                return Ok(());
            }
            if args.check_native_project_draft_lifecycle {
                project_draft_lifecycle_check::check(&session)?;
            } else if args.check_native_project_lifecycle {
                project_lifecycle_check::check(&session)?;
            } else if args.check_native_project_wire_run {
                if isolated_mode()? != project_app::WirePreview::OneTurn {
                    return Err(
                        "This check requires the isolated one-turn ACP wire project composer.",
                    );
                }
                project_run_check::check_wire(&session)?;
            } else if args.check_native_project_wire_two_run {
                if isolated_mode()? != project_app::WirePreview::TwoTurn {
                    return Err(
                        "This check requires the isolated two-turn ACP wire project composer.",
                    );
                }
                project_run_check::check_wire_two(&session)?;
            } else if args.check_native_project_wire_plan {
                project_run_check::check_wire_stream_plan(&session)?;
            } else if args.check_native_project_wire_stream {
                project_run_check::check_wire_stream(&session)?;
                println!("Native ACP client received provisional text and verified Stop and durable history.");
            } else if args.check_native_project_run {
                if session.is_generated_project_composer() {
                    if isolated_mode()? != project_app::WirePreview::None {
                        return Err("Use the explicit ACP wire check for an ACP wire composer.");
                    }
                    project_run_check::check_generated(&session)?;
                } else {
                    project_run_check::check(&session)?;
                }
            } else if args.check_native_projects {
                if let Some(query) = args.check_native_project_transcript_search.as_deref() {
                    let results = session.search_project_transcript(query, false)?;
                    if results.hits.is_empty() {
                        return Err(
                            "The generated query did not match a completed Preview message.",
                        );
                    }
                    println!("Searched completed Preview messages.");
                } else if let Some(thread_id) = args.check_native_project_composer_draft.as_deref()
                {
                    session
                        .project_composer_draft(thread_id)?
                        .ok_or("The native preview thread has no saved unsent draft.")?;
                    println!("Loaded a saved unsent Preview draft.");
                } else if let Some(thread_id) =
                    args.check_native_project_composer_preferences.as_deref()
                {
                    session.project_composer_preferences(thread_id)?;
                    println!("Loaded saved Preview composer preferences.");
                } else if args.check_native_thread_pins {
                    if session.project_thread_pins()?.pins.is_empty() {
                        return Err("No saved pins appeared in the diagnostic catalog.");
                    }
                    println!("Loaded saved thread pins.");
                } else if args.check_native_project_appearance {
                    let mode = resolve_project_appearance(args.appearance, || {
                        if session.is_generated_project_composer() {
                            Ok(None)
                        } else {
                            session.project_appearance()
                        }
                    })?;
                    println!("Native project appearance: {}", appearance_name(mode));
                } else if args.check_native_project_acp_drafts {
                    project_drafts_check::check(&session)?;
                } else if let Some(project_id) = args.check_native_project_git_head.as_deref() {
                    let _ = session.project_git_head(project_id)?;
                    println!("Loaded the linked project Git HEAD without printing its value.");
                } else if let Some(project_id) = args.check_native_project_git_index.as_deref() {
                    let inventory = session.project_git_inventory(project_id)?;
                    if inventory.entries.is_empty() {
                        return Err("The linked project Git index contains no tracked entries.");
                    }
                    println!("Loaded the linked project Git index without reading worktree files.");
                } else if let Some(thread_id) = args.check_native_project_chat.as_deref() {
                    if session
                        .project_chat_history(thread_id, None)?
                        .turns
                        .is_empty()
                    {
                        return Err("The synthetic project thread has no persisted history.");
                    }
                    println!("Loaded persisted synthetic ACP thread history.");
                } else {
                    session.project_snapshot()?;
                    println!("Loaded native project and thread metadata.");
                }
            } else {
                let mode = resolve_project_appearance(args.appearance, || {
                    if session.is_generated_project_composer() {
                        Ok(None)
                    } else {
                        session.project_appearance()
                    }
                })?;
                let wire_preview = isolated_mode()?;
                project_app::run(
                    session,
                    mode,
                    approved_files,
                    args.approved_files_project,
                    args.project_git_index,
                    args.project_git_head,
                    wire_preview,
                    None,
                );
                return Ok(());
            }
            if let Some(client) = approved_files.as_ref() {
                verify_approved_files(client)?;
                println!("Read launch-approved Files alongside native projects.");
            }
            Ok(())
        });
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.approved_files_project.is_some() || args.approved_files_git_compare {
        eprintln!("Project Files binding and comparison require native projects mode.");
        std::process::exit(1);
    }
    let approved_files = args.approved_files_server.map(|files_server| {
        let connect = || {
            if !(args.test_thread || args.check_approved_files_chat) {
                return Err(
                    "Use approved Files only with native projects or the disposable test chat.",
                );
            }
            let chat_nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
                .map_err(|_| "Set a fresh test bootstrap credential before opening the preview.")?;
            let files_token = std::env::var("T3_NATIVE_WORKSPACE_TOKEN")
                .map_err(|_| "A local workspace token is required.")?;
            approved_files_client(args.server, files_server, &chat_nonce, &files_token)
        };
        connect().unwrap_or_else(|error| {
            eprintln!("{error}");
            std::process::exit(1);
        })
    });
    if args.check_approved_files_chat {
        if let Err(error) = headless_approved_files_chat(
            args.server,
            approved_files.expect("clap requires an approved Files server"),
        ) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.check_appearance {
        println!("Native appearance: {}", appearance_name(legacy_appearance));
        return;
    }
    if args.local_workspace || args.check_local_workspace {
        let client = std::env::var("T3_NATIVE_WORKSPACE_TOKEN")
            .map_err(|_| "A local workspace token is required.")
            .and_then(|token| thread::LocalWorkspace::new(args.server, &token));
        match client {
            Ok(client) if args.local_workspace => workspace_app::run(client, legacy_appearance),
            Ok(client) => {
                if let Err(error) = workspace_app::check(&client) {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.check_test_thread_find_history {
        if let Err(error) = headless_thread_find_history(args.server) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.check_test_thread_find {
        if let Err(error) = headless_thread_find(args.server) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.check_test_files {
        if let Err(error) = headless_files(args.server) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.check_test_acp_chat {
        let result =
            test_session(args.server).and_then(|session| fixture_acp_ui::headless_check(&session));
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.check_test_acp_drafts {
        if let Err(error) = headless_acp_drafts(args.server) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(query) = args.search_test_registry {
        match test_session(args.server).and_then(|session| session.search_registry(&query)) {
            Ok(provider_ui::RegistryResults::Disabled) => {
                println!("{}", serde_json::json!({"available":false}))
            }
            Ok(provider_ui::RegistryResults::Available(rows)) => println!(
                "{}",
                serde_json::json!({
                    "available":true,
                    "agents":rows.iter().map(|row| serde_json::json!({"id":row.id,"name":row.name,"version":row.version})).collect::<Vec<_>>()
                })
            ),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.print_test_providers {
        match test_session(args.server).and_then(|session| session.providers()) {
            Ok(entries) => println!(
                "{}",
                serde_json::Value::Array(
                    entries
                        .iter()
                        .map(|entry| serde_json::json!({
                            "name":entry.name(), "driver":entry.driver, "state":entry.state_label(),
                            "enabled":entry.enabled, "installed":entry.installed,
                        }))
                        .collect()
                )
            ),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.print_test_sidebar {
        match test_session(args.server).and_then(|session| session.sidebar()) {
            Ok(data) => println!(
                "{}",
                serde_json::json!({
                    "sequence":data.sequence, "project":data.project_title, "thread":data.thread_title,
                })
            ),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.check_test_history {
        if let Err(error) = headless_history(args.server) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(text) = args.watch_test_message {
        if let Err(error) = headless_watch(args.server, text) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.print_test_thread {
        let transcript =
            test_session(args.server).and_then(|session| match args.send_test_message {
                Some(text) => session.send_and_read(&thread::Draft::new(text)?),
                None => session.transcript(),
            });
        match transcript {
            Ok(transcript) => {
                println!("{}", transcript.title);
                for message in transcript.messages {
                    println!("{}", message.text);
                }
                return;
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    }
    Application::new().run(move |cx: &mut App| {
        appearance::install(cx, legacy_appearance);
        composer::bind(cx);
        let bounds = Bounds::centered(
            None,
            size(
                px(if approved_files.is_some() {
                    1100.
                } else {
                    580.
                }),
                px(if args.test_thread { 520. } else { 330. }),
            ),
            cx,
        );
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                appearance::follow_window(window, cx);
                cx.new(|cx| {
                    let composer = cx.new(composer::Composer::new);
                    let acp_label =
                        cx.new(|cx| composer::Composer::with_placeholder("e.g. Work", true, cx));
                    let acp_id =
                        cx.new(|cx| composer::Composer::with_placeholder("acp_work", true, cx));
                    let acp_executable = cx.new(|cx| {
                        composer::Composer::with_placeholder("Executable path", true, cx)
                    });
                    let acp_accent =
                        cx.new(|cx| composer::Composer::with_placeholder("#8B5CF6", true, cx));
                    cx.observe(&acp_accent, |_, _, cx| cx.notify()).detach();
                    for field in [&acp_label, &acp_id, &acp_executable, &acp_accent] {
                        cx.subscribe_in(
                            field,
                            window,
                            |view: &mut Preview, _, _: &composer::SendRequested, window, cx| {
                                view.review_acp_draft(window, cx);
                            },
                        )
                        .detach();
                    }
                    let acp_rename_input = cx.new(|cx| {
                        composer::Composer::with_placeholder("Use the instance ID", true, cx)
                    });
                    cx.subscribe_in(
                        &acp_rename_input,
                        window,
                        |view: &mut Preview, _, _: &composer::SendRequested, window, cx| {
                            view.rename_acp_draft(window, cx);
                        },
                    )
                    .detach();
                    let registry_query = cx
                        .new(|cx| composer::Composer::with_placeholder("Search agents…", true, cx));
                    cx.subscribe(
                        &registry_query,
                        |view: &mut Preview, _, _: &composer::SendRequested, cx| {
                            view.search_registry(cx);
                        },
                    )
                    .detach();
                    cx.observe(&composer, |_, _, cx| cx.notify()).detach();
                    cx.subscribe(
                        &composer,
                        |view: &mut Preview, _, _: &composer::SendRequested, cx| {
                            view.send_draft(cx);
                        },
                    )
                    .detach();
                    let quick_switch_query = cx.new(|cx| {
                        composer::Composer::with_placeholder(
                            "Find the test thread or Providers…",
                            true,
                            cx,
                        )
                    });
                    cx.observe(&quick_switch_query, |_, _, cx| cx.notify())
                        .detach();
                    cx.subscribe_in(
                        &quick_switch_query,
                        window,
                        |view: &mut Preview, _, _: &composer::SendRequested, window, cx| {
                            view.choose_quick_switch(None, window, cx);
                        },
                    )
                    .detach();
                    let thread_find_input = cx.new(|cx| {
                        composer::Composer::with_placeholder("Find in thread…", true, cx)
                    });
                    cx.observe(&thread_find_input, |view: &mut Preview, _, cx| {
                        if view.thread_find_open {
                            view.update_thread_find(cx);
                            cx.notify();
                        }
                    })
                    .detach();
                    cx.subscribe(
                        &thread_find_input,
                        |view: &mut Preview, _, _: &composer::SendRequested, cx| {
                            view.step_thread_find(false, cx);
                        },
                    )
                    .detach();
                    // The first keystroke may precede any focused element.
                    // Keep the opener tied to this window and weak view; the
                    // focused picker handles closing and movement itself.
                    let quick_switch_window = window.window_handle().window_id();
                    let weak_preview = cx.weak_entity();
                    let quick_switch_open_trigger =
                        cx.intercept_keystrokes(move |event, window, cx| {
                            if window.window_handle().window_id() != quick_switch_window {
                                return;
                            }
                            let opened = if quick_switch_chord(&event.keystroke) {
                                weak_preview
                                    .update(cx, |view, cx| view.open_quick_switch(window, cx))
                            } else if thread_find_chord(&event.keystroke) {
                                weak_preview
                                    .update(cx, |view, cx| view.open_thread_find(window, cx))
                            } else {
                                return;
                            };
                            if opened.unwrap_or(false) {
                                cx.stop_propagation();
                            }
                        });
                    let files_panel = cx.new(if approved_files.is_some() {
                        files_panel::Panel::new_local
                    } else {
                        files_panel::Panel::new
                    });
                    cx.subscribe_in(
                        &files_panel,
                        window,
                        |view: &mut Preview, _, _: &files_panel::CloseRequested, window, cx| {
                            view.close_files_panel(window, cx);
                        },
                    )
                    .detach();
                    cx.subscribe_in(
                        &files_panel,
                        window,
                        |view: &mut Preview, _, event: &files_panel::PreviewRequested, _, cx| {
                            view.load_workspace_preview(event, cx);
                        },
                    )
                    .detach();
                    let mut view = Preview {
                        server: args.server,
                        connection: Connection::default(),
                        test_thread: TestThread::Disabled,
                        composer,
                        quick_switch_open: false,
                        quick_switch: quick_switch::State::default(),
                        quick_switch_query,
                        quick_switch_return_focus: None,
                        _quick_switch_open_trigger: quick_switch_open_trigger,
                        thread_find_open: false,
                        thread_find: thread_find::State::default(),
                        thread_find_input,
                        thread_find_controls: std::array::from_fn(|_| cx.focus_handle()),
                        thread_find_history_pending: false,
                        thread_find_history_error: None,
                        thread_find_history_expanded: false,
                        thread_find_open_focus: cx.focus_handle(),
                        thread_find_return_focus: None,
                        approved_files: approved_files.clone(),
                        files_open: false,
                        files_request: 0,
                        files_toggle_focus: cx.focus_handle(),
                        files_resize_focus: cx.focus_handle(),
                        files_preferred_width: files_dock_width::DEFAULT,
                        files_panel,
                        transcript_scroll: ScrollHandle::new(),
                        transcript_copy_focus: HashMap::new(),
                        transcript_copy_feedback: transcript_actions::CopyFeedback::default(),
                        transcript_copy_task: None,
                        live_task: None,
                        live_status: LiveStatus::default(),
                        pending: None,
                        sending: false,
                        send_error: None,
                        acp_chat: args.test_acp_chat,
                        acp_chat_enabled: false,
                        acp_profile: thread::AcpFixtureProfile::default(),
                        acp_profile_focus: std::array::from_fn(|_| cx.focus_handle()),
                        acp_model: thread::AcpFixtureModel::default(),
                        acp_model_focus: std::array::from_fn(|_| cx.focus_handle()),
                        acp_turn: None,
                        acp_stop: fixture_acp_ui::Stop::None,
                        acp_stop_focus: cx.focus_handle(),
                        history_pending: false,
                        history_error: None,
                        sidebar: None,
                        sidebar_visible: true,
                        sidebar_focus: cx.focus_handle(),
                        sidebar_toggle_focus: cx.focus_handle(),
                        project_expanded: true,
                        project_focus: cx.focus_handle(),
                        sidebar_thread_focus: cx.focus_handle(),
                        transcript_focus: cx.focus_handle(),
                        provider_screen: ProviderScreen::Closed,
                        provider_selected: 0,
                        provider_request: 0,
                        providers_focus: cx.focus_handle(),
                        appearance_focus: std::array::from_fn(|_| cx.focus_handle()),
                        back_focus: cx.focus_handle(),
                        provider_row_focus: Vec::new(),
                        registry_screen: RegistryScreen::Closed,
                        registry_query,
                        registry_link_focus: cx.focus_handle(),
                        registry_back_focus: cx.focus_handle(),
                        registry_search_focus: cx.focus_handle(),
                        registry_request: 0,
                        registry_row_focus: Vec::new(),
                        acp_draft: None,
                        acp_saved: None,
                        acp_save_request: 0,
                        acp_save_focus: cx.focus_handle(),
                        acp_remove_candidate: None,
                        acp_remove_pending: false,
                        acp_remove_error: None,
                        acp_remove_row_focus: HashMap::new(),
                        acp_remove_cancel_focus: cx.focus_handle(),
                        acp_remove_confirm_focus: cx.focus_handle(),
                        acp_rename_target: None,
                        acp_rename_pending: false,
                        acp_rename_error: None,
                        acp_rename_row_focus: HashMap::new(),
                        acp_rename_cancel_focus: cx.focus_handle(),
                        acp_rename_save_focus: cx.focus_handle(),
                        acp_rename_input,
                        acp_origin_row: None,
                        acp_local_focus: cx.focus_handle(),
                        acp_add_argument_focus: cx.focus_handle(),
                        acp_executable,
                        acp_arguments: Vec::new(),
                        acp_next_argument: 0,
                        acp_label,
                        acp_id,
                        acp_accent,
                        acp_clear_accent_focus: cx.focus_handle(),
                        acp_back_focus: cx.focus_handle(),
                        acp_cancel_focus: cx.focus_handle(),
                        acp_next_focus: cx.focus_handle(),
                    };
                    view.refresh(cx);
                    if args.test_thread {
                        view.load_test_thread(cx);
                    }
                    view
                })
            },
        );
        match result {
            Ok(_) => cx.activate(true),
            Err(error) => {
                eprintln!("Could not open preview window: {error}");
                cx.quit();
            }
        }
    });
}

#[cfg(test)]
mod catalog_lifecycle_cli_tests {
    use super::*;

    #[test]
    fn catalog_lifecycle_is_an_exclusive_headless_action() {
        let lifecycle = "--check-native-project-lifecycle";
        assert!(
            Args::try_parse_from(["app", lifecycle])
                .unwrap()
                .check_native_project_lifecycle
        );
        for other in [
            "--native-projects",
            "--check-native-projects",
            "--check-native-project-run",
            "--check-native-project-wire-run",
            "--check-native-project-wire-two-run",
            "--local-workspace",
            "--check-local-workspace",
            "--test-thread",
            "--app",
        ] {
            assert!(Args::try_parse_from(["app", lifecycle, other]).is_err());
        }
        assert!(
            Args::try_parse_from([
                "app",
                lifecycle,
                "--approved-files-server",
                "http://127.0.0.1:43832",
            ])
            .is_err()
        );
        assert!(Args::try_parse_from(["app", lifecycle, "--appearance", "dark"]).is_err());
        let draft = "--check-native-project-draft-lifecycle";
        assert!(
            Args::try_parse_from(["app", draft])
                .unwrap()
                .check_native_project_draft_lifecycle
        );
        for other in [
            lifecycle,
            "--native-projects",
            "--check-native-projects",
            "--check-native-project-run",
            "--check-native-project-wire-two-run",
            "--local-workspace",
            "--test-thread",
            "--app",
        ] {
            assert!(Args::try_parse_from(["app", draft, other]).is_err());
        }
        assert!(
            Args::try_parse_from([
                "app",
                draft,
                "--approved-files-server",
                "http://127.0.0.1:43832",
            ])
            .is_err()
        );
    }
}

#[cfg(test)]
mod quick_switch_chord_tests {
    use super::quick_switch_chord;

    #[test]
    fn only_the_pinned_platform_modifier_and_k_open_quick_switch() {
        use gpui::Keystroke;
        assert!(quick_switch_chord(
            &Keystroke::parse("secondary-k").unwrap()
        ));
        for other in ["k", "secondary-shift-k", "secondary-alt-k", "secondary-j"] {
            assert!(!quick_switch_chord(&Keystroke::parse(other).unwrap()));
        }
    }
}

#[cfg(test)]
mod approved_files_tests {
    use super::*;

    #[test]
    fn workspace_requires_an_exact_http_loopback_origin() {
        for ok in ["http://127.0.0.1:9131", "http://[::1]:9131"] {
            assert!(workspace_origin(ok).is_ok());
        }
        for invalid in [
            "127.0.0.1:9131",
            "https://127.0.0.1:9131",
            "http://localhost:9131",
            "http://192.168.0.1:9131",
            "http://127.0.0.1:09131",
            "http://127.0.0.1:0",
            "http://127.0.0.1:9131/",
            "http://127.0.0.1:9131?query=1",
            "http://name@127.0.0.1:9131",
        ] {
            assert!(workspace_origin(invalid).is_err());
        }
    }

    #[test]
    fn approved_files_require_separate_address_and_credential() {
        let chat = "127.0.0.1:8123".parse().unwrap();
        let workspace = "127.0.0.1:8124".parse().unwrap();
        let chat_nonce = "a".repeat(64);
        let file_token = "b".repeat(64);
        assert!(approved_files_client(chat, chat, &chat_nonce, &file_token).is_err());
        assert!(approved_files_client(chat, workspace, &chat_nonce, &chat_nonce).is_err());
        assert!(approved_files_client(chat, workspace, &chat_nonce, &file_token).is_ok());
    }

    #[test]
    fn native_project_modes_accept_approved_files_without_fixture_chat_flags() {
        for mode in [
            "--native-projects",
            "--check-native-projects",
            "--check-native-project-run",
        ] {
            let args = [
                "app",
                "--approved-files-server",
                "http://127.0.0.1:8131",
                mode,
            ];
            assert!(Args::try_parse_from(args).is_ok());
            for conflict in [
                "--test-thread",
                "--check-approved-files-chat",
                "--local-workspace",
                "--check-local-workspace",
                "--check-appearance",
            ] {
                assert!(Args::try_parse_from(args.into_iter().chain([conflict])).is_err());
            }
        }
    }

    #[test]
    fn check_is_explicit_and_incompatible_with_other_modes() {
        assert!(Args::try_parse_from(["app", "--check-approved-files-chat"]).is_err());
        for other in [
            "--local-workspace",
            "--check-test-files",
            "--test-thread",
            "--check-appearance",
        ] {
            assert!(
                Args::try_parse_from([
                    "app",
                    "--approved-files-server",
                    "http://127.0.0.1:8131",
                    "--check-approved-files-chat",
                    other
                ])
                .is_err()
            );
        }
        assert!(
            Args::try_parse_from([
                "app",
                "--approved-files-server",
                "http://127.0.0.1:8131",
                "--test-thread",
                "--test-acp-chat"
            ])
            .is_ok()
        );
    }
}

#[cfg(test)]
mod project_wire_mode_tests {
    use super::*;
    use project_app::WirePreview;

    #[test]
    fn isolated_wire_modes_require_exact_distinct_labels_and_capability() {
        for (label, mode) in [
            (GENERATED_PROJECT_COMPOSER_LABEL, WirePreview::None),
            (WIRE_PROJECT_COMPOSER_LABEL, WirePreview::OneTurn),
            (WIRE_TWO_PROJECT_COMPOSER_LABEL, WirePreview::TwoTurn),
            (WIRE_STREAM_PROJECT_COMPOSER_LABEL, WirePreview::TwoTurn),
            (WIRE_PLAN_PROJECT_COMPOSER_LABEL, WirePreview::TwoTurn),
        ] {
            assert_eq!(project_wire_mode(true, Some(label)), Ok(mode));
            assert_eq!(project_wire_mode(false, Some(label)), Ok(WirePreview::None));
        }
        for label in [
            None,
            Some("T3 ACP wire two-turn project composer "),
            Some("T3 ACP wire two-turn project composer preview"),
            Some("T3 acp wire two-turn project composer"),
            Some("wire-two-turn"),
            Some("T3 ACP wire plan project composer "),
            Some("T3 ACP wire plan preview"),
        ] {
            assert!(project_wire_mode(true, label).is_err());
        }
    }

    #[test]
    fn combined_admission_is_exact_and_never_reuses_an_old_mode() {
        fn allowed(extra: &[&str]) -> bool {
            let command = Args::command();
            let Ok(parsed) = command.clone().try_get_matches_from(
                ["app", "--private-native-wire-two-approved-files"]
                    .into_iter()
                    .chain(extra.iter().copied()),
            ) else {
                return false;
            };
            let args = Args::from_arg_matches(&parsed).unwrap();
            combined_native_launch_allowed(&args, &command, &parsed)
        }
        let window = "--native-projects";
        let headless = "--check-native-project-wire-two-approved-files";
        let separate = [
            "--server=127.0.0.1:43831",
            "--approved-files-server=http://127.0.0.1:43832",
        ];
        for option in [window, headless] {
            let valid = [separate[0], separate[1], option];
            assert!(allowed(&valid));
            for extra in [
                "--project-git-index",
                "--approved-files-git-compare",
                "--check-native-project-wire-two-run",
                "--check-sample-terminal",
            ] {
                assert!(!allowed(&[valid[0], valid[1], valid[2], extra]));
            }
            assert!(!allowed(&[separate[1], option]));
            assert!(!allowed(&[separate[0], option]));
            assert!(!allowed(&[
                separate[0],
                "--approved-files-server=http://127.0.0.1:43831",
                option,
            ]));
        }
        assert!(!allowed(&separate));
        assert!(Args::try_parse_from(["app", separate[0], separate[1], headless]).is_err());
        assert!(
            Args::try_parse_from([
                "app",
                separate[0],
                separate[1],
                "--check-native-project-wire-two-run",
            ])
            .is_err()
        );
        assert!(combined_wire_two_scope(
            true,
            false,
            false,
            Some(WIRE_TWO_PROJECT_COMPOSER_LABEL)
        ));
        for state in [
            (true, false, false, Some(WIRE_STREAM_PROJECT_COMPOSER_LABEL)),
            (true, false, false, Some(WIRE_PLAN_PROJECT_COMPOSER_LABEL)),
            (false, false, false, Some(WIRE_TWO_PROJECT_COMPOSER_LABEL)),
            (true, true, false, Some(WIRE_TWO_PROJECT_COMPOSER_LABEL)),
            (true, false, true, Some(WIRE_TWO_PROJECT_COMPOSER_LABEL)),
            (true, false, false, None),
        ] {
            assert!(!combined_wire_two_scope(state.0, state.1, state.2, state.3));
        }
    }

    #[test]
    fn wire_diagnostics_are_explicit_and_mutually_exclusive() {
        let one = "--check-native-project-wire-run";
        let two = "--check-native-project-wire-two-run";
        let stream = "--check-native-project-wire-stream";
        assert!(
            Args::try_parse_from(["app", stream])
                .unwrap()
                .check_native_project_wire_stream
        );
        for other in [one, two, "--native-projects", "--local-workspace", "--app"] {
            assert!(Args::try_parse_from(["app", stream, other]).is_err());
            assert!(Args::try_parse_from(["app", other, stream]).is_err());
        }
        let plan = "--check-native-project-wire-plan";
        assert!(
            Args::try_parse_from(["app", plan])
                .unwrap()
                .check_native_project_wire_plan
        );
        for other in [
            one,
            two,
            stream,
            "--native-projects",
            "--local-workspace",
            "--app",
            "--check-native-project-lifecycle",
            "--check-native-project-draft-lifecycle",
        ] {
            assert!(Args::try_parse_from(["app", plan, other]).is_err());
            assert!(Args::try_parse_from(["app", other, plan]).is_err());
        }
        assert!(Args::try_parse_from(["app", plan, "--appearance=dark"]).is_err());
        let old = Args::try_parse_from(["app", one]).unwrap();
        let new = Args::try_parse_from(["app", two]).unwrap();
        assert!(old.check_native_project_wire_run && !old.check_native_project_wire_two_run);
        assert!(new.check_native_project_wire_two_run && !new.check_native_project_wire_run);
        for conflict in [
            one,
            "--check-native-project-run",
            "--native-projects",
            "--check-native-projects",
            "--local-workspace",
            "--test-thread",
        ] {
            assert!(Args::try_parse_from(["app", two, conflict]).is_err());
            assert!(Args::try_parse_from(["app", conflict, two]).is_err());
        }
    }
}

#[cfg(test)]
mod project_appearance_flag_tests {
    use super::*;

    #[test]
    fn project_launch_uses_override_then_saved_preference_then_dark() {
        assert_eq!(
            resolve_project_appearance(Some(Appearance::Dark), || {
                panic!("An explicit launch override should not inspect or write preferences")
            }),
            Ok(Appearance::Dark),
        );
        assert_eq!(
            resolve_project_appearance(None, || Ok(Some(Appearance::System))),
            Ok(Appearance::System),
        );
        assert_eq!(
            resolve_project_appearance(None, || Ok(None)),
            Ok(Appearance::Dark)
        );
        assert_eq!(
            resolve_project_appearance(None, || Err("failed")),
            Err("failed")
        );
    }

    #[test]
    fn project_appearance_diagnostic_requires_explicit_project_mode_and_no_competing_check() {
        let flag = "--check-native-project-appearance";
        assert!(Args::try_parse_from(["app", flag]).is_err());
        let entry = ["app", "--check-native-projects", flag];
        assert_eq!(Args::try_parse_from(entry).unwrap().appearance, None);
        assert_eq!(
            Args::try_parse_from(entry.into_iter().chain(["--appearance=dark"]))
                .unwrap()
                .appearance,
            Some(Appearance::Dark),
        );
        for conflicting in [
            vec!["--check-native-project-chat", "thread"],
            vec!["--check-native-project-acp-drafts"],
            vec![
                "--check-native-project-git-index",
                "15cb42f2-1ae1-4940-977b-ce5449cdb173",
            ],
            vec!["--approved-files-server", "http://127.0.0.1:8131"],
        ] {
            assert!(Args::try_parse_from(entry.into_iter().chain(conflicting)).is_err());
        }
    }
}

#[cfg(test)]
mod project_draft_flag_tests {
    use super::*;

    #[test]
    fn project_draft_diagnostic_is_explicit_and_not_a_files_or_chat_check() {
        let flag = "--check-native-project-acp-drafts";
        assert!(Args::try_parse_from(["app", flag]).is_err());
        let entry = ["app", "--check-native-projects", flag];
        assert!(Args::try_parse_from(entry).is_ok());
        for conflicting in [
            ["--check-native-project-chat", "thread"],
            ["--approved-files-server", "http://127.0.0.1:8131"],
        ] {
            assert!(Args::try_parse_from(entry.into_iter().chain(conflicting)).is_err());
        }
    }
}

#[cfg(test)]
mod sidebar_toggle_tests {
    use super::{KeyDownEvent, sidebar_toggle_chord};
    use gpui::Keystroke;

    #[test]
    fn sidebar_accepts_only_unrepeated_platform_modifier_b() {
        let check = |raw, is_held| {
            sidebar_toggle_chord(&KeyDownEvent {
                keystroke: Keystroke::parse(raw).unwrap(),
                is_held,
            })
        };
        assert!(check("secondary-b", false));
        assert!(!check("secondary-b", true));
        for other in ["b", "secondary-alt-b", "secondary-shift-b", "secondary-k"] {
            assert!(!check(other, false));
        }
        #[cfg(target_os = "macos")]
        assert!(!check("ctrl-b", false));
        #[cfg(not(target_os = "macos"))]
        assert!(!check("cmd-b", false));
    }
}

#[cfg(test)]
mod scripted_engine_mode_tests {
    use super::*;

    #[test]
    fn fixture_mode_does_not_accept_other_desktop_arguments() {
        let parse = |args: &[&str]| {
            parse_scripted_engine_fixture(
                &args
                    .iter()
                    .map(std::ffi::OsString::from)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(parse(&["--native-projects"]), Ok(None));
        assert_eq!(
            parse(&[SCRIPTED_ENGINE_FIXTURE_FLAG]),
            Ok(Some(ScriptedEngineLaunch::ReadOnly { headless: false }))
        );
        assert_eq!(
            parse(&[SCRIPTED_ENGINE_FIXTURE_FLAG, "--headless"]),
            Ok(Some(ScriptedEngineLaunch::ReadOnly { headless: true }))
        );
        assert_eq!(
            parse(&[INTERACTIVE_SCRIPTED_ENGINE_FIXTURE_FLAG, "--headless"]),
            Ok(Some(ScriptedEngineLaunch::Interactive { headless: true }))
        );
        assert!(
            parse(&[
                INTERACTIVE_SCRIPTED_ENGINE_FIXTURE_FLAG,
                SCRIPTED_ENGINE_FIXTURE_FLAG
            ])
            .is_err()
        );
        assert!(parse(&[INTERACTIVE_SCRIPTED_ENGINE_FIXTURE_FLAG, "--app"]).is_err());
        assert!(
            parse(&[
                "--server",
                "127.0.0.1:43831",
                INTERACTIVE_SCRIPTED_ENGINE_FIXTURE_FLAG
            ])
            .is_err()
        );
        assert!(parse(&[SCRIPTED_ENGINE_FIXTURE_FLAG, "--server", "127.0.0.1:1"]).is_err());
        assert!(parse(&["--native-projects", SCRIPTED_ENGINE_FIXTURE_FLAG]).is_err());
        assert!(parse(&[SCRIPTED_ENGINE_FIXTURE_FLAG, "--headless", "--headless"]).is_err());
        assert_eq!(
            parse(&[INTERACTIVE_STOP_SCRIPTED_ENGINE_FIXTURE_FLAG, "--headless"]),
            Ok(Some(ScriptedEngineLaunch::InteractiveStop {
                headless: true
            }))
        );
        assert!(
            parse(&[
                INTERACTIVE_STOP_SCRIPTED_ENGINE_FIXTURE_FLAG,
                INTERACTIVE_SCRIPTED_ENGINE_FIXTURE_FLAG
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "--native-projects",
                INTERACTIVE_STOP_SCRIPTED_ENGINE_FIXTURE_FLAG
            ])
            .is_err()
        );
        assert!(
            parse(&[
                INTERACTIVE_STOP_SCRIPTED_ENGINE_FIXTURE_FLAG,
                "--server",
                "127.0.0.1:1"
            ])
            .is_err()
        );
    }
}
