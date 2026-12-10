mod acp_process;
mod provider_probe;
#[cfg(target_os = "linux")]
mod workspace_api;

use std::{
    error::Error,
    fs, io,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

use clap::Parser;
use t3_native_protocol::{Capabilities, EnvironmentDescriptor, Platform};
use t3_native_server::{
    AppState,
    acp_instance_store::{AcpInstanceStore, PROJECT_STORE_FILE, PROJECT_STORE_JOURNAL_FILE},
    auth::{BrowserAuth, routes as auth_routes},
    load_or_create_identity,
    native_project_store::{
        Command, OriginalCreationSource, OriginalDormantRootFacts, OriginalThreadActor,
        ProjectStore, ProviderInstanceKey, ProviderInteractionMode, ProviderRuntimeMode,
        STORE_FILE,
    },
    router,
    services::orch_engine::project_preview::PreviewActor,
};

#[derive(Parser)]
#[command(version, about = "Experimental loopback-only T3 Rust server")]
#[command(group(
    clap::ArgGroup::new("workspace_binding")
        .args(["link_native_project_workspace", "unlink_native_project_workspace"])
        .multiple(false)
))]
struct Args {
    #[arg(
        long,
        default_value = "127.0.0.1:43831",
        default_value_if(
            "enable_search_stream_fixture",
            clap::builder::ArgPredicate::IsPresent,
            Some("127.0.0.1:0")
        ),
        value_parser = parse_loopback
    )]
    listen: SocketAddr,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Enable only native project/thread metadata in a dedicated private state directory.
    #[arg(long, requires = "state_dir", conflicts_with_all = ["readiness_secret", "test_thread_fixture", "test_turn_submit", "test_acp_drafts", "test_web_startup", "probe_codex_app_server", "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent", "workspace_root"])]
    native_project_metadata: bool,
    /// Enable the in-memory synthetic ACP peer for native project chat. No provider is launched.
    #[arg(long, requires = "native_project_metadata")]
    enable_synthetic_project_chat: bool,
    /// Serve a read-only generated catalog with up to two disposable turns per thread.
    #[arg(long, conflicts_with_all = [
        "state_dir", "native_project_metadata", "enable_synthetic_project_chat",
        "enable_project_acp_drafts", "enable_project_rpc_title_compat",
        "enable_project_rpc_archive_compat", "enable_project_rpc_pin_compat",
        "enable_project_rpc_shell_compat", "enable_project_git_index", "enable_project_git_head",
        "readiness_secret", "test_thread_fixture", "test_dormant_projection", "test_turn_submit",
        "test_acp_drafts", "test_web_startup", "probe_codex_app_server", "probe_mock_codex_turn",
        "probe_mock_codex_interrupt", "probe_acp_agent", "probe_generated_git_status",
        "probe_generated_git_diff", "link_native_project_workspace",
        "unlink_native_project_workspace", "native_project_workspace_path", "workspace_root",
        "workspace_services", "workspace_file", "workspace_git_compare",
    ])]
    enable_generated_project_composer: bool,
    /// Allow the original bounded-history reader on the same disposable
    /// generated composer. Does not enable legacy writes, paging, or RPC.
    #[arg(long, requires = "enable_generated_project_composer", conflicts_with_all = [
        "enable_wire_project_composer", "enable_wire_two_project_composer",
        "enable_wire_stream_project_composer", "enable_wire_plan_project_composer",
        "enable_search_stream_fixture", "state_dir", "native_project_metadata",
        "test_thread_fixture", "test_dormant_projection", "test_web_startup",
        "workspace_root", "workspace_services",
    ])]
    enable_shared_project_history: bool,
    /// Serve one first text turn per seeded thread through an in-memory ACP wire peer.
    #[arg(long, conflicts_with_all = [
        "enable_generated_project_composer",
        "state_dir", "native_project_metadata", "enable_synthetic_project_chat",
        "enable_project_acp_drafts", "enable_project_rpc_title_compat",
        "enable_project_rpc_archive_compat", "enable_project_rpc_pin_compat",
        "enable_project_rpc_shell_compat", "enable_project_git_index", "enable_project_git_head",
        "readiness_secret", "test_thread_fixture", "test_dormant_projection", "test_turn_submit",
        "test_acp_drafts", "test_web_startup", "probe_codex_app_server", "probe_mock_codex_turn",
        "probe_mock_codex_interrupt", "probe_acp_agent", "probe_generated_git_status",
        "probe_generated_git_diff", "link_native_project_workspace",
        "unlink_native_project_workspace", "native_project_workspace_path", "workspace_root",
        "workspace_services", "workspace_file", "workspace_git_compare",
    ])]
    enable_wire_project_composer: bool,
    /// Serve up to two text turns on one disposable ACP wire session per seeded thread.
    #[arg(long, conflicts_with_all = [
        "enable_generated_project_composer", "enable_wire_project_composer",
        "state_dir", "native_project_metadata", "enable_synthetic_project_chat",
        "enable_project_acp_drafts", "enable_project_rpc_title_compat",
        "enable_project_rpc_archive_compat", "enable_project_rpc_pin_compat",
        "enable_project_rpc_shell_compat", "enable_project_git_index", "enable_project_git_head",
        "readiness_secret", "test_thread_fixture", "test_dormant_projection", "test_turn_submit",
        "test_acp_drafts", "test_web_startup", "probe_codex_app_server", "probe_mock_codex_turn",
        "probe_mock_codex_interrupt", "probe_acp_agent", "probe_generated_git_status",
        "probe_generated_git_diff", "link_native_project_workspace",
        "unlink_native_project_workspace", "native_project_workspace_path", "workspace_root",
        "workspace_services", "workspace_file", "workspace_git_compare",
    ])]
    enable_wire_two_project_composer: bool,
    /// Serve two staged ACP preview turns; provisional text is never saved.
    #[arg(long, conflicts_with_all = [
        "enable_generated_project_composer", "enable_wire_project_composer",
        "enable_wire_two_project_composer", "enable_search_stream_fixture",
        "state_dir", "native_project_metadata", "enable_synthetic_project_chat",
        "enable_project_acp_drafts", "enable_project_rpc_title_compat",
        "enable_project_rpc_archive_compat", "enable_project_rpc_pin_compat",
        "enable_project_rpc_shell_compat", "enable_project_git_index", "enable_project_git_head",
        "readiness_secret", "test_thread_fixture", "test_dormant_projection", "test_turn_submit",
        "test_acp_drafts", "test_web_startup", "probe_codex_app_server", "probe_mock_codex_turn",
        "probe_mock_codex_interrupt", "probe_acp_agent", "probe_generated_git_status",
        "probe_generated_git_diff", "link_native_project_workspace",
        "unlink_native_project_workspace", "native_project_workspace_path", "workspace_root",
        "workspace_services", "workspace_file", "workspace_git_compare",
    ])]
    enable_wire_stream_project_composer: bool,
    /// Serve an inert generated ACP plan and text through a disposable wire peer.
    #[arg(long, conflicts_with_all = [
        "enable_generated_project_composer", "enable_wire_project_composer",
        "enable_wire_two_project_composer", "enable_wire_stream_project_composer",
        "enable_search_stream_fixture",
        "state_dir", "native_project_metadata", "enable_synthetic_project_chat",
        "enable_project_acp_drafts", "enable_project_rpc_title_compat",
        "enable_project_rpc_archive_compat", "enable_project_rpc_pin_compat",
        "enable_project_rpc_shell_compat", "enable_project_git_index", "enable_project_git_head",
        "readiness_secret", "test_thread_fixture", "test_dormant_projection", "test_turn_submit",
        "test_acp_drafts", "test_web_startup", "probe_codex_app_server", "probe_mock_codex_turn",
        "probe_mock_codex_interrupt", "probe_acp_agent", "probe_generated_git_status",
        "probe_generated_git_diff", "link_native_project_workspace",
        "unlink_native_project_workspace", "native_project_workspace_path", "workspace_root",
        "workspace_services", "workspace_file", "workspace_git_compare",
    ])]
    enable_wire_plan_project_composer: bool,
    /// Serve an isolated search stream backed only by generated in-memory data.
    #[arg(long, conflicts_with_all = [
        "state_dir", "native_project_metadata", "enable_synthetic_project_chat",
        "enable_generated_project_composer", "enable_wire_project_composer",
        "enable_wire_two_project_composer", "enable_project_acp_drafts",
        "enable_project_rpc_title_compat", "enable_project_rpc_archive_compat",
        "enable_project_rpc_pin_compat", "enable_project_rpc_shell_compat",
        "enable_project_git_index", "enable_project_git_head", "readiness_secret",
        "test_thread_fixture", "test_dormant_projection", "test_turn_submit",
        "test_acp_drafts", "test_web_startup", "probe_codex_app_server",
        "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent",
        "probe_generated_git_status", "probe_generated_git_diff",
        "link_native_project_workspace", "unlink_native_project_workspace",
        "native_project_workspace_path", "workspace_root", "workspace_services",
        "workspace_file", "workspace_git_compare",
    ])]
    enable_search_stream_fixture: bool,
    /// Serve only scoped original dormant thread creation in a new disposable catalog.
    #[arg(long, conflicts_with_all = [
        "state_dir", "native_project_metadata", "enable_synthetic_project_chat",
        "enable_generated_project_composer", "enable_shared_project_history",
        "enable_wire_project_composer", "enable_wire_two_project_composer",
        "enable_wire_stream_project_composer", "enable_wire_plan_project_composer",
        "enable_search_stream_fixture", "enable_project_acp_drafts",
        "enable_project_rpc_title_compat", "enable_project_rpc_archive_compat",
        "enable_project_rpc_pin_compat", "enable_project_rpc_shell_compat",
        "enable_project_git_index", "enable_project_git_head", "readiness_secret",
        "test_thread_fixture", "test_dormant_projection", "test_turn_submit",
        "test_acp_drafts", "test_web_startup", "probe_codex_app_server",
        "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent",
        "probe_acp_json", "probe_generated_git_status", "probe_generated_git_diff",
        "link_native_project_workspace", "unlink_native_project_workspace",
        "native_project_workspace_path", "workspace_root", "workspace_services",
        "native_keybindings_scratch", "workspace_file", "workspace_git_compare",
    ])]
    enable_project_rpc_dormant_create: bool,
    /// Serve the original event-backed shell and dormant create in disposable state.
    #[arg(long, conflicts_with_all = [
        "state_dir", "native_project_metadata", "enable_synthetic_project_chat",
        "enable_generated_project_composer", "enable_shared_project_history",
        "enable_wire_project_composer", "enable_wire_two_project_composer",
        "enable_wire_stream_project_composer", "enable_wire_plan_project_composer",
        "enable_search_stream_fixture", "enable_project_acp_drafts", "enable_project_rpc_dormant_create",
        "enable_project_rpc_title_compat", "enable_project_rpc_archive_compat",
        "enable_project_rpc_pin_compat", "enable_project_rpc_shell_compat",
        "enable_project_git_index", "enable_project_git_head", "readiness_secret",
        "test_thread_fixture", "test_dormant_projection", "test_turn_submit",
        "test_acp_drafts", "test_web_startup", "probe_codex_app_server",
        "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent",
        "probe_acp_json", "probe_generated_git_status", "probe_generated_git_diff",
        "link_native_project_workspace", "unlink_native_project_workspace",
        "native_project_workspace_path", "workspace_root", "workspace_services",
        "native_keybindings_scratch", "workspace_file", "workspace_git_compare",
    ])]
    enable_project_rpc_event_shell: bool,
    /// Manage disabled custom ACP configuration drafts, without launching an executable.
    #[arg(long, requires = "native_project_metadata")]
    enable_project_acp_drafts: bool,
    /// Enable the title-only native thread edit over the original dispatch RPC.
    #[arg(long, requires = "native_project_metadata")]
    enable_project_rpc_title_compat: bool,
    /// Enable archived-state commands on the original dispatch RPC in a non-chat native catalog.
    #[arg(
        long,
        requires = "native_project_metadata",
        conflicts_with = "enable_synthetic_project_chat"
    )]
    enable_project_rpc_archive_compat: bool,
    /// Enable pin/unpin on the original dispatch RPC in a non-chat native catalog.
    #[arg(
        long,
        requires = "native_project_metadata",
        conflicts_with = "enable_synthetic_project_chat"
    )]
    enable_project_rpc_pin_compat: bool,
    /// Disclose stored workspace paths on the original shell HTTP format for project-only catalogs.
    #[arg(long, requires = "native_project_metadata")]
    enable_project_rpc_shell_compat: bool,
    /// Read the index only for a linked workspace; no Git process or working-file reads.
    #[arg(long, requires = "native_project_metadata")]
    enable_project_git_index: bool,
    /// Read a linked workspace's current Git branch label on Linux without running Git.
    #[arg(long, requires = "native_project_metadata")]
    enable_project_git_head: bool,
    #[arg(long, env = "T3_NATIVE_DESKTOP_READINESS_SECRET", hide = true)]
    readiness_secret: Option<String>,
    /// Enable a synthetic, read-only transcript in a disposable environment.
    #[arg(long)]
    test_thread_fixture: bool,
    /// Serve one generated dormant thread projection in fresh, disposable state.
    #[arg(long, requires = "state_dir", conflicts_with_all = [
        "native_project_metadata", "readiness_secret", "test_thread_fixture",
        "test_turn_submit", "test_acp_drafts", "test_web_startup",
        "probe_codex_app_server", "probe_mock_codex_turn", "probe_mock_codex_interrupt",
        "probe_acp_agent", "probe_generated_git_status", "probe_generated_git_diff",
        "link_native_project_workspace", "unlink_native_project_workspace", "workspace_root",
    ])]
    test_dormant_projection: bool,
    /// Allow a signed-in test client to send plain text to the fixed echo fixture.
    #[arg(long, requires = "test_thread_fixture")]
    test_turn_submit: bool,
    /// Allow an authenticated client to save inert ACP drafts in temporary storage.
    #[arg(long, requires = "test_thread_fixture")]
    test_acp_drafts: bool,
    /// Advertise protocol 2 and accept a same-origin read-only browser fixture.
    #[arg(long, requires = "test_thread_fixture", conflicts_with_all = ["test_turn_submit", "test_acp_drafts"])]
    test_web_startup: bool,
    /// Check a trusted absolute Codex executable's App Server handshake, then exit.
    #[arg(long, value_name = "ABSOLUTE_EXECUTABLE", conflicts_with_all = ["test_thread_fixture", "test_turn_submit"])]
    probe_codex_app_server: Option<PathBuf>,
    /// Verify an in-memory synthetic Codex protocol turn, then exit.
    #[arg(long, conflicts_with_all = ["probe_codex_app_server", "test_thread_fixture", "test_turn_submit"])]
    probe_mock_codex_turn: bool,
    /// Verify cancellation of an in-memory synthetic Codex protocol turn, then exit.
    #[arg(long, conflicts_with_all = ["probe_codex_app_server", "probe_mock_codex_turn", "test_thread_fixture", "test_turn_submit"])]
    probe_mock_codex_interrupt: bool,
    /// Initialize a trusted local ACP agent and create a disposable session, then exit.
    #[arg(long, value_name = "ABSOLUTE_EXECUTABLE", conflicts_with_all = ["probe_codex_app_server", "probe_mock_codex_turn", "probe_mock_codex_interrupt", "test_thread_fixture", "test_turn_submit"])]
    probe_acp_agent: Option<PathBuf>,
    /// Print only whitelisted startup metadata from the explicit ACP probe.
    #[arg(
        long,
        requires = "probe_acp_agent",
        conflicts_with = "enable_search_stream_fixture"
    )]
    probe_acp_json: bool,
    /// Read Git status from an app-generated disposable repository and exit.
    #[arg(long, conflicts_with_all = ["state_dir", "readiness_secret", "native_project_metadata", "test_thread_fixture", "test_turn_submit", "test_acp_drafts", "test_web_startup", "probe_codex_app_server", "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent", "workspace_root"])]
    probe_generated_git_status: bool,
    /// Compare staged and unstaged diffs in an app-generated disposable Git repository.
    #[arg(long, conflicts_with_all = ["probe_generated_git_status", "state_dir", "readiness_secret", "native_project_metadata", "test_thread_fixture", "test_turn_submit", "test_acp_drafts", "test_web_startup", "probe_codex_app_server", "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent", "workspace_root"])]
    probe_generated_git_diff: bool,
    /// Link one existing catalog project to local workspace metadata and exit.
    #[arg(long, value_name = "PROJECT_UUID", requires_all = ["state_dir", "native_project_workspace_path"], conflicts_with_all = ["native_project_metadata", "workspace_root", "test_thread_fixture", "test_turn_submit", "test_acp_drafts", "test_web_startup", "readiness_secret", "probe_generated_git_status", "probe_generated_git_diff", "probe_codex_app_server", "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent"])]
    link_native_project_workspace: Option<String>,
    /// Remove a catalog binding only if the saved path exactly matches.
    #[arg(long, value_name = "PROJECT_UUID", requires_all = ["state_dir", "native_project_workspace_path"], conflicts_with_all = ["native_project_metadata", "workspace_root", "test_thread_fixture", "test_turn_submit", "test_acp_drafts", "test_web_startup", "readiness_secret", "probe_generated_git_status", "probe_generated_git_diff", "probe_codex_app_server", "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent"])]
    unlink_native_project_workspace: Option<String>,
    /// An existing canonical directory. Linking never grants file or Git access.
    #[arg(
        long,
        value_name = "ABSOLUTE_CANONICAL_DIRECTORY",
        requires = "workspace_binding"
    )]
    native_project_workspace_path: Option<PathBuf>,
    /// Start isolated Linux workspace mode with an explicit approved root.
    #[arg(
        long,
        value_name = "ABSOLUTE_DIRECTORY",
        requires = "workspace_file",
        conflicts_with_all = [
            "readiness_secret",
            "test_thread_fixture",
            "test_turn_submit",
            "test_acp_drafts",
            "test_web_startup",
            "probe_codex_app_server",
            "probe_mock_codex_turn",
            "probe_mock_codex_interrupt",
            "probe_acp_agent",
        ]
    )]
    workspace_root: Option<PathBuf>,
    /// Serve the real terminal, files, Git, settings and scheduled-task RPC
    /// families for this directory to the bootstrap session. Needs a fresh
    /// T3_NATIVE_DESKTOP_BOOTSTRAP credential and a disposable state directory.
    #[arg(
        long,
        value_name = "ABSOLUTE_DIRECTORY",
        requires = "state_dir",
        conflicts_with_all = [
            "native_project_metadata",
            "workspace_root",
            "test_thread_fixture",
            "test_turn_submit",
            "test_acp_drafts",
            "test_web_startup",
            "readiness_secret",
        ]
    )]
    workspace_services: Option<PathBuf>,
    /// Record scoped browser OTLP traces locally; never forwards to a collector.
    #[arg(long, requires = "workspace_services", conflicts_with = "enable_search_stream_fixture")]
    local_trace_ingest: bool,
    /// Serve an explicitly supplied prebuilt renderer dist on this loopback server.
    #[arg(long, value_name = "ABSOLUTE_DIST", requires = "workspace_services", conflicts_with = "enable_search_stream_fixture")]
    renderer_dist: Option<PathBuf>,
    /// Enable inactive scratch editing in an existing absolute Linux state directory.
    #[arg(long, requires = "workspace_services", conflicts_with_all = [
        "enable_search_stream_fixture", "enable_generated_project_composer",
        "enable_wire_project_composer", "enable_wire_two_project_composer",
        "enable_wire_stream_project_composer", "enable_wire_plan_project_composer",
        "native_project_metadata", "workspace_root", "test_dormant_projection",
        "test_thread_fixture", "test_web_startup", "probe_codex_app_server",
        "probe_mock_codex_turn", "probe_mock_codex_interrupt", "probe_acp_agent",
        "probe_generated_git_status", "probe_generated_git_diff",
        "link_native_project_workspace", "unlink_native_project_workspace",
    ])]
    native_keybindings_scratch: bool,
    /// Approve one relative source file. Repeat for each allowed file.
    #[arg(long, value_name = "RELATIVE_SOURCE_FILE", requires = "workspace_root")]
    workspace_file: Vec<String>,
    /// Allow a literal byte comparison of an approved file with its Git index entry.
    #[arg(long, requires = "workspace_root")]
    workspace_git_compare: bool,
}

fn parse_loopback(input: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = input
        .parse()
        .map_err(|e: std::net::AddrParseError| e.to_string())?;
    if matches!(addr.ip(), IpAddr::V4(ip) if ip.is_loopback())
        || matches!(addr.ip(), IpAddr::V6(ip) if ip.is_loopback())
    {
        Ok(addr)
    } else {
        Err("only loopback addresses are supported in this prototype".into())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    #[cfg(target_os = "linux")]
    let renderer_dist = args
        .renderer_dist
        .as_deref()
        .map(t3_native_server::renderer_static::RendererDist::open)
        .transpose()?;
    #[cfg(not(target_os = "linux"))]
    if args.renderer_dist.is_some() {
        return Err("--renderer-dist requires the Linux descriptor-confined renderer lane.".into());
    }
    if args.enable_project_rpc_event_shell {
        return serve_project_rpc_event_shell(args.listen).await;
    }
    if args.enable_project_rpc_dormant_create {
        return serve_project_rpc_dormant_create(args.listen).await;
    }
    if args.enable_shared_project_history && !args.enable_generated_project_composer {
        return Err("Shared history requires the disposable generated composer.".into());
    }
    if args.enable_search_stream_fixture {
        return serve_search_stream_fixture(args.listen).await;
    }
    let isolated_composer = if args.enable_wire_plan_project_composer {
        Some(IsolatedComposer::WirePlan)
    } else if args.enable_wire_stream_project_composer {
        Some(IsolatedComposer::WireStream)
    } else if args.enable_wire_two_project_composer {
        Some(IsolatedComposer::WireTwo)
    } else if args.enable_wire_project_composer {
        Some(IsolatedComposer::WireOne)
    } else if args.enable_generated_project_composer {
        Some(IsolatedComposer::Generated)
    } else {
        None
    };
    if let Some(composer) = isolated_composer {
        return serve_isolated_project_composer(
            args.listen,
            composer,
            args.enable_shared_project_history,
        )
        .await;
    }
    if args.test_dormant_projection {
        return serve_dormant_projection(
            args.listen,
            args.state_dir
                .as_deref()
                .expect("clap requires a state directory"),
        )
        .await;
    }
    if let Some(project_id) = args
        .link_native_project_workspace
        .as_ref()
        .or(args.unlink_native_project_workspace.as_ref())
    {
        let workspace = args
            .native_project_workspace_path
            .as_deref()
            .ok_or("Specify the canonical workspace directory.")?;
        let removing = args.unlink_native_project_workspace.is_some();
        if removing {
            ProjectStore::validate_workspace_unlink_inputs(project_id, workspace)
                .map_err(|_| "Specify the exact stored workspace path and a valid project UUID.")?;
        } else {
            ProjectStore::validate_workspace_link_inputs(project_id, workspace)
                .map_err(|_| "Specify an existing canonical directory and a valid project UUID.")?;
        }
        let root = project_state_dir(
            args.state_dir
                .as_deref()
                .ok_or("Specify the dedicated existing native project catalog directory.")?,
        )?;
        if !root.join(STORE_FILE).is_file() {
            return Err(
                "Workspace binding changes require an existing native project catalog.".into(),
            );
        }
        let store = ProjectStore::open(&root)?;
        if removing {
            store
                .unlink_project_workspace(project_id, workspace)
                .map_err(|_| "Could not remove the workspace link for this native project.")?;
            println!("Removed the native project's workspace link.");
        } else {
            store
                .link_project_workspace(project_id, workspace)
                .map_err(|_| "Could not link the native project to this workspace.")?;
            println!("Linked the existing native project to a local workspace.");
        }
        return Ok(());
    }
    if args.probe_generated_git_diff {
        let diff = t3_native_server::git_local_probe::generated_diff()
            .await
            .map_err(|_| "The generated Git diff check could not finish.")?;
        println!("{}", serde_json::to_string(&diff)?);
        return Ok(());
    }
    if args.probe_generated_git_status {
        let snapshot = t3_native_server::git_local_probe::generated_status()
            .await
            .map_err(|_| "The generated Git status check could not finish.")?;
        println!("{}", serde_json::to_string(&snapshot)?);
        return Ok(());
    }
    if args.native_project_metadata {
        return serve_project_metadata(
            args.listen,
            args.state_dir
                .as_deref()
                .expect("clap requires a state directory"),
            ProjectModes {
                synthetic_chat: args.enable_synthetic_project_chat,
                acp_drafts: args.enable_project_acp_drafts,
                title_compat: args.enable_project_rpc_title_compat,
                archive_compat: args.enable_project_rpc_archive_compat,
                pin_compat: args.enable_project_rpc_pin_compat,
                shell_compat: args.enable_project_rpc_shell_compat,
                git_index: args.enable_project_git_index,
                git_head: args.enable_project_git_head,
            },
        )
        .await;
    }
    if let Some(root) = &args.workspace_root {
        if std::env::var_os("T3_NATIVE_DESKTOP_BOOTSTRAP").is_some() {
            return Err("Workspace mode cannot be combined with browser bootstrap.".into());
        }
        #[cfg(target_os = "linux")]
        {
            workspace_api::serve(
                args.listen,
                root,
                &args.workspace_file,
                args.workspace_git_compare,
                shutdown(),
            )
            .await?;
            return Ok(());
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root;
            return Err(
                "Approved workspace mode is only available on supported Linux hosts.".into(),
            );
        }
    }
    if let Some(executable) = args.probe_acp_agent {
        let summary = acp_process::probe(&executable).await?;
        if args.probe_acp_json {
            println!("{}", serde_json::to_string(&summary)?);
        } else {
            println!("ACP initialization and session creation passed; no prompt was sent.");
        }
        return Ok(());
    }
    if let Some(executable) = args.probe_codex_app_server {
        provider_probe::probe(&executable).await?;
        println!("Codex App Server handshake passed; no provider turn was started.");
        return Ok(());
    }
    if args.probe_mock_codex_turn {
        let deltas = provider_probe::probe_mock_turn().await?;
        println!(
            "Synthetic Codex protocol turn completed ({deltas} deltas); no executable or provider was used."
        );
        return Ok(());
    }
    if args.probe_mock_codex_interrupt {
        let deltas = provider_probe::probe_mock_interrupt().await?;
        println!(
            "Synthetic Codex protocol turn interrupted ({deltas} delta); no executable or provider was used."
        );
        return Ok(());
    }
    if args.test_acp_drafts && std::env::var_os("T3_NATIVE_DESKTOP_BOOTSTRAP").is_none() {
        return Err("Test ACP drafts require an explicit desktop bootstrap credential.".into());
    }
    if args.test_web_startup && std::env::var_os("T3_NATIVE_DESKTOP_BOOTSTRAP").is_none() {
        return Err("Web startup requires an explicit fixture bootstrap credential.".into());
    }
    let state_dir = args
        .state_dir
        .unwrap_or_else(|| PathBuf::from(".t3-native-state"));
    if args.native_keybindings_scratch && (!cfg!(target_os = "linux") || !state_dir.is_absolute()) {
        return Err(
            "Scratch keybindings require Linux and an explicit absolute state directory.".into(),
        );
    }
    // With scratch opted in, reject a missing, redirected or unsuitable
    // state directory before the generic initializer could touch that path.
    let scratch_admission = args
        .native_keybindings_scratch
        .then(|| {
            t3_native_server::auth::NativeKeybindingsScratchAdmission::pin_existing(&state_dir)
        })
        .transpose()?;
    let id = load_or_create_identity(&state_dir)?;
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "T3 Rust preview".into(),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: (args.test_web_startup
                || args.workspace_services.is_some())
            .then_some(2),
        },
        readiness_secret: args
            .readiness_secret
            .filter(|key| !key.is_empty())
            .map(Into::into),
    };
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    let credential = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP");
    let credential = match &credential {
        Ok(value) => Some(value.as_str()),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.clone().into()),
    };
    if args.test_turn_submit && credential.is_none() {
        return Err(
            "Test turn submission requires an explicit desktop bootstrap credential.".into(),
        );
    }
    let state_dir = state_dir.canonicalize()?;
    let auth = BrowserAuth::new(listener.local_addr()?, id, credential)?.with_server_config(
        state.descriptor.clone(),
        if args.test_web_startup {
            state_dir.clone()
        } else {
            std::env::current_dir()?
        },
        state_dir.clone(),
    );
    let auth = if args.test_thread_fixture {
        auth.with_test_thread_fixture(&state_dir, args.test_turn_submit)?
    } else {
        auth
    };
    let auth = if args.test_acp_drafts {
        auth.with_test_acp_drafts()?
    } else {
        auth
    };
    let auth = if args.test_turn_submit
        && std::env::var_os("T3_NATIVE_TEST_ACP_CHAT").is_some_and(|value| value == "1")
    {
        auth.with_test_acp_chat()?
    } else {
        auth
    };
    let auth = if args.test_web_startup {
        auth.with_test_web_startup()?
    } else {
        auth
    };
    let auth = match &args.workspace_services {
        Some(root) if root.is_absolute() && root.is_dir() => {
            let auth = auth.with_persisted_sessions(&state_dir, credential)?;
            if let Some(url) = auth.startup_pairing_url()? {
                println!("  pairingUrl: {url}");
            }
            auth.with_workspace_services(t3_native_server::services::Lane {
                state_dir: state_dir.clone(),
                workspace_root: root.canonicalize()?,
            })?
        }
        Some(_) => return Err("--workspace-services needs an absolute existing directory.".into()),
        None => auth,
    };
    let auth = if args.local_trace_ingest {
        auth.with_local_trace_ingest()?
    } else {
        auth
    };
    let auth = if let Some(admission) = scratch_admission {
        auth.with_native_keybindings_scratch(admission)?
    } else {
        auth
    };
    eprintln!(
        "Listening on http://{} (Rust preview, loopback only)",
        listener.local_addr()?
    );
    let services = args.workspace_services.is_some();
    if services {
        t3_native_server::services::pull_request_poller::PullRequestSyncReactor::ensure_started(
            &state_dir,
        )?;
    }
    let app = router(state).merge(auth_routes(auth));
    // The signed-URL and discovery routes belong to the lane that mints their
    // claims, so they are served with it and not in a fixture mode.
    let app = if services {
        app.merge(t3_native_server::http_routes::routes(state_dir.clone()))
    } else {
        app
    };
    #[cfg(target_os = "linux")]
    let app = match renderer_dist {
        Some(dist) => dist.mount_for_origin(app, listener.local_addr()?),
        None => app,
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown())
        .await?;
    if services {
        t3_native_server::services::terminal::shutdown(&state_dir);
    }
    Ok(())
}

/// Accept no existing state, even another native fixture. This path never opens
/// any database from the supplied directory; it creates a private random child
/// and drops it when the disposable fixture stops normally.
fn dormant_state_parent(path: &Path) -> io::Result<PathBuf> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use an empty private absolute directory for the dormant projection fixture.",
        )
    };
    if !path.is_absolute() {
        return Err(invalid());
    }
    let directory = path
        .parent()
        .ok_or_else(invalid)?
        .join(path.file_name().ok_or_else(invalid)?);
    let meta = fs::symlink_metadata(&directory).map_err(|_| invalid())?;
    if !meta.is_dir() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(invalid());
        }
    }
    let parent = directory.canonicalize().map_err(|_| invalid())?;
    if parent.parent().is_none()
        || fs::read_dir(&parent)
            .map_err(|_| invalid())?
            .next()
            .is_some()
    {
        return Err(invalid());
    }
    Ok(parent)
}

async fn serve_search_stream_fixture(listen: SocketAddr) -> Result<(), Box<dyn Error>> {
    let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
        .map_err(|_| "The search stream fixture requires an explicit bootstrap credential.")?;
    if nonce.len() != 64
        || nonce.bytes().all(|byte| byte == b'0')
        || !nonce
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("The search stream fixture requires a random bootstrap credential.".into());
    }
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let address = listener.local_addr()?;
    let id = uuid::Uuid::new_v4();
    let auth = BrowserAuth::new(address, id, Some(&nonce))?.with_search_fixture()?;
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "T3 search stream fixture".into(),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: Some(2),
        },
        readiness_secret: None,
    };
    eprintln!("Listening on http://{address} (search stream fixture, loopback only)");
    axum::serve(listener, router(state).merge(auth_routes(auth)))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn serve_project_rpc_dormant_create(listen: SocketAddr) -> Result<(), Box<dyn Error>> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err("The dormant create fixture is supported on Linux and macOS.".into());
    }
    let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
        .map_err(|_| "Dormant create requires an explicit fresh bootstrap credential.")?;
    if nonce.bytes().all(|byte| byte == b'0') {
        return Err("Dormant create requires a random bootstrap credential.".into());
    }
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let id = uuid::Uuid::new_v4();
    let auth = BrowserAuth::new(listener.local_addr()?, id, Some(&nonce))?
        .with_project_rpc_dormant_create()?;
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "T3 dormant thread create fixture".into(),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: None,
        },
        readiness_secret: None,
    };
    eprintln!(
        "Listening on http://{} (Rust preview, loopback only)",
        listener.local_addr()?
    );
    axum::serve(listener, router(state).merge(auth_routes(auth)))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn serve_project_rpc_event_shell(listen: SocketAddr) -> Result<(), Box<dyn Error>> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err("The event-backed shell fixture is supported on Linux and macOS.".into());
    }
    let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
        .map_err(|_| "Event-backed shell requires an explicit fresh bootstrap credential.")?;
    if nonce.bytes().all(|byte| byte == b'0') {
        return Err("Event-backed shell requires a random bootstrap credential.".into());
    }
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let id = uuid::Uuid::new_v4();
    let auth = BrowserAuth::new(listener.local_addr()?, id, Some(&nonce))?
        .with_project_rpc_event_shell()?;
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "T3 event-backed shell fixture".into(),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: Some(2),
        },
        readiness_secret: None,
    };
    eprintln!(
        "Listening on http://{} (Rust preview, loopback only)",
        listener.local_addr()?
    );
    axum::serve(listener, router(state).merge(auth_routes(auth)))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn serve_dormant_projection(
    listen: SocketAddr,
    state_path: &Path,
) -> Result<(), Box<dyn Error>> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err("The dormant projection fixture is supported on Linux and macOS.".into());
    }
    let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
        .map_err(|_| "The dormant projection fixture requires an explicit bootstrap credential.")?;
    if nonce.bytes().all(|byte| byte == b'0') {
        return Err(
            "The dormant projection fixture requires a random bootstrap credential.".into(),
        );
    }
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let id = uuid::Uuid::new_v4();
    // Validate the bootstrap before creating any data. No capability other than
    // the dedicated read-only fixture lane is ever installed on this auth.
    let auth = BrowserAuth::new(listener.local_addr()?, id, Some(&nonce))?;
    let parent = dormant_state_parent(state_path)?;
    let directory = tempfile::Builder::new()
        .prefix("t3-dormant-")
        .tempdir_in(parent)?;
    let store = ProjectStore::open(directory.path())?;
    let project_id = "b3ff42a1-86e2-42ae-9301-9a5dd9647000";
    let thread_id = uuid::Uuid::parse_str("b3ff42a1-86e2-42ae-9301-9a5dd9647001")?;
    store.dispatch(Command::ProjectCreate {
        command_id: uuid::Uuid::new_v4().to_string(),
        project_id: project_id.into(),
        title: "Dormant preview project".into(),
    })?;
    let facts = OriginalDormantRootFacts::new(
        OriginalThreadActor::System,
        OriginalCreationSource::Server,
        ProviderInstanceKey::parse("fixture-acp")?,
        "preview-model",
        ProviderRuntimeMode::ApprovalRequired,
        ProviderInteractionMode::Default,
    )?;
    store.create_original_dormant_root(
        uuid::Uuid::new_v4().to_string(),
        thread_id.to_string(),
        project_id.into(),
        "Dormant preview thread".into(),
        &facts,
    )?;
    let auth = auth.with_test_dormant_projection(store, thread_id)?;
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "T3 dormant projection fixture".into(),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: None,
        },
        readiness_secret: None,
    };
    eprintln!(
        "Listening on http://{} (dormant projection fixture, loopback only)",
        listener.local_addr()?
    );
    axum::serve(listener, router(state).merge(auth_routes(auth)))
        .with_graceful_shutdown(shutdown())
        .await?;
    directory.close()?;
    Ok(())
}

fn seed_generated_catalog(
    store: &ProjectStore,
) -> Result<(uuid::Uuid, Vec<uuid::Uuid>), Box<dyn Error>> {
    use uuid::{Uuid, uuid};

    let project = uuid!("b3ff42a1-86e2-42ae-9301-9a5dd9647100");
    let threads = vec![
        uuid!("b3ff42a1-86e2-42ae-9301-9a5dd9647101"),
        uuid!("b3ff42a1-86e2-42ae-9301-9a5dd9647102"),
    ];
    store.dispatch(Command::ProjectCreate {
        command_id: Uuid::new_v4().to_string(),
        project_id: project.to_string(),
        title: "Generated preview project".into(),
    })?;
    for (index, thread) in threads.iter().enumerate() {
        store.dispatch(Command::ThreadCreate {
            command_id: Uuid::new_v4().to_string(),
            thread_id: thread.to_string(),
            project_id: project.to_string(),
            title: format!("Generated preview thread {}", index + 1),
        })?;
    }
    Ok((project, threads))
}

#[derive(Clone, Copy)]
enum IsolatedComposer {
    Generated,
    WireOne,
    WireTwo,
    WireStream,
    WirePlan,
}

impl IsolatedComposer {
    fn label(self) -> &'static str {
        match self {
            Self::Generated => "generated project composer",
            Self::WireOne => "ACP wire project composer",
            Self::WireTwo => "ACP wire two-turn project composer",
            Self::WireStream => "ACP wire streaming project composer",
            Self::WirePlan => "ACP wire plan project composer",
        }
    }
}

async fn serve_isolated_project_composer(
    listen: SocketAddr,
    composer: IsolatedComposer,
    shared_history: bool,
) -> Result<(), Box<dyn Error>> {
    let mode = composer.label();
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err(format!("The {mode} is supported on Linux and macOS.").into());
    }

    let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
        .map_err(|_| format!("The {mode} requires an explicit bootstrap credential."))?;
    if nonce.bytes().all(|byte| byte == b'0') {
        return Err(format!("The {mode} requires a random bootstrap credential.").into());
    }
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let id = uuid::Uuid::new_v4();
    // Validate bootstrap before creating data. Never load identity, content or
    // a workspace from a caller-supplied path; both stores are disposable.
    let auth = BrowserAuth::new(listener.local_addr()?, id, Some(&nonce))?;
    let mut temp = tempfile::Builder::new();
    temp.prefix("t3-generated-catalog-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        temp.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = temp.tempdir()?;
    let store = ProjectStore::open(directory.path())?;
    let (project, threads) = seed_generated_catalog(&store)?;
    let actor = match composer {
        IsolatedComposer::Generated => {
            PreviewActor::with_two_generated_turns(project, threads).await?
        }
        IsolatedComposer::WireOne => PreviewActor::with_wire_preview(project, threads).await?,
        IsolatedComposer::WireTwo => PreviewActor::with_wire_two_preview(project, threads).await?,
        IsolatedComposer::WireStream => {
            PreviewActor::with_wire_stream_preview(project, threads).await?
        }
        IsolatedComposer::WirePlan => {
            PreviewActor::with_wire_plan_preview(project, threads).await?
        }
    };
    let exit_receipt = actor.exit_receipt();
    let auth = auth.with_generated_project_composer(store, actor)?;
    let auth = if shared_history {
        auth.with_shared_project_history()?
    } else {
        auth
    };
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: format!("T3 {mode}"),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: shared_history.then_some(2),
        },
        readiness_secret: None,
    };
    eprintln!(
        "Listening on http://{} ({mode}, loopback only)",
        listener.local_addr()?
    );
    let result = axum::serve(listener, router(state).merge(auth_routes(auth)))
        .with_graceful_shutdown(shutdown())
        .await;
    exit_receipt.await?;
    result?;
    directory.close()?;
    Ok(())
}

/// Metadata mode has no project roots, real T3 data, or live provider settings.
/// Two exact names reserve storage for disabled custom ACP drafts. Do not
/// initialize an identity in a different app's directory.
fn project_state_dir(path: &Path) -> io::Result<PathBuf> {
    fn invalid() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use a dedicated private absolute directory for native project metadata.",
        )
    }
    fn private(metadata: &fs::Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            metadata.permissions().mode() & 0o077 == 0
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            true
        }
    }

    if !path.is_absolute() {
        return Err(invalid());
    }
    // Rejoin the final component so a trailing slash cannot make the
    // operating system dereference a directory symlink before the check.
    let name = path.file_name().ok_or_else(invalid)?;
    let directory = path.parent().ok_or_else(invalid)?.join(name);
    let meta = fs::symlink_metadata(&directory).map_err(|_| invalid())?;
    if !meta.is_dir() || !private(&meta) {
        return Err(invalid());
    }
    let root = directory.canonicalize().map_err(|_| invalid())?;
    if root.parent().is_none() {
        return Err(invalid());
    }
    let journal = format!("{STORE_FILE}-journal");
    let mut has_acp_state = false;
    for entry in fs::read_dir(&root).map_err(|_| invalid())? {
        let entry = entry.map_err(|_| invalid())?;
        let name = entry.file_name();
        let metadata = fs::symlink_metadata(entry.path()).map_err(|_| invalid())?;
        if !metadata.is_file()
            || (name != STORE_FILE
                && name != "environment-id"
                && name != journal.as_str()
                && name != PROJECT_STORE_FILE
                && name != PROJECT_STORE_JOURNAL_FILE)
        {
            return Err(invalid());
        }
        has_acp_state |= name == PROJECT_STORE_FILE || name == PROJECT_STORE_JOURNAL_FILE;
        if name == "environment-id" && metadata.len() != 37 {
            return Err(invalid());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.nlink() != 1 || metadata.uid() != meta.uid() {
                return Err(invalid());
            }
        }
    }
    // A name on the allowlist is not enough to establish ownership. Validate
    // an existing drafts database before opening project metadata or writing
    // an environment ID, even when the optional ACP routes stay disabled.
    if has_acp_state {
        AcpInstanceStore::validate_existing_project(&root).map_err(|_| invalid())?;
    }
    Ok(root)
}

struct ProjectModes {
    synthetic_chat: bool,
    acp_drafts: bool,
    title_compat: bool,
    archive_compat: bool,
    pin_compat: bool,
    shell_compat: bool,
    git_index: bool,
    git_head: bool,
}

async fn serve_project_metadata(
    listen: SocketAddr,
    state_path: &Path,
    modes: ProjectModes,
) -> Result<(), Box<dyn Error>> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err("Native project metadata is supported on Linux and macOS.".into());
    }
    if modes.git_index && !cfg!(target_os = "linux") {
        return Err("Reading a linked workspace Git index currently requires Linux.".into());
    }
    if modes.git_head && !cfg!(target_os = "linux") {
        return Err("Reading a linked workspace Git branch currently requires Linux.".into());
    }
    let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
        .map_err(|_| "Native project metadata needs a fresh bootstrap credential.")?;
    if nonce.len() != 64
        || !nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || nonce.bytes().all(|b| b == b'0')
    {
        return Err("Native project metadata requires a valid bootstrap credential.".into());
    }
    let state_dir = project_state_dir(state_path)?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let store = ProjectStore::open(&state_dir)?;
    let id = load_or_create_identity(&state_dir)?;
    let state = AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: id.to_string(),
            label: "T3 native project metadata".into(),
            platform: Platform::current(),
            server_version: format!("{}-rust-preview", env!("CARGO_PKG_VERSION")),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: None,
        },
        readiness_secret: None,
    };
    let auth =
        BrowserAuth::new(listener.local_addr()?, id, Some(&nonce))?.with_project_metadata(store)?;
    let auth = if modes.synthetic_chat {
        auth.with_synthetic_project_chat()?
    } else {
        auth
    };
    let auth = if modes.title_compat {
        auth.with_project_rpc_title_compat()?
    } else {
        auth
    };
    let auth = if modes.archive_compat {
        auth.with_project_rpc_archive_compat()?
    } else {
        auth
    };
    let auth = if modes.pin_compat {
        auth.with_project_rpc_pin_compat()?
    } else {
        auth
    };
    let auth = if modes.shell_compat {
        auth.with_project_rpc_shell_compat()?
    } else {
        auth
    };
    let auth = if modes.git_index {
        auth.with_project_git_index()?
    } else {
        auth
    };
    let auth = if modes.git_head {
        auth.with_project_git_head()?
    } else {
        auth
    };
    let auth = if modes.acp_drafts {
        let drafts = AcpInstanceStore::open_project(&state_dir)
            .map_err(|_| "Could not open the dedicated native project ACP draft store.")?;
        auth.with_project_acp_drafts(drafts)?
    } else {
        auth
    };
    eprintln!(
        "Listening on http://{} (Rust preview, loopback only)",
        listener.local_addr()?
    );
    axum::serve(listener, router(state).merge(auth_routes(auth)))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn shutdown() {
    async fn interrupt() -> io::Result<()> {
        tokio::signal::ctrl_c().await
    }
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! { _ = interrupt() => {}, _ = term.recv() => {} }
            return;
        }
    }
    let _ = interrupt().await;
}

#[cfg(test)]
mod project_mode_tests {
    use super::*;

    #[test]
    fn metadata_mode_requires_an_explicit_state_directory_and_excludes_fixtures() {
        assert!(Args::try_parse_from(["app", "--native-project-metadata"]).is_err());
        assert!(Args::try_parse_from(["app", "--enable-project-acp-drafts"]).is_err());
        assert!(
            Args::try_parse_from([
                "app",
                "--native-project-metadata",
                "--state-dir",
                "/not-used",
                "--test-thread-fixture"
            ])
            .is_err()
        );
        assert!(
            Args::try_parse_from([
                "app",
                "--native-project-metadata",
                "--state-dir",
                "/not-used",
                "--workspace-root",
                "/project",
                "--workspace-file",
                "foo.rs"
            ])
            .is_err()
        );
    }

    #[test]
    fn search_stream_fixture_accepts_only_loopback_listen_and_no_other_mode_args() {
        use clap::{CommandFactory, error::ErrorKind};

        const MODE: &str = "--enable-search-stream-fixture";
        assert_eq!(
            Args::try_parse_from(["app", MODE]).unwrap().listen,
            "127.0.0.1:0".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            Args::try_parse_from(["app", MODE, "--listen", "[::1]:48437"])
                .unwrap()
                .listen,
            "[::1]:48437".parse::<SocketAddr>().unwrap()
        );
        for addr in ["0.0.0.0:0", "192.0.2.1:48437", "[::]:0", "localhost:0"] {
            assert_eq!(
                Args::try_parse_from(["app", MODE, "--listen", addr])
                    .err()
                    .unwrap()
                    .kind(),
                ErrorKind::ValueValidation
            );
        }

        // Walk all current CLI args: any new service flag must also conflict
        // with this fixture unless it merely selects the local socket.
        for option in Args::command().get_arguments() {
            let Some(long) = option.get_long() else {
                continue;
            };
            if matches!(
                long,
                "enable-search-stream-fixture" | "listen" | "help" | "version"
            ) {
                continue;
            }
            let flag = format!("--{long}");
            let mut args = vec!["app", MODE, flag.as_str()];
            if option.get_action().takes_values() {
                args.push("/unused");
            }
            assert_eq!(
                Args::try_parse_from(args).err().unwrap().kind(),
                ErrorKind::ArgumentConflict,
                "{flag}"
            );
        }
    }

    #[test]
    fn event_shell_is_explicit_and_excludes_existing_modes_and_caller_state() {
        const EVENT: &str = "--enable-project-rpc-event-shell";
        assert!(
            !Args::try_parse_from(["app"])
                .unwrap()
                .enable_project_rpc_event_shell
        );
        assert!(
            Args::try_parse_from(["app", EVENT, "--listen", "127.0.0.1:0"])
                .unwrap()
                .enable_project_rpc_event_shell
        );
        assert!(Args::try_parse_from(["app", EVENT, "--listen", "0.0.0.0:0"]).is_err());
        for other in [
            &["--enable-project-rpc-dormant-create"][..],
            &["--enable-search-stream-fixture"],
            &["--enable-generated-project-composer"],
            &["--enable-wire-project-composer"],
            &["--native-project-metadata", "--state-dir", "/unused"],
            &["--test-dormant-projection", "--state-dir", "/unused"],
            &["--workspace-services", "/unused", "--state-dir", "/unused"],
            &["--state-dir", "/unused"],
        ] {
            let mut args = vec!["app", EVENT];
            args.extend_from_slice(other);
            assert_eq!(
                Args::try_parse_from(args).err().unwrap().kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{other:?}"
            );
        }
    }

    #[test]
    fn dormant_create_owns_its_generated_scope_and_excludes_other_modes() {
        const CREATE: &str = "--enable-project-rpc-dormant-create";
        let args = Args::try_parse_from(["app", CREATE, "--listen", "127.0.0.1:0"]).unwrap();
        assert!(args.enable_project_rpc_dormant_create && args.state_dir.is_none());
        assert!(
            !Args::try_parse_from(["app"])
                .unwrap()
                .enable_project_rpc_dormant_create
        );
        assert!(Args::try_parse_from(["app", CREATE, "--listen", "0.0.0.0:0"]).is_err());
        for other in [
            &["--enable-generated-project-composer"][..],
            &["--enable-search-stream-fixture"],
            &["--enable-wire-two-project-composer"],
            &["--native-project-metadata", "--state-dir", "/unused"],
            &["--test-dormant-projection", "--state-dir", "/unused"],
            &["--workspace-services", "/unused", "--state-dir", "/unused"],
            &["--state-dir", "/unused"],
            &["--probe-acp-agent", "/unused"],
        ] {
            let mut argv = vec!["app", CREATE];
            argv.extend_from_slice(other);
            assert_eq!(
                Args::try_parse_from(argv).err().unwrap().kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{other:?}"
            );
        }
    }

    #[test]
    fn shared_history_requires_the_disposable_generated_composer() {
        const SHARED: &str = "--enable-shared-project-history";
        const GENERATED: &str = "--enable-generated-project-composer";
        assert!(Args::try_parse_from(["app", SHARED]).is_err());
        assert!(
            Args::try_parse_from(["app", SHARED, "--enable-wire-stream-project-composer"]).is_err()
        );
        let args =
            Args::try_parse_from(["app", GENERATED, SHARED, "--listen", "127.0.0.1:0"]).unwrap();
        assert!(args.enable_shared_project_history && args.state_dir.is_none());
        assert!(
            Args::try_parse_from(["app", GENERATED, SHARED, "--state-dir", "/unused"]).is_err()
        );
        assert!(Args::try_parse_from(["app", GENERATED, SHARED, "--listen", "0.0.0.0:0"]).is_err());
    }

    #[test]
    fn isolated_composers_are_explicit_loopback_only_and_exclude_all_other_modes() {
        const GENERATED: &str = "--enable-generated-project-composer";
        const WIRE: &str = "--enable-wire-project-composer";
        const WIRE_TWO: &str = "--enable-wire-two-project-composer";
        const WIRE_STREAM: &str = "--enable-wire-stream-project-composer";
        const WIRE_PLAN: &str = "--enable-wire-plan-project-composer";
        let modes = [GENERATED, WIRE, WIRE_TWO, WIRE_STREAM, WIRE_PLAN];
        for mode in modes {
            for other in modes {
                if mode != other {
                    let err = Args::try_parse_from(["app", mode, other]).err().unwrap();
                    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
                }
            }
        }
        let conflicts: &[&[&str]] = &[
            &["--state-dir", "/unused"],
            &["--native-project-metadata", "--state-dir", "/unused"],
            &["--enable-synthetic-project-chat"],
            &["--enable-project-rpc-shell-compat"],
            &["--enable-project-rpc-title-compat"],
            &["--enable-project-rpc-archive-compat"],
            &["--enable-project-rpc-pin-compat"],
            &["--enable-project-acp-drafts"],
            &["--enable-project-git-index"],
            &["--enable-project-git-head"],
            &["--readiness-secret", "unused"],
            &["--test-thread-fixture"],
            &["--test-thread-fixture", "--test-turn-submit"],
            &["--test-thread-fixture", "--test-acp-drafts"],
            &["--test-thread-fixture", "--test-web-startup"],
            &["--test-dormant-projection", "--state-dir", "/unused"],
            &[
                "--workspace-root",
                "/unused",
                "--workspace-file",
                "sample.txt",
            ],
            &[
                "--workspace-root",
                "/unused",
                "--workspace-file",
                "sample.txt",
                "--workspace-git-compare",
            ],
            &["--workspace-services", "/unused", "--state-dir", "/unused"],
            &[
                "--state-dir",
                "/unused",
                "--native-project-workspace-path",
                "/unused",
                "--link-native-project-workspace",
                "12345678-1234-4234-8234-123456789abc",
            ],
            &[
                "--state-dir",
                "/unused",
                "--native-project-workspace-path",
                "/unused",
                "--unlink-native-project-workspace",
                "12345678-1234-4234-8234-123456789abc",
            ],
            &["--probe-codex-app-server", "/unused"],
            &["--probe-acp-agent", "/unused"],
            &["--probe-mock-codex-turn"],
            &["--probe-mock-codex-interrupt"],
            &["--probe-generated-git-status"],
            &["--probe-generated-git-diff"],
        ];
        for flag in modes {
            let args = Args::try_parse_from(["app", flag, "--listen", "127.0.0.1:0"]).unwrap();
            assert_eq!(args.enable_generated_project_composer, flag == GENERATED);
            assert_eq!(args.enable_wire_project_composer, flag == WIRE);
            assert_eq!(args.enable_wire_two_project_composer, flag == WIRE_TWO);
            assert_eq!(
                args.enable_wire_stream_project_composer,
                flag == WIRE_STREAM
            );
            assert_eq!(args.enable_wire_plan_project_composer, flag == WIRE_PLAN);
            assert_eq!(
                Args::try_parse_from(["app", flag, "--enable-search-stream-fixture"])
                    .err()
                    .unwrap()
                    .kind(),
                clap::error::ErrorKind::ArgumentConflict
            );
            assert!(args.state_dir.is_none());
            assert!(!args.native_project_metadata);
            assert!(!args.enable_synthetic_project_chat);
            assert!(Args::try_parse_from(["app", flag, "--listen", "[::1]:0"]).is_ok());
            for nonlocal in ["0.0.0.0:0", "192.0.2.1:0", "[::]:0", "[2001:db8::1]:0"] {
                assert!(Args::try_parse_from(["app", flag, "--listen", nonlocal]).is_err());
            }
            for other in conflicts {
                let mut arguments = vec!["app", flag];
                arguments.extend_from_slice(other);
                assert!(
                    Args::try_parse_from(arguments).is_err(),
                    "{flag}: {other:?}"
                );
            }
        }
    }

    #[test]
    fn generated_catalog_seed_matches_the_actor_allowlist_exactly() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(directory.path()).unwrap();
        let (project, threads) = seed_generated_catalog(&store).unwrap();
        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot.sequence, 3);
        assert_eq!(snapshot.projects.len(), 1);
        assert_eq!(snapshot.projects[0].id, project.to_string());
        assert_eq!(threads.len(), 2);
        assert_eq!(snapshot.threads.len(), threads.len());
        for (thread, id) in snapshot.threads.iter().zip(threads) {
            assert_eq!(thread.project_id, project.to_string());
            assert_eq!(thread.id, id.to_string());
            assert_eq!(thread.archived_sequence, None);
        }
    }

    #[test]
    fn git_branch_read_is_independent_and_requires_explicit_metadata_mode() {
        assert!(Args::try_parse_from(["app", "--enable-project-git-head"]).is_err());
        let args = Args::try_parse_from([
            "app",
            "--native-project-metadata",
            "--state-dir",
            "/unused",
            "--enable-project-git-head",
        ])
        .unwrap();
        assert!(args.enable_project_git_head);
        assert!(!args.enable_project_git_index);
        assert!(!args.enable_synthetic_project_chat);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_foreign_state_and_nonprivate_directories() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("project-state");
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            project_state_dir(&path).unwrap(),
            path.canonicalize().unwrap()
        );
        let linked = temp.path().join("linked");
        symlink(&path, &linked).unwrap();
        assert!(project_state_dir(&linked).is_err());
        assert!(project_state_dir(&linked.join("")).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(project_state_dir(&path).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(path.join("generated-unrelated-data"), "fixture").unwrap();
        assert!(project_state_dir(&path).is_err());
        assert!(!path.join("environment-id").exists());
        assert!(!path.join(STORE_FILE).exists());
    }
    #[cfg(unix)]
    #[test]
    fn rejects_reserved_draft_filenames_without_proven_identity() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        let drafts = path.join(PROJECT_STORE_FILE);
        let journal = path.join(PROJECT_STORE_JOURNAL_FILE);
        assert!(project_state_dir(path).is_ok());
        assert!(!drafts.exists());

        fs::write(&journal, "unrelated rollback log").unwrap();
        fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(project_state_dir(path).is_err());
        fs::remove_file(&journal).unwrap();

        let foreign = rusqlite::Connection::open(&drafts).unwrap();
        foreign
            .execute("CREATE TABLE unknown (data TEXT)", [])
            .unwrap();
        drop(foreign);
        fs::set_permissions(&drafts, fs::Permissions::from_mode(0o600)).unwrap();
        let before = fs::read(&drafts).unwrap();
        assert!(project_state_dir(path).is_err());
        assert_eq!(fs::read(&drafts).unwrap(), before);
        assert!(!path.join("environment-id").exists());
        assert!(!path.join(STORE_FILE).exists());

        fs::remove_file(&drafts).unwrap();
        drop(AcpInstanceStore::open_project(path).unwrap());
        assert!(project_state_dir(path).is_ok());
    }
}

#[cfg(all(test, unix))]
mod dormant_state_tests {
    use super::*;
    use std::os::unix::{fs::PermissionsExt as _, fs::symlink};

    #[test]
    fn dormant_parent_requires_empty_private_absolute_directory_without_final_symlink() {
        let private = tempfile::tempdir().unwrap();
        let directory = private.path().join("generated");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            dormant_state_parent(&directory).unwrap(),
            directory.canonicalize().unwrap()
        );
        let alias = private.path().join("link");
        symlink(&directory, &alias).unwrap();
        assert!(dormant_state_parent(&alias).is_err());
        assert!(dormant_state_parent(Path::new("relative")).is_err());
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(dormant_state_parent(&directory).is_err());
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let existing = directory.join("environment-id");
        fs::write(&existing, b"leave me untouched").unwrap();
        assert!(dormant_state_parent(&directory).is_err());
        assert_eq!(fs::read(existing).unwrap(), b"leave me untouched");
    }
}
