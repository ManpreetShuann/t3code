//! Syntax colours for code blocks, command output and diffs.
//!
//! The original highlights with Shiki and the `pierre-dark` / `pierre-light`
//! themes (`lib/diffRendering.ts` `DIFF_THEME_NAMES`), the light one darkened
//! until it reads on every light code surface (`lib/readableSyntaxTheme.ts`).
//! A TextMate grammar per language is out of reach here, so `highlight` is a
//! small scanner for the shared shapes of the common languages: comments,
//! strings, numbers, keywords, calls, types, decorators and punctuation. Its
//! colours are the theme's own and are pinned against
//! `fixtures/syntax_tokens.json`, which `tools/chat_syntax_tokens.mjs`
//! extracts from the original's theme files; which word gets which colour is
//! an approximation of the grammars, not a copy of them.

use std::ops::Range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TokenKind {
    Comment,
    String,
    Number,
    Constant,
    LanguageConstant,
    Keyword,
    Function,
    Type,
    Variable,
    Parameter,
    Operator,
    Punctuation,
    Decorator,
    Added,
    Removed,
    Hunk,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Token {
    pub(crate) kind: TokenKind,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

impl Token {
    pub(crate) fn range(&self) -> Range<usize> {
        self.start..self.end
    }
}

/// 0xRRGGBBAA per token class, plus the surface the theme was designed for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SyntaxPalette {
    pub(crate) foreground: u32,
    pub(crate) comment: u32,
    pub(crate) string: u32,
    pub(crate) number: u32,
    pub(crate) constant: u32,
    pub(crate) language_constant: u32,
    pub(crate) keyword: u32,
    pub(crate) function: u32,
    pub(crate) type_name: u32,
    pub(crate) variable: u32,
    pub(crate) parameter: u32,
    pub(crate) operator: u32,
    pub(crate) punctuation: u32,
    pub(crate) decorator: u32,
}

/// `pierre-dark`.
pub(crate) const DARK: SyntaxPalette = SyntaxPalette {
    foreground: 0xfafafaff,
    comment: 0x737373ff,
    string: 0x5ecc71ff,
    number: 0x68cdf2ff,
    constant: 0xffd452ff,
    language_constant: 0x68cdf2ff,
    keyword: 0xff678dff,
    function: 0x9d6afbff,
    type_name: 0xd568eaff,
    variable: 0xffa359ff,
    parameter: 0xa3a3a3ff,
    operator: 0x636363ff,
    punctuation: 0x636363ff,
    decorator: 0x69b1ffff,
};

/// `t3-light`: `pierre-light` after `readableOnLightCode`.
pub(crate) const LIGHT: SyntaxPalette = SyntaxPalette {
    foreground: 0x0a0a0aff,
    comment: 0x5c5c5cff,
    string: 0x106a2bff,
    number: 0x0b5267ff,
    constant: 0x735b02ff,
    language_constant: 0x0b5267ff,
    keyword: 0xb12251ff,
    function: 0x693acfff,
    type_name: 0x912ba7ff,
    variable: 0x8f4e17ff,
    parameter: 0x4b4b4bff,
    operator: 0x4b4b4bff,
    punctuation: 0x4b4b4bff,
    decorator: 0x0d4c7dff,
};

impl SyntaxPalette {
    pub(crate) fn for_dark(dark: bool) -> Self {
        if dark { DARK } else { LIGHT }
    }

    /// The diff row colours of `@pierre/diffs`: its added, modified and
    /// deleted bases in the current scheme.
    pub(crate) fn color(&self, kind: TokenKind, dark: bool) -> u32 {
        match kind {
            TokenKind::Comment => self.comment,
            TokenKind::String => self.string,
            TokenKind::Number => self.number,
            TokenKind::Constant => self.constant,
            TokenKind::LanguageConstant => self.language_constant,
            TokenKind::Keyword => self.keyword,
            TokenKind::Function => self.function,
            TokenKind::Type => self.type_name,
            TokenKind::Variable => self.variable,
            TokenKind::Parameter => self.parameter,
            TokenKind::Operator => self.operator,
            TokenKind::Punctuation => self.punctuation,
            TokenKind::Decorator => self.decorator,
            TokenKind::Added => {
                if dark {
                    0x5ecc71ff
                } else {
                    0x0dbe4eff
                }
            }
            TokenKind::Removed => {
                if dark {
                    0xff6762ff
                } else {
                    0xff2e3fff
                }
            }
            TokenKind::Hunk => {
                if dark {
                    0x69b1ffff
                } else {
                    0x009fffff
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Family {
    /// No highlighting: text fences and unknown languages.
    Plain,
    CLike,
    Rust,
    Python,
    Shell,
    Json,
    Config,
    Css,
    Markup,
    Sql,
    Diff,
}

/// The language id a fence names, in the highlighter's terms. Mirrors
/// `highlighterLanguageOf` and the aliases Shiki accepts for the common ones.
fn family_of(language: &str) -> Family {
    match language.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => Family::Rust,
        "python" | "py" | "python3" | "ruby" | "rb" => Family::Python,
        "sh" | "bash" | "zsh" | "fish" | "shell" | "shellscript" | "console" | "powershell"
        | "pwsh" | "ps1" => Family::Shell,
        "json" | "jsonc" | "json5" => Family::Json,
        "toml" | "yaml" | "yml" | "ini" | "gitignore" | "dotenv" | "env" | "properties" => {
            Family::Config
        }
        "css" | "scss" | "less" => Family::Css,
        "html" | "xml" | "svg" | "vue" | "svelte" | "xhtml" => Family::Markup,
        "sql" | "psql" | "mysql" | "postgres" => Family::Sql,
        "diff" | "patch" => Family::Diff,
        "ts" | "tsx" | "typescript" | "js" | "jsx" | "javascript" | "mjs" | "cjs" | "go"
        | "golang" | "java" | "kotlin" | "kt" | "c" | "h" | "cpp" | "c++" | "cc" | "hpp"
        | "cs" | "csharp" | "swift" | "scala" | "dart" | "php" | "zig" | "objective-c" => {
            Family::CLike
        }
        _ => Family::Plain,
    }
}

const KEYWORDS_COMMON: &[&str] = &[
    "if", "else", "for", "while", "do", "switch", "case", "default", "break", "continue", "return",
    "try", "catch", "finally", "throw", "throws", "new", "delete", "typeof", "instanceof", "in",
    "of", "as", "import", "export", "from", "package", "class", "interface", "enum", "extends",
    "implements", "struct", "type", "func", "function", "fn", "var", "let", "const", "static",
    "public", "private", "protected", "abstract", "async", "await", "yield", "void", "this",
    "super", "self", "with", "where", "defer", "go", "chan", "select", "range", "map", "namespace",
    "using", "override", "readonly", "declare", "module", "extern", "inline", "unsafe", "final",
    "val", "object", "trait", "lazy", "operator", "fun", "init", "get", "set",
];

const KEYWORDS_RUST: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "type", "unsafe", "use",
    "where", "while",
];

const KEYWORDS_PYTHON: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield", "self",
    "end", "module", "begin", "unless", "then", "do", "puts",
];

const KEYWORDS_SHELL: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "in", "function", "select", "time", "export", "local", "readonly", "return", "exit", "set",
    "unset", "source", "alias", "cd", "echo", "eval", "exec", "shift", "trap",
];

const KEYWORDS_SQL: &[&str] = &[
    "select", "from", "where", "and", "or", "not", "insert", "into", "values", "update", "set",
    "delete", "create", "table", "alter", "drop", "index", "join", "left", "right", "inner",
    "outer", "on", "group", "by", "order", "having", "limit", "offset", "as", "distinct", "union",
    "all", "primary", "key", "references", "foreign", "default", "in", "is", "like", "between",
    "case", "when", "then", "else", "end", "begin", "commit", "rollback", "with", "view",
];

const LANGUAGE_CONSTANTS: &[&str] = &[
    "true", "false", "null", "nil", "none", "None", "True", "False", "undefined", "NaN",
    "Infinity", "NULL", "TRUE", "FALSE",
];

const BUILTIN_TYPES: &[&str] = &[
    "string", "number", "boolean", "bigint", "symbol", "object", "any", "unknown", "never", "int",
    "float", "double", "char", "bool", "byte", "short", "long", "i8", "i16", "i32", "i64", "i128",
    "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f32", "f64", "str", "String", "Vec",
    "Option", "Result", "Box", "uint", "int32", "int64", "uint32", "uint64", "rune", "error",
    "list", "dict", "tuple", "set", "bytes",
];

fn is_ident_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_' || ch == '$'
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

fn push(tokens: &mut Vec<Token>, kind: TokenKind, start: usize, end: usize) {
    if end > start {
        tokens.push(Token { kind, start, end });
    }
}

/// Highlight one code block. Tokens are in order, never overlap, and leave
/// plain text out. A language this does not know yields no tokens.
pub(crate) fn highlight(language: &str, code: &str) -> Vec<Token> {
    let family = family_of(language);
    match family {
        Family::Plain => Vec::new(),
        Family::Diff => highlight_diff(code),
        _ => scan(family, code),
    }
}

fn highlight_diff(code: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut offset = 0;
    for line in code.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let kind = if body.starts_with("+++") || body.starts_with("---") {
            Some(TokenKind::Hunk)
        } else if body.starts_with('+') {
            Some(TokenKind::Added)
        } else if body.starts_with('-') {
            Some(TokenKind::Removed)
        } else if body.starts_with("@@") {
            Some(TokenKind::Hunk)
        } else {
            None
        };
        if let Some(kind) = kind {
            push(&mut tokens, kind, offset, offset + body.len());
        }
        offset += line.len();
    }
    tokens
}

fn line_comment(family: Family) -> &'static [&'static str] {
    match family {
        Family::CLike | Family::Rust | Family::Css => &["//"],
        Family::Python | Family::Shell | Family::Config => &["#"],
        Family::Sql => &["--"],
        Family::Json => &["//"],
        Family::Markup | Family::Plain | Family::Diff => &[],
    }
}

fn has_block_comment(family: Family) -> bool {
    matches!(
        family,
        Family::CLike | Family::Rust | Family::Css | Family::Sql | Family::Json
    )
}

fn scan(family: Family, code: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let bytes = code.as_bytes();
    let mut index = 0;
    let line_prefixes = line_comment(family);
    let keywords: &[&str] = match family {
        Family::Rust => KEYWORDS_RUST,
        Family::Python => KEYWORDS_PYTHON,
        Family::Shell => KEYWORDS_SHELL,
        Family::Sql => KEYWORDS_SQL,
        Family::CLike => KEYWORDS_COMMON,
        _ => &[],
    };
    let case_insensitive_keywords = family == Family::Sql;
    let mut command_position = family == Family::Shell;
    while index < code.len() {
        let rest = &code[index..];
        let ch = rest.chars().next().expect("index is inside the text");
        if ch == '\n' {
            command_position = family == Family::Shell;
            index += 1;
            continue;
        }
        if ch.is_whitespace() {
            index += ch.len_utf8();
            continue;
        }
        if family == Family::Markup && ch == '<' {
            index = scan_tag(code, index, &mut tokens);
            continue;
        }
        if line_prefixes
            .iter()
            .any(|prefix| rest.starts_with(prefix) && comment_allowed(family, code, index, prefix))
        {
            let end = rest.find('\n').map_or(code.len(), |at| index + at);
            push(&mut tokens, TokenKind::Comment, index, end);
            index = end;
            continue;
        }
        if has_block_comment(family) && rest.starts_with("/*") {
            let end = rest[2..].find("*/").map_or(code.len(), |at| index + 2 + at + 2);
            push(&mut tokens, TokenKind::Comment, index, end);
            index = end;
            continue;
        }
        if family == Family::Markup && rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(code.len(), |at| index + at + 3);
            push(&mut tokens, TokenKind::Comment, index, end);
            index = end;
            continue;
        }
        if ch == '"' || ch == '`' || (ch == '\'' && quote_opens_string(family, rest)) {
            let end = string_end(code, index, ch);
            let kind = if family == Family::Json && followed_by_colon(code, end) {
                TokenKind::Variable
            } else {
                TokenKind::String
            };
            push(&mut tokens, kind, index, end);
            index = end;
            command_position = false;
            continue;
        }
        if ch == '\'' && family == Family::Rust {
            // A lifetime: `'a`, coloured as the type it names.
            let end = rest[1..]
                .char_indices()
                .find(|(_, ch)| !is_ident_continue(*ch))
                .map_or(code.len(), |(at, _)| index + 1 + at);
            push(&mut tokens, TokenKind::Type, index, end);
            index = end;
            continue;
        }
        if ch.is_ascii_digit()
            || (ch == '.' && bytes.get(index + 1).is_some_and(u8::is_ascii_digit))
        {
            let end = number_end(code, index);
            push(&mut tokens, TokenKind::Number, index, end);
            index = end;
            command_position = false;
            continue;
        }
        if ch == '$' && family == Family::Shell {
            let end = rest[1..]
                .char_indices()
                .find(|(_, ch)| !(is_ident_continue(*ch) || *ch == '{' || *ch == '}'))
                .map_or(code.len(), |(at, _)| index + 1 + at);
            push(&mut tokens, TokenKind::Variable, index, end.max(index + 1));
            index = end.max(index + 1);
            command_position = false;
            continue;
        }
        if ch == '@' && matches!(family, Family::CLike | Family::Python) {
            let end = rest[1..]
                .char_indices()
                .find(|(_, ch)| !(is_ident_continue(*ch) || *ch == '.'))
                .map_or(code.len(), |(at, _)| index + 1 + at);
            if end > index + 1 {
                push(&mut tokens, TokenKind::Decorator, index, end);
                index = end;
                continue;
            }
        }
        if ch == '#' && family == Family::Rust && rest[1..].starts_with(['[', '!']) {
            let end = rest.find(']').map_or(code.len(), |at| index + at + 1);
            push(&mut tokens, TokenKind::Decorator, index, end);
            index = end;
            continue;
        }
        if ch == '-' && family == Family::Shell && rest[1..].starts_with(|c: char| c.is_alphanumeric() || c == '-')
        {
            let end = rest[1..]
                .char_indices()
                .find(|(_, ch)| ch.is_whitespace() || *ch == '=')
                .map_or(code.len(), |(at, _)| index + 1 + at);
            push(&mut tokens, TokenKind::Parameter, index, end);
            index = end;
            continue;
        }
        if is_ident_start(ch) {
            let end = rest
                .char_indices()
                .find(|(_, ch)| !is_ident_continue(*ch) && !(family == Family::Shell && matches!(ch, '-' | '.' | '/')))
                .map_or(code.len(), |(at, _)| index + at);
            let word = &code[index..end];
            let next = code[end..].chars().next();
            let kind = classify_word(
                family,
                word,
                next,
                keywords,
                case_insensitive_keywords,
                command_position,
                family == Family::Config && is_config_key(code, index),
            );
            if let Some(kind) = kind {
                push(&mut tokens, kind, index, end);
            }
            command_position = false;
            index = end;
            continue;
        }
        let width = ch.len_utf8();
        match ch {
            '|' | '&' | ';' if family == Family::Shell => {
                push(&mut tokens, TokenKind::Operator, index, index + width);
                command_position = true;
            }
            '{' | '}' | '[' | ']' | '(' | ')' | ',' | ';' | '.' => {
                push(&mut tokens, TokenKind::Punctuation, index, index + width);
            }
            '+' | '-' | '*' | '/' | '%' | '=' | '<' | '>' | '!' | '&' | '|' | '^' | '~' | '?'
            | ':' => {
                push(&mut tokens, TokenKind::Operator, index, index + width);
            }
            _ => {}
        }
        index += width;
    }
    tokens
}

fn comment_allowed(family: Family, code: &str, index: usize, prefix: &str) -> bool {
    if prefix != "#" {
        return true;
    }
    // A shell `#` starts a comment only at a word boundary; `$#` and `a#b` do not.
    if family == Family::Shell || family == Family::Config {
        return code[..index]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
    }
    true
}

fn quote_opens_string(family: Family, rest: &str) -> bool {
    if family != Family::Rust {
        return true;
    }
    // `'x'` and `'\n'` are char literals; `'a` is a lifetime.
    let mut chars = rest.chars().skip(1);
    match (chars.next(), chars.next(), chars.next()) {
        (Some('\\'), _, _) => true,
        (Some(_), Some('\''), _) => true,
        _ => false,
    }
}

fn string_end(code: &str, start: usize, quote: char) -> usize {
    let mut escaped = false;
    for (offset, ch) in code[start + quote.len_utf8()..].char_indices() {
        let at = start + quote.len_utf8() + offset;
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return at + ch.len_utf8();
        } else if ch == '\n' && quote != '`' {
            return at;
        }
    }
    code.len()
}

fn followed_by_colon(code: &str, end: usize) -> bool {
    code[end..]
        .trim_start_matches([' ', '\t'])
        .starts_with(':')
}

fn number_end(code: &str, start: usize) -> usize {
    let rest = &code[start..];
    let mut end = start;
    let mut previous = '\0';
    for (offset, ch) in rest.char_indices() {
        let part_of_number = ch.is_ascii_alphanumeric()
            || ch == '_'
            || (ch == '.' && rest[offset + 1..].starts_with(|c: char| c.is_ascii_digit()))
            || ((ch == '+' || ch == '-') && matches!(previous, 'e' | 'E') && !rest.starts_with("0x"));
        if !part_of_number {
            break;
        }
        previous = ch;
        end = start + offset + ch.len_utf8();
    }
    end
}

fn is_config_key(code: &str, start: usize) -> bool {
    let line_start = code[..start].rfind('\n').map_or(0, |at| at + 1);
    if !code[line_start..start].trim().is_empty() && !code[line_start..start].trim_start().starts_with('-') {
        return false;
    }
    let rest = &code[start..];
    let line_end = rest.find('\n').unwrap_or(rest.len());
    rest[..line_end].contains([':', '='])
}

fn classify_word(
    family: Family,
    word: &str,
    next: Option<char>,
    keywords: &[&str],
    case_insensitive: bool,
    command_position: bool,
    config_key: bool,
) -> Option<TokenKind> {
    if config_key {
        return Some(TokenKind::Variable);
    }
    if LANGUAGE_CONSTANTS.contains(&word) {
        return Some(TokenKind::LanguageConstant);
    }
    let is_keyword = if case_insensitive {
        keywords.contains(&word.to_ascii_lowercase().as_str())
    } else {
        keywords.contains(&word)
    };
    if is_keyword {
        return Some(TokenKind::Keyword);
    }
    if family == Family::Shell {
        return command_position.then_some(TokenKind::Function);
    }
    if matches!(family, Family::Json | Family::Config | Family::Markup | Family::Css) {
        return None;
    }
    if BUILTIN_TYPES.contains(&word) {
        return Some(TokenKind::Type);
    }
    if next == Some('(') || (family == Family::Rust && next == Some('!')) {
        return Some(TokenKind::Function);
    }
    if word.chars().next().is_some_and(char::is_uppercase)
        && word.chars().any(char::is_lowercase)
    {
        return Some(TokenKind::Type);
    }
    if word.len() > 1 && word.chars().all(|ch| ch.is_uppercase() || ch.is_ascii_digit() || ch == '_') {
        return Some(TokenKind::Constant);
    }
    None
}

fn scan_tag(code: &str, start: usize, tokens: &mut Vec<Token>) -> usize {
    let rest = &code[start..];
    let end = rest.find('>').map_or(code.len(), |at| start + at + 1);
    let tag = &code[start..end];
    let name_start = start + 1 + usize::from(tag[1..].starts_with('/'));
    let name_end = code[name_start..end]
        .find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
        .map_or(end, |at| name_start + at);
    push(tokens, TokenKind::Punctuation, start, name_start);
    push(tokens, TokenKind::Keyword, name_start, name_end);
    let mut at = name_end;
    while at < end {
        let ch = code[at..].chars().next().expect("inside the tag");
        if ch == '"' || ch == '\'' {
            let close = string_end(code, at, ch).min(end);
            push(tokens, TokenKind::String, at, close);
            at = close;
        } else if is_ident_start(ch) {
            let close = code[at..end]
                .find(|c: char| !(is_ident_continue(c) || c == '-' || c == ':'))
                .map_or(end, |off| at + off);
            push(tokens, TokenKind::Variable, at, close);
            at = close;
        } else {
            if matches!(ch, '/' | '>' | '=') {
                push(tokens, TokenKind::Punctuation, at, at + 1);
            }
            at += ch.len_utf8();
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn kinds(language: &str, code: &str) -> Vec<(TokenKind, String)> {
        highlight(language, code)
            .into_iter()
            .map(|token| (token.kind, code[token.range()].to_owned()))
            .collect()
    }

    fn hex(value: &Value, key: &str) -> u32 {
        let text = value[key].as_str().expect(key).trim_start_matches('#');
        (u32::from_str_radix(text, 16).expect("a hex colour") << 8) | 0xff
    }

    #[test]
    fn the_palettes_are_the_originals_extracted_theme_colours() {
        let fixture: Value = serde_json::from_str(include_str!("fixtures/syntax_tokens.json"))
            .expect("the fixture is JSON");
        for (palette, name) in [(DARK, "dark"), (LIGHT, "light")] {
            let theme = &fixture[name];
            assert_eq!(palette.foreground, hex(theme, "foreground"), "{name} foreground");
            assert_eq!(palette.comment, hex(theme, "comment"), "{name} comment");
            assert_eq!(palette.string, hex(theme, "string"), "{name} string");
            assert_eq!(palette.number, hex(theme, "number"), "{name} number");
            assert_eq!(palette.constant, hex(theme, "constant"), "{name} constant");
            assert_eq!(
                palette.language_constant,
                hex(theme, "language_constant"),
                "{name} language constant"
            );
            assert_eq!(palette.keyword, hex(theme, "keyword"), "{name} keyword");
            assert_eq!(palette.function, hex(theme, "function"), "{name} function");
            assert_eq!(palette.type_name, hex(theme, "type"), "{name} type");
            assert_eq!(palette.variable, hex(theme, "variable"), "{name} variable");
            assert_eq!(palette.parameter, hex(theme, "parameter"), "{name} parameter");
            assert_eq!(palette.operator, hex(theme, "operator"), "{name} operator");
            assert_eq!(palette.punctuation, hex(theme, "punctuation"), "{name} punctuation");
            assert_eq!(palette.decorator, hex(theme, "decorator"), "{name} decorator");
        }
    }

    #[test]
    fn text_fences_and_unknown_languages_stay_plain() {
        assert!(highlight("text", "let x = 1;").is_empty());
        assert!(highlight("plaintext", "fn main() {}").is_empty());
        assert!(highlight("klingon", "qapla'").is_empty());
    }

    #[test]
    fn rust_keywords_calls_types_lifetimes_and_comments() {
        let found = kinds("rust", "pub fn run<'a>(x: &'a str) -> Result<u8> { // go\n    run(1) }");
        assert!(found.contains(&(TokenKind::Keyword, "pub".into())));
        assert!(found.contains(&(TokenKind::Keyword, "fn".into())));
        assert!(found.contains(&(TokenKind::Function, "run".into())));
        assert!(found.contains(&(TokenKind::Type, "'a".into())));
        assert!(found.contains(&(TokenKind::Type, "str".into())));
        assert!(found.contains(&(TokenKind::Type, "Result".into())));
        assert!(found.contains(&(TokenKind::Comment, "// go".into())));
        assert!(found.contains(&(TokenKind::Number, "1".into())));
    }

    #[test]
    fn strings_keep_their_escapes_and_stop_at_a_newline() {
        let found = kinds("ts", "const a = \"x\\\"y\";\nconst b = 'z';");
        assert!(found.contains(&(TokenKind::String, "\"x\\\"y\"".into())));
        assert!(found.contains(&(TokenKind::String, "'z'".into())));
        let open = kinds("ts", "let a = \"open\nlet b = 2");
        assert!(open.contains(&(TokenKind::String, "\"open".into())));
        assert!(open.contains(&(TokenKind::Keyword, "let".into())));
    }

    #[test]
    fn json_keys_are_properties_and_values_are_not() {
        let found = kinds("json", "{\"a\": \"b\", \"n\": 1.5e3, \"t\": true}");
        assert!(found.contains(&(TokenKind::Variable, "\"a\"".into())));
        assert!(found.contains(&(TokenKind::String, "\"b\"".into())));
        assert!(found.contains(&(TokenKind::Number, "1.5e3".into())));
        assert!(found.contains(&(TokenKind::LanguageConstant, "true".into())));
    }

    #[test]
    fn shell_commands_flags_variables_and_comments() {
        let found = kinds("bash", "git commit -m \"x\" $HOME # note\ncat f | grep x");
        assert!(found.contains(&(TokenKind::Function, "git".into())));
        assert!(found.contains(&(TokenKind::Parameter, "-m".into())));
        assert!(found.contains(&(TokenKind::String, "\"x\"".into())));
        assert!(found.contains(&(TokenKind::Variable, "$HOME".into())));
        assert!(found.contains(&(TokenKind::Comment, "# note".into())));
        assert!(found.contains(&(TokenKind::Function, "cat".into())));
        assert!(found.contains(&(TokenKind::Function, "grep".into())));
    }

    #[test]
    fn a_diff_fence_colours_whole_lines() {
        let code = "--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n same";
        let found = kinds("diff", code);
        assert_eq!(
            found,
            [
                (TokenKind::Hunk, "--- a/f".to_owned()),
                (TokenKind::Hunk, "+++ b/f".to_owned()),
                (TokenKind::Hunk, "@@ -1 +1 @@".to_owned()),
                (TokenKind::Removed, "-old".to_owned()),
                (TokenKind::Added, "+new".to_owned()),
            ]
        );
    }

    #[test]
    fn tokens_are_ordered_disjoint_and_on_char_boundaries() {
        let code = "fn é() { /* ü */ let s = \"日本\"; 'x' }\n// 終わり";
        let tokens = highlight("rust", code);
        let mut at = 0;
        for token in &tokens {
            assert!(token.start >= at, "{tokens:?}");
            assert!(code.is_char_boundary(token.start) && code.is_char_boundary(token.end));
            at = token.end;
        }
    }

    #[test]
    fn markup_tags_split_into_name_attributes_and_values() {
        let found = kinds("html", "<a href=\"x\">hi</a>");
        assert!(found.contains(&(TokenKind::Keyword, "a".into())));
        assert!(found.contains(&(TokenKind::Variable, "href".into())));
        assert!(found.contains(&(TokenKind::String, "\"x\"".into())));
    }
}
