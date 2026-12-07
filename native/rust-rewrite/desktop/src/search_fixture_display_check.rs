//! Headless acceptance for the dedicated native Find display model.
//! Only the disposable fixture receives these fixed test inputs.

use std::{net::SocketAddr, sync::atomic::AtomicBool};

use crate::{
    search_fixture_diagnostic::{SearchEvent, SearchExit, SearchFixtureClient},
    search_stream_view_state::{SearchState, Snapshot},
};

const FIRST: &str = "02cbf2ae-e85f-4bef-9490-6ce04ebd0008";
const SECOND: &str = "f3a5ed18-6c93-4d5d-b4c8-d191808eef24";
const RUN: &str = "010fc028-b374-4eea-993e-197df746c2ca";

type Check<T> = Result<T, &'static str>;

fn search(client: &SearchFixtureClient, query: &str) -> Check<Vec<SearchEvent>> {
    let mut events = Vec::with_capacity(3);
    let exit = client.search(query, &AtomicBool::new(false), |event| {
        if events.len() < 4 {
            events.push(event);
        }
    })?;
    if exit != SearchExit::Completed {
        return Err("The disposable Find request did not finish normally.");
    }
    Ok(events)
}

fn begin(state: &mut SearchState, query: &str) -> Check<(Option<u64>, u64)> {
    let (prior, next) = state.begin(query);
    next.map(|generation| (prior, generation))
        .ok_or("The Find display rejected a valid fixture query.")
}

fn expect(
    state: &SearchState,
    label: &str,
    selected: Option<(&str, usize)>,
    pending: bool,
    can_step: bool,
) -> Check<()> {
    let selected = selected.map(|(entry, occurrence)| (entry, RUN, occurrence));
    let hit = state
        .current()
        .map(|hit| (hit.entry_id.as_str(), hit.run_id.as_str(), hit.occurrence));
    if state.label() != label
        || hit != selected
        || state.is_pending() != pending
        || state.can_step() != can_step
    {
        return Err("The native Find display did not preserve the expected selection or phase.");
    }
    Ok(())
}

fn read_match_pair(events: &[SearchEvent]) -> Check<(&Snapshot, &Snapshot)> {
    match events {
        [
            SearchEvent::Provisional(provisional),
            SearchEvent::Final(final_frame),
            SearchEvent::Exit(SearchExit::Completed),
        ] if provisional.snapshot_sequence == 7 && final_frame.snapshot_sequence == 7 => {
            Ok((provisional, final_frame))
        }
        _ => Err("The disposable Find did not deliver a same-sequence match pair and Exit."),
    }
}

pub(crate) fn check(server: SocketAddr, credential: &str) -> Check<()> {
    // This client validates descriptor/scope and never falls back to ordinary
    // project, workspace, or provider transport.
    let client = SearchFixtureClient::login(server, credential)?;
    let mut state = SearchState::default();
    expect(&state, "", None, false, false)?;

    let query = "résumé";
    let (_, generation) = begin(&mut state, query)?;
    expect(&state, "Searching…", None, true, false)?;
    let events = search(&client, query)?;
    let (provisional, final_frame) = read_match_pair(&events)?;
    if !state.receive(generation, provisional.clone()) || state.step(false) {
        return Err(
            "Provisional Find did not acknowledge the anchor, or allowed early navigation.",
        );
    }
    expect(
        &state,
        "Match found; counting…",
        Some((FIRST, 0)),
        true,
        false,
    )?;
    if !state.receive(generation, final_frame.clone()) || state.step(false) {
        return Err("The final frame became navigable before its successful Exit.");
    }
    if !state.complete(generation, true) {
        return Err("Final Find did not settle after its successful Exit.");
    }
    expect(&state, "1/3", Some((FIRST, 0)), false, true)?;
    for (backwards, label, entry, occurrence) in [
        (true, "3/3", SECOND, 1), // Previous wraps across rendered rows.
        (false, "1/3", FIRST, 0), // Next wraps back to the first occurrence.
        (false, "2/3", SECOND, 0),
        (false, "3/3", SECOND, 1), // Same row, distinct occurrence.
        (true, "2/3", SECOND, 0),
    ] {
        if !state.step(backwards) {
            return Err("The final Find display did not navigate between occurrences.");
        }
        expect(&state, label, Some((entry, occurrence)), false, true)?;
    }

    // Match text crossing Markdown link display boundaries, not link targets.
    let normalized_query = "then release notes online";
    let (_, old) = begin(&mut state, normalized_query)?;
    let normalized = search(&client, normalized_query)?;
    let (first, final_normalized) = read_match_pair(&normalized)?;
    if !state.receive(old, first.clone()) || final_normalized.total_matches != 1 {
        return Err("Find did not match the fixture's rendered Markdown text.");
    }
    expect(
        &state,
        "Match found; counting…",
        Some((FIRST, 0)),
        true,
        false,
    )?;

    let miss_query = "destination-token";
    let (previous, fresh) = begin(&mut state, miss_query)?;
    if previous != Some(old)
        || old == fresh
        || state.receive(old, final_normalized.clone())
        || state.complete(old, true)
    {
        return Err("A stale Find generation changed the current query.");
    }
    expect(&state, "Searching…", None, true, false)?;
    let missed = search(&client, miss_query)?;
    match missed.as_slice() {
        [
            SearchEvent::Final(frame),
            SearchEvent::Exit(SearchExit::Completed),
        ] if frame.snapshot_sequence == 7
            && frame.total_matches == 0
            && state.receive(fresh, frame.clone()) => {}
        _ => {
            return Err(
                "A hidden link destination matched, or no-match emitted a provisional hit.",
            );
        }
    }
    if !state.complete(fresh, true) || state.step(true) || state.step(false) {
        return Err("An empty Find result did not settle without navigation.");
    }
    expect(&state, "0/0", None, false, false)?;
    println!(
        "Native Find display generations, exact occurrence navigation, and rendered text verified."
    );
    Ok(())
}
