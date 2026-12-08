#!/usr/bin/env bash
# Start the native metadata preview without touching existing T3 files.
set +x
set -euo pipefail
umask 077

usage() {
    cat <<'HELP'
Usage: bash tools/run_native_projects.sh [--headless] [--catalog-lifecycle | --draft-lifecycle] [--synthetic-chat | --generated-composer | --wire-composer | --wire-two-composer | --wire-two-with-approved-files | --wire-stream-composer | --wire-plan-composer] [--acp-drafts] [--rpc-title-compat] [--rpc-archive-compat] [--rpc-pin-compat] [--rpc-shell-compat] [--git-index] [--git-head] [--no-build] [--offline] [--appearance=dark|light|system] [--state-dir /absolute/private/directory] [--approved-files-project PROJECT_UUID] [--approved-files-git-compare] [--approved-files /absolute/project relative/source [relative/source ...]]
Without --state-dir, metadata is disposable. Use a dedicated existing
private directory to keep it. Do not point this at existing T3 data.
Metadata never opens project directories or providers. --synthetic-chat
sends plain text to an in-memory test peer, with local transcript storage.
--generated-composer starts a distinct read-only catalog and up to two
generated turns per seeded thread. Stopped turns count toward the limit.
This mode never opens a real provider or caller state.
--wire-composer uses an in-memory ACP peer for one text turn per seeded
thread. It never starts a provider executable or accesses caller state.
--wire-two-composer uses the same isolated ACP preview for up to two text
turns per seeded thread. A stopped turn consumes a slot.
--wire-two-with-approved-files is a separate Linux mode for the disposable
two-turn composer beside one explicitly approved read-only text file.
It requires --approved-files /absolute/project relative/file, last.
The file is not attached to chat. No persisted state, Git, or other modes.
Use --headless to verify both services without printing names or contents.
--wire-stream-composer explicitly stages a visible reply prefix before
settlement in the same disposable, two-turn ACP fixture.
--wire-plan-composer stages reply text and two typed plan revisions in the
disposable two-turn ACP fixture. No provisional text or plan is committed.
--rpc-title-compat allows only the original ticketed thread-title edit;
it does not advertise full original-client or orchestration support.
--rpc-archive-compat adds the original archive and restore commands in a
non-chat catalog. It cannot be used with --synthetic-chat.
--rpc-pin-compat adds the original pin and unpin commands in a non-chat
catalog. It does not expose threads or pin events to original-client reads.
--rpc-shell-compat discloses saved workspace paths to the signed-in
same-origin client for linked project-only catalogs; no threads are served.
--git-index allows reading the tracked-file index of explicitly linked
Linux repositories without invoking Git or reading working-tree files.
--git-head with --git-index adds an explicit Read HEAD control to show
the local branch label or detached state, without resolving refs.
--acp-drafts opts into separately stored, disabled local ACP setup drafts.
It never runs a command or connects to a provider. Do not enter secrets.
--approved-files, if used, must be last and requires Linux. It starts a
separate read-only view of 1 to 32 individually specified files; these
files are never attached to chat or sent to a provider. Avoid sensitive files.
--approved-files-git-compare adds an explicit compare button for those
files only; it compares literal bytes and never starts Git.
With an explicit --state-dir, --approved-files-project limits this view
to an existing catalog project UUID and its threads for this launch only.
--headless --synthetic-chat exercises generated sends, permission choices
and Stop in disposable state. --headless --generated-composer uses the
same desktop Send, Stop and history API against the generated runtime.
--headless --wire-composer checks first-turn Send, Stop and history over
the same desktop API backed by the in-memory ACP transport.
--headless --wire-two-composer checks two turns, both Stop orders, dense
history and exact retries using that same isolated ACP transport.
--headless --catalog-lifecycle checks native rename, archive, restore,
pin, unpin, and replay in a fresh disposable metadata directory, then
restarts the server to verify navigation between two saved threads. It
cannot be combined with persisted state, Files, Git, or chat.
--headless --draft-lifecycle verifies exact saved unsent draft revisions,
archive/restore and clear in disposable synthetic metadata. It never
sends a prompt and cannot be combined with persisted state or other modes.
With --state-dir, headless remains read-only.
HELP
}

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"
state=
build=1
mode=--native-projects
appearance_args=()
appearance_selected=0
cargo_extra=()
server_args=()
synthetic_chat=0
catalog_lifecycle=0
draft_lifecycle=0
generated_composer=0
wire_composer=0
wire_two_composer=0
wire_two_with_approved_files=0
wire_two_files_desktop_args=()
wire_stream_composer=0
wire_plan_composer=0
acp_drafts=0
rpc_title_compat=0
rpc_archive_compat=0
rpc_pin_compat=0
rpc_shell_compat=0
git_index=0
git_head=0
git_index_args=()
# Remove any caller export flags on variables that will hold approved paths.
unset project file workspace_binding
project=
workspace_binding=
manifest=()
workspace_binding_args=()
workspace_git_compare=0
workspace_git_server_args=()
workspace_git_desktop_args=()
while (($#)); do
    case "$1" in
        --headless) mode=--check-native-projects ;;
        --catalog-lifecycle) catalog_lifecycle=1 ;;
        --draft-lifecycle) draft_lifecycle=1 ;;
        --synthetic-chat) synthetic_chat=1 ;;
        --generated-composer) generated_composer=1 ;;
        --wire-composer) wire_composer=1 ;;
        --wire-two-composer) wire_two_composer=1 ;;
        --wire-two-with-approved-files)
            if ((wire_two_with_approved_files)); then usage >&2; exit 2; fi
            wire_two_with_approved_files=1 ;;
        --wire-stream-composer) wire_stream_composer=1 ;;
        --wire-plan-composer) wire_plan_composer=1 ;;
        --acp-drafts) acp_drafts=1 ;;
        --rpc-title-compat) rpc_title_compat=1 ;;
        --rpc-archive-compat) rpc_archive_compat=1 ;;
        --rpc-pin-compat) rpc_pin_compat=1 ;;
        --rpc-shell-compat) rpc_shell_compat=1 ;;
        --git-index) git_index=1 ;;
        --git-head) git_head=1 ;;
        --no-build) build=0 ;;
        --offline) cargo_extra=(--offline) ;;
        --appearance=dark|--appearance=light|--appearance=system)
            appearance_args=(--appearance "${1#*=}"); appearance_selected=1 ;;
        --state-dir)
            if (($# < 2)) || [[ "$2" != /* || -n "$state" ]]; then usage >&2; exit 2; fi
            state="$2"
            shift ;;
        --approved-files-project)
            if (($# < 2)) || [[ -n $workspace_binding ||
                  ! $2 =~ ^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$ ]]; then
                echo 'Use a canonical project UUIDv4 for the Files binding.' >&2
                exit 2
            fi
            workspace_binding=$2
            workspace_binding_args=(--approved-files-project "$workspace_binding")
            shift ;;
        --approved-files-git-compare)
            workspace_git_compare=1 ;;
        --approved-files)
            shift
            if (($# < 2 || $# > 33)) || [[ $1 != /* || $1 == / ]]; then usage >&2; exit 2; fi
            project=$1
            shift
            for file in "$@"; do
                if [[ -z $file || $file == /* || $file == --* ]]; then usage >&2; exit 2; fi
                manifest+=("--workspace-file=$file")
            done
            break ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done

if ((wire_two_with_approved_files)); then
    if [[ -n $state || -n $workspace_binding || -z $project ]] ||
        (( ${#manifest[@]} != 1 || catalog_lifecycle || draft_lifecycle || synthetic_chat ||
           generated_composer || wire_composer || wire_two_composer || wire_stream_composer ||
           wire_plan_composer || acp_drafts || rpc_title_compat || rpc_archive_compat ||
           rpc_pin_compat || rpc_shell_compat || git_index || git_head || workspace_git_compare )); then
        echo 'The combined preview requires exactly one explicitly approved file and no other mode, state, or Git options.' >&2
        exit 2
    fi
    server_args+=(--enable-wire-two-project-composer)
    wire_two_files_desktop_args=(--private-native-wire-two-approved-files)
    if [[ $mode == --check-native-projects ]]; then
        mode=--check-native-project-wire-two-approved-files
    fi
fi

if ((catalog_lifecycle || draft_lifecycle)); then
    if [[ $mode != --check-native-projects || -n $state || -n $project || -n $workspace_binding ]] ||
        ((synthetic_chat || generated_composer || wire_composer || wire_two_composer || wire_stream_composer || wire_plan_composer ||
          acp_drafts || rpc_title_compat || rpc_archive_compat || rpc_pin_compat ||
          rpc_shell_compat || git_index || git_head || workspace_git_compare || appearance_selected ||
          (catalog_lifecycle && draft_lifecycle))); then
        echo 'Catalog lifecycle requires --headless with disposable plain metadata and no extra features.' >&2
        exit 2
    fi
    if ((draft_lifecycle)); then
        mode=--check-native-project-draft-lifecycle
        synthetic_chat=1
    else
        mode=--check-native-project-lifecycle
    fi
fi

if ((generated_composer || wire_composer || wire_two_composer || wire_stream_composer || wire_plan_composer)); then
    if [[ -n $state || -n $project || -n $workspace_binding ]] ||
        ((synthetic_chat || acp_drafts || rpc_title_compat || rpc_archive_compat ||
          rpc_pin_compat || rpc_shell_compat || git_index || git_head || workspace_git_compare ||
          generated_composer + wire_composer + wire_two_composer + wire_stream_composer + wire_plan_composer > 1)); then
        echo 'An isolated composer cannot be combined with another composer, state, legacy chat, compatibility routes, Files, or Git.' >&2
        exit 2
    fi
    if ((wire_plan_composer)); then
        server_args+=(--enable-wire-plan-project-composer)
        if [[ $mode == --check-native-projects ]]; then
            if ((appearance_selected)); then
                echo 'The ACP wire plan headless check does not accept an appearance override.' >&2
                exit 2
            fi
            mode=--check-native-project-wire-plan
        fi
    elif ((wire_stream_composer)); then
        server_args+=(--enable-wire-stream-project-composer)
        if [[ $mode == --check-native-projects ]]; then
            mode=--check-native-project-wire-stream
        fi
    elif ((wire_two_composer)); then
        server_args+=(--enable-wire-two-project-composer)
        if [[ $mode == --check-native-projects ]]; then
            mode=--check-native-project-wire-two-run
        fi
    elif ((wire_composer)); then
        server_args+=(--enable-wire-project-composer)
        if [[ $mode == --check-native-projects ]]; then
            mode=--check-native-project-wire-run
        fi
    else
        server_args+=(--enable-generated-project-composer)
        if [[ $mode == --check-native-projects ]]; then
            mode=--check-native-project-run
        fi
    fi
fi

if ((workspace_git_compare)); then
    if [[ -z $project ]]; then
        echo 'Git comparison requires an explicit Files manifest.' >&2
        exit 2
    fi
    workspace_git_server_args=(--workspace-git-compare)
    workspace_git_desktop_args=(--approved-files-git-compare)
fi

if [[ -n $workspace_binding && ( -z $project || -z $state ) ]]; then
    echo 'Project-scoped Files requires a manifest and an explicit private state directory.' >&2
    exit 2
fi

if ((synthetic_chat)); then server_args+=(--enable-synthetic-project-chat); fi
if ((acp_drafts)); then server_args+=(--enable-project-acp-drafts); fi
if ((rpc_title_compat)); then server_args+=(--enable-project-rpc-title-compat); fi
if ((rpc_archive_compat)); then
    if ((synthetic_chat)); then
        echo 'Original archive commands require a catalog without running chat.' >&2
        exit 2
    fi
    server_args+=(--enable-project-rpc-archive-compat)
fi
if ((rpc_pin_compat)); then
    if ((synthetic_chat)); then
        echo 'Original pin commands require a catalog without running chat.' >&2
        exit 2
    fi
    server_args+=(--enable-project-rpc-pin-compat)
fi
if ((rpc_shell_compat)); then server_args+=(--enable-project-rpc-shell-compat); fi
if ((git_index)); then
    if [[ -z $state ]]; then
        echo 'The Git index requires an explicit private catalog directory.' >&2
        exit 2
    fi
    server_args+=(--enable-project-git-index)
    if [[ $mode == --native-projects ]]; then git_index_args=(--project-git-index); fi
fi

if ((git_head)); then
    if ((! git_index)) || [[ $mode != --native-projects ]]; then
        echo 'The Read HEAD control requires a desktop launch with --git-index.' >&2
        exit 2
    fi
    server_args+=(--enable-project-git-head)
    git_index_args+=(--project-git-head)
fi

case "$(uname -s)" in
    Linux)
        if [[ $mode == --native-projects && -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
            echo 'No Linux desktop session found. Open a desktop terminal or pass --headless.' >&2
            exit 2
        fi ;;
    Darwin)
        if [[ -n $project ]] || ((git_index)); then
            echo 'Approved local files and the Git index currently require Linux.' >&2
            exit 2
        fi ;;
    *) echo 'The native project preview launcher supports Linux and macOS only.' >&2; exit 2 ;;
esac

unset T3_NATIVE_DESKTOP_BOOTSTRAP T3_NATIVE_DESKTOP_READINESS_SECRET \
    T3_NATIVE_WORKSPACE_TOKEN T3_NATIVE_TEST_KEYBINDINGS \
    T3_NATIVE_TEST_ACP_CHAT T3_NATIVE_TEST_PROVIDER_CATALOG \
    T3_NATIVE_CATALOG_LIFECYCLE T3_NATIVE_CATALOG_REOPEN T3_NATIVE_DRAFT_LIFECYCLE nonce workspace_bearer first_nonce reopen
server_target="${CARGO_TARGET_DIR:-"$root/target"}"
desktop_target="${T3_DESKTOP_TARGET_DIR:-"$root/desktop/target"}"
if [[ "$server_target" != /* || "$desktop_target" != /* ]]; then
    echo 'Build-cache overrides must be absolute paths.' >&2
    exit 2
fi
if ((build)); then
    CARGO_TARGET_DIR="$server_target" cargo build --locked -p t3-native-server ${cargo_extra[@]+"${cargo_extra[@]}"}
    CARGO_TARGET_DIR="$desktop_target" cargo build --locked --manifest-path desktop/Cargo.toml ${cargo_extra[@]+"${cargo_extra[@]}"}
fi
server="$server_target/debug/t3-native-server"
desktop="$desktop_target/debug/t3-native-desktop"
if [[ ! -x "$server" || ! -x "$desktop" ]]; then
    echo 'Preview binaries were not found. Try starting without --no-build.' >&2
    exit 1
fi

scratch="$(mktemp -d "${TMPDIR:-/tmp}/t3-native-projects.XXXXXXXX")"
server_pid=
workspace_pid=
desktop_pid=
cleanup() {
    local status=$? pid i running
    trap - EXIT
    trap '' INT TERM HUP
    for pid in "$desktop_pid" "$workspace_pid" "$server_pid"; do
        [[ -z $pid ]] || kill -TERM "$pid" 2>/dev/null || true
    done
    for ((i=0; i<30; i++)); do
        running=0
        for pid in "$desktop_pid" "$workspace_pid" "$server_pid"; do
            if [[ -n $pid ]] && kill -0 "$pid" 2>/dev/null; then running=1; fi
        done
        ((running)) || break
        sleep 0.1
    done
    for pid in "$desktop_pid" "$workspace_pid" "$server_pid"; do
        [[ -n $pid ]] || continue
        kill -KILL "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
    rm -rf -- "$scratch"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

if ((! generated_composer && ! wire_composer && ! wire_two_composer &&
      ! wire_two_with_approved_files && ! wire_stream_composer && ! wire_plan_composer)); then
    if [[ -z "$state" ]]; then
        state="$scratch/state"
        mkdir -- "$state"
        if [[ $mode == --check-native-projects ]] && ((synthetic_chat)); then
            mode=--check-native-project-run
        fi
    fi
    server_args=(--native-project-metadata --state-dir "$state" "${server_args[@]}")
fi
# Scope any temporary files left by interrupted startup beneath this launcher.
# Process logs are private and never used as user-facing error output.
mkdir -- "$scratch/server-tmp" "$scratch/desktop-tmp"
: >"$scratch/server.log"
nonce="$(openssl rand -hex 32)"
[[ "$nonce" =~ ^[0-9a-f]{64}$ ]]
if [[ -n $project ]]; then
    mkdir -- "$scratch/workspace-tmp"
    : >"$scratch/workspace.log"
    : >"$scratch/desktop.log"
    workspace_bearer="$(openssl rand -hex 32)"
    [[ $workspace_bearer =~ ^[0-9a-f]{64}$ && $workspace_bearer != "$nonce" ]]
    TMPDIR="$scratch/workspace-tmp" T3_NATIVE_WORKSPACE_TOKEN="$workspace_bearer" \
        "$server" --listen 127.0.0.1:0 "--workspace-root=$project" "${manifest[@]}" \
        ${workspace_git_server_args[@]+"${workspace_git_server_args[@]}"} \
        >"$scratch/workspace.log" 2>&1 &
    workspace_pid=$!
fi
start_project_server() {
    TMPDIR="$scratch/server-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
        "$server" --listen 127.0.0.1:0 "${server_args[@]}" >"$scratch/server.log" 2>&1 &
    server_pid=$!
}
start_project_server

addr=
workspace_addr=
startup_label='Rust preview'
if ((generated_composer)); then startup_label='generated project composer'; fi
if ((wire_composer)); then startup_label='ACP wire project composer'; fi
if ((wire_two_composer || wire_two_with_approved_files)); then startup_label='ACP wire two-turn project composer'; fi
if ((wire_stream_composer)); then startup_label='ACP wire streaming project composer'; fi
if ((wire_plan_composer)); then startup_label='ACP wire plan project composer'; fi
wait_for_project_listener() {
    local i
    addr=
    for ((i=0; i<100; i++)); do
        addr="$(sed -nE "s/^Listening on http:\/\/(127\.0\.0\.1:[1-9][0-9]{0,4}) \($startup_label, loopback only\)$/\1/p" "$scratch/server.log")"
        if [[ -n $workspace_pid ]]; then
            workspace_addr="$(sed -nE 's/^Workspace listening on (127\.0\.0\.1:[1-9][0-9]{0,4})$/\1/p' "$scratch/workspace.log")"
            kill -0 "$workspace_pid" 2>/dev/null || break
        fi
        kill -0 "$server_pid" 2>/dev/null || break
        if [[ -n $addr && ( -z $workspace_pid || -n $workspace_addr ) ]]; then break; fi
        sleep 0.1
    done
}
wait_for_project_listener
if [[ -n $workspace_pid ]] && {
    [[ ! $workspace_addr =~ ^127\.0\.0\.1:[1-9][0-9]{0,4}$ || $workspace_addr == "$addr" ]] ||
    ! kill -0 "$workspace_pid" 2>/dev/null;
}; then
    echo 'The approved local file server did not start. Check your Linux version and approved file list.' >&2
    exit 1
fi
if [[ ! "$addr" =~ ^127\.0\.0\.1:[1-9][0-9]{0,4}$ ]] || ! kill -0 "$server_pid" 2>/dev/null; then
    if ((wire_composer || wire_two_composer || wire_two_with_approved_files || wire_stream_composer || wire_plan_composer)); then
        echo 'The ACP wire project preview did not start.' >&2
    elif ((generated_composer)); then
        echo 'The generated Rust project preview did not start.' >&2
    else
        echo 'The Rust project preview did not start. Use a dedicated private existing state directory.' >&2
    fi
    exit 1
fi
if [[ -n $workspace_pid ]]; then
    echo 'Approved files are a separate, read-only preview.'
    # Capturing the desktop log also keeps future diagnostic errors from
    # accidentally printing workspace paths, contents or credentials.
    TMPDIR="$scratch/desktop-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
    T3_NATIVE_WORKSPACE_TOKEN="$workspace_bearer" \
        "$desktop" --server "$addr" --approved-files-server "http://$workspace_addr" \
        "$mode" ${wire_two_files_desktop_args[@]+"${wire_two_files_desktop_args[@]}"} \
        ${workspace_binding_args[@]+"${workspace_binding_args[@]}"} \
        ${workspace_git_desktop_args[@]+"${workspace_git_desktop_args[@]}"} \
        ${git_index_args[@]+"${git_index_args[@]}"} \
        ${appearance_args[@]+"${appearance_args[@]}"} >"$scratch/desktop.log" 2>&1 &
elif [[ $mode == --check-native-project-wire-plan ]]; then
    TMPDIR="$scratch/desktop-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
    T3_NATIVE_WIRE_PLAN_LIFECYCLE="$nonce" \
        "$desktop" --server "$addr" "$mode" &
elif ((draft_lifecycle)); then
    TMPDIR="$scratch/desktop-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
    T3_NATIVE_DRAFT_LIFECYCLE="$nonce" \
        "$desktop" --server "$addr" "$mode" &
elif ((catalog_lifecycle)); then
    TMPDIR="$scratch/desktop-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
    T3_NATIVE_CATALOG_LIFECYCLE="$nonce" \
        "$desktop" --server "$addr" "$mode" >"$scratch/catalog-seed.log" 2>&1 &
else
    TMPDIR="$scratch/desktop-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
        "$desktop" --server "$addr" "$mode" ${git_index_args[@]+"${git_index_args[@]}"} \
        ${appearance_args[@]+"${appearance_args[@]}"} &
fi
desktop_pid=$!
status=0
wait "$desktop_pid" 2>/dev/null || status=$?
desktop_pid=
if [[ -n $workspace_pid ]]; then
    if ((status)); then
        echo 'The native projects preview with approved Files did not finish successfully.' >&2
    elif [[ $mode == --check-native-project-wire-two-approved-files ]]; then
        # A zero exit without exactly one receipt is not a verified launch.
        receipt='Native combined composer and approved Files verified.'
        if [[ $(grep -aFxc -- "$receipt" "$scratch/desktop.log" || true) == 1 ]]; then
            printf '%s\n' "$receipt"
        else
            echo 'The combined preview did not confirm both checks.' >&2
            status=1
        fi
    elif [[ $mode != --native-projects ]]; then
        grep -aFx \
            -e 'Loaded native project and thread metadata.' \
            -e 'Native synthetic project streaming and Stop verified.' \
            -e 'Read launch-approved Files alongside native projects.' \
            -- "$scratch/desktop.log" || true
    fi
fi
if ((catalog_lifecycle)); then
    seed_receipt='Native catalog lifecycle verified rename, archive, restore, thread and project pins, and exact replay.'
    reopen_receipt='Native catalog reopened two same-project threads and verified scoped navigation.'
    uuid='[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}'
    reopen="$(sed -nE "s/^reopen:(($uuid:){4}$uuid)$/\1/p" "$scratch/catalog-seed.log")"
    if ((status)) || [[ ! $reopen =~ ^($uuid:){4}$uuid$ ||
        $(grep -aFxc -- "$seed_receipt" "$scratch/catalog-seed.log" || true) != 1 ]]; then
        echo 'The disposable native catalog lifecycle did not produce its expected handoff.' >&2
        exit 1
    fi

    # Retire the original process before reopening its exact owned state.
    kill -TERM "$server_pid" 2>/dev/null || true
    for ((i=0; i<30; i++)); do
        if ! kill -0 "$server_pid" 2>/dev/null; then break; fi
        sleep 0.1
    done
    if kill -0 "$server_pid" 2>/dev/null; then
        echo 'The initial disposable metadata server did not stop.' >&2
        exit 1
    fi
    wait "$server_pid" 2>/dev/null || true
    server_pid=
    first_nonce=$nonce
    nonce="$(openssl rand -hex 32)"
    [[ $nonce =~ ^[0-9a-f]{64}$ && $nonce != "$first_nonce" ]]
    start_project_server
    wait_for_project_listener
    if [[ ! $addr =~ ^127\.0\.0\.1:[1-9][0-9]{0,4}$ ]] || ! kill -0 "$server_pid" 2>/dev/null; then
        echo 'The disposable metadata server did not reopen.' >&2
        exit 1
    fi
    TMPDIR="$scratch/desktop-tmp" T3_NATIVE_DESKTOP_BOOTSTRAP="$nonce" \
    T3_NATIVE_CATALOG_LIFECYCLE="$nonce" T3_NATIVE_CATALOG_REOPEN="$reopen" \
        "$desktop" --server "$addr" "$mode" >"$scratch/catalog-reopen.log" 2>&1 &
    desktop_pid=$!
    wait "$desktop_pid" 2>/dev/null || status=$?
    desktop_pid=
    if ((status)) || [[ $(cat "$scratch/catalog-reopen.log") != "$reopen_receipt" ]]; then
        echo 'The disposable native catalog did not confirm scoped navigation after restart.' >&2
        exit 1
    fi
    printf '%s\n' "$seed_receipt" "$reopen_receipt"
fi
exit "$status"
