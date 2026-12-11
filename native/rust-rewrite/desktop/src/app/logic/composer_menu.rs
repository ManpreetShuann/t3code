//! The composer's mention, slash and skill menu: which items a trigger lists,
//! and what choosing one does to the draft.
//!
//! Ported from `useComposerMenuItems.ts` (items, empty states),
//! `client-runtime/providerSkills.ts` (which skills and commands show),
//! `providerSkillSearch.ts` (skill ranking) and `ChatComposer.tsx`
//! `onSelectComposerItem` (what each choice inserts). The `@` menu lists
//! workspace entries only; the original also mentions threads, machines,
//! models and projects there.

use std::collections::HashSet;

use serde_json::Value;

use super::{
    composer_logic::{
        BuiltinAvailability, SkillInfo, SlashItem, SlashKind, Trigger, TriggerKind,
        builtin_slash_items, extend_replacement_range_for_trailing_space, replace_text_range,
        score_provider_skill, search_slash_items, slash_items_for_prompt_position,
    },
    search_ranking::{Ranked, insert_ranked, normalize_search_query},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderSkill {
    pub(crate) info: SkillInfo,
    pub(crate) enabled: bool,
    pub(crate) user_invocable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderSlashCommand {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) hint: Option<String>,
}

/// `isProviderSkillUserInvocable` plus `dedupeProviderSkillsByName`.
pub(crate) fn invocable_skills(skills: &[ProviderSkill]) -> Vec<SkillInfo> {
    let mut seen = HashSet::new();
    skills
        .iter()
        .filter(|skill| skill.enabled && skill.user_invocable)
        .filter(|skill| seen.insert(skill.info.name.trim().to_lowercase()))
        .map(|skill| skill.info.clone())
        .collect()
}

/// `getProviderSlashCommandsForSlashMenu`: a skill's native command stays hidden.
pub(crate) fn commands_for_slash_menu(
    commands: &[ProviderSlashCommand],
    skills: &[ProviderSkill],
) -> Vec<ProviderSlashCommand> {
    let skill_names: HashSet<String> = skills
        .iter()
        .filter(|skill| skill.enabled && skill.user_invocable)
        .map(|skill| skill.info.name.trim().to_lowercase())
        .collect();
    commands
        .iter()
        .filter(|command| !skill_names.contains(&command.name.trim().to_lowercase()))
        .cloned()
        .collect()
}

fn skill_description(skill: &SkillInfo, fallback: &str) -> String {
    skill
        .short_description
        .clone()
        .or_else(|| skill.description.clone())
        .or_else(|| skill.scope.as_ref().map(|scope| format!("{scope} skill")))
        .unwrap_or_else(|| fallback.to_owned())
}

/// `searchProviderSkills`.
pub(crate) fn search_skills(skills: &[ProviderSkill], query: &str) -> Vec<SkillInfo> {
    let enabled = invocable_skills(skills);
    let normalized = normalize_search_query(query, Some(|ch| is_currency(ch)));
    if normalized.is_empty() {
        return enabled;
    }
    let mut ranked: Vec<Ranked<SkillInfo>> = Vec::new();
    for skill in enabled {
        let Some(score) = score_provider_skill(&skill, &normalized) else {
            continue;
        };
        let tie_breaker = format!("{}\u{0}{}", skill.label().to_lowercase(), skill.name);
        insert_ranked(
            &mut ranked,
            Ranked {
                item: skill,
                score,
                tie_breaker,
            },
            usize::MAX,
        );
    }
    ranked.into_iter().map(|entry| entry.item).collect()
}

fn is_currency(ch: char) -> bool {
    matches!(ch, '$' | '€' | '£' | '¥' | '¢' | '₹' | '₩' | '₽')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuItem {
    Path { path: String, directory: bool },
    Slash(SlashItem),
    Skill { item: SlashItem },
}

impl MenuItem {
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Path { path, directory } => {
                format!("path:{}:{path}", if *directory { "directory" } else { "file" })
            }
            Self::Slash(item) | Self::Skill { item } => item.id.clone(),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::Path { path, .. } => path.rsplit('/').next().unwrap_or(path).to_owned(),
            Self::Slash(item) | Self::Skill { item } => item.label.clone(),
        }
    }

    pub(crate) fn description(&self) -> String {
        match self {
            Self::Path { path, .. } => path
                .rfind('/')
                .map(|index| path[..index].to_owned())
                .unwrap_or_default(),
            Self::Slash(item) | Self::Skill { item } => item.description.clone(),
        }
    }
}

pub(crate) struct ProviderContext<'a> {
    pub(crate) provider: &'a str,
    pub(crate) skills: &'a [ProviderSkill],
    pub(crate) slash_commands: &'a [ProviderSlashCommand],
    pub(crate) show_skills_in_slash_menu: bool,
    pub(crate) availability: &'a BuiltinAvailability,
}

/// The items for a `/` or `$` trigger.
pub(crate) fn provider_items(trigger: &Trigger, context: &ProviderContext<'_>) -> Vec<MenuItem> {
    let provider = context.provider.to_owned();
    match trigger.kind {
        TriggerKind::SlashCommand => {
            let mut items = builtin_slash_items(context.availability);
            let visible = commands_for_slash_menu(context.slash_commands, context.skills);
            items.extend(visible.into_iter().filter_map(|command| {
                (command.name != "clear" || !context.availability.fresh_session_available).then(
                    || SlashItem {
                        id: format!("provider-slash-command:{provider}:{}", command.name),
                        kind: SlashKind::Provider {
                            provider: provider.clone(),
                        },
                        label: format!("/{}", command.name),
                        description: command
                            .description
                            .or(command.hint)
                            .unwrap_or_else(|| "Run provider command".to_owned()),
                        skill: None,
                    },
                )
            }));
            if context.show_skills_in_slash_menu {
                items.extend(invocable_skills(context.skills).into_iter().map(|skill| {
                    SlashItem {
                        id: format!("skill:{provider}:{}", skill.name),
                        kind: SlashKind::Skill {
                            provider: provider.clone(),
                        },
                        label: format!("/skill:{}", skill.name),
                        description: skill_description(&skill, ""),
                        skill: Some(skill),
                    }
                }));
            }
            let positioned = slash_items_for_prompt_position(&items, trigger.range_start == 0);
            search_slash_items(&positioned, trigger.query.trim())
                .into_iter()
                .map(|item| match item.kind {
                    SlashKind::Skill { .. } => MenuItem::Skill { item },
                    _ => MenuItem::Slash(item),
                })
                .collect()
        }
        TriggerKind::Skill => search_skills(context.skills, &trigger.query)
            .into_iter()
            .map(|skill| MenuItem::Skill {
                item: SlashItem {
                    id: format!("skill:{provider}:{}", skill.name),
                    kind: SlashKind::Skill {
                        provider: provider.clone(),
                    },
                    label: skill.label().to_owned(),
                    description: skill_description(&skill, "Run provider skill"),
                    skill: Some(skill),
                },
            })
            .collect(),
        TriggerKind::Path | TriggerKind::PullRequest => Vec::new(),
    }
}

/// The `entries` of a `projects.searchEntries` reply as path items.
pub(crate) fn path_items(reply: &Value) -> Vec<MenuItem> {
    reply
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some(MenuItem::Path {
                        path: entry.get("path")?.as_str()?.to_owned(),
                        directory: entry.get("kind")?.as_str()? == "directory",
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn empty_state(kind: TriggerKind, query: &str) -> &'static str {
    let _ = query;
    match kind {
        TriggerKind::Skill => "No skills found. Try / to browse provider commands.",
        TriggerKind::Path => "No matching files or folders.",
        TriggerKind::PullRequest => "Pull requests are not available for this project.",
        TriggerKind::SlashCommand => "No matching command.",
    }
}

/// What choosing an item does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Replace `range` of the draft with `text`.
    Replace {
        start: usize,
        end: usize,
        text: String,
    },
    /// `/model`: remove the trigger and open the model picker.
    OpenModelPicker { start: usize, end: usize },
}

/// `onSelectComposerItem`. `None` leaves the draft alone (`/clear`, `/side` and
/// `/btw` are not offered by this client yet).
pub(crate) fn select(draft: &str, trigger: &Trigger, item: &MenuItem) -> Option<Selection> {
    let inserting = |replacement: String| {
        let end = extend_replacement_range_for_trailing_space(draft, trigger.range_end, &replacement);
        Selection::Replace {
            start: trigger.range_start,
            end,
            text: replacement,
        }
    };
    match item {
        MenuItem::Path { path, .. } => Some(inserting(format!("@{path} "))),
        MenuItem::Skill { item } => item
            .skill
            .as_ref()
            .map(|skill| inserting(format!("${} ", skill.name))),
        MenuItem::Slash(item) => match &item.kind {
            SlashKind::Builtin("model") => Some(Selection::OpenModelPicker {
                start: trigger.range_start,
                end: trigger.range_end,
            }),
            SlashKind::Builtin(command @ ("side" | "btw")) => {
                Some(inserting(format!("/{command} ")))
            }
            SlashKind::Builtin(_) => None,
            SlashKind::Provider { .. } => Some(inserting(format!("{} ", item.label))),
            SlashKind::Skill { .. } => None,
        },
    }
}

/// The draft after a selection and where the caret lands.
pub(crate) fn apply(draft: &str, selection: &Selection) -> (String, usize) {
    match selection {
        Selection::Replace { start, end, text } => replace_text_range(draft, *start, *end, text),
        Selection::OpenModelPicker { start, end } => replace_text_range(draft, *start, *end, ""),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::app::logic::composer_logic::detect_trigger;

    fn skill(name: &str, enabled: bool, invocable: bool) -> ProviderSkill {
        ProviderSkill {
            info: SkillInfo {
                name: name.into(),
                display_name: None,
                short_description: Some(format!("{name} does a thing")),
                description: None,
                scope: Some("repo".into()),
            },
            enabled,
            user_invocable: invocable,
        }
    }

    fn command(name: &str) -> ProviderSlashCommand {
        ProviderSlashCommand {
            name: name.into(),
            description: None,
            hint: Some("an argument".into()),
        }
    }

    const NO_SIDE: BuiltinAvailability = BuiltinAvailability {
        side_chat_available: false,
        side_chat_disabled_reason: None,
        fresh_session_available: false,
    };

    fn context<'a>(
        skills: &'a [ProviderSkill],
        commands: &'a [ProviderSlashCommand],
    ) -> ProviderContext<'a> {
        ProviderContext {
            provider: "codex",
            skills,
            slash_commands: commands,
            show_skills_in_slash_menu: true,
            availability: &NO_SIDE,
        }
    }

    #[test]
    fn disabled_agent_only_and_duplicate_skills_are_left_out() {
        let skills = [
            skill("review", true, true),
            skill("Review", true, true),
            skill("off", false, true),
            skill("agent", true, false),
        ];
        let names: Vec<String> = invocable_skills(&skills).into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["review"]);
    }

    #[test]
    fn a_skill_hides_its_native_command() {
        let skills = [skill("review", true, true)];
        let commands = [command("review"), command("compact")];
        let shown = commands_for_slash_menu(&commands, &skills);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].name, "compact");
    }

    #[test]
    fn the_slash_menu_lists_model_commands_then_skills_and_filters_by_query() {
        let skills = [skill("review", true, true)];
        let commands = [command("compact")];
        let trigger = detect_trigger("/", 1).unwrap();
        let ids: Vec<String> = provider_items(&trigger, &context(&skills, &commands))
            .iter()
            .map(MenuItem::id)
            .collect();
        assert_eq!(
            ids,
            [
                "slash:model",
                "provider-slash-command:codex:compact",
                "skill:codex:review"
            ]
        );
        let narrowed = detect_trigger("/rev", 4).unwrap();
        let items = provider_items(&narrowed, &context(&skills, &commands));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label(), "/skill:review");
        assert_eq!(items[0].description(), "review does a thing");
    }

    #[test]
    fn mid_message_slash_hides_nothing_this_client_offers_but_provider_commands() {
        let skills = [skill("review", true, true)];
        let commands = [command("compact")];
        let trigger = detect_trigger("hello /", 7).unwrap();
        let ids: Vec<String> = provider_items(&trigger, &context(&skills, &commands))
            .iter()
            .map(MenuItem::id)
            .collect();
        assert_eq!(ids, ["slash:model", "skill:codex:review"]);
    }

    #[test]
    fn a_dollar_trigger_searches_skills_and_inserts_the_dollar_form() {
        let skills = [skill("review", true, true), skill("deploy", true, true)];
        let text = "run $dep";
        let trigger = detect_trigger(text, text.len()).unwrap();
        let items = provider_items(&trigger, &context(&skills, &[]));
        assert_eq!(items.len(), 1);
        let chosen = select(text, &trigger, &items[0]).unwrap();
        assert_eq!(apply(text, &chosen), ("run $deploy ".to_owned(), 12));
    }

    #[test]
    fn choosing_a_path_swallows_one_following_space() {
        let reply = json!({"entries": [
            {"path": "src/main.rs", "kind": "file"},
            {"path": "src", "kind": "directory"}
        ], "truncated": false});
        let items = path_items(&reply);
        assert_eq!(items[0].label(), "main.rs");
        assert_eq!(items[0].description(), "src");
        let text = "see @ma then";
        let trigger = detect_trigger(&text[..7], 7).unwrap();
        let chosen = select(text, &trigger, &items[0]).unwrap();
        assert_eq!(apply(text, &chosen), ("see @src/main.rs then".to_owned(), 17));
    }

    #[test]
    fn model_opens_the_picker_and_clears_the_trigger() {
        let trigger = detect_trigger("/mod", 4).unwrap();
        let items = provider_items(&trigger, &context(&[], &[]));
        let chosen = select("/mod", &trigger, &items[0]).unwrap();
        assert_eq!(chosen, Selection::OpenModelPicker { start: 0, end: 4 });
        assert_eq!(apply("/mod", &chosen), (String::new(), 0));
    }
}
