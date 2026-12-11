//! The side panel's tab model: RightPanelTabs.tsx's tab list plus
//! shared/terminalLabels.ts, without any rendering.

pub(crate) const DEFAULT_WIDTH: f32 = 540.;
const MIN_WIDTH: f32 = 360.;
const MAX_VIEWPORT_FRACTION: f32 = 0.7;
const SIBLING_MIN_WIDTH: f32 = 360.;

/// usePreviewPanelInlineSize.ts: at least 360, at most 70% of the viewport,
/// and never so wide that the chat column falls under 360. The minimum wins
/// when the two caps cross.
pub(crate) fn clamp_width(requested: f32, viewport: f32, container: f32) -> f32 {
    let cap = (viewport * MAX_VIEWPORT_FRACTION).floor().min((container - SIBLING_MIN_WIDTH).floor()).max(MIN_WIDTH);
    requested.clamp(MIN_WIDTH, cap)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Tab {
    Diff,
    Files,
    PullRequest,
    Linked,
    Terminal(String),
}

impl Tab {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Diff => "Diff".into(),
            Self::Files => "Files".into(),
            Self::PullRequest => "Pull request".into(),
            Self::Linked => "Linked items".into(),
            Self::Terminal(id) => terminal_label(id),
        }
    }
}

/// `term-3` and `terminal-3` (optionally followed by a uuid) are terminal 3.
pub(crate) fn terminal_number(id: &str) -> Option<u32> {
    let rest = id.strip_prefix("terminal-").or_else(|| id.strip_prefix("term-"))?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let tail = &rest[digits.len()..];
    let tail_ok = tail.is_empty()
        || tail.strip_prefix('-').is_some_and(|uuid| {
            uuid.len() == 36 && uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        });
    tail_ok.then(|| digits.parse().ok()).flatten()
}

pub(crate) fn terminal_label(id: &str) -> String {
    match terminal_number(id) {
        Some(number) => format!("Terminal {number}"),
        None => id.to_string(),
    }
}

/// The smallest unused `term-N`.
pub(crate) fn next_terminal_id<'a>(existing: impl IntoIterator<Item = &'a str>) -> String {
    let used: Vec<u32> = existing.into_iter().filter_map(terminal_number).collect();
    let next = (1..).find(|n| !used.contains(n)).unwrap_or(1);
    format!("term-{next}")
}

/// The original right panel allows four PTYs in a tab. A new split determines
/// the orientation for the whole group. The tab's key survives closing its
/// first pane, so tab focus never depends on the currently active PTY.
pub(crate) const MAX_PANES: usize = 4;

#[derive(Clone, Debug)]
pub(crate) struct TerminalGroup {
    panes: Vec<String>,
    active: usize,
    pub(crate) vertical: bool,
}

impl TerminalGroup {
    pub(crate) fn new(id: String) -> Self {
        Self { panes: vec![id], active: 0, vertical: false }
    }

    pub(crate) fn panes(&self) -> &[String] {
        &self.panes
    }

    pub(crate) fn active(&self) -> &str {
        &self.panes[self.active]
    }

    pub(crate) fn activate(&mut self, pane: &str) {
        if let Some(index) = self.panes.iter().position(|id| id == pane) {
            self.active = index;
        }
    }

    pub(crate) fn split(&mut self, pane: String, vertical: bool) -> bool {
        if self.panes.len() >= MAX_PANES || self.panes.contains(&pane) {
            return false;
        }
        self.active = self.panes.len();
        self.panes.push(pane);
        self.vertical = vertical;
        true
    }

    /// The final pane is closed by closing its whole tab.
    pub(crate) fn close(&mut self, pane: &str) -> bool {
        let Some(index) = self.panes.iter().position(|id| id == pane) else { return false; };
        if self.panes.len() == 1 { return false; }
        self.panes.remove(index);
        if self.active > index || self.active == self.panes.len() {
            self.active -= 1;
        }
        true
    }
}

#[derive(Default)]
pub(crate) struct Tabs {
    tabs: Vec<Tab>,
    active: Option<usize>,
}

impl Tabs {
    pub(crate) fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub(crate) fn active(&self) -> Option<&Tab> {
        self.active.and_then(|index| self.tabs.get(index))
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.tabs.is_empty()
    }

    /// Opens the tab if it is new and makes it the active one.
    pub(crate) fn open(&mut self, tab: Tab) {
        let index = match self.tabs.iter().position(|existing| *existing == tab) {
            Some(index) => index,
            None => {
                self.tabs.push(tab);
                self.tabs.len() - 1
            }
        };
        self.active = Some(index);
    }

    pub(crate) fn activate(&mut self, tab: &Tab) {
        if let Some(index) = self.tabs.iter().position(|existing| existing == tab) {
            self.active = Some(index);
        }
    }

    /// Closes the tab; the neighbour to its left (or right) takes over.
    pub(crate) fn close(&mut self, tab: &Tab) {
        let Some(index) = self.tabs.iter().position(|existing| existing == tab) else {
            return;
        };
        self.tabs.remove(index);
        self.active = match self.active {
            _ if self.tabs.is_empty() => None,
            Some(active) if active == index => Some(index.saturating_sub(1)),
            Some(active) if active > index => Some(active - 1),
            other => other,
        };
    }

    pub(crate) fn clear(&mut self) {
        self.tabs.clear();
        self.active = None;
    }

    pub(crate) fn terminal_ids(&self) -> impl Iterator<Item = &str> {
        self.tabs.iter().filter_map(|tab| match tab {
            Tab::Terminal(id) => Some(id.as_str()),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitting_rotates_the_group_and_closing_preserves_or_advances_focus() {
        let mut group = TerminalGroup::new("a".into());
        assert!(group.split("b".into(), false));
        assert!(group.split("c".into(), true));
        assert!(group.vertical);
        assert!(group.split("d".into(), false));
        assert!(!group.split("e".into(), true));
        assert!(!group.vertical);
        assert_eq!(group.active(), "d");
        group.activate("b");
        assert!(group.close("a"));
        assert_eq!(group.active(), "b");
        assert!(group.close("b"));
        assert_eq!(group.active(), "c");
        group.activate("d");
        assert!(group.close("d"));
        assert_eq!(group.active(), "c");
        assert!(!group.close("c"));
    }

    #[test]
    fn widths_clamp_like_the_original_panel() {
        assert_eq!(clamp_width(540., 1600., 1600.), 540.);
        assert_eq!(clamp_width(100., 1600., 1600.), 360.);
        assert_eq!(clamp_width(1500., 1600., 1600.), 1120.);
        assert_eq!(clamp_width(900., 1600., 1000.), 640.);
        assert_eq!(clamp_width(900., 600., 600.), 360.);
    }

    #[test]
    fn terminal_numbers_and_labels_follow_the_original() {
        assert_eq!(terminal_number("term-4"), Some(4));
        assert_eq!(terminal_number("terminal-12"), Some(12));
        assert_eq!(terminal_number("terminal-2-123e4567-e89b-12d3-a456-426614174000"), Some(2));
        assert_eq!(terminal_number("default"), None);
        assert_eq!(terminal_number("term-"), None);
        assert_eq!(terminal_number("term-1x"), None);
        assert_eq!(terminal_label("term-3"), "Terminal 3");
        assert_eq!(terminal_label("default"), "default");
    }

    #[test]
    fn next_terminal_id_fills_the_first_gap() {
        assert_eq!(next_terminal_id([]), "term-1");
        assert_eq!(next_terminal_id(["term-1", "term-2"]), "term-3");
        assert_eq!(next_terminal_id(["term-2", "terminal-3"]), "term-1");
        assert_eq!(next_terminal_id(["default"]), "term-1");
    }

    #[test]
    fn opening_an_existing_tab_activates_it() {
        let mut tabs = Tabs::default();
        tabs.open(Tab::Diff);
        tabs.open(Tab::Files);
        tabs.open(Tab::Diff);
        assert_eq!(tabs.tabs().len(), 2);
        assert_eq!(tabs.active(), Some(&Tab::Diff));
    }

    #[test]
    fn closing_the_active_tab_selects_a_neighbour() {
        let mut tabs = Tabs::default();
        tabs.open(Tab::Diff);
        tabs.open(Tab::Files);
        tabs.open(Tab::Terminal("term-1".into()));
        tabs.close(&Tab::Terminal("term-1".into()));
        assert_eq!(tabs.active(), Some(&Tab::Files));
        tabs.activate(&Tab::Diff);
        tabs.close(&Tab::Files);
        assert_eq!(tabs.active(), Some(&Tab::Diff));
        tabs.close(&Tab::Diff);
        assert!(!tabs.is_open());
        assert_eq!(tabs.active(), None);
    }

    #[test]
    fn closing_a_tab_before_the_active_one_keeps_it_active() {
        let mut tabs = Tabs::default();
        tabs.open(Tab::Diff);
        tabs.open(Tab::Files);
        tabs.close(&Tab::Diff);
        assert_eq!(tabs.active(), Some(&Tab::Files));
    }
}
