//! Display-only navigation DTOs for one scoped persisted original catalog.
//! This codec grants no file, database, project, or session capability.
//! The caller supplies an independently approved project and frames bytes.

use std::{collections::HashSet, fmt, marker::PhantomData};

use serde::{
    Deserialize, Serialize,
    de::{Error, IgnoredAny, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};

pub const PERSISTED_NAVIGATION_MAX_WIRE_BYTES: usize = 3 * 1024 * 1024;
const MAX_THREADS: usize = 512;
const MAX_ID_BYTES: usize = 256;
const MAX_TITLE_BYTES: usize = 1024;
const INVALID: &str = "invalid persisted navigation catalog";

// Match the existing original catalog projector. Do not trim or normalize
// IDs on ingress; an exact project/thread binding cannot tolerate aliases.
const JS_TRIM: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\
    \u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

/// Can only be decoded against caller-approved scope. Preserves original
/// ordering: there is no timestamp or rank on this deliberately narrow wire.
#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct PersistedNavigationCatalog {
    project: PersistedNavigationProject,
    threads: Vec<PersistedNavigationThread>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct PersistedNavigationProject {
    id: String,
    title: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedNavigationThread {
    id: String,
    project_id: String,
    title: String,
}

impl PersistedNavigationCatalog {
    /// Decode one already-framed DTO. `wire_bytes` must be the actual length
    /// of the supplied frame (not a declared content length). The transport
    /// must limit reading the frame and reject trailing data itself.
    pub fn decode_for_project<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
        wire_bytes: usize,
        approved_project_id: &str,
    ) -> Result<Self, D::Error> {
        if !(1..=PERSISTED_NAVIGATION_MAX_WIRE_BYTES).contains(&wire_bytes)
            || !valid(approved_project_id, MAX_ID_BYTES)
        {
            return Err(D::Error::custom(INVALID));
        }
        let wire: CatalogWire = named_object(deserializer)?;
        if wire.project.id != approved_project_id || !valid(&wire.project.title, MAX_TITLE_BYTES) {
            return Err(D::Error::custom(INVALID));
        }
        let mut seen = HashSet::with_capacity(wire.threads.len());
        for thread in &wire.threads {
            if thread.project_id != approved_project_id
                || !valid(&thread.id, MAX_ID_BYTES)
                || !valid(&thread.title, MAX_TITLE_BYTES)
                || !seen.insert(thread.id.as_str())
            {
                return Err(D::Error::custom(INVALID));
            }
        }
        drop(seen);
        Ok(Self {
            project: PersistedNavigationProject {
                id: wire.project.id,
                title: wire.project.title,
            },
            threads: wire
                .threads
                .into_iter()
                .map(|thread| PersistedNavigationThread {
                    id: thread.id,
                    project_id: thread.project_id,
                    title: thread.title,
                })
                .collect(),
        })
    }

    pub fn project(&self) -> &PersistedNavigationProject {
        &self.project
    }

    pub fn threads(&self) -> &[PersistedNavigationThread] {
        &self.threads
    }

    /// View a thread already present in this exact validated project, never
    /// by guessed, trimmed, case-normalized, or foreign ID.
    pub fn exact_thread(&self, thread_id: &str) -> Option<&PersistedNavigationThread> {
        if !valid(thread_id, MAX_ID_BYTES) {
            return None;
        }
        self.threads.iter().find(|thread| thread.id == thread_id)
    }
}

impl PersistedNavigationProject {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn title(&self) -> &str {
        &self.title
    }
}

impl PersistedNavigationThread {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn project_id(&self) -> &str {
        &self.project_id
    }
    pub fn title(&self) -> &str {
        &self.title
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogWire {
    #[serde(deserialize_with = "named_object")]
    project: ProjectWire,
    #[serde(deserialize_with = "bounded_threads")]
    threads: Vec<ThreadWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectWire {
    id: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadFields {
    id: String,
    project_id: String,
    title: String,
}

struct ThreadWire {
    id: String,
    project_id: String,
    title: String,
}

impl<'de> Deserialize<'de> for ThreadWire {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields: ThreadFields = named_object(deserializer)?;
        Ok(Self {
            id: fields.id,
            project_id: fields.project_id,
            title: fields.title,
        })
    }
}

/// A derived struct accepts positional sequences in some formats. Only
/// named objects qualify for this DTO, including each nested row.
fn named_object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Object<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a persisted navigation object")
        }
        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_map(Object(PhantomData))
}

fn bounded_threads<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ThreadWire>, D::Error> {
    struct Threads;
    impl<'de> Visitor<'de> for Threads {
        type Value = Vec<ThreadWire>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded persisted navigation thread array")
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
            let mut threads = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX_THREADS));
            while threads.len() < MAX_THREADS {
                match seq.next_element()? {
                    Some(thread) => threads.push(thread),
                    None => return Ok(threads),
                }
            }
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(S::Error::custom(INVALID));
            }
            Ok(threads)
        }
    }
    deserializer.deserialize_seq(Threads)
}

fn valid(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.trim_matches(|c| JS_TRIM.contains(c)) == value
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use serde::{
        Deserializer,
        de::{
            IntoDeserializer, value,
            value::{MapDeserializer, SeqDeserializer},
        },
    };

    use super::*;

    const PROJECT: &str = "project-approved";

    // Drive the real Serde visitors without a protocol-wide JSON dependency.
    enum Input {
        Text(String),
        Named(Vec<(&'static str, Input)>),
        Items(Vec<Input>),
    }

    impl<'de> IntoDeserializer<'de, value::Error> for Input {
        type Deserializer = Self;
        fn into_deserializer(self) -> Self {
            self
        }
    }

    impl<'de> Deserializer<'de> for Input {
        type Error = value::Error;
        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            match self {
                Self::Text(text) => visitor.visit_string(text),
                Self::Named(fields) => visitor.visit_map(MapDeserializer::new(fields.into_iter())),
                Self::Items(items) => visitor.visit_seq(SeqDeserializer::new(items.into_iter())),
            }
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
            map struct enum identifier ignored_any
        }
    }

    fn text(value: &str) -> Input {
        Input::Text(value.into())
    }

    fn project(id: &str) -> Input {
        Input::Named(vec![("id", text(id)), ("title", text("Authored project"))])
    }

    fn thread(id: &str, project: &str, title: &str) -> Input {
        Input::Named(vec![
            ("id", text(id)),
            ("projectId", text(project)),
            ("title", text(title)),
        ])
    }

    fn frame(project: Input, threads: Vec<Input>) -> Input {
        Input::Named(vec![
            ("project", project),
            ("threads", Input::Items(threads)),
        ])
    }

    fn decode(input: Input) -> Result<PersistedNavigationCatalog, value::Error> {
        // A generated in-memory model has no wire byte stream; this supplies
        // an in-range length to exercise the decode's frame-size contract.
        PersistedNavigationCatalog::decode_for_project(input, 512, PROJECT)
    }

    #[test]
    fn ordered_inert_rows_and_exact_project_thread_lookup() {
        let view = decode(frame(
            project(PROJECT),
            vec![
                thread("first-new", PROJECT, "First title"),
                thread("old-second", PROJECT, "Second title"),
            ],
        ))
        .unwrap();
        assert_eq!(view.project().id(), PROJECT);
        assert_eq!(view.project().title(), "Authored project");
        assert_eq!(
            view.threads()
                .iter()
                .map(PersistedNavigationThread::id)
                .collect::<Vec<_>>(),
            ["first-new", "old-second"]
        );
        let selected = view.exact_thread("old-second").unwrap();
        assert_eq!(selected.title(), "Second title");
        assert_eq!(selected.project_id(), PROJECT);
        for bad_id in ["Old-second", "old-second ", "unlisted", ""] {
            assert!(view.exact_thread(bad_id).is_none());
        }
        assert!(
            decode(frame(project(PROJECT), vec![]))
                .unwrap()
                .threads()
                .is_empty()
        );
    }

    #[test]
    fn refuses_unknown_fields_positional_objects_duplicate_and_cross_project_rows() {
        assert!(decode(frame(project("foreign"), vec![])).is_err());
        assert!(
            decode(frame(
                project(PROJECT),
                vec![thread("exact", "foreign", "Other")]
            ))
            .is_err()
        );
        assert!(
            decode(frame(
                project(PROJECT),
                vec![
                    thread("twice", PROJECT, "One"),
                    thread("twice", PROJECT, "Two"),
                ]
            ))
            .is_err()
        );
        assert!(
            decode(frame(
                project(PROJECT),
                vec![
                    thread("understood", PROJECT, "One"),
                    thread("alias ", PROJECT, "Two"),
                ]
            ))
            .is_err()
        );
        assert!(
            decode(frame(
                project(PROJECT),
                vec![Input::Items(vec![
                    text("id"),
                    text(PROJECT),
                    text("Positional row")
                ]),]
            ))
            .is_err()
        );
        assert!(
            decode(frame(
                Input::Items(vec![text(PROJECT), text("Positional project")]),
                vec![]
            ))
            .is_err()
        );
        assert!(decode(Input::Items(vec![project(PROJECT), Input::Items(vec![])])).is_err());
        for bad in [
            Input::Named(vec![
                ("id", text("id")),
                ("projectId", text(PROJECT)),
                ("title", text("Row")),
                ("workspaceRoot", text("not-a-wire-field")),
            ]),
            Input::Named(vec![
                ("id", text("id")),
                ("projectId", text(PROJECT)),
                ("title", text("Row")),
                ("title", text("Duplicate key")),
            ]),
            Input::Named(vec![
                ("id", text("id")),
                ("title", text("No project column")),
            ]),
        ] {
            assert!(decode(frame(project(PROJECT), vec![bad])).is_err());
        }
    }

    #[test]
    fn bounds_frame_count_identifier_and_title() {
        for bytes in [0, PERSISTED_NAVIGATION_MAX_WIRE_BYTES + 1] {
            assert!(
                PersistedNavigationCatalog::decode_for_project(
                    frame(project(PROJECT), vec![]),
                    bytes,
                    PROJECT,
                )
                .is_err()
            );
        }
        let make_threads = |count| {
            (0..count)
                .map(|i| thread(&format!("fixture-{i}"), PROJECT, "Valid row"))
                .collect()
        };
        assert_eq!(
            decode(frame(project(PROJECT), make_threads(MAX_THREADS)))
                .unwrap()
                .threads()
                .len(),
            MAX_THREADS
        );
        assert!(decode(frame(project(PROJECT), make_threads(MAX_THREADS + 1))).is_err());
        assert!(
            decode(frame(
                project(PROJECT),
                vec![thread(&"x".repeat(MAX_ID_BYTES + 1), PROJECT, "Valid row"),]
            ))
            .is_err()
        );
        assert!(
            decode(frame(
                project(PROJECT),
                vec![thread("valid", PROJECT, &"x".repeat(MAX_TITLE_BYTES + 1)),]
            ))
            .is_err()
        );
        assert!(
            decode(frame(
                project(PROJECT),
                vec![thread("valid", PROJECT, "\x1b[31mNot an inert title"),]
            ))
            .is_err()
        );
    }
}
