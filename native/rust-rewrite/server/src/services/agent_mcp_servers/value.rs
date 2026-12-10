//! The two config syntaxes the original reads with `jsonc-parser` and
//! `smol-toml`, as one order-preserving tree.
//!
//! A JavaScript object lists integer-like keys first, ascending, then the rest
//! in insertion order; [`Value::object`] reproduces that, since the listing
//! order of servers follows it.

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number,
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

/// An array index in `ToString` form, which a JavaScript object lists first.
fn array_index(key: &str) -> Option<u64> {
    let canonical = key == "0" || !key.starts_with('0');
    if !canonical
        || key.is_empty()
        || key.len() > 10
        || !key.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    key.parse::<u64>()
        .ok()
        .filter(|index| *index < u32::MAX as u64)
}

impl Value {
    /// Entries as a JavaScript object holds them: a repeated key keeps its first
    /// position and its last value.
    pub fn object(entries: Vec<(String, Value)>) -> Value {
        let mut unique: Vec<(String, Value)> = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            match unique.iter_mut().find(|(existing, _)| *existing == key) {
                Some(slot) => slot.1 = value,
                None => unique.push((key, value)),
            }
        }
        let (mut indexed, rest): (Vec<_>, Vec<_>) = unique
            .into_iter()
            .partition(|(key, _)| array_index(key).is_some());
        indexed.sort_by_key(|(key, _)| array_index(key));
        indexed.extend(rest);
        Value::Object(indexed)
    }

    pub fn as_record(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_record()?
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }
}

pub fn parse_toml(text: &str) -> Option<Value> {
    use toml_edit::{DocumentMut, Item, Value as Toml};

    fn value(item: &Toml) -> Value {
        match item {
            Toml::String(text) => Value::String(text.value().clone()),
            Toml::Integer(_) | Toml::Float(_) => Value::Number,
            Toml::Boolean(flag) => Value::Bool(*flag.value()),
            Toml::Datetime(_) => Value::Object(Vec::new()),
            Toml::Array(array) => Value::Array(array.iter().map(value).collect()),
            Toml::InlineTable(table) => Value::object(
                table
                    .iter()
                    .map(|(key, item)| (key.to_owned(), value(item)))
                    .collect(),
            ),
        }
    }

    fn item(node: &Item) -> Value {
        match node {
            Item::None => Value::Null,
            Item::Value(inner) => value(inner),
            Item::Table(table) => Value::object(
                table
                    .iter()
                    .map(|(key, inner)| (key.to_owned(), item(inner)))
                    .collect(),
            ),
            Item::ArrayOfTables(tables) => Value::Array(
                tables
                    .iter()
                    .map(|table| {
                        Value::object(
                            table
                                .iter()
                                .map(|(key, inner)| (key.to_owned(), item(inner)))
                                .collect(),
                        )
                    })
                    .collect(),
            ),
        }
    }

    let document = text.parse::<DocumentMut>().ok()?;
    Some(Value::object(
        document
            .as_table()
            .iter()
            .map(|(key, inner)| (key.to_owned(), item(inner)))
            .collect(),
    ))
}

/// `jsonc-parser`'s `parse`: comments, trailing commas and missing commas are
/// accepted. Unlike the original, which keeps what it could read of a damaged
/// file, a syntax error the parser cannot step over yields `None`, which the
/// caller treats as a file that names no server.
pub fn parse_jsonc(text: &str) -> Option<Value> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        at: 0,
    };
    parser.skip();
    parser.value(0)
}

struct Parser {
    chars: Vec<char>,
    at: usize,
}

fn jsonc_whitespace(character: char) -> bool {
    matches!(
        character,
        ' ' | '\t' | '\n' | '\r' | '\u{000b}' | '\u{000c}' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

const MAX_DEPTH: usize = 512;

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn skip(&mut self) {
        loop {
            match self.peek() {
                Some(character) if jsonc_whitespace(character) => self.at += 1,
                Some('/') if self.chars.get(self.at + 1) == Some(&'/') => {
                    while !matches!(self.peek(), None | Some('\n' | '\r')) {
                        self.at += 1;
                    }
                }
                Some('/') if self.chars.get(self.at + 1) == Some(&'*') => {
                    self.at += 2;
                    while self.peek().is_some()
                        && !(self.peek() == Some('*') && self.chars.get(self.at + 1) == Some(&'/'))
                    {
                        self.at += 1;
                    }
                    self.at = (self.at + 2).min(self.chars.len());
                }
                _ => return,
            }
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            '{' => self.object(depth),
            '[' => self.array(depth),
            '"' => self.string().map(Value::String),
            't' => self.literal("true", Value::Bool(true)),
            'f' => self.literal("false", Value::Bool(false)),
            'n' => self.literal("null", Value::Null),
            '-' | '0'..='9' => self.number(),
            _ => None,
        }
    }

    fn literal(&mut self, word: &str, value: Value) -> Option<Value> {
        let end = self.at + word.chars().count();
        let found: String = self.chars.get(self.at..end)?.iter().collect();
        if found == word {
            self.at = end;
            Some(value)
        } else {
            None
        }
    }

    fn number(&mut self) -> Option<Value> {
        if self.peek() == Some('-') {
            self.at += 1;
        }
        let digits = self.at;
        while matches!(self.peek(), Some('0'..='9')) {
            self.at += 1;
        }
        if self.at == digits {
            return None;
        }
        if self.peek() == Some('.') {
            self.at += 1;
            let fraction = self.at;
            while matches!(self.peek(), Some('0'..='9')) {
                self.at += 1;
            }
            if self.at == fraction {
                return None;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.at += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.at += 1;
            }
            let exponent = self.at;
            while matches!(self.peek(), Some('0'..='9')) {
                self.at += 1;
            }
            if self.at == exponent {
                return None;
            }
        }
        Some(Value::Number)
    }

    fn string(&mut self) -> Option<String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let character = self.peek()?;
            self.at += 1;
            match character {
                '"' => return Some(out),
                '\\' => {
                    let escape = self.peek()?;
                    self.at += 1;
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let unit = self.hex4()?;
                            if (0xd800..0xdc00).contains(&unit)
                                && self.peek() == Some('\\')
                                && self.chars.get(self.at + 1) == Some(&'u')
                            {
                                let saved = self.at;
                                self.at += 2;
                                match self.hex4() {
                                    Some(low) if (0xdc00..0xe000).contains(&low) => {
                                        let code =
                                            0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
                                        out.push(char::from_u32(code)?);
                                    }
                                    _ => {
                                        self.at = saved;
                                        out.push('\u{fffd}');
                                    }
                                }
                            } else {
                                out.push(char::from_u32(unit).unwrap_or('\u{fffd}'));
                            }
                        }
                        _ => return None,
                    }
                }
                '\n' | '\r' => return None,
                other => out.push(other),
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits: String = self.chars.get(self.at..self.at + 4)?.iter().collect();
        let unit = u32::from_str_radix(&digits, 16).ok()?;
        self.at += 4;
        Some(unit)
    }

    fn object(&mut self, depth: usize) -> Option<Value> {
        self.at += 1;
        let mut entries = Vec::new();
        loop {
            self.skip();
            match self.peek()? {
                '}' => {
                    self.at += 1;
                    return Some(Value::object(entries));
                }
                ',' => self.at += 1,
                '"' => {
                    let key = self.string()?;
                    self.skip();
                    if self.peek()? != ':' {
                        return None;
                    }
                    self.at += 1;
                    self.skip();
                    entries.push((key, self.value(depth + 1)?));
                }
                _ => return None,
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<Value> {
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.skip();
            match self.peek()? {
                ']' => {
                    self.at += 1;
                    return Some(Value::Array(items));
                }
                ',' => self.at += 1,
                _ => items.push(self.value(depth + 1)?),
            }
        }
    }
}
