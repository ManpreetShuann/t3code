//! The 80 commands the engine accepts, and their strict decode.
//!
//! `tasks/RUST-ORCH-PLAN.md` section 1.1 sketched one Rust enum arm per
//! variant, each with its own struct. This file takes a different shape, and
//! the reason is worth stating because every Stage-B slice builds on it.
//!
//! The authoritative definition of a command is a `Schema.Struct` in
//! `packages/contracts/src/orchestrationV2.ts` (59 client commands) and in the
//! same file's unexported `OrchestrationV2InternalCommand` (21 more). Those
//! structs carry 600-odd fields between them, nearly all of which the engine
//! passes through untouched: the original's own deciders read a handful of
//! keying fields and put the rest in an event payload. Mirroring every field
//! as a Rust struct would be a second source of truth for a schema Rust cannot
//! derive from, and the first contract change would silently desynchronize it.
//! That is risk 1 of the plan, bought for nothing.
//!
//! So the shape is a typed envelope over a validated body:
//!
//! * `commands-client.tsv` and `commands-internal.tsv` are generated from the
//!   original schemas by `tools/orch-core-capture-catalog.mjs`. Each row is a
//!   `type` string and its fields, each marked required or optional.
//! * [`ServerCommand::decode_client`] rejects an unknown `type`, a field the
//!   row does not list, and a missing required field. That is the refusal the
//!   original's schema makes, enforced from the original's own field list.
//! * The keying fields every slice needs - `commandId` and the aggregate's
//!   thread id - are parsed into [`CommandId`] and [`ThreadId`] once, here.
//! * The rest of the body stays as the decoded JSON object, which the owning
//!   slice reads through the typed accessors below.
//!
//! What this does not check is a field's own type: a number where the original
//! wants a string decodes here and is caught by the owning slice's accessor
//! instead of by this envelope. Recorded as a gap in
//! `tasks/RUST-SWARM-ORCH-CORE.md`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::{Map, Value};

use super::errors::{Decoded, Invalid};
use super::ids::{CommandId, ThreadId};

const CLIENT_CATALOG: &str = include_str!("commands-client.tsv");
const INTERNAL_CATALOG: &str = include_str!("commands-internal.tsv");

/// Whether a client may send this command, or only the server issues it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// A member of `OrchestrationV2Command`.
    Client,
    /// A member of `OrchestrationV2InternalCommand`.
    Internal,
}

/// One command's declaration, as the original's schema has it.
#[derive(Debug)]
pub struct Variant {
    pub tag: &'static str,
    pub origin: Origin,
    /// Every field but `type`, with `true` for an optional one.
    pub fields: Vec<(&'static str, bool)>,
}

impl Variant {
    fn optional(&self, name: &str) -> Option<bool> {
        self.fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, optional)| *optional)
    }

    /// Which field names the aggregate this command belongs to.
    ///
    /// `Orchestrator.ts::commandThreadId` (line 683) is an 80-arm switch over
    /// three answers. Reading it against the generated field lists shows the
    /// switch is a consequence of the schemas: `threadId` where there is one,
    /// else `parentThreadId` (the seven `delegated_task.*` commands and
    /// `thread.created.record`, which also carries a `targetThreadId` the
    /// original does not key on), else `targetThreadId` (`thread.fork` and
    /// `thread.merge_back`, which also carry a `sourceThreadId` the original
    /// does not key on). `tests/orch_core.rs` pins the three groups against
    /// the original's switch, so a schema change that broke the precedence
    /// would fail there.
    pub fn thread_id_field(&self) -> &'static str {
        for candidate in ["threadId", "parentThreadId", "targetThreadId"] {
            if self.optional(candidate).is_some() {
                return candidate;
            }
        }
        unreachable!("every command keys on one of the three thread id fields")
    }
}

/// Every command the engine knows, by `type`.
pub struct Catalog {
    variants: BTreeMap<&'static str, Variant>,
}

impl Catalog {
    pub fn get(&self, tag: &str) -> Option<&Variant> {
        self.variants.get(tag)
    }

    pub fn tags(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.variants.keys().copied()
    }

    pub fn variants(&self) -> impl Iterator<Item = &Variant> + '_ {
        self.variants.values()
    }

    pub fn len(&self) -> usize {
        self.variants.len()
    }

    pub fn is_empty(&self) -> bool {
        self.variants.is_empty()
    }
}

fn parse_catalog(source: &'static str, origin: Origin, into: &mut BTreeMap<&'static str, Variant>) {
    for line in source.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (tag, columns) = line.split_once('\t').unwrap_or((line, ""));
        let fields = columns
            .split(',')
            .filter(|column| !column.is_empty())
            .filter_map(|column| {
                let (name, flag) = column.split_once(':')?;
                Some((name, flag == "opt"))
            })
            .collect();
        into.insert(
            tag,
            Variant {
                tag,
                origin,
                fields,
            },
        );
    }
}

pub fn catalog() -> &'static Catalog {
    static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
        let mut variants = BTreeMap::new();
        parse_catalog(CLIENT_CATALOG, Origin::Client, &mut variants);
        parse_catalog(INTERNAL_CATALOG, Origin::Internal, &mut variants);
        Catalog { variants }
    });
    &CATALOG
}

/// One decoded command: the fields the engine routes on, and the body.
#[derive(Clone, Debug)]
pub struct ServerCommand {
    variant: &'static Variant,
    command_id: CommandId,
    thread_id: ThreadId,
    body: Map<String, Value>,
}

impl ServerCommand {
    /// A payload from `orchestration.dispatchCommand`. An internal command's
    /// `type` is refused here, as the original's client schema refuses it.
    pub fn decode_client(payload: &Value) -> Decoded<Self> {
        Self::decode(payload, Some(Origin::Client))
    }

    /// A command the engine built: a reactor's follow-up, or one of the
    /// server-only commands an RPC handler issues. Either origin is accepted,
    /// and the fields are checked the same way, so a mistake in engine code
    /// fails here rather than at the store.
    pub fn decode_internal(payload: &Value) -> Decoded<Self> {
        Self::decode(payload, None)
    }

    fn decode(payload: &Value, require: Option<Origin>) -> Decoded<Self> {
        let Some(object) = payload.as_object() else {
            return Err(Invalid("a command payload is an object".to_owned()));
        };
        let tag = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Invalid("a command payload has a string `type`".to_owned()))?;
        let variant = catalog()
            .get(tag)
            .ok_or_else(|| Invalid(format!("unknown orchestration command type `{tag}`")))?;
        if require.is_some_and(|origin| origin != variant.origin) {
            return Err(Invalid(format!(
                "`{tag}` is a server-only orchestration command"
            )));
        }
        for name in object.keys() {
            if name == "type" || internal_only_field(require, tag, name) {
                continue;
            }
            if variant.optional(name).is_none() {
                return Err(Invalid(format!("`{tag}` has no field `{name}`")));
            }
        }
        for (name, optional) in &variant.fields {
            if !optional && !object.contains_key(*name) {
                return Err(Invalid(format!("`{tag}` is missing `{name}`")));
            }
        }
        let command_id = required_id(object, tag, "commandId")?;
        let thread_id = required_id(object, tag, variant.thread_id_field())?;
        let mut body = object.clone();
        body.remove("type");
        Ok(Self {
            variant,
            command_id: CommandId::new(command_id),
            thread_id: ThreadId::new(thread_id),
            body,
        })
    }
}

/// The original's `RunInterruptCommand` widens the contract's `run.interrupt`
/// with `allowAlreadySettled` for engine-built dispatches only; the client
/// schema has no such field.
fn internal_only_field(require: Option<Origin>, tag: &str, name: &str) -> bool {
    require.is_none() && tag == "run.interrupt" && name == "allowAlreadySettled"
}

impl ServerCommand {
    pub fn type_tag(&self) -> &'static str {
        self.variant.tag
    }

    pub fn origin(&self) -> Origin {
        self.variant.origin
    }

    pub fn command_id(&self) -> &CommandId {
        &self.command_id
    }

    /// The aggregate this command commits to, by the original's keying rule.
    pub fn thread_id(&self) -> &ThreadId {
        &self.thread_id
    }

    /// Every field but `type`, as the client sent them.
    pub fn body(&self) -> &Map<String, Value> {
        &self.body
    }

    /// The payload again, `type` included: what a receipt and a log line hold.
    pub fn to_payload(&self) -> Value {
        let mut payload = self.body.clone();
        payload.insert(
            "type".to_owned(),
            Value::String(self.variant.tag.to_owned()),
        );
        Value::Object(payload)
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        self.body.get(name).filter(|value| !value.is_null())
    }

    /// A required string field, which is how most keying fields read.
    pub fn str_field(&self, name: &str) -> Decoded<&str> {
        self.field(name)
            .and_then(Value::as_str)
            .ok_or_else(|| self.wrong("a string", name))
    }

    pub fn opt_str_field(&self, name: &str) -> Decoded<Option<&str>> {
        match self.field(name) {
            None => Ok(None),
            Some(value) => value
                .as_str()
                .map(Some)
                .ok_or_else(|| self.wrong("a string", name)),
        }
    }

    /// A required branded id, parsed into its own type.
    pub fn id_field<T: From<String>>(&self, name: &str) -> Decoded<T> {
        Ok(T::from(self.str_field(name)?.to_owned()))
    }

    pub fn opt_id_field<T: From<String>>(&self, name: &str) -> Decoded<Option<T>> {
        Ok(self
            .opt_str_field(name)?
            .map(|value| T::from(value.to_owned())))
    }

    pub fn opt_bool_field(&self, name: &str) -> Decoded<Option<bool>> {
        match self.field(name) {
            None => Ok(None),
            Some(value) => value
                .as_bool()
                .map(Some)
                .ok_or_else(|| self.wrong("a boolean", name)),
        }
    }

    pub fn opt_u64_field(&self, name: &str) -> Decoded<Option<u64>> {
        match self.field(name) {
            None => Ok(None),
            Some(value) => value
                .as_u64()
                .map(Some)
                .ok_or_else(|| self.wrong("a non-negative integer", name)),
        }
    }

    pub fn object_field(&self, name: &str) -> Decoded<&Map<String, Value>> {
        self.field(name)
            .and_then(Value::as_object)
            .ok_or_else(|| self.wrong("an object", name))
    }

    pub fn array_field(&self, name: &str) -> Decoded<&Vec<Value>> {
        self.field(name)
            .and_then(Value::as_array)
            .ok_or_else(|| self.wrong("an array", name))
    }

    fn wrong(&self, expected: &str, name: &str) -> Invalid {
        Invalid(format!(
            "`{}` wants {expected} in `{name}`",
            self.variant.tag
        ))
    }
}

fn required_id<'a>(object: &'a Map<String, Value>, tag: &str, name: &str) -> Decoded<&'a str> {
    object
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Invalid(format!("`{tag}` wants a non-empty `{name}`")))
}
