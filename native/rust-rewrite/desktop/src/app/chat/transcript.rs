//! The message list and what waits under it: MessagesTimeline.tsx with its
//! user, assistant and work rows, ProposedPlanCard, the pending approval and
//! question cards, the older-history control and the diff panel's entry points.
//!
//! What a row contains is decided in `timeline`, `work` and `requests`; this
//! file lays those rows out and wires their buttons to the server.

mod activity;
mod find;
mod queue;

use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui::{
    AnyElement, AppContext, Context, Animation, AnimationExt, Entity, Image, ObjectFit, StyledImage, img, FocusHandle, FontWeight, KeyDownEvent, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Task,
    Window, div, prelude::FluentBuilder, px, relative, rgba,
};
use serde_json::Value;

use crate::{
    app::icons::{Icon, icon},
    appearance::LAYOUT,
    app::theme::{self, METRICS, Theme},
    composer::{Composer, SendRequested},
    live::store::LiveStore,
};

use super::{
    diff_panel::Scope,
    panel_tabs::Tab,
    side_panel::SidePanel,
    history,
    markdown::{self, Block},
    markdown_view::{self, Look},
    announce::{self, Memory},
    empty,
    thumbs::{self, Layout},
    toasts::{self, Stack, Tone as ToastTone},
    revert::{self, Target},
    requests::{self, Draft, PendingApproval, PendingUserInput},
    style::{self, USER_BUBBLE_JOINED_RADIUS, USER_BUBBLE_PADDING, USER_BUBBLE_RADIUS, with_alpha},
    time, timeline::{self, Plan, PlanCard, Row, Tone, WorkGroup},
    widgets,
    work::{self, Lifecycle, WorkEntry},
};

pub(crate) struct Transcript {
    store: Entity<LiveStore>,
    side: Entity<SidePanel>,
    answer: Entity<Composer>,
    queue_edit: Option<queue::Edit>,
    question_focus: FocusHandle,
    announced: Memory,
    toasts: Stack,
    pictures: HashMap<String, Picture>,
    scroll: ScrollHandle,
    find: find::Find,
    twenty_four: bool,
    find_input: Entity<Composer>,
    expanded: HashSet<String>,
    parsed: HashMap<String, (u64, Rc<Vec<Block>>)>,
    drafts: HashMap<String, Draft>,
    question: HashMap<String, usize>,
    responding: HashSet<String>,
    notice: Option<String>,
    loading_history: bool,
    seen: (usize, usize),
    ticker: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

enum Picture {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

fn hash_of(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

impl Transcript {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let side = cx.new(|cx| SidePanel::new(store.clone(), cx));
        let answer = cx.new(|cx| Composer::with_placeholder("Type your own answer", false, cx));
        let find_input = cx.new(|cx| Composer::with_placeholder("Find in thread", false, cx));
        let subscriptions = vec![
            cx.observe(&find_input, |view, _, cx| view.find_step(0, cx)),
            cx.subscribe(&find_input, |view, _, _: &SendRequested, cx| view.find_step(1, cx)),
            cx.observe(&store, |view, _, cx| {
                view.follow_find(cx);
                view.announce_changes(cx);
                cx.notify();
            }),
            cx.observe(&side, |_, _, cx| cx.notify()),
            cx.subscribe(&answer, |view, _, _: &SendRequested, cx| view.submit_custom(cx)),
        ];
        Self {
            store,
            side,
            answer,
            queue_edit: None,
            question_focus: cx.focus_handle(),
            announced: Memory::new(),
            toasts: Stack::default(),
            pictures: HashMap::new(),
            scroll: ScrollHandle::new(),
            find: find::Find::default(),
            twenty_four: false,
            find_input,
            expanded: HashSet::new(),
            parsed: HashMap::new(),
            drafts: HashMap::new(),
            question: HashMap::new(),
            responding: HashSet::new(),
            notice: None,
            loading_history: false,
            seen: (0, 0),
            ticker: None,
            _subscriptions: subscriptions,
        }
    }

    /// Other threads' status changes become toasts; opening a thread clears its own.
    fn announce_changes(&mut self, cx: &mut Context<Self>) {
        let (snapshots, open) = {
            let store = self.store.read(cx);
            let now = time::now_ms();
            let snapshots: Vec<_> = store.shell.threads().iter().filter_map(|thread| announce::snapshot(&thread.raw, now)).collect();
            (snapshots, store.selected.clone())
        };
        let (memory, found) = announce::next(&self.announced, &snapshots, open.as_deref());
        self.announced = memory;
        if let Some(open) = &open {
            self.toasts.dismiss_thread(open);
        }
        let in_app = crate::app::client_settings::current(cx).values().get("inAppNotificationsEnabled").and_then(Value::as_bool).unwrap_or(false);
        for announcement in found.into_iter().filter(|_| in_app) {
            if let Some(id) = self.toasts.push(&announcement) {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(toasts::DISMISS_AFTER_MS)).await;
                    let _ = this.update(cx, |view, cx| {
                        view.toasts.dismiss(id);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    fn toast_stack(&mut self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let items: Vec<AnyElement> = self
            .toasts
            .items()
            .iter()
            .map(|toast| {
                let id = toast.id;
                let thread_key = toast.thread_key.clone();
                let color = match toast.tone {
                    ToastTone::Success => theme.success,
                    ToastTone::Warning => theme.warning,
                    ToastTone::Error => theme.error,
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .px(px(14.))
                    .py(px(10.))
                    .rounded(px(METRICS.radius_lg))
                    .border_1()
                    .border_color(rgba(theme.border))
                    .bg(rgba(theme.popover))
                    .text_color(rgba(theme.popover_foreground))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(toast.icon, 16., color))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(div().text_size(px(METRICS.text_sm)).font_weight(FontWeight::MEDIUM).child(toast.title))
                                    .child(
                                        div()
                                            .text_size(px(METRICS.text_xs))
                                            .text_color(rgba(theme.muted_foreground))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(toast.description.clone()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(4.))
                            .child(widgets::ghost(SharedString::from(format!("toast-dismiss-{id}")), "Dismiss", theme).on_click(cx.listener(move |view, _, _, cx| {
                                view.toasts.dismiss(id);
                                cx.notify();
                            })))
                            .child(widgets::ghost(SharedString::from(format!("toast-open-{id}")), "Open thread", theme).on_click(cx.listener(move |view, _, _, cx| {
                                view.toasts.dismiss(id);
                                let key = thread_key.clone();
                                view.store.update(cx, |store, cx| store.select_thread(key, cx));
                                cx.notify();
                            }))),
                    )
                    .shadow_md()
                    .with_animation(SharedString::from(format!("toast-enter-{id}")),
                        Animation::new(Duration::from_millis(200)), |card,t| {
                            let remaining = (1. - t).powi(3);
                            card.opacity(1. - remaining).relative().top(px(8. * remaining))
                        })
                    .into_any_element()
            })
            .collect();
        div().absolute().bottom(px(16.)).right(px(16.)).w(px(360.)).flex().flex_col().gap(px(8.)).children(items).into_any_element()
    }

    /// Starts the download of an image attachment the first time a row shows it.
    fn load_picture(&mut self, attachment: &timeline::Attachment, cx: &mut Context<Self>) {
        if self.pictures.contains_key(&attachment.id) || attachment.id.is_empty() {
            return;
        }
        let Some(format) = thumbs::format_of(&attachment.mime_type, &attachment.name) else {
            self.pictures.insert(attachment.id.clone(), Picture::Failed);
            return;
        };
        let (client, origin) = {
            let store = self.store.read(cx);
            (store.client(), store.origin.clone())
        };
        let Some(client) = client else { return };
        self.pictures.insert(attachment.id.clone(), Picture::Loading);
        let id = attachment.id.clone();
        let (tag, payload) = thumbs::create_url_request(&attachment.id, &attachment.name, &attachment.mime_type);
        cx.spawn(async move |this, cx| {
            let url = client.request(tag, payload).recv().await.ok().and_then(|reply| thumbs::relative_url(&reply));
            let bytes = match url {
                Some(url) => cx.background_executor().spawn(async move { thumbs::download(&origin, &url) }).await.ok(),
                None => None,
            };
            let _ = this.update(cx, |view, cx| {
                view.pictures.insert(
                    id,
                    match bytes {
                        Some(bytes) => Picture::Ready(Arc::new(Image::from_bytes(format, bytes))),
                        None => Picture::Failed,
                    },
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn picture(&self, attachment: &timeline::Attachment, width: Option<f32>, height: Option<f32>, theme: Theme) -> AnyElement {
        let frame = div().overflow_hidden().rounded(px(METRICS.radius_lg)).bg(rgba(with_alpha(theme.background, 0.7)));
        let frame = match width {
            Some(width) => frame.w(px(width)),
            None => frame,
        };
        let frame = match height {
            Some(height) => frame.h(px(height)),
            None => frame,
        };
        match self.pictures.get(&attachment.id) {
            Some(Picture::Ready(image)) => frame.child(img(image.clone()).size_full().object_fit(ObjectFit::Cover)).into_any_element(),
            _ => frame
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(rgba(with_alpha(theme.border, 0.8)))
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(match self.pictures.get(&attachment.id) {
                    Some(Picture::Failed) => attachment.name.clone(),
                    _ => "Loading\u{2026}".to_owned(),
                })
                .into_any_element(),
        }
    }

    fn toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_owned());
        }
        cx.notify();
    }

    fn blocks(&mut self, id: &str, text: &str, line_breaks: bool) -> Rc<Vec<Block>> {
        let hash = hash_of(text) ^ u64::from(line_breaks);
        if let Some((cached, blocks)) = self.parsed.get(id)
            && *cached == hash
        {
            return blocks.clone();
        }
        let blocks = Rc::new(markdown::parse(text, line_breaks));
        self.parsed.insert(id.to_owned(), (hash, blocks.clone()));
        blocks
    }

    fn markdown(
        &mut self,
        id: &str,
        text: &str,
        line_breaks: bool,
        look: &Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocks = self.blocks(id, text, line_breaks);
        markdown_view::render(id, &blocks, look, window, cx)
    }

    fn dispatch(&mut self, request_id: String, command: Value, cx: &mut Context<Self>) {
        let Some(actions) = self.store.read(cx).actions() else {
            self.notice = Some("The server is not connected.".into());
            cx.notify();
            return;
        };
        self.responding.insert(request_id.clone());
        self.notice = None;
        cx.spawn(async move |this, cx| {
            let result = actions.dispatch(command).await;
            let _ = this.update(cx, |view, cx| {
                view.responding.remove(&request_id);
                if result.is_ok() && view.queue_edit.as_ref().is_some_and(|edit| edit.key == request_id) {
                    view.queue_edit = None;
                }
                if let Err(error) = result {
                    view.notice = Some(error);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_older(&mut self, cx: &mut Context<Self>) {
        if self.loading_history {
            return;
        }
        let (origin, bearer, thread_id, cursor) = {
            let store = self.store.read(cx);
            let Some(thread) = store.thread.as_ref() else {
                return;
            };
            (
                store.origin.clone(),
                store.bearer(),
                thread.thread_id.clone(),
                thread.history_cursor.clone(),
            )
        };
        let (Some(bearer), Some(cursor)) = (bearer, cursor) else {
            self.notice = Some("This thread has no older messages to load.".into());
            cx.notify();
            return;
        };
        self.loading_history = true;
        self.notice = None;
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let id = thread_id.clone();
            let page = cx
                .background_executor().spawn(async move { history::fetch(&origin, &bearer, &id, &cursor) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.loading_history = false;
                match page {
                    Ok(page) => store.update(cx, |store, cx| {
                        store.apply_history(&thread_id, &page.items, page.next_cursor, page.has_more, cx);
                    }),
                    Err(error) => view.notice = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_custom(&mut self, cx: &mut Context<Self>) {
        let text = self.answer.read(cx).draft().to_owned();
        let pending = self.pending(cx);
        let Some(input) = pending.user_inputs.first() else {
            return;
        };
        let index = self.question.get(&input.request_id).copied().unwrap_or(0);
        let Some(question) = input.questions.get(index) else {
            return;
        };
        let key = format!("{}/{}", input.request_id, question.id);
        let draft = requests::set_custom_answer(question, self.drafts.get(&key), &text);
        self.drafts.insert(key, draft);
        self.advance(input, cx);
    }

    /// Picks the option at `position`, as a click or a digit key does. A single
    /// choice moves on after 200ms, as the original's panel does.
    fn pick(&mut self, input: &PendingUserInput, position: usize, cx: &mut Context<Self>) {
        let index = self.question.get(&input.request_id).copied().unwrap_or(0);
        let Some(question) = input.questions.get(index) else {
            return;
        };
        let Some(option) = question.options.get(position) else {
            return;
        };
        let key = format!("{}/{}", input.request_id, question.id);
        let next = requests::toggle_option(question, self.drafts.get(&key), option.answer());
        self.drafts.insert(key, next);
        cx.notify();
        if question.multi_select {
            return;
        }
        let input = input.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let _ = this.update(cx, |view, cx| {
                if view.pending(cx).user_inputs.iter().any(|pending| pending.request_id == input.request_id) {
                    view.advance(&input, cx);
                }
            });
        })
        .detach();
    }

    fn advance(&mut self, input: &PendingUserInput, cx: &mut Context<Self>) {
        let index = self.question.get(&input.request_id).copied().unwrap_or(0);
        if index + 1 < input.questions.len() {
            self.question.insert(input.request_id.clone(), index + 1);
            self.answer.update(cx, |answer, cx| answer.set_draft("", cx));
            cx.notify();
            return;
        }
        let drafts: HashMap<String, Draft> = input
            .questions
            .iter()
            .filter_map(|question| {
                self.drafts
                    .get(&format!("{}/{}", input.request_id, question.id))
                    .map(|draft| (question.id.clone(), draft.clone()))
            })
            .collect();
        let Some(answers) = requests::build_answers(&input.questions, &drafts) else {
            return;
        };
        let Some(thread_id) = self.store.read(cx).selected.clone() else {
            return;
        };
        let command = requests::user_input_response(&thread_id, &input.request_id, answers);
        self.dispatch(input.request_id.clone(), command, cx);
        self.answer.update(cx, |answer, cx| answer.set_draft("", cx));
    }

    fn pending(&self, cx: &Context<Self>) -> requests::Pending {
        let store = self.store.read(cx);
        store.thread.as_ref().map_or_else(requests::Pending::default, |thread| {
            requests::derive_pending(thread.runtime_requests(), &thread.ordered_items())
        })
    }

    fn open_turn_diff(&mut self, checkpoint_id: &str, cx: &mut Context<Self>) {
        let ordinal = self.store.read(cx).thread.as_ref().and_then(|thread| {
            thread
                .checkpoints()
                .find(|checkpoint| checkpoint.get("id").and_then(Value::as_str) == Some(checkpoint_id))
                .and_then(|checkpoint| checkpoint.get("appRunOrdinal").and_then(Value::as_u64))
        });
        match ordinal {
            Some(count) => self.side.update(cx, |panel, cx| panel.show_diff(Scope::Turn(count), cx)),
            None => {
                self.notice = Some("This turn has no recorded checkpoint to compare.".into());
                cx.notify();
            }
        }
    }

    /// Opens the diff for every turn of the thread, or the uncommitted
    /// changes when no turn has a checkpoint yet.
    pub(crate) fn open_thread_diff(&mut self, cx: &mut Context<Self>) {
        let latest = self.store.read(cx).thread.as_ref().and_then(|thread| {
            thread
                .checkpoints()
                .filter_map(|checkpoint| checkpoint.get("appRunOrdinal").and_then(Value::as_u64))
                .max()
        });
        let scope = latest.map_or(Scope::Uncommitted, Scope::All);
        self.side.update(cx, |panel, cx| panel.show_diff(scope, cx));
    }

    pub(crate) fn terminal_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.side.read(cx).terminal_focused(window, cx)
    }

    pub(crate) fn panel_open(&self, cx: &gpui::App) -> bool {
        self.side.read(cx).is_open()
    }

    pub(crate) fn panel_command(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.side.update(cx, |panel, cx| panel.command(command, window, cx))
    }

    pub(crate) fn open_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.side.update(cx, |panel, cx| panel.open_tab(Tab::Files, window, cx));
    }

    pub(crate) fn open_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.side.update(cx, |panel, cx| {
            if panel.is_open() { panel.new_terminal(window, cx); }
            else { panel.command("terminal.toggle", window, cx); }
        });
    }

    pub(crate) fn has_changes(&self, cx: &gpui::App) -> bool {
        self.store.read(cx).thread.is_some()
    }

    fn meta(&self, id: &str, text: String, copy: String, align_end: bool, theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let group = SharedString::from(format!("msg-{id}"));
        let copy_id = SharedString::from(format!("copy-{id}"));
        let flash = window.use_keyed_state(copy_id.clone(), cx, |_, _| widgets::Flash(false));
        let copied = flash.read(cx).0;
        let copy_button = div().id(copy_id).flex().items_center().justify_center()
            .size(px(24.)).rounded(px(METRICS.radius_md)).cursor_pointer()
            .hover(|style| style.bg(rgba(theme.accent)))
            .child(icon(if copied {Icon::Check} else {Icon::Copy}, 12.,
                if copied { theme.primary } else { theme.muted_foreground }))
            .on_click(move |_,_,cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
                flash.update(cx, |flash, cx| flash.trigger(cx));
            });
        let clock = time::clock(&text, self.twenty_four);
        let row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .opacity(0.0)
            .group_hover(group, |style| style.opacity(1.0))
            .text_size(px(METRICS.text_xs))
            .text_color(rgba(theme.muted_foreground))
            .when(align_end, |row| row.pr(px(4.)).child(clock.clone()))
            .child(copy_button)
            .when(!align_end, |row| row.child(clock));
        div().flex().when(align_end, |row| row.justify_end()).child(row).into_any_element()
    }

    fn user_row(&mut self, message: &timeline::UserMessage, joined: bool, joins_next: bool, revert: Option<&Target>, look: &Look, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = look.theme;
        let id = message.id.clone();
        let collapsible = timeline::collapses(&message.text);
        let expanded = self.expanded.contains(&format!("full-{id}"));
        let user_look = Look { color: theme.message_foreground, ..look.clone() };
        let body = self.markdown(&format!("user-{id}"), &message.text, true, &user_look, window, cx);
        for attachment in message.attachments.iter().filter(|attachment| attachment.is_image) {
            self.load_picture(attachment, cx);
        }
        let images: Vec<&timeline::Attachment> = message.attachments.iter().filter(|attachment| attachment.is_image).collect();
        let standalone = message.text.trim().is_empty() && images.len() == message.attachments.len();
        let media_above = !standalone && !images.is_empty();
        let media = match (images.len(), thumbs::layout(images.len(), standalone)) {
            (0, _) => None,
            (_, Layout::Lone) => Some(div().max_w_full().child(self.picture(images[0], None, Some(thumbs::LONE_HEIGHT), theme)).into_any_element()),
            (_, Layout::Collage { height, tiles }) => Some(
                div()
                    .relative()
                    .w(px(thumbs::COLLAGE_WIDTH))
                    .h(px(height))
                    .rounded(px(16.))
                    .overflow_hidden()
                    .children(images.iter().zip(tiles).map(|(attachment, tile)| {
                        div().absolute().left(px(tile.x)).top(px(tile.y)).child(self.picture(attachment, Some(tile.width), Some(tile.height), theme))
                    }))
                    .into_any_element(),
            ),
            (_, Layout::Grid { tile_width }) => Some(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(thumbs::GRID_GAP))
                    .max_w(px(thumbs::GRID_WIDTH))
                    .children(images.iter().map(|attachment| self.picture(attachment, Some(tile_width), Some(tile_width * 0.75), theme)))
                    .into_any_element(),
            ),
        };
        let files = message.attachments.iter().filter(|attachment| !attachment.is_image).map(|attachment| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(METRICS.radius_md))
                .bg(rgba(with_alpha(theme.message_foreground, 0.1)))
                .text_size(px(METRICS.text_xs))
                .child(icon(Icon::File, 16., theme.message_foreground))
                .child(div().min_w_0().truncate().child(attachment.name.clone()))
                .child(div().text_color(rgba(with_alpha(theme.message_foreground, 0.6))).child(attachment.size.clone()))
        });
        let toggle_key = format!("full-{id}");
        let group = SharedString::from(format!("msg-{id}"));
        div()
            .group(group)
            .flex()
            .flex_col()
            .items_end()
            .gap(px(4.))
            .children(media)
            .when(!standalone, |row| row.child(
                div()
                    .max_w(relative(timeline_fraction()))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .when(!standalone, |bubble| {
                        bubble
                            .p(px(USER_BUBBLE_PADDING))
                            .rounded(px(USER_BUBBLE_RADIUS))
                            .when(joined || media_above, |bubble| bubble.rounded_tr(px(USER_BUBBLE_JOINED_RADIUS)))
                            .when(joins_next, |bubble| bubble.rounded_br(px(USER_BUBBLE_JOINED_RADIUS)))
                            .bg(rgba(theme.message_surface))
                    })
                    .text_color(rgba(theme.message_foreground))
                    .children(files)
                    .child(div().id(SharedString::from(format!("body-{id}"))).when(collapsible && !expanded, |body| body.max_h(px(176.)).overflow_hidden()).child(body))
                    .when(collapsible, |bubble| {
                        bubble.child(
                            widgets::ghost(SharedString::from(format!("fold-{id}")), if expanded { "Show less" } else { "Show full message" }, theme)
                                .on_click(cx.listener(move |view, _, _, cx| view.toggle(&toggle_key, cx))),
                        )
                    }),
            ))
            .when(!message.text.trim().is_empty(), |row| row.child(self.meta(&id, message.created_at.clone().unwrap_or_default(), message.text.clone(), true, theme, window, cx)))
            .children(revert.map(|target| self.revert_controls(&id, target, theme, cx)))
            .into_any_element()
    }

    /// Rewinds the thread to before a message: `checkpoint.rollback`, with the
    /// files restored or the conversation alone.
    fn revert_controls(&mut self, id: &str, target: &Target, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let key = format!("revert-{id}");
        let open = self.expanded.contains(&key);
        let toggle_key = key.clone();
        let busy = self.responding.contains(&key);
        let thread_id = self.store.read(cx).selected.clone().unwrap_or_default();
        let choice = |this: &Self, label: &'static str, restore: bool, cx: &mut Context<Self>| -> AnyElement {
            let command = requests::checkpoint_rollback(&thread_id, &target.scope_id, &target.checkpoint_id, Some(restore));
            let request_key = key.clone();
            let _ = this;
            widgets::ghost(SharedString::from(format!("{key}-{restore}")), label, theme)
                .when(busy, |button| button.opacity(0.5))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.responding.contains(&request_key) {
                        view.expanded.remove(&request_key);
                        view.dispatch(request_key.clone(), command.clone(), cx);
                    }
                }))
                .into_any_element()
        };
        let mut row = div().flex().items_center().justify_end().gap(px(6.)).text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground));
        row = if open {
            row.child("Rewind to before this message?")
                .child(choice(self, "Restore files", true, cx))
                .child(choice(self, "Conversation only", false, cx))
                .child(widgets::ghost(SharedString::from(format!("{key}-cancel")), "Cancel", theme).on_click(cx.listener(move |view, _, _, cx| view.toggle(&toggle_key, cx))))
        } else {
            row.child(widgets::ghost(SharedString::from(format!("{key}-open")), "Revert", theme).on_click(cx.listener(move |view, _, _, cx| view.toggle(&toggle_key, cx))))
        };
        row.into_any_element()
    }

    fn assistant_row(&mut self, message: &timeline::AssistantMessage, look: &Look, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = look.theme;
        let id = message.id.clone();
        let body = self.markdown(&format!("assistant-{id}"), &message.text, false, look, window, cx);
        div()
            .group(SharedString::from(format!("msg-{id}")))
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(4.))
            .py(px(2.))
            .child(body)
            .when(message.interrupted, |column| {
                column.child(
                    div().flex().child(div()
                        .flex().rounded_full().border_1()
                        .border_color(rgba(with_alpha(theme.border,0.7)))
                        .px(px(6.)).py(px(2.))
                        .font_family(look.fonts.mono.clone())
                        .text_size(px(10.))
                        .text_color(rgba(theme.muted_foreground))
                        .child("interrupted")),
                )
            })
            .when(!message.streaming, |column| {
                column.child(self.meta(&id, message.created_at.clone().unwrap_or_default(), message.text.clone(), false, theme, window, cx))
            })
            .into_any_element()
    }

    fn entry_row(&mut self, entry: &WorkEntry, live: bool, look: &Look, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = look.theme;
        let fonts = look.fonts.clone();
        let label = work::entry_label(entry, live);
        let has_detail = entry.command.is_some() || entry.output.is_some() || entry.detail.is_some();
        let key = format!("entry-{}", entry.id);
        let open = has_detail && self.expanded.contains(&key);
        let glyph_color = match entry.lifecycle {
            Lifecycle::Failed | Lifecycle::Declined => with_alpha(theme.error, 0.4),
            _ => with_alpha(theme.icon_muted, 0.7),
        };
        let toggle_key = key.clone();
        let row = div()
            .id(SharedString::from(key.clone()))
            .flex()
            .items_center()
            .min_h(px(style::WORK_ROW_HEIGHT))
            .gap(px(style::WORK_ROW_GAP))
            .when(has_detail, |row| {
                row.cursor_pointer().on_click(cx.listener(move |view, _, _, cx| view.toggle(&toggle_key, cx)))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(style::WORK_ICON_BOX))
                    .flex_shrink_0()
                    .child(icon(work::entry_icon(entry), style::WORK_ICON_SIZE, glyph_color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(if entry.item_type == "reasoning" { with_alpha(theme.foreground, 0.8) } else { theme.secondary_label }))
                    .child(activity::label(entry.id.clone(), label, live && entry.lifecycle == Lifecycle::InProgress, theme)),
            )
            .children(entry.created_at.as_deref().map(|at| {
                div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(time::clock(at, self.twenty_four))
            }))
            .when(has_detail, |row| {
                row.child(icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 12., theme.muted_foreground))
            });
        let detail: Option<AnyElement> = open.then(|| {
            let mut column = div().flex().flex_col().gap(px(6.)).ml(px(style::WORK_DETAIL_INDENT)).mb(px(4.));
            if let Some(command) = &entry.command {
                column = column.child(command_block(&format!("cmd-{}", entry.id), command, entry.output.as_deref(), theme, &fonts, window, cx));
            } else if entry.item_type == "file_change" {
                if let Some(diff_text) = &entry.output {
                    column = column.child(file_change_block(&entry.id, diff_text, theme, &fonts));
                }
            } else if let Some(text) = &entry.detail {
                let element = self.markdown(&format!("thought-{}", entry.id), text, false, &Look { color: theme.muted_foreground, ..look.clone() }, window, cx);
                column = column.child(element);
            }
            column.into_any_element()
        });
        div().flex().flex_col().child(row).children(detail).into_any_element()
    }

    fn work_row(&mut self, group: &WorkGroup, look: &Look, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = look.theme;
        let summary = work::summarize_group(&group.entries);
        let key = format!("group-{}", group.id);
        let open = group.live || self.expanded.contains(&key);
        let toggle_key = key.clone();
        let header = div()
            .id(SharedString::from(key))
            .flex()
            .items_center()
            .gap(px(style::WORK_ROW_GAP))
            .min_h(px(style::WORK_ROW_HEIGHT))
            .px(px(4.))
            .when(!group.live, |header| {
                header.cursor_pointer().on_click(cx.listener(move |view, _, _, cx| view.toggle(&toggle_key, cx)))
            })
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(if summary.has_failure { theme.error } else { theme.secondary_label }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(style::WORK_ICON_BOX))
                    .flex_shrink_0()
                    .child(icon(work::group_icon(&group.entries), style::WORK_ICON_SIZE, if summary.has_failure { with_alpha(theme.error, 0.4) } else { with_alpha(theme.icon_muted, 0.7) })),
            )
            .child(summary.summary)
            .when(!group.live, |header| {
                header.child(icon(if open { Icon::ChevronDown } else { Icon::ChevronRight }, 12., theme.muted_foreground))
            });
        let mut column = div().flex().flex_col().child(header);
        if open {
            let last = group.entries.len().saturating_sub(1);
            for (index, entry) in group.entries.iter().enumerate() {
                column = column.child(self.entry_row(entry, group.live && index == last, look, window, cx));
            }
        }
        column.into_any_element()
    }

    fn plan_row(&mut self, card: &PlanCard, implementable: bool, look: &Look, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = look.theme;
        let implement_markdown = match &card.plan {
            Plan::Proposed { markdown } => markdown.clone(),
            Plan::Todo { .. } => String::new(),
        };
        let implementable = implementable && card.plan_id.is_some() && matches!(card.plan, Plan::Proposed { .. });
        let (title, copy, body): (String, String, AnyElement) = match &card.plan {
            Plan::Proposed { markdown } => {
                let title = timeline::plan_title(markdown).unwrap_or_else(|| "Proposed plan".into());
                let shown = timeline::plan_body(markdown);
                let long = shown.lines().count() > 24;
                let key = format!("plan-{}", card.id);
                let open = self.expanded.contains(&key);
                let element = self.markdown(&format!("plan-md-{}", card.id), &shown, false, look, window, cx);
                let toggle_key = key.clone();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(div().id(SharedString::from(format!("plan-body-{}", card.id))).when(long && !open, |body| body.max_h(px(416.)).overflow_hidden()).child(element))
                    .when(long, |column| {
                        column.child(div().flex().justify_center().child(
                            widgets::ghost(SharedString::from(format!("plan-fold-{}", card.id)), if open { "Collapse plan" } else { "Expand plan" }, theme)
                                .on_click(cx.listener(move |view, _, _, cx| view.toggle(&toggle_key, cx))),
                        ))
                    })
                    .into_any_element();
                (title, markdown.clone(), body)
            }
            Plan::Todo { steps, explanation } => {
                let mut column = div().flex().flex_col().gap(px(4.));
                if let Some(explanation) = explanation {
                    column = column.child(div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground)).child(explanation.clone()));
                }
                for step in steps {
                    let done = step.status == "completed";
                    column = column.child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .text_size(px(METRICS.text_sm))
                            .text_color(rgba(if done { theme.muted_foreground } else { theme.foreground }))
                            .child(match step.status.as_str() {
                                "completed" => "\u{2713}",
                                "in_progress" | "inProgress" => "\u{25cf}",
                                _ => "\u{25cb}",
                            })
                            .child(step.text.clone()),
                    );
                }
                let copy = steps.iter().map(|step| format!("- {}", step.text)).collect::<Vec<_>>().join("\n");
                (card.title.clone().unwrap_or_else(|| "Plan".into()), copy, column.into_any_element())
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .rounded(px(METRICS.radius_2xl))
            .border_1()
            .border_color(rgba(with_alpha(theme.border, 0.8)))
            .bg(rgba(with_alpha(theme.card, 0.7)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(
                                div()
                                    .px(px(6.))
                                    .rounded(px(METRICS.radius_sm))
                                    .bg(rgba(theme.secondary))
                                    .text_size(px(METRICS.text_2xs))
                                    .text_color(rgba(theme.secondary_foreground))
                                    .child("Plan"),
                            )
                            .child(div().truncate().text_size(px(METRICS.text_sm)).font_weight(FontWeight::MEDIUM).child(title)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .when(implementable, |row| {
                                let plan_id = card.plan_id.clone().unwrap_or_default();
                                let markdown = implement_markdown.clone();
                                let request_key = format!("implement-{}", card.id);
                                let thread_id = self.store.read(cx).selected.clone().unwrap_or_default();
                                row.child(
                                    widgets::ghost(SharedString::from(request_key.clone()), "Implement plan", theme)
                                        .bg(rgba(theme.primary))
                                        .text_color(rgba(theme.primary_foreground))
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            if !view.responding.contains(&request_key) {
                                                let command = requests::plan_implementation(&thread_id, &plan_id, &markdown);
                                                view.dispatch(request_key.clone(), command, cx);
                                            }
                                        })),
                                )
                            })
                            .child(widgets::copy_button(format!("plan-copy-{}", card.id), copy, theme, window, cx)),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn checkpoint_row(&mut self, card: &timeline::CheckpointCard, theme: Theme, fonts: &style::ChatFonts, cx: &mut Context<Self>) -> AnyElement {
        let (additions, deletions) = card
            .files
            .iter()
            .fold((0, 0), |(add, del), file| (add + file.additions, del + file.deletions));
        let checkpoint = card.checkpoint_id.clone();
        let mut column = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(12.))
            .rounded(px(METRICS.radius_lg))
            .border_1()
            .border_color(rgba(theme.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .text_size(px(METRICS.text_sm))
                            .child(format!("{} {}", card.files_total, if card.files_total == 1 { "file changed" } else { "files changed" }))
                            .child(div().text_color(rgba(theme.success)).child(format!("+{additions}")))
                            .child(div().text_color(rgba(theme.error)).child(format!("\u{2212}{deletions}"))),
                    )
                    .child(
                        widgets::ghost(SharedString::from(format!("view-diff-{}", card.id)), "View diff", theme)
                            .on_click(cx.listener(move |view, _, _, cx| view.open_turn_diff(&checkpoint, cx))),
                    ),
            );
        for file in card.files.iter().take(6) {
            column = column.child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(8.))
                    .font_family(fonts.mono.clone())
                    .text_size(px(METRICS.text_xs))
                    .child(div().truncate().child(file.path.clone()))
                    .child(div().text_color(rgba(theme.muted_foreground)).child(format!("+{} \u{2212}{}", file.additions, file.deletions))),
            );
        }
        if card.files_total > 6 {
            column = column.child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(format!("and {} more", card.files_total - 6)));
        }
        column.into_any_element()
    }

    fn approval_card(&mut self, approval: &PendingApproval, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let theme = look.theme;
        let busy = self.responding.contains(&approval.request_id);
        let thread_id = self.store.read(cx).selected.clone().unwrap_or_default();
        let more_key = format!("approval-more-{}", approval.request_id);
        let more_open = self.expanded.contains(&more_key);
        let option_button = |this: &Self, option: &requests::ApprovalOption, primary: bool, cx: &mut Context<Self>| -> AnyElement {
            let request_id = approval.request_id.clone();
            let decision = option.decision.clone();
            let thread = thread_id.clone();
            let button = widgets::ghost(SharedString::from(format!("approval-{}-{}", request_id, decision)), &option.label, theme)
                .h(px(28.))
                .px(px(12.))
                .border_1()
                .border_color(rgba(if primary { theme.primary } else { theme.input }))
                .when(primary, |button| button.bg(rgba(theme.primary)).text_color(rgba(theme.primary_foreground)))
                .when(busy || !approval.live, |button| button.opacity(0.5));
            let _ = this;
            if busy || !approval.live {
                return button.into_any_element();
            }
            button
                .on_click(cx.listener(move |view, _, _, cx| {
                    let command = requests::approval_response(&thread, &request_id, &decision, None);
                    view.dispatch(request_id.clone(), command, cx);
                }))
                .into_any_element()
        };
        let primary: Vec<AnyElement> = approval
            .primary_options()
            .into_iter()
            .map(|option| option_button(self, option, option.decision == "accept", cx))
            .collect();
        let more: Vec<AnyElement> = if more_open {
            approval.more_options().into_iter().map(|option| option_button(self, option, false, cx)).collect()
        } else {
            Vec::new()
        };
        let has_more = !approval.more_options().is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(METRICS.radius_xl))
            .border_1()
            .border_color(rgba(with_alpha(theme.warning, 0.4)))
            .bg(rgba(theme.warning_surface))
            .child(div().text_size(px(METRICS.text_sm)).font_weight(FontWeight::MEDIUM).text_color(rgba(theme.warning_foreground)).child("Waiting for approval"))
            .children(approval.detail.clone().map(|detail| div().text_size(px(METRICS.text_sm)).child(detail)))
            .children(approval.reason.clone().map(|reason| div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(reason)))
            .child(if approval.live {
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .children(primary)
                    .when(has_more, |row| {
                        row.child(
                            widgets::ghost(SharedString::from(more_key.clone()), if more_open { "Fewer options" } else { "More options" }, theme)
                                .on_click(cx.listener(move |view, _, _, cx| view.toggle(&more_key, cx))),
                        )
                    })
                    .children(more)
            } else {
                div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(requests::NOT_RESUMABLE)
            })
            .into_any_element()
    }

    fn question_card(&mut self, input: &PendingUserInput, look: &Look, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = look.theme;
        let index = self.question.get(&input.request_id).copied().unwrap_or(0).min(input.questions.len().saturating_sub(1));
        let Some(question) = input.questions.get(index).cloned() else {
            return div().into_any_element();
        };
        let busy = self.responding.contains(&input.request_id);
        let key = format!("{}/{}", input.request_id, question.id);
        let draft = self.drafts.get(&key).cloned();
        let resolved = requests::resolve_answer(&question, draft.as_ref()).is_some();
        let last = index + 1 >= input.questions.len();
        let text = self.markdown(&format!("question-{key}"), &question.question, false, look, window, cx);
        let mut options = div().flex().flex_col().gap(px(4.));
        for (position, option) in question.options.iter().enumerate() {
            let selected = requests::is_selected(&question, draft.as_ref(), option.answer());
            let input_for_pick = input.clone();
            let marker = match (question.multi_select, selected) {
                (true, true) => "\u{2611}",
                (true, false) => "\u{2610}",
                (false, true) => "\u{25c9}",
                (false, false) => "\u{25cb}",
            };
            options = options.child(
                div()
                    .id(SharedString::from(format!("option-{key}-{position}")))
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(METRICS.radius_md))
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgba(if selected { theme.primary } else { theme.border }))
                    .hover(move |style| style.bg(rgba(theme.accent)))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&view.question_focus);
                        view.pick(&input_for_pick, position, cx);
                    }))
                    .child(div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground)).child(format!("{marker} {}", position + 1)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(METRICS.text_sm)).child(option.label.clone()))
                            .when(!option.description.is_empty(), |column| {
                                column.child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(option.description.clone()))
                            }),
                    ),
            );
        }
        let input_for_next = input.clone();
        let input_for_dismiss = input.request_id.clone();
        let request_back = input.request_id.clone();
        let thread_id = self.store.read(cx).selected.clone().unwrap_or_default();
        let input_for_keys = input.clone();
        let option_count = question.options.len();
        div()
            .id("pending-question")
            .track_focus(&self.question_focus)
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if view.answer.read(cx).is_focused(window) || event.keystroke.modifiers.modified() {
                    return;
                }
                if let Some(position) = requests::digit_option(&event.keystroke.key, option_count) {
                    view.pick(&input_for_keys, position, cx);
                }
            }))
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(METRICS.radius_xl))
            .border_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.card))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(question.header.clone())
                    .when(input.questions.len() > 1, |row| row.child(format!("{}/{}", index + 1, input.questions.len()))),
            )
            .child(text)
            .child(options)
            .when(question.allow_custom_answer != Some(false), |card| card.child(self.answer.clone()))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .when(input.dismissible, |row| {
                        row.child(
                            widgets::ghost(SharedString::from(format!("dismiss-{}", input.request_id)), "Dismiss", theme).on_click(cx.listener(move |view, _, _, cx| {
                                let command = requests::dismiss_user_input(&thread_id, &input_for_dismiss);
                                view.dispatch(input_for_dismiss.clone(), command, cx);
                            })),
                        )
                    })
                    .when(index > 0, |row| {
                        row.child(widgets::ghost(SharedString::from(format!("back-{}", input.request_id)), "Back", theme).on_click(cx.listener(move |view, _, _, cx| {
                            view.question.insert(request_back.clone(), index - 1);
                            cx.notify();
                        })))
                    })
                    .child(
                        widgets::ghost(SharedString::from(format!("next-{}", input.request_id)), if last { "Submit answers" } else { "Next question" }, theme)
                            .h(px(28.))
                            .px(px(12.))
                            .bg(rgba(theme.primary))
                            .text_color(rgba(theme.primary_foreground))
                            .when(!resolved || busy || !input.live && !input.dismissible, |button| button.opacity(0.5))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if resolved && !busy {
                                    view.advance(&input_for_next, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }
}

fn timeline_fraction() -> f32 {
    style::USER_BUBBLE_MAX_FRACTION
}

fn command_block(id: &str, command: &str, output: Option<&str>, theme: Theme, fonts: &style::ChatFonts, window: &mut Window, cx: &mut gpui::App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(METRICS.radius_lg))
        .border_1()
        .border_color(rgba(theme.border))
        .bg(rgba(with_alpha(theme.muted, 0.5)))
        .font_family(fonts.mono.clone())
        .text_size(px(METRICS.text_sm))
        .child(
            div()
                .flex()
                .justify_between()
                .gap(px(8.))
                .child(div().flex().gap(px(8.)).min_w_0().child(div().text_color(rgba(theme.muted_foreground)).child("$")).child(div().min_w_0().child(command.to_owned())))
                .child(widgets::copy_button(format!("{id}-copy"), command.to_owned(), theme, window, cx)),
        )
        .children(output.filter(|text| !text.trim().is_empty()).map(|text| {
            div()
                .id(SharedString::from(format!("{id}-output")))
                .max_h(px(240.))
                .overflow_y_scroll()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(text.trim_end().to_owned())
        }))
        .into_any_element()
}

fn file_change_block(id: &str, diff_text: &str, theme: Theme, fonts: &style::ChatFonts) -> AnyElement {
    let dark = style::is_dark(&theme);
    let colors = style::diff_colors(&theme, dark);
    let mut column = div()
        .id(SharedString::from(format!("{id}-diff")))
        .flex()
        .flex_col()
        .max_h(px(320.))
        .overflow_y_scroll()
        .rounded(px(METRICS.radius_lg))
        .border_1()
        .border_color(rgba(theme.border))
        .font_family(fonts.mono.clone())
        .text_size(px(METRICS.text_xs));
    for line in diff_text.lines() {
        let (background, foreground) = match line.chars().next() {
            Some('+') if !line.starts_with("+++") => (Some(colors.add_background), theme.foreground),
            Some('-') if !line.starts_with("---") => (Some(colors.delete_background), theme.foreground),
            Some('@') => (Some(with_alpha(theme.info, 0.08)), theme.muted_foreground),
            _ => (None, theme.foreground),
        };
        column = column.child(
            div()
                .px(px(8.))
                .text_color(rgba(foreground))
                .when_some(background, |row, color| row.bg(rgba(color)))
                .child(line.to_owned()),
        );
    }
    column.into_any_element()
}

impl Render for Transcript {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let fonts = style::fonts(cx);
        let look = Look::new(theme, fonts.clone(), with_alpha(theme.foreground, style::PROSE_FOREGROUND_ALPHA));
        let device = crate::app::client_settings::current(cx);
        self.twenty_four = time::uses_24_hour_clock(device.values()["timestampFormat"].as_str());
        let tool_calls = device.values().get("toolCallVisibility").and_then(Value::as_str).unwrap_or("showAll").to_owned();
        let tool_calls = tool_calls.as_str();
        let (rows, working_since, has_more, hero, reverts) = {
            let store = self.store.read(cx);
            let hero = (store.selected.is_none() && store.shell.sidebar().is_empty()).then(|| {
                let groups = store.shell.sidebar();
                empty::hero(!groups.is_empty(), groups.iter().any(|group| !group.threads.is_empty()))
            });
            match store.thread.as_ref() {
                Some(thread) => {
                    let running = thread.active_run_status().is_some();
                    let items = thread.ordered_items();
                    let runs: Vec<&Value> = thread.runs().collect();
                    let active = thread.thread().get("activeRunId").and_then(Value::as_str);
                    let checkpoints: Vec<&Value> = thread.checkpoints().collect();
                    let reverts = if running { HashMap::new() } else { revert::targets(&items, &checkpoints, None) };
                    (
                        timeline::apply_visibility(timeline::build(&items, running), tool_calls),
                        running.then(|| timeline::working_since(&runs, active)).flatten(),
                        thread.has_more_history,
                        hero,
                        reverts,
                    )
                }
                None => (Vec::new(), None, false, hero, HashMap::new()),
            }
        };
        let working = working_since.is_some() || self.store.read(cx).thread.as_ref().is_some_and(|thread| thread.active_run_status().is_some());
        if working && self.ticker.is_none() {
            self.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        } else if !working {
            self.ticker = None;
        }
        let tail = rows.last().map_or(0, |row| match row {
            Row::Assistant(message) => message.text.len(),
            Row::Work(group) => group.entries.len(),
            _ => 0,
        });
        let marker = (rows.len(), tail);
        if marker != self.seen {
            let near_bottom = (self.scroll.max_offset().height + self.scroll.offset().y).abs() < px(80.);
            if self.seen == (0, 0) || near_bottom {
                self.scroll.scroll_to_bottom();
            }
            self.seen = marker;
        }

        let target = self.find_target(&rows, has_more, cx);
        let find_bar = self.find_bar(target.is_none(), has_more, theme, cx);
        let width = match device.values()["chatWidth"].as_str() {
            Some("wide") => Some(1152.),
            Some("full") => None,
            _ => Some(LAYOUT.lane_max),
        };
        let mut lane = div()
            .flex()
            .flex_col()
            .w_full()
            .when_some(width, |lane, max| lane.max_w(px(max + 2. * LAYOUT.lane_gutter)))
            .mx_auto()
            .px(px(LAYOUT.lane_gutter))
            .py(px(16.));
        if has_more {
            let rule = || div().flex_1().h(px(1.)).bg(rgba(theme.border));
            lane = lane.child(div().flex().items_center().gap_3().pb_2().child(rule()).child(
                widgets::ghost("load-older", if self.loading_history { "Loading earlier turns…" } else { "Load earlier turns" }, theme)
                    .on_click(cx.listener(|view, _, _, cx| view.load_older(cx))),
            ).child(rule()));
        }
        if rows.is_empty() && self.store.read(cx).selected.is_some() && !working && !has_more {
            lane = lane.justify_center().items_center().child(
                div()
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(theme.muted_foreground))
                    .child("Send a message to start the conversation."),
            );
        }
        let latest_plan = rows.iter().rev().find_map(|row| match row {
            Row::Plan(card) if matches!(card.plan, Plan::Proposed { .. }) => Some(card.id.clone()),
            _ => None,
        });
        for index in 0..rows.len() {
            let joined = timeline::joins_previous_user(&rows, index);
            let joins_next = index + 1 < rows.len() && timeline::joins_previous_user(&rows, index + 1);
            let spacing = match &rows[index] {
                Row::Work(_) => 0.,
                Row::Assistant(message) if message.streaming => 8.,
                Row::User(_) if joins_next => 4.,
                _ => 16.,
            };
            let element = match &rows[index] {
                Row::User(message) => self.user_row(message, joined, joins_next, reverts.get(&message.id), &look, window, cx),
                Row::Assistant(message) => self.assistant_row(message, &look, window, cx),
                Row::Work(group) => self.work_row(group, &look, window, cx),
                Row::Plan(card) => self.plan_row(card, !working && latest_plan.as_deref() == Some(card.id.as_str()), &look, window, cx),
                Row::Checkpoint(card) => self.checkpoint_row(card, theme, &fonts, cx),
                Row::Notice { text, tone, .. } => div()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(match tone {
                        Tone::Info => theme.muted_foreground,
                        Tone::Warning => theme.warning_foreground,
                        Tone::Error => theme.error,
                    }))
                    .child(text.clone())
                    .into_any_element(),
                Row::Error { message, detail, .. } => div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(METRICS.radius_md))
                    .bg(rgba(theme.error_surface))
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(theme.error_foreground))
                    .child(message.clone())
                    .children(detail.clone().map(|code| div().text_size(px(METRICS.text_xs)).child(code)))
                    .into_any_element(),
                Row::Compaction { label, .. } => div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().h(px(1.)).bg(rgba(theme.border)))
                    .child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(label.clone()))
                    .child(div().flex_1().h(px(1.)).bg(rgba(theme.border)))
                    .into_any_element(),
            };
            lane = lane.child(div().flex().flex_col().flex_shrink_0().pb(px(spacing))
                .when(target == Some(index), |el| el.bg(rgba(theme.accent))
                    .border_l_2().border_color(rgba(theme.primary)).rounded(px(6.)).p_2())
                .child(element));
        }
        if working {
            let thread = self.store.read(cx).thread.as_ref();
            let preparing = thread.is_some_and(|t| t.active_run_status() == Some("preparing"));
            let compacting = thread.is_some_and(|t| t.ordered_items().iter().any(|item| {
                item["type"] == "compaction" && matches!(item["status"].as_str(), Some("running" | "in_progress"))
            }));
            let label = if preparing {
                "Setting up worktree…".to_owned()
            } else if let Some(started) = &working_since {
                let verb = if compacting { "Compacting" } else { "Working" };
                format!("{verb} for {}", time::working_timer(started, time::now_ms()))
            } else if compacting { "Compacting…".into() } else { "Working...".into() };
            lane = lane.child(
                div().flex_shrink_0().pt(px(4.)).pb(px(8.)).mb(px(6.))
                    .border_b_1().border_color(rgba(with_alpha(theme.border, 0.6)))
                    .child(div().flex().items_center().gap(px(6.)).h(px(24.)).px(px(4.))
                        .text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground))
                        .child(activity::label("working".into(), label, preparing || compacting, theme))),
            );
        }

        let pending = self.pending(cx);
        let mut cards: Vec<AnyElement> = Vec::new();
        for approval in &pending.approvals {
            cards.push(self.approval_card(approval, &look, cx));
        }
        for input in pending.user_inputs.iter().take(1) {
            cards.push(self.question_card(input, &look, window, cx));
        }
        let notice = self.notice.clone();
        let queue = self.queue_bar(theme, cx);
        let side_open = self.side.read(cx).is_open();
        let toast_stack = (!self.toasts.items().is_empty()).then(|| self.toast_stack(theme, cx));
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(!self.side.read(cx).maximized(), |row| row.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .children(find_bar)
                    .child(match hero {
                        Some(hero) => crate::app::widgets::empty_hero(theme, hero.title, hero.description, Vec::new()).into_any_element(),
                        None => lane.id("live-transcript").flex_1().min_h_0()
                            .overflow_y_scroll().track_scroll(&self.scroll)
                            .into_any_element(),
                    })
                    .children(queue)
                    .when(!cards.is_empty() || notice.is_some(), |column| {
                        column.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .w_full()
                                .when_some(width, |lane, max| lane.max_w(px(max + 2. * LAYOUT.lane_gutter)))
                                .mx_auto()
                                .px(px(LAYOUT.lane_gutter))
                                .pb(px(8.))
                                .children(cards)
                                .children(notice.map(|notice| div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(notice))),
                        )
                    }),
            ))
            .when(side_open, |row| row.child(self.side.clone()))
            .children(toast_stack)
    }
}
