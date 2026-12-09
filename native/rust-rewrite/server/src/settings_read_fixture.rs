//! Synthetic settings payload for the pinned read-only settings contract.
//!
//! No user settings, secrets, or paths enter this type. This is a wire
//! projection only: it never configures runtime capability or reads storage.

use serde::Serialize;

/// An encoded preview-only server settings value.
#[must_use]
pub fn read_only_server_settings_fixture() -> ReadOnlyServerSettings {
    ReadOnlyServerSettings {
        favorites: (),
        provider_model_preferences: (),
        worktree_cleanup: (),
        storage_cleanup: StorageCleanup {
            worktree_keep_when: "uncommitted-changes",
            worktree_after_days: (),
            worktree_settled_after_days: (),
            worktree_on_merge: false,
            worktree_on_delete: false,
            worktree_unchanged: false,
            browser_artifacts_after_days: (),
            logs_after_days: (),
        },
        worktrees_directory: "",
        fast_worktree_checkout: false,
        previous_worktrees_directories: [],
        response_streaming_mode: "paragraph",
        agent_feedback: AgentFeedback { mode: "off" },
        enable_provider_update_checks: false,
        continue_threads_after_server_update: false,
        keep_awake_while_agents_work: false,
        require_connect_device_approval: false,
        enable_agent_browser_access: false,
        enable_preview_tunnel: false,
        cloud_speech_credentials: CloudSpeechCredentials {
            openai: "",
            xai: "",
            openrouter: "",
            elevenlabs: "",
        },
        speech_model_id: "handy-computer/parakeet-unified-en-0.6b-gguf",
        speech_acceleration: "auto",
        speech_model_unload_timeout: "min_15",
        speech_project_custom_words: [],
        speech_post_processing_model_selection: (),
        project_agent_browser_access_overrides: EmptyMap {},
        default_auto_pull: false,
        default_project_scripts: [],
        project_script_overrides: EmptyMap {},
        project_auto_pull_overrides: EmptyMap {},
        default_model_selection: (),
        fallback_model_selection: (),
        default_runtime_mode: "approval-required",
        project_settings_overrides: EmptyMap {},
        project_settings_folded: false,
        enable_agent_device_access: false,
        enable_device_support: false,
        device_onboarding_completed: false,
        device_hosts: [],
        eas_device_hosts: [],
        simlock_device_hosts: [],
        simlock_device_hosts_enabled: false,
        sidebar_auto_settle_after_days: (),
        compact_idle_threads: false,
        snooze_limited_threads: false,
        auto_resume_limited_threads: false,
        snooze_presets: [
            SnoozePreset::After { minutes: 60 },
            SnoozePreset::After { minutes: 180 },
            SnoozePreset::At {
                day: "today",
                time: "18:00",
            },
            SnoozePreset::At {
                day: "tomorrow",
                time: "09:00",
            },
            SnoozePreset::At {
                day: "monday",
                time: "09:00",
            },
        ],
        hidden_thread_tags: [],
        hide_tagged_threads: false,
        guest_sharing_enabled: false,
        linked_environments_enabled: false,
        workflows_enabled: false,
        workflow_skipped_runs_kept: 500,
        prompt_suggestions_enabled: false,
        sidebar_auto_settle_keep_pull_requests: false,
        sidebar_auto_settle_on_merge: false,
        background_activity: BackgroundActivity {
            schema_version: 1,
            profile: "balanced",
            overrides: EmptyMap {},
        },
        automatic_git_fetch_interval: 30000,
        provider_health_refresh_interval: 300000,
        background_activity_profile: "balanced",
        default_theme: "",
        default_theme_set_at: "",
        default_appearance: "",
        default_appearance_set_at: "",
        environment_icon: (),
        new_worktrees_start_from_origin: true,
        worktree_submodules: (),
        add_project_base_directory: "",
        ghq_clone_layout: false,
        text_generation_model_selection: TextGenerationModelSelection {
            instance_id: "codex",
            model: "gpt-6-luna",
            options: [ModelOption {
                id: "reasoningEffort",
                value: "low",
            }],
        },
        thread_title_instructions: "",
        branch_naming_mode: "static",
        branch_name_prefix: "t3",
        branch_name_instructions: "",
        remove_agent_credits_on_merge: false,
        source_control_writing_style: SourceControlWritingStyle {
            mode: "repo_conventions",
            custom_instructions: "",
            follow_change_request_templates: true,
        },
        source_control_writer_model_selection: (),
        review_guides_enabled: false,
        review_guide_model_selection: (),
        review_guide_instructions: "",
        pull_request_merge_method: (),
        provider_instances: EmptyMap {},
        observability: Observability {
            otlp_traces_url: "",
            otlp_metrics_url: "",
            otlp_logs_url: "",
        },
        source_control_hosts: EmptyMap {},
        offered_source_control_providers: EmptyMap {},
        usage_limit_sources: EmptyMap {},
        text_generators: EmptyMap {},
        secret_providers: EmptyMap {},
        usage_history_retention_days: 92,
        usage_price_overrides: EmptyMap {},
        usage_model_aliases: EmptyMap {},
        mcp_servers: EmptyMap {},
        disabled_skills: [],
        provider_display_names_migrated: false,
        github_star_prompt_dismissed: false,
        thread_groups_enabled: false,
        mcp_gateway_enabled: false,
        environment_name: "",
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadOnlyServerSettings {
    favorites: (),
    provider_model_preferences: (),
    worktree_cleanup: (),
    storage_cleanup: StorageCleanup,
    worktrees_directory: &'static str,
    fast_worktree_checkout: bool,
    previous_worktrees_directories: [(); 0],
    response_streaming_mode: &'static str,
    agent_feedback: AgentFeedback,
    enable_provider_update_checks: bool,
    continue_threads_after_server_update: bool,
    keep_awake_while_agents_work: bool,
    require_connect_device_approval: bool,
    enable_agent_browser_access: bool,
    enable_preview_tunnel: bool,
    cloud_speech_credentials: CloudSpeechCredentials,
    speech_model_id: &'static str,
    speech_acceleration: &'static str,
    speech_model_unload_timeout: &'static str,
    speech_project_custom_words: [(); 0],
    speech_post_processing_model_selection: (),
    project_agent_browser_access_overrides: EmptyMap,
    default_auto_pull: bool,
    default_project_scripts: [(); 0],
    project_script_overrides: EmptyMap,
    project_auto_pull_overrides: EmptyMap,
    default_model_selection: (),
    fallback_model_selection: (),
    default_runtime_mode: &'static str,
    project_settings_overrides: EmptyMap,
    project_settings_folded: bool,
    enable_agent_device_access: bool,
    enable_device_support: bool,
    device_onboarding_completed: bool,
    device_hosts: [(); 0],
    eas_device_hosts: [(); 0],
    simlock_device_hosts: [(); 0],
    simlock_device_hosts_enabled: bool,
    sidebar_auto_settle_after_days: (),
    compact_idle_threads: bool,
    snooze_limited_threads: bool,
    auto_resume_limited_threads: bool,
    snooze_presets: [SnoozePreset; 5],
    hidden_thread_tags: [(); 0],
    hide_tagged_threads: bool,
    guest_sharing_enabled: bool,
    linked_environments_enabled: bool,
    workflows_enabled: bool,
    workflow_skipped_runs_kept: u32,
    prompt_suggestions_enabled: bool,
    sidebar_auto_settle_keep_pull_requests: bool,
    sidebar_auto_settle_on_merge: bool,
    background_activity: BackgroundActivity,
    automatic_git_fetch_interval: u32,
    provider_health_refresh_interval: u32,
    background_activity_profile: &'static str,
    default_theme: &'static str,
    default_theme_set_at: &'static str,
    default_appearance: &'static str,
    default_appearance_set_at: &'static str,
    environment_icon: (),
    new_worktrees_start_from_origin: bool,
    worktree_submodules: (),
    add_project_base_directory: &'static str,
    ghq_clone_layout: bool,
    text_generation_model_selection: TextGenerationModelSelection,
    thread_title_instructions: &'static str,
    branch_naming_mode: &'static str,
    branch_name_prefix: &'static str,
    branch_name_instructions: &'static str,
    remove_agent_credits_on_merge: bool,
    source_control_writing_style: SourceControlWritingStyle,
    source_control_writer_model_selection: (),
    review_guides_enabled: bool,
    review_guide_model_selection: (),
    review_guide_instructions: &'static str,
    pull_request_merge_method: (),
    provider_instances: EmptyMap,
    observability: Observability,
    source_control_hosts: EmptyMap,
    offered_source_control_providers: EmptyMap,
    usage_limit_sources: EmptyMap,
    text_generators: EmptyMap,
    secret_providers: EmptyMap,
    usage_history_retention_days: u32,
    usage_price_overrides: EmptyMap,
    usage_model_aliases: EmptyMap,
    mcp_servers: EmptyMap,
    disabled_skills: [(); 0],
    provider_display_names_migrated: bool,
    github_star_prompt_dismissed: bool,
    thread_groups_enabled: bool,
    mcp_gateway_enabled: bool,
    environment_name: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Observability {
    otlp_traces_url: &'static str,
    otlp_metrics_url: &'static str,
    otlp_logs_url: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceControlWritingStyle {
    mode: &'static str,
    custom_instructions: &'static str,
    follow_change_request_templates: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TextGenerationModelSelection {
    instance_id: &'static str,
    model: &'static str,
    options: [ModelOption; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelOption {
    id: &'static str,
    value: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BackgroundActivity {
    schema_version: u32,
    profile: &'static str,
    overrides: EmptyMap,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CloudSpeechCredentials {
    openai: &'static str,
    xai: &'static str,
    openrouter: &'static str,
    elevenlabs: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentFeedback {
    mode: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StorageCleanup {
    worktree_keep_when: &'static str,
    worktree_after_days: (),
    worktree_settled_after_days: (),
    worktree_on_merge: bool,
    worktree_on_delete: bool,
    worktree_unchanged: bool,
    browser_artifacts_after_days: (),
    logs_after_days: (),
}

/// Always encodes an empty JSON object, not null.
#[derive(Serialize)]
struct EmptyMap {}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum SnoozePreset {
    After {
        minutes: u32,
    },
    At {
        day: &'static str,
        time: &'static str,
    },
}
