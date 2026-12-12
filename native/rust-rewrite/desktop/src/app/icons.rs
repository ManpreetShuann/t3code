//! The lucide glyphs the chat and its side panels draw, served to GPUI as
//! `icons/<name>.svg` assets. The table is generated from the original's
//! lucide-react (tools/chat_icons.mjs), so a glyph is the one the web shows.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString, Styled, Svg, px, rgba, svg};

use super::icons_data::ICONS;

pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(path
            .strip_prefix("icons/")
            .and_then(|name| name.strip_suffix(".svg"))
            .and_then(|name| ICONS.iter().find(|(known, _)| *known == name))
            .map(|(_, markup)| Cow::Borrowed(markup.as_bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if !path.trim_end_matches('/').eq("icons") {
            return Ok(Vec::new());
        }
        Ok(ICONS.iter().map(|(name, _)| SharedString::from(format!("icons/{name}.svg"))).collect())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Icon {
    ArrowUp,
    ListPlus,
    CornerUpRight,
    FolderGit2,
    Maximize2,
    Minimize2,
    PanelRightClose,
    Columns2,
    Rows3,
    TextWrap,
    Pilcrow,
    RefreshCw,
    ChevronsDownUp,
    ChevronsUpDown,
    PanelLeft,
    Settings,
    Ellipsis,
    PanelRight,
    ArrowLeft,
    FolderPlus,
    PanelBottom,
    Settings2,
    Palette,
    Keyboard,
    FolderTree,
    Server,
    CalendarClock,
    MessageSquareText,
    Mic,
    PanelsTopLeft,
    KeyRound,
    FlaskConical,
    Info,
    Archive,
    ScanLine,
    ShieldCheck,
    ArrowRight,
    Bot,
    Brain,
    Browser,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    CircleAlert,
    CircleCheck,
    CircleDot,
    Code,
    Copy,
    Download,
    ExternalLink,
    Eye,
    File,
    FileDiff,
    FileText,
    Files,
    Folder,
    FolderOpen,
    GitBranch,
    GitPullRequest,
    Globe,
    Hammer,
    ListTodo,
    MessageCircle,
    MessageCircleQuestion,
    MessagesSquare,
    Plus,
    RotateCcw,
    Search,
    ShieldQuestion,
    Smartphone,
    SquarePen,
    Terminal,
    TerminalSquare,
    Undo,
    Wrench,
    X,
    Zap,
}

impl Icon {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ArrowUp => "arrow-up",
            Self::ListPlus => "list-plus",
            Self::CornerUpRight => "corner-up-right",
            Self::FolderGit2 => "folder-git-2",
            Self::Maximize2 => "maximize-2",
            Self::Minimize2 => "minimize-2",
            Self::PanelRightClose => "panel-right-close",
            Self::Columns2 => "columns-2",
            Self::Rows3 => "rows-3",
            Self::TextWrap => "text-wrap",
            Self::Pilcrow => "pilcrow",
            Self::RefreshCw => "refresh-cw",
            Self::ChevronsDownUp => "chevrons-down-up",
            Self::ChevronsUpDown => "chevrons-up-down",
            Self::PanelLeft => "panel-left",
            Self::Settings => "settings",
            Self::Ellipsis => "ellipsis",
            Self::PanelRight => "panel-right",
            Self::ArrowLeft => "arrow-left",
            Self::FolderPlus => "folder-plus",
            Self::PanelBottom => "panel-bottom",
            Self::Settings2 => "settings-2",
            Self::Palette => "palette",
            Self::Keyboard => "keyboard",
            Self::FolderTree => "folder-tree",
            Self::Server => "server",
            Self::CalendarClock => "calendar-clock",
            Self::MessageSquareText => "message-square-text",
            Self::Mic => "mic",
            Self::PanelsTopLeft => "panels-top-left",
            Self::KeyRound => "key-round",
            Self::FlaskConical => "flask-conical",
            Self::Info => "info",
            Self::Archive => "archive",
            Self::ScanLine => "scan-line",
            Self::ShieldCheck => "shield-check",
            Self::ArrowRight => "arrow-right",
            Self::Bot => "bot",
            Self::Brain => "brain",
            Self::Browser => "browser",
            Self::Check => "check",
            Self::ChevronDown => "chevron-down",
            Self::ChevronLeft => "chevron-left",
            Self::ChevronRight => "chevron-right",
            Self::CircleAlert => "circle-alert",
            Self::CircleCheck => "circle-check",
            Self::CircleDot => "circle-dot",
            Self::Code => "code-xml",
            Self::Copy => "copy",
            Self::Download => "download",
            Self::ExternalLink => "external-link",
            Self::Eye => "eye",
            Self::File => "file",
            Self::FileDiff => "file-diff",
            Self::FileText => "file-text",
            Self::Files => "files",
            Self::Folder => "folder",
            Self::FolderOpen => "folder-open",
            Self::GitBranch => "git-branch",
            Self::GitPullRequest => "git-pull-request",
            Self::Globe => "globe",
            Self::Hammer => "hammer",
            Self::ListTodo => "list-todo",
            Self::MessageCircle => "message-circle",
            Self::MessageCircleQuestion => "message-circle-question",
            Self::MessagesSquare => "messages-square",
            Self::Plus => "plus",
            Self::RotateCcw => "rotate-ccw",
            Self::Search => "search",
            Self::ShieldQuestion => "shield-question",
            Self::Smartphone => "smartphone",
            Self::SquarePen => "square-pen",
            Self::Terminal => "terminal",
            Self::TerminalSquare => "terminal-square",
            Self::Undo => "undo-2",
            Self::Wrench => "wrench",
            Self::X => "x",
            Self::Zap => "zap",
        }
    }

    fn path(self) -> String {
        format!("icons/{}.svg", self.name())
    }
}

/// `size-N` icons in the original are square boxes tinted with the text colour.
pub(crate) fn icon(icon: Icon, size: f32, color: u32) -> Svg {
    svg().path(icon.path()).size(px(size)).flex_shrink_0().text_color(rgba(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Icon; 42] = [
        Icon::ArrowRight, Icon::Bot, Icon::Brain, Icon::Browser, Icon::Check, Icon::ChevronDown, Icon::ChevronLeft,
        Icon::ChevronRight, Icon::CircleAlert, Icon::CircleCheck, Icon::CircleDot, Icon::Code, Icon::Copy,
        Icon::Download, Icon::ExternalLink, Icon::Eye, Icon::File, Icon::FileDiff, Icon::FileText, Icon::Files,
        Icon::Folder, Icon::FolderOpen, Icon::GitBranch, Icon::GitPullRequest, Icon::Globe, Icon::Hammer,
        Icon::ListTodo, Icon::MessageCircle, Icon::MessageCircleQuestion, Icon::MessagesSquare, Icon::Plus,
        Icon::RotateCcw, Icon::Search, Icon::ShieldQuestion, Icon::Smartphone, Icon::SquarePen, Icon::Terminal,
        Icon::TerminalSquare, Icon::Undo, Icon::Wrench, Icon::X, Icon::Zap,
    ];

    #[test]
    fn every_icon_is_in_the_generated_table_as_a_stroked_svg() {
        for icon in ALL {
            let bytes = Assets.load(&icon.path()).unwrap().unwrap_or_else(|| panic!("{} is missing", icon.name()));
            let markup = std::str::from_utf8(&bytes).unwrap();
            assert!(markup.starts_with("<svg ") && markup.ends_with("</svg>"), "{}", icon.name());
        }
    }

    #[test]
    fn unknown_paths_load_nothing() {
        assert!(Assets.load("icons/nope.svg").unwrap().is_none());
        assert!(Assets.load("other/check.svg").unwrap().is_none());
    }

    #[test]
    fn the_table_carries_the_original_geometry() {
        let check = ICONS.iter().find(|(name, _)| *name == "check").unwrap().1;
        assert!(check.contains(r#"d="M20 6 9 17l-5-5""#));
        assert!(check.contains(r#"stroke-width="2""#));
    }
}
