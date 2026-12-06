//! `orchestration.searchThreads`: the message hits of
//! `apps/server/src/orchestration-v2/ThreadSearch.ts`, ranked as
//! `rankMessageMatches` ranks them, with the older-settled rows the shell
//! leaves out.
//!
//! The SQL below is the original's `messageHitsQuery`, clause for clause: the
//! `eligible` CTE, the FTS5 `MATCH` path and the scan path, the async-answer,
//! rolled-back and cancelled exclusions, and the two narrowing `NOT EXISTS`
//! filters. The `rusqlite` build is `bundled` with FTS5, so the trigram index
//! the original's migrations create works here and the index path is the one
//! that runs on a real database.
//!
//! The accented-Latin tables are not transcribed from the original: they are
//! built by folding each character of the same ranges through [`fold`], the
//! port of `foldCharacter`, so the GLOB patterns and the UTF-8 lead-byte test
//! are the original's by construction rather than by copying.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use rusqlite::Connection;
use serde_json::{Value, json};

use super::db::Stored;
use super::fold::{self, decay, string, units};
use super::matcher::{self, Matcher};
use super::snippet;

/// The newest hits read per query (`MESSAGE_HIT_LIMIT`).
const MESSAGE_HIT_LIMIT: i64 = 2000;
/// How many of the newest index hits the filters may pass over
/// (`MESSAGE_CANDIDATE_LIMIT`).
const MESSAGE_CANDIDATE_LIMIT: i64 = 10_000;
/// Without the index, how many of the newest messages a search scans.
const MESSAGE_SCAN_LIMIT: i64 = 20_000;
/// Title rows a client gets per older-settled search.
const OLDER_SETTLED_TITLE_ROWS: usize = 15;
/// `USE_BOOST_LIMIT`.
const USE_BOOST_LIMIT: f64 = 2.5;
/// `PICK_WINDOW_MS`: 21 days.
const PICK_WINDOW_MS: i64 = 21 * 86_400_000;
/// `PICK_PREFIX_MIN_LENGTH`.
const PICK_PREFIX_MIN_LENGTH: usize = 3;
/// `ATTACHMENT_ONLY_BOOTSTRAP_PROMPT`'s own whitespace set, as the original
/// spells it for SQLite's `ltrim`.
const BOOTSTRAP_PREFIX_WHITESPACE: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
const ATTACHMENT_ONLY_BOOTSTRAP_PROMPT: &str = "[User attached one or more files without additional text. Respond using the conversation context and the attached files.]";

/// What the caller asks of [`search`].
pub struct Request {
    pub query: String,
    pub limit: usize,
    /// `None` for every project.
    pub project_ids: Option<Vec<String>>,
    /// Threads the caller already lists, left out before the hit limit.
    pub excluded_thread_ids: Vec<String>,
    /// Off for an agent's search, which has no use for the user's picks.
    pub picks: bool,
}

/// One `OrchestrationThreadSearchMatch`.
pub struct Match {
    pub thread_id: String,
    pub message_id: String,
    pub project_id: String,
    pub source: String,
    pub snippet: String,
    pub message_created_at: Option<String>,
    pub quality: f64,
    pub hits: usize,
}

impl Match {
    pub fn to_json(&self) -> Value {
        json!({
            "hits": self.hits,
            "threadId": self.thread_id,
            "messageId": self.message_id,
            "projectId": self.project_id,
            "source": self.source,
            "snippet": self.snippet,
            "messageCreatedAt": self.message_created_at,
            "quality": self.quality,
        })
    }
}

// ---------------------------------------------------------------------------
// The accented-Latin tables, folded rather than transcribed.
// ---------------------------------------------------------------------------

struct Accents {
    /// For each ASCII letter, the accented characters that fold to it.
    forms: HashMap<char, Vec<char>>,
    /// Every such character, for the `accented` flag.
    all: HashSet<char>,
    /// `MESSAGE_HOLDS_ACCENTED_LATIN`, the UTF-8 lead-byte test.
    holds: String,
}

fn accents() -> &'static Accents {
    static ACCENTS: OnceLock<Accents> = OnceLock::new();
    ACCENTS.get_or_init(|| {
        let mut forms: HashMap<char, Vec<char>> = HashMap::new();
        let mut all = HashSet::new();
        // Latin-1 Supplement and Extended-A/B, then Latin Extended Additional.
        for code in (0xc0u32..0x250).chain(0x1e00..0x1f00) {
            let Some(character) = char::from_u32(code) else {
                continue;
            };
            let folded = string(&fold::fold_search_query(&units(&character.to_string())));
            let mut letters = folded.chars();
            match (letters.next(), letters.next()) {
                (Some(letter), None) if letter.is_ascii_lowercase() => {
                    forms.entry(letter).or_default().push(character);
                    all.insert(character);
                }
                _ => {}
            }
        }
        // `Buffer.from(char).toString("hex", 0, 1)`: the distinct lead bytes.
        let leads: BTreeSet<u8> = all
            .iter()
            .map(|character| character.to_string().as_bytes()[0])
            .collect();
        let holds = leads
            .iter()
            .map(|lead| format!("instr(CAST(message.text AS BLOB), x'{lead:02x}') > 0"))
            .collect::<Vec<_>>()
            .join(" OR ");
        Accents { forms, all, holds }
    })
}

/// `accentInsensitiveGlob`: a GLOB pattern for `token` anywhere, in any case
/// and with or without Latin accents.
fn accent_insensitive_glob(token: &str) -> String {
    let accents = accents();
    let mut pattern = String::from("*");
    for character in token.chars() {
        let folded = string(&fold::fold_search_query(&units(&character.to_string())));
        let mut letters = folded.chars();
        match (letters.next(), letters.next()) {
            (Some(letter), None) if letter.is_ascii_lowercase() => {
                pattern.push('[');
                pattern.push(letter);
                pattern.extend(letter.to_uppercase());
                if let Some(forms) = accents.forms.get(&letter) {
                    pattern.extend(forms.iter().copied());
                }
                pattern.push(']');
            }
            _ => {
                if matches!(character, '*' | '?' | '[') {
                    pattern.push('[');
                    pattern.push(character);
                    pattern.push(']');
                } else {
                    pattern.push(character);
                }
            }
        }
    }
    pattern.push('*');
    pattern
}

/// `character.normalize("NFD").replace(/\p{M}/gu, "")`, derived from the
/// generated fold table rather than from a normalizer the crate does not
/// have. `foldCharacter` is NFKD, lowercase, and three substitutions on top,
/// so the three are undone and the source's case is put back; what is left is
/// NFD-strip for every letter, and differs only for a compatibility
/// character whose NFKD form is one unit (`²` folds to `2` here, where NFD
/// leaves it alone). These spellings only widen a SQL narrowing filter, which
/// the matcher checks again in full.
fn nfd_stripped(character: char) -> String {
    // NFD leaves `foldCharacter`'s own substitutions alone.
    if matches!(
        character,
        'ς' | 'ł' | 'ø' | 'đ' | 'ð' | 'ħ' | 'ı' | '\u{2018}' | '\u{2019}'
    ) {
        return character.to_string();
    }
    let mut encoded = [0u16; 2];
    let encoded = character.encode_utf16(&mut encoded);
    let [unit] = encoded else {
        return character.to_string();
    };
    let folded = fold::folded_unit(*unit);
    if folded == *unit {
        return character.to_string();
    }
    let Some(letter) = char::from_u32(u32::from(folded)) else {
        return character.to_string();
    };
    if character.is_uppercase() {
        letter.to_uppercase().collect()
    } else {
        letter.to_string()
    }
}

/// `shortTokenSpellings`: SQLite's `lower()` folds ASCII only, so a short
/// word is checked as each spelling it can match.
fn short_token_spellings(token: &str) -> Vec<String> {
    let forms = |character: char| -> Vec<String> {
        let plain = nfd_stripped(character);
        vec![
            character.to_string(),
            character.to_uppercase().collect::<String>(),
            plain.clone(),
            plain.to_uppercase(),
        ]
    };
    let mut spellings: Vec<String> = vec![String::new()];
    for character in token.chars() {
        spellings = spellings
            .iter()
            .flat_map(|prefix| {
                forms(character)
                    .into_iter()
                    .map(move |form| format!("{prefix}{form}"))
            })
            .collect();
    }
    // `new Set(...)`: first occurrence wins, order kept.
    let mut seen = HashSet::new();
    spellings.retain(|spelling| seen.insert(spelling.clone()));
    spellings
}

/// The SQL inputs for a message search (`buildMessageSearch`), or `None` when
/// the query has no token long enough to search.
struct MessageSearch {
    /// The FTS5 query, or `None` to scan messages instead.
    match_query: Option<String>,
    hit_limit: i64,
    /// `[{token, accentInsensitive, accented}]`, as JSON.
    substrings: String,
    /// `[[spelling, ...], ...]`, as JSON.
    short_spellings: String,
}

fn build_message_search(query: &str, has_index: bool) -> Option<MessageSearch> {
    let tokens = matcher::message_search_tokens(&units(query));
    if tokens.long.is_empty() {
        return None;
    }
    let spell = |word: &Vec<u16>| string(word);
    let long: Vec<String> = tokens.long.iter().map(spell).collect();
    let short: Vec<String> = tokens.short.iter().map(spell).collect();
    let words: Vec<String> = tokens.words.iter().map(spell).collect();
    // Two-character CJK words are too short for trigrams.
    let indexed = has_index && long.iter().all(|token| token.chars().count() >= 3);
    let narrowing: Vec<&String> = short.iter().filter(|token| token.is_ascii()).collect();
    let phrases = long
        .iter()
        .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    // An exact query's words sit together, so the index reads only hits that
    // hold them that close.
    let near = if tokens.exact && long.len() > 1 {
        // `words.join(" ").length`, in UTF-16 units as JS counts them.
        let joined: usize = words.iter().map(|word| units(word).len()).sum::<usize>()
            + words.len().saturating_sub(1);
        Some(
            joined + (words.len() - 1) * (matcher::EXACT_PHRASE_GAP + matcher::PHRASE_WORD_ACCENTS),
        )
    } else {
        None
    };
    let match_query = if !indexed {
        None
    } else {
        Some(match near {
            None => phrases,
            Some(near) => format!("NEAR({phrases}, {near})"),
        })
    };
    let substring_tokens: Vec<&String> = if indexed {
        narrowing.clone()
    } else {
        long.iter().chain(narrowing.iter().copied()).collect()
    };
    let substrings: Vec<Value> = substring_tokens
        .iter()
        .map(|token| {
            json!({
                "token": token,
                "accentInsensitive": accent_insensitive_glob(token),
                "accented": token.chars().any(|character| accents().all.contains(&character)),
            })
        })
        .collect();
    let short_spellings: Vec<Vec<String>> = short
        .iter()
        .filter(|token| !token.is_ascii())
        .map(|token| short_token_spellings(token))
        .collect();
    Some(MessageSearch {
        match_query,
        hit_limit: if tokens.exact && words.len() > 1 {
            MESSAGE_CANDIDATE_LIMIT
        } else {
            MESSAGE_HIT_LIMIT
        },
        substrings: Value::from(substrings).to_string(),
        short_spellings: serde_json::to_string(&short_spellings).unwrap_or_else(|_| "[]".into()),
    })
}

// ---------------------------------------------------------------------------
// The SQL fragments of `messageSearchIndex.ts`.
// ---------------------------------------------------------------------------

/// `messageSearchText`: a message's text as it reads.
fn message_search_text(row: &str) -> String {
    format!("COALESCE({row}.search_text, json_extract({row}.payload_json, '$.text'))")
}

/// `foldedMessageSearchText`: what the index stores, apostrophes folded.
fn folded_message_search_text(row: &str) -> String {
    let text = message_search_text(row);
    format!("replace(replace({text}, '’', ''''), '‘', '''')")
}

/// `nonPlaceholderMessageCondition`.
fn non_placeholder_message_condition(row: &str) -> String {
    let whitespace = BOOTSTRAP_PREFIX_WHITESPACE.replace('\'', "''");
    let prompt = ATTACHMENT_ONLY_BOOTSTRAP_PROMPT.replace('\'', "''");
    format!(
        "CASE
           WHEN NOT json_valid({row}.payload_json) THEN NULL
           WHEN substr(json_extract({row}.payload_json, '$.text'), 1, 11) = 'Ultrathink:' COLLATE NOCASE
             THEN ltrim(substr(json_extract({row}.payload_json, '$.text'), 12), '{whitespace}')
           ELSE json_extract({row}.payload_json, '$.text')
         END COLLATE BINARY <> '{prompt}'"
    )
}

/// `indexedMessageCondition`.
fn indexed_message_condition(row: &str) -> String {
    let non_placeholder = non_placeholder_message_condition(row);
    format!(
        "{row}.streaming = 0
         AND json_valid({row}.payload_json)
         AND (
           {row}.role = 'assistant'
           OR (
             {row}.role = 'user'
             AND COALESCE(json_extract({row}.payload_json, '$.createdBy'), 'user') = 'user'
           )
         )
         AND NOT EXISTS (
           SELECT 1 FROM orchestration_v2_projection_threads AS subagent_threads
           WHERE subagent_threads.thread_id = {row}.thread_id
             AND json_valid(subagent_threads.payload_json)
             AND json_extract(subagent_threads.payload_json, '$.lineage.relationshipToParent') = 'subagent'
         )
         AND {non_placeholder}"
    )
}

/// `latestUserMessageAt`: when the user last wrote in the thread aliased
/// `threads`; agent notices in the user role do not count.
const LATEST_USER_MESSAGE_AT: &str = "(
  SELECT messages.updated_at
  FROM orchestration_v2_projection_messages AS messages
  WHERE messages.thread_id = threads.thread_id
    AND messages.role = 'user'
    AND COALESCE(json_extract(messages.payload_json, '$.createdBy'), 'user') = 'user'
  ORDER BY messages.updated_at DESC, messages.message_id DESC
  LIMIT 1
)";

/// `messageHitsQuery`, with `?1` the project ids (or NULL), `?2` the excluded
/// ids, `?3` the substrings, `?4` the short spellings, `?5` the hit limit and,
/// on the index path, `?6` the FTS5 query.
fn message_hits_query(match_query: Option<&str>) -> String {
    let text = message_search_text("messages");
    let folded = folded_message_search_text("messages");
    let selected = match match_query {
        None => format!(
            "SELECT
               messages.rowid AS messageRowid,
               messages.message_id AS messageId,
               messages.thread_id AS threadId,
               eligible.project_id AS projectId,
               messages.role AS source,
               {text} AS text,
               messages.created_at AS messageCreatedAt
             FROM orchestration_v2_projection_messages AS messages
             INNER JOIN eligible ON eligible.thread_id = messages.thread_id
             WHERE {condition}
               AND messages.rowid > (
                 SELECT coalesce(max(rowid), 0) FROM orchestration_v2_projection_messages
               ) - {MESSAGE_SCAN_LIMIT}",
            condition = indexed_message_condition("messages")
        ),
        Some(_) => format!(
            "SELECT
               orchestration_v2_message_search.rowid AS messageRowid,
               messages.message_id AS messageId,
               messages.thread_id AS threadId,
               eligible.project_id AS projectId,
               messages.role AS source,
               {text} AS text,
               messages.created_at AS messageCreatedAt
             FROM orchestration_v2_message_search
             INNER JOIN orchestration_v2_projection_messages AS messages
               ON messages.rowid = orchestration_v2_message_search.rowid
             INNER JOIN eligible ON eligible.thread_id = messages.thread_id
             WHERE orchestration_v2_message_search MATCH ?6
               AND orchestration_v2_message_search.rowid >= coalesce((
                 SELECT orchestration_v2_message_search.rowid FROM orchestration_v2_message_search
                 WHERE orchestration_v2_message_search MATCH ?6
                 ORDER BY orchestration_v2_message_search.rowid DESC
                 LIMIT 1 OFFSET {offset}
               ), 0)
               AND {condition}",
            offset = MESSAGE_CANDIDATE_LIMIT - 1,
            condition = non_placeholder_message_condition("messages")
        ),
    };
    let holds_accented = &accents().holds;
    format!(
        "WITH eligible AS MATERIALIZED (
           SELECT threads.thread_id, threads.project_id
           FROM orchestration_v2_projection_threads AS threads
           INNER JOIN projection_projects AS projects
             ON projects.project_id = threads.project_id
           WHERE threads.deleted_at IS NULL
             AND threads.archived_at IS NULL
             AND projects.deleted_at IS NULL
             AND (?1 IS NULL
               OR threads.project_id IN (SELECT value FROM json_each(?1)))
             AND threads.thread_id NOT IN (SELECT value FROM json_each(?2))
             AND json_extract(threads.payload_json, '$.lineage.relationshipToParent')
               IS NOT 'subagent'
             AND json_extract(threads.payload_json, '$.lineage.sideChat') IS NOT 1
         )
         {selected}
           AND messages.message_id NOT LIKE 'async-answer:%'
           AND NOT EXISTS (
             SELECT 1 FROM orchestration_v2_projection_runs AS runs
             WHERE runs.run_id = messages.run_id
               AND (
                 runs.status = 'rolled_back'
                 OR (
                   runs.status = 'cancelled'
                   AND NOT EXISTS (
                     SELECT 1 FROM orchestration_v2_projection_turn_items AS items
                     WHERE items.thread_id = messages.thread_id
                       AND items.type IN ('user_message', 'assistant_message')
                       AND json_valid(items.payload_json)
                       AND json_extract(items.payload_json, '$.messageId') = +messages.message_id
                       AND items.run_id = runs.run_id
                       AND (
                         json_extract(items.payload_json, '$.inputIntent') IS NOT 'queued_turn'
                         OR json_extract(runs.payload_json, '$.startedAt') IS NOT NULL
                       )
                   )
                 )
               )
           )
           AND NOT EXISTS (
             SELECT 1 FROM (SELECT {folded} AS text) AS message,
               json_each(?3) AS substring
             WHERE instr(lower(message.text), json_extract(substring.value, '$.token')) = 0
               AND NOT (
                 (json_extract(substring.value, '$.accented') OR {holds_accented})
                 AND message.text GLOB json_extract(substring.value, '$.accentInsensitive')
               )
           )
           AND NOT EXISTS (
             SELECT 1 FROM json_each(?4) AS token
             WHERE NOT EXISTS (
               SELECT 1 FROM json_each(token.value) AS spelling
               WHERE instr({folded}, spelling.value) > 0
             )
           )
         ORDER BY messageRowid DESC
         LIMIT ?5"
    )
}

/// One row of the hits query.
struct Row {
    message_id: String,
    thread_id: String,
    project_id: String,
    source: String,
    text: String,
    message_created_at: Option<String>,
}

fn hit_rows(sql: &Connection, request: &Request) -> Stored<Vec<Row>> {
    let has_index: bool = sql
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE name = 'orchestration_v2_message_search'",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
    let Some(search) = build_message_search(&request.query, has_index) else {
        return Ok(Vec::new());
    };
    let project_ids = request
        .project_ids
        .as_ref()
        .map(|ids| serde_json::to_string(ids).unwrap_or_else(|_| "[]".into()));
    let excluded =
        serde_json::to_string(&request.excluded_thread_ids).unwrap_or_else(|_| "[]".into());
    let statement = message_hits_query(search.match_query.as_deref());
    let mut prepared = sql.prepare(&statement)?;
    let read = |row: &rusqlite::Row<'_>| {
        Ok(Row {
            message_id: row.get("messageId")?,
            thread_id: row.get("threadId")?,
            project_id: row.get("projectId")?,
            source: row.get("source")?,
            text: row.get::<_, Option<String>>("text")?.unwrap_or_default(),
            message_created_at: row.get("messageCreatedAt")?,
        })
    };
    let rows = match &search.match_query {
        None => prepared
            .query_map(
                rusqlite::params![
                    project_ids,
                    excluded,
                    search.substrings,
                    search.short_spellings,
                    search.hit_limit
                ],
                read,
            )?
            .collect::<rusqlite::Result<Vec<Row>>>()?,
        Some(match_query) => prepared
            .query_map(
                rusqlite::params![
                    project_ids,
                    excluded,
                    search.substrings,
                    search.short_spellings,
                    search.hit_limit,
                    match_query
                ],
                read,
            )?
            .collect::<rusqlite::Result<Vec<Row>>>()?,
    };
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Ranking: `rankMessageMatches` and what it reads.
// ---------------------------------------------------------------------------

/// `ThreadOpenStats`, as the thread's `opens` stores it.
#[derive(Default)]
pub struct Opens {
    pub opened_at: i64,
    pub scored_at: Option<i64>,
    pub score: f64,
    /// `[(query, at)]`.
    pub picks: Vec<(String, i64)>,
}

impl Opens {
    fn from_json(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        Some(Self {
            opened_at: object.get("openedAt")?.as_i64()?,
            scored_at: object.get("scoredAt").and_then(Value::as_i64),
            score: object.get("score")?.as_f64()?,
            picks: object
                .get("picks")
                .and_then(Value::as_array)
                .map(|picks| {
                    picks
                        .iter()
                        .filter_map(|pick| {
                            Some((
                                pick.get("query")?.as_str()?.to_owned(),
                                pick.get("at")?.as_i64()?,
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

/// What the ranker reads of a thread (`ThreadSearchSubject`, the fields
/// message ranking uses).
#[derive(Default)]
pub struct Subject {
    /// Latest user activity, in epoch ms.
    pub activity_at: Option<i64>,
    pub opens: Option<Opens>,
}

/// `threadUsageBoost`: 1 for a stale, never-opened thread, about 2 for one
/// active today, up to 2.5 for threads opened often.
fn thread_usage_boost(subject: &Subject, now: i64) -> f64 {
    let recency = match subject.activity_at {
        None => 0.0,
        Some(at) => decay((now - at) as f64),
    };
    let opens = match &subject.opens {
        None => 0.0,
        Some(opens) => {
            opens.score * decay((now - opens.scored_at.unwrap_or(opens.opened_at)) as f64)
        }
    };
    (1.0 + recency + 0.5 * (1.0 + opens).log2()).min(USE_BOOST_LIMIT)
}

/// `activePick`: the latest pick of the thread for this query, while it lasts.
fn active_pick(subject: &Subject, normalized_query: &str, now: i64) -> Option<i64> {
    let query = string(&fold::picked_query(&units(normalized_query)));
    let prefix = query.chars().count() >= PICK_PREFIX_MIN_LENGTH;
    let mut exact: Option<i64> = None;
    let mut latest: Option<i64> = None;
    for (picked, at) in subject.opens.iter().flat_map(|opens| opens.picks.iter()) {
        if now - at > PICK_WINDOW_MS {
            continue;
        }
        if *picked == query && exact.is_none_or(|best| *at > best) {
            exact = Some(*at);
        }
        let matches = *picked == query || (prefix && picked.starts_with(&query));
        if matches && latest.is_none_or(|best| *at > best) {
            latest = Some(*at);
        }
    }
    exact.or(latest)
}

/// `messageMatchWeight`: 21 hits about 5.5, one hit 2.
fn message_match_weight(hits: usize) -> f64 {
    1.0 + (1.0 + hits as f64).log2()
}

/// `search`: message text matches, ranked as the clients rank them.
pub fn search(sql: &Connection, request: &Request, now: i64) -> Stored<Vec<Match>> {
    let rows = hit_rows(sql, request)?;

    struct Hit {
        row: Row,
        text: String,
        quality: f64,
        offset: usize,
    }
    /// `newer`, by `messageCreatedAt` descending.
    fn newer(left: &Hit, right: &Hit) -> std::cmp::Ordering {
        right
            .row
            .message_created_at
            .as_deref()
            .unwrap_or("")
            .cmp(left.row.message_created_at.as_deref().unwrap_or(""))
    }
    /// `compareHits`: best quality, then what the user wrote, then newest.
    fn compare_hits(left: &Hit, right: &Hit) -> std::cmp::Ordering {
        right
            .quality
            .partial_cmp(&left.quality)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                i32::from(left.row.source != "user").cmp(&i32::from(right.row.source != "user"))
            })
            .then_with(|| newer(left, right))
    }

    // One message per thread: the best word match, then what the user wrote,
    // then the newest by when it was written.
    let mut best: BTreeMap<String, Hit> = BTreeMap::new();
    let mut hit_counts: HashMap<String, usize> = HashMap::new();
    let query_units = units(&request.query);
    let matcher = Matcher::new(&query_units);
    for row in rows {
        // A thread shows a link as its text, and a webhook token is withheld
        // before matching, so a snippet cut inside the URL has none.
        let text = matcher::without_webhook_url_token(&matcher::link_labels(&row.text));
        let text_units = units(&text);
        let Some(graded) = matcher.grade(&text_units) else {
            continue;
        };
        let hit = Hit {
            row,
            text,
            quality: graded.quality,
            offset: graded.offset,
        };
        let thread_id = hit.row.thread_id.clone();
        match best.get(&thread_id) {
            None => {
                hit_counts.insert(thread_id.clone(), 1);
            }
            Some(current) if hit.quality > current.quality => {
                hit_counts.insert(thread_id.clone(), 1);
            }
            Some(current) if hit.quality == current.quality => {
                let count = hit_counts.get(&thread_id).copied().unwrap_or(1) + 1;
                hit_counts.insert(thread_id.clone(), count);
            }
            Some(_) => {}
        }
        let replaces = match best.get(&thread_id) {
            None => true,
            Some(current) => compare_hits(&hit, current) == std::cmp::Ordering::Less,
        };
        if replaces {
            best.insert(thread_id, hit);
        }
    }
    if best.is_empty() {
        return Ok(Vec::new());
    }

    let subject_by_id = thread_subjects(sql, &best.keys().cloned().collect::<Vec<_>>())?;
    let normalized_query = string(&fold::fold_search_query(&query_units));

    struct Ranked {
        hit: Hit,
        quality: f64,
        picked_at: i64,
        score: f64,
        hits: usize,
    }
    let mut ranked: Vec<Ranked> = best
        .into_values()
        .filter_map(|hit| {
            let subject = subject_by_id.get(&hit.row.thread_id)?;
            let hits = hit_counts
                .get(&hit.row.thread_id)
                .copied()
                .unwrap_or(1)
                .max(1);
            Some(Ranked {
                quality: hit.quality,
                picked_at: if request.picks {
                    active_pick(subject, &normalized_query, now).unwrap_or(0)
                } else {
                    0
                },
                score: message_match_weight(hits) * thread_usage_boost(subject, now),
                hits,
                hit,
            })
        })
        .collect();
    // Word matches first; among them a pick, then the closer match.
    ranked.sort_by(|left, right| {
        i32::from(right.quality >= matcher::PREFIX)
            .cmp(&i32::from(left.quality >= matcher::PREFIX))
            .then_with(|| right.picked_at.cmp(&left.picked_at))
            .then_with(|| {
                right
                    .quality
                    .partial_cmp(&left.quality)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                right
                    .score
                    .partial_cmp(&left.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                right
                    .hit
                    .row
                    .message_created_at
                    .as_deref()
                    .unwrap_or("")
                    .cmp(left.hit.row.message_created_at.as_deref().unwrap_or(""))
            })
    });

    Ok(ranked
        .into_iter()
        .take(request.limit)
        .map(|entry| Match {
            snippet: snippet::build(&units(&entry.hit.text), entry.hit.offset),
            hits: entry.hits,
            quality: entry.quality,
            thread_id: entry.hit.row.thread_id,
            message_id: entry.hit.row.message_id,
            project_id: entry.hit.row.project_id,
            source: entry.hit.row.source,
            message_created_at: entry.hit.row.message_created_at,
        })
        .collect())
}

/// `threadOpens`: each thread's open history and latest user message.
fn thread_subjects(sql: &Connection, thread_ids: &[String]) -> Stored<HashMap<String, Subject>> {
    let ids = serde_json::to_string(thread_ids).unwrap_or_else(|_| "[]".into());
    let statement = format!(
        "SELECT
           threads.thread_id AS threadId,
           json_extract(threads.payload_json, '$.opens') AS opens,
           {LATEST_USER_MESSAGE_AT} AS latestUserMessageAt
         FROM orchestration_v2_projection_threads AS threads
         WHERE threads.thread_id IN (SELECT value FROM json_each(?1))"
    );
    let mut prepared = sql.prepare(&statement)?;
    let rows = prepared.query_map([&ids], |row| {
        Ok((
            row.get::<_, String>("threadId")?,
            row.get::<_, Option<String>>("opens")?,
            row.get::<_, Option<String>>("latestUserMessageAt")?,
        ))
    })?;
    let mut subjects = HashMap::new();
    for row in rows {
        let (thread_id, opens, latest) = row?;
        subjects.insert(
            thread_id,
            Subject {
                activity_at: latest.as_deref().and_then(parse_iso_ms),
                opens: opens
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .as_ref()
                    .and_then(Opens::from_json),
            },
        );
    }
    Ok(subjects)
}

/// `Date.parse` for the ISO instants the projection stores: `toISOString`
/// output, and the contract's "ISO with offset" spelling. `scheduled::time`
/// has the same reader, but its module is private to that family, so this
/// slice keeps its own rather than widening another family's seam.
pub fn parse_iso_ms(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| value.get(range)?.parse::<i64>().ok();
    let year = number(0..4)?;
    let month = number(5..7)?;
    let day = number(8..10)?;
    if !matches!(bytes[10], b'T' | b't' | b' ') || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut rest = &value[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits: String = fraction
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>();
        if digits.is_empty() {
            return None;
        }
        // `Date.parse` keeps the first three digits and drops the rest.
        let mut truncated: String = digits.chars().take(3).collect();
        while truncated.len() < 3 {
            truncated.push('0');
        }
        millis = truncated.parse::<i64>().ok()?;
        rest = &rest[1 + digits.len()..];
    }
    let offset = match rest.as_bytes().first() {
        None => 0,
        Some(b'Z' | b'z') if rest.len() == 1 => 0,
        Some(sign @ (b'+' | b'-')) if rest.len() == 6 && rest.as_bytes()[3] == b':' => {
            let hours = rest.get(1..3)?.parse::<i64>().ok()?;
            let minutes = rest.get(4..6)?.parse::<i64>().ok()?;
            let magnitude = hours * 3_600_000 + minutes * 60_000;
            if *sign == b'+' { magnitude } else { -magnitude }
        }
        _ => return None,
    };
    Some(
        (days_from_civil(year, month, day) * 86_400_000)
            + hour * 3_600_000
            + minute * 60_000
            + second * 1000
            + millis
            - offset,
    )
}

/// Days since 1970-01-01, by Howard Hinnant's `days_from_civil`.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `searchOlderSettled`, the half this slice ports exactly: of the threads
/// the message search found, those settled before `before` that the shell
/// leaves out, in the message search's own order.
///
/// The original also puts up to `OLDER_SETTLED_TITLE_ROWS` threads whose
/// *titles* match ahead of them, ranked by `scoreThreadSearch`. That scorer is
/// the command palette's whole field matcher, which this slice does not port;
/// `tasks/RUST-SWARM-ORCH-READ2.md` records the gap. The rows that do come
/// back are the original's, and no row comes back that the original would
/// leave out.
pub fn search_older_settled(
    sql: &Connection,
    before: &str,
    project_ids: Option<&[String]>,
    message_thread_ids: &[String],
) -> Stored<Vec<String>> {
    let mut seen = HashSet::new();
    let candidates: Vec<String> = message_thread_ids
        .iter()
        .filter(|id| seen.insert((*id).clone()))
        .cloned()
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(&candidates).unwrap_or_else(|_| "[]".into());
    let projects =
        project_ids.map(|ids| serde_json::to_string(ids).unwrap_or_else(|_| "[]".into()));
    let mut prepared = sql.prepare(
        "SELECT threads.thread_id AS id
         FROM orchestration_v2_projection_threads AS threads
         WHERE threads.thread_id IN (SELECT value FROM json_each(?1))
           AND threads.deleted_at IS NULL
           AND threads.archived_at IS NULL
           AND json_extract(threads.payload_json, '$.lineage.relationshipToParent')
             IS NOT 'subagent'
           AND json_extract(threads.payload_json, '$.lineage.sideChat') IS NOT 1
           AND json_type(threads.payload_json, '$.delegatedFrom') IS NOT 'object'
           AND json_extract(threads.payload_json, '$.settledOverride') = 'settled'
           AND json_extract(threads.payload_json, '$.settledAt') < ?2
           AND (?3 IS NULL
             OR threads.project_id IN (SELECT value FROM json_each(?3)))",
    )?;
    let older: HashSet<String> = prepared
        .query_map(rusqlite::params![ids, before, projects], |row| {
            row.get::<_, String>("id")
        })?
        .collect::<rusqlite::Result<HashSet<String>>>()?;
    let _ = OLDER_SETTLED_TITLE_ROWS;
    Ok(candidates
        .into_iter()
        .filter(|id| older.contains(id))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_accent_tables_are_folded_from_the_same_ranges() {
        let accents = accents();
        // é, ê, ē, ę and ệ all fold to e; ß is not a single ASCII letter.
        for character in ['é', 'ê', 'ē', 'ę', 'ệ'] {
            assert!(accents.all.contains(&character), "{character}");
            assert!(
                accents.forms[&'e'].contains(&character),
                "e is missing {character}"
            );
        }
        assert!(!accents.all.contains(&'ß'));
        // The lead bytes are read off UTF-8, so Extended Additional's 0xe1 is
        // there beside Latin-1's 0xc3.
        assert!(accents.holds.contains("x'c3'"), "{}", accents.holds);
        assert!(accents.holds.contains("x'e1'"), "{}", accents.holds);
    }

    #[test]
    fn a_glob_accepts_every_spelling_of_a_letter() {
        let pattern = accent_insensitive_glob("cafe");
        assert!(pattern.starts_with("*[cC"), "{pattern}");
        assert!(pattern.ends_with("]*"), "{pattern}");
        assert!(pattern.contains('é'), "{pattern}");
        // A GLOB metacharacter is escaped as a one-character class, and a
        // character that is no ASCII letter goes in as it is.
        let starred = accent_insensitive_glob("a*b");
        assert!(starred.contains("][*]["), "{starred}");
        assert_eq!(accent_insensitive_glob("-"), "*-*");
        assert_eq!(accent_insensitive_glob("?"), "*[?]*");
    }

    #[test]
    fn a_short_non_ascii_word_is_checked_as_each_spelling() {
        let spellings = short_token_spellings("é");
        assert!(spellings.contains(&"é".to_owned()));
        assert!(spellings.contains(&"É".to_owned()));
        assert!(spellings.contains(&"e".to_owned()));
        assert!(spellings.contains(&"E".to_owned()));
        // Each spelling once.
        let mut sorted = spellings.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), spellings.len());
    }

    #[test]
    fn a_long_query_goes_to_the_index_and_a_cjk_pair_does_not() {
        let indexed = build_message_search("sidebar fix", true).expect("a search");
        assert_eq!(indexed.match_query.as_deref(), Some("\"sidebar\" \"fix\""));
        assert_eq!(indexed.hit_limit, MESSAGE_HIT_LIMIT);
        // Two-character CJK words are too short for trigrams.
        let scanned = build_message_search("設定", true).expect("a search");
        assert_eq!(scanned.match_query, None);
        // Nothing long enough to search.
        assert!(build_message_search("a b", true).is_none());
    }

    #[test]
    fn an_exact_query_reads_every_candidate_near_its_words() {
        let search = build_message_search("\"fix the sidebar\"", true).expect("a search");
        assert_eq!(search.hit_limit, MESSAGE_CANDIDATE_LIMIT);
        let near = search.match_query.expect("a NEAR query");
        assert!(
            near.starts_with("NEAR(\"fix\" \"the\" \"sidebar\", "),
            "{near}"
        );
    }

    #[test]
    fn use_lifts_a_thread_but_never_past_the_limit() {
        let day = 86_400_000;
        let now = 1_700_000_000_000;
        let stale = Subject::default();
        assert_eq!(thread_usage_boost(&stale, now), 1.0);
        let active = Subject {
            activity_at: Some(now),
            opens: None,
        };
        assert_eq!(thread_usage_boost(&active, now), 2.0);
        let busy = Subject {
            activity_at: Some(now),
            opens: Some(Opens {
                opened_at: now,
                scored_at: None,
                score: 40.0,
                picks: Vec::new(),
            }),
        };
        assert_eq!(thread_usage_boost(&busy, now), USE_BOOST_LIMIT);
        // A fortnight is one half-life.
        let fortnight = Subject {
            activity_at: Some(now - 14 * day),
            opens: None,
        };
        assert!((thread_usage_boost(&fortnight, now) - 1.5).abs() < 1e-12);
    }

    #[test]
    fn a_pick_counts_for_three_weeks_and_from_three_letters() {
        let now = 1_700_000_000_000;
        let subject = |at: i64, query: &str| Subject {
            activity_at: None,
            opens: Some(Opens {
                opened_at: at,
                scored_at: None,
                score: 1.0,
                picks: vec![(query.to_owned(), at)],
            }),
        };
        assert_eq!(
            active_pick(&subject(now - 1000, "sidebar"), "sidebar", now),
            Some(now - 1000)
        );
        // The query's start counts from three letters.
        assert_eq!(
            active_pick(&subject(now - 1000, "sidebar"), "sid", now),
            Some(now - 1000)
        );
        assert_eq!(
            active_pick(&subject(now - 1000, "sidebar"), "si", now),
            None
        );
        // Past the window it no longer counts.
        assert_eq!(
            active_pick(
                &subject(now - PICK_WINDOW_MS - 1, "sidebar"),
                "sidebar",
                now
            ),
            None
        );
    }

    #[test]
    fn hits_weigh_more_than_recency_or_use() {
        assert_eq!(message_match_weight(1), 2.0);
        assert!((message_match_weight(21) - 5.459_431_618_637_297).abs() < 1e-12);
    }
}
