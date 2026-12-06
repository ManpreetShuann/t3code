//! Path ranking after the original's index (fff over neo_frizbee): query
//! parsing, typo-tolerant Smith-Waterman scoring with fff's filename bonuses,
//! and the ICU-like ordering `localeCompare` gives listings.
//!
//! The original lowercases every path query first (`normalizeSearchQuery`),
//! so matching is case-insensitive and the case bonuses never apply.

use std::cmp::Ordering;

use globset::{GlobBuilder, GlobMatcher};

const MATCH_SCORE: u16 = 12;
const MISMATCH_PENALTY: u16 = 6;
const GAP_OPEN_PENALTY: u16 = 5;
const GAP_EXTEND_PENALTY: u16 = 1;
const PREFIX_BONUS: u16 = 12;
const DELIMITER_BONUS: u16 = 4;
const EXACT_MATCH_BONUS: u16 = 8;

/// fff drops fuzzy parts shorter than this.
const MIN_PART_LEN: usize = 2;

pub const SPECIAL_ENTRY_FILES: [&str; 17] = [
    "mod.rs",
    "lib.rs",
    "main.rs",
    "index.js",
    "index.jsx",
    "index.ts",
    "index.tsx",
    "index.mjs",
    "index.cjs",
    "index.vue",
    "__init__.py",
    "__main__.py",
    "main.go",
    "main.c",
    "index.php",
    "main.rb",
    "index.rb",
];

enum Constraint {
    Glob(GlobMatcher),
    Extension(String),
    /// `/src/` or `src/`: a folder the path passes through.
    PathSegment(String),
    /// A file path token among others: the path ends with it at a `/`.
    FilePath(String),
    Not(Box<Constraint>),
    /// `!word`: the path must not contain it.
    Text(String),
}

impl Constraint {
    fn admits(&self, path: &str, is_dir: bool) -> bool {
        match self {
            Self::Glob(glob) => glob.is_match(path),
            Self::Extension(extension) => {
                !is_dir
                    && path
                        .rsplit_once('.')
                        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(extension))
            }
            Self::PathSegment(segment) => {
                let folder = if is_dir {
                    path
                } else {
                    path.rsplit_once('/').map_or("", |(dir, _)| dir)
                };
                let folder = folder.to_ascii_lowercase();
                let segment = segment.to_ascii_lowercase();
                folder == segment
                    || folder.starts_with(&format!("{segment}/"))
                    || folder.contains(&format!("/{segment}/"))
                    || folder.ends_with(&format!("/{segment}"))
            }
            Self::FilePath(suffix) => {
                let path = path.to_ascii_lowercase();
                let suffix = suffix.to_ascii_lowercase();
                path == suffix || path.ends_with(&format!("/{suffix}"))
            }
            Self::Not(inner) => !inner.admits(path, is_dir),
            Self::Text(text) => path.to_lowercase().contains(&text.to_lowercase()),
        }
    }
}

fn has_wildcards(token: &str) -> bool {
    token.contains(['*', '?', '[', '{'])
}

fn glob(pattern: &str) -> Option<Constraint> {
    GlobBuilder::new(pattern)
        .literal_separator(false)
        .backslash_escape(true)
        .build()
        .ok()
        .map(|glob| Constraint::Glob(glob.compile_matcher()))
}

fn is_filename_token(token: &str) -> bool {
    if token.is_empty() || (token.ends_with('/') && !token.starts_with('.')) || has_wildcards(token)
    {
        return false;
    }
    let filename = token.rsplit('/').next().unwrap_or(token);
    filename.rfind('.').is_some_and(|dot| {
        let extension = &filename[dot + 1..];
        extension.starts_with(|c: char| c.is_ascii_alphabetic())
            && extension.len() <= 10
            && extension.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn parse_token(token: &str, many: bool) -> Option<Constraint> {
    if let Some(negated) = token.strip_prefix('!').filter(|rest| !rest.is_empty()) {
        let inner = parse_token(negated, true).unwrap_or_else(|| Constraint::Text(negated.into()));
        return Some(Constraint::Not(Box::new(inner)));
    }
    if let Some(extension) = token
        .strip_prefix("*.")
        .filter(|ext| !ext.is_empty() && !has_wildcards(ext) && !ext.contains('/'))
    {
        return Some(Constraint::Extension(extension.into()));
    }
    if has_wildcards(token) {
        return glob(token);
    }
    let trimmed = token.trim_matches('/');
    if token.ends_with('/') && !trimmed.is_empty() {
        return Some(Constraint::PathSegment(trimmed.into()));
    }
    if many && token.contains('/') && is_filename_token(token) {
        return Some(Constraint::FilePath(token.trim_start_matches('/').into()));
    }
    None
}

/// A parsed path query: fuzzy parts, then filters every result must pass.
pub struct Query {
    parts: Vec<String>,
    constraints: Vec<Constraint>,
    /// A lone `folder/` asks for folders.
    pub directories_only: bool,
}

impl Query {
    pub fn parse(query: &str) -> Self {
        let tokens: Vec<&str> = query.split_whitespace().collect();
        let many = tokens.len() > 1;
        let mut parts = Vec::new();
        let mut constraints = Vec::new();
        for token in &tokens {
            match parse_token(token, many) {
                // A single path-like word is fuzzy text, not a filter.
                Some(Constraint::PathSegment(_) | Constraint::FilePath(_)) if !many => {
                    parts.push(token.trim_end_matches('/').to_owned());
                }
                Some(constraint) => constraints.push(constraint),
                None => parts.push((*token).to_owned()),
            }
        }
        let directories_only = tokens.len() == 1 && tokens[0].ends_with('/') && tokens[0].len() > 1;
        Self {
            parts: parts
                .into_iter()
                .filter(|part| part.chars().count() >= MIN_PART_LEN)
                .collect(),
            constraints,
            directories_only,
        }
    }

    pub fn is_fuzzy(&self) -> bool {
        !self.parts.is_empty()
    }

    pub fn admits(&self, path: &str, is_dir: bool) -> bool {
        self.constraints
            .iter()
            .all(|constraint| constraint.admits(path, is_dir))
    }

    fn max_typos(&self) -> usize {
        let first = self.parts.first().map_or(0, String::len);
        (first / 4).clamp(2, 6)
    }

    /// fff's total for a file or folder, or `None` when it does not match.
    pub fn score(&self, path: &str, is_dir: bool) -> Option<i32> {
        if !self.admits(path, is_dir) {
            return None;
        }
        let Some(main) = self.parts.first() else {
            return Some(0);
        };
        let haystack: Vec<char> = path.chars().collect();
        let max_typos = self.max_typos();
        // Two parts narrow with the longer one first, whose end column then counts.
        let lead = usize::from(self.parts.len() == 2 && self.parts[1].len() > self.parts[0].len());
        let mut total = 0u32;
        let mut lead_match = None;
        for (index, part) in self.parts.iter().enumerate() {
            let typos = if index == 0 && lead == 0 {
                max_typos
            } else {
                max_typos.min(part.len())
            };
            let found = Needle::new(part).score(&haystack, typos)?;
            total += u32::from(found.score);
            if index == lead {
                lead_match = Some(found);
            }
        }
        let lead_match = lead_match?;
        let base = if self.parts.len() == 1 {
            i32::from(lead_match.score)
        } else {
            (total / self.parts.len() as u32).min(u32::from(u16::MAX)) as i32
        };
        let main_len = main.chars().count();
        let match_start = lead_match
            .end_col
            .saturating_sub(main_len.saturating_sub(1));
        let name_start = path
            .rfind('/')
            .map_or(0, |slash| path[..=slash].chars().count());
        let name = &path[path.rfind('/').map_or(0, |slash| slash + 1)..];
        let in_name = match_start >= name_start;
        let exact_name = in_name && main.eq_ignore_ascii_case(name);
        if is_dir {
            let bonus = if exact_name {
                base / 5 * 2
            } else if in_name {
                base / 6
            } else {
                0
            };
            return Some(base + bonus);
        }
        let searches_path = self.parts.iter().any(|part| part.contains('/'));
        let name_match = if in_name || searches_path {
            None
        } else {
            Needle::new(main).score(&name.chars().collect::<Vec<_>>(), max_typos)
        };
        let name_len = name.len();
        let bonus = if exact_name || name_match.as_ref().is_some_and(|found| found.exact) {
            base / 5 * 2
        } else if in_name || name_match.is_some() {
            let max_bonus = (base / 6).min(30);
            match &name_match {
                Some(found) => {
                    let max_possible = main_len as i32 * 16;
                    max_bonus * i32::from(found.score).min(max_possible) / max_possible.max(1)
                }
                None => max_bonus,
            }
        } else if (5..=11).contains(&name_len) && SPECIAL_ENTRY_FILES.contains(&name) {
            base * 5 / 100
        } else {
            0
        };
        let alignment = if searches_path && main.len() > 10 {
            let common = common_suffix_ignore_case(path, main);
            let coverage = (common * 100 / main.len()) as i32;
            if common > 10 && coverage >= 30 {
                base * coverage / 100
            } else {
                0
            }
        } else {
            0
        };
        Some(base + bonus + alignment)
    }
}

fn common_suffix_ignore_case(left: &str, right: &str) -> usize {
    left.bytes()
        .rev()
        .zip(right.bytes().rev())
        .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
        .count()
}

struct Found {
    score: u16,
    end_col: usize,
    exact: bool,
}

struct Needle {
    text: String,
    chars: Vec<char>,
}

fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(single), None) => single,
        _ => c,
    }
}

fn is_delimiter(c: char) -> bool {
    c.is_ascii() && !c.is_ascii_alphanumeric()
}

impl Needle {
    fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            chars: text.chars().map(fold).collect(),
        }
    }

    /// The longest run of needle characters found in order; frizbee lets the
    /// rest be typos.
    fn matched_in_order(&self, haystack: &[char]) -> usize {
        let n = self.chars.len();
        let mut row = vec![0usize; n + 1];
        for &h in haystack {
            let h = fold(h);
            let mut diagonal = 0;
            for i in 1..=n {
                let above = row[i];
                row[i] = if self.chars[i - 1] == h {
                    diagonal + 1
                } else {
                    row[i].max(row[i - 1])
                };
                diagonal = above;
            }
        }
        row[n]
    }

    fn score(&self, haystack: &[char], max_typos: usize) -> Option<Found> {
        let n = self.chars.len();
        if n == 0 || haystack.len() + max_typos < n {
            return None;
        }
        if self.matched_in_order(haystack) + max_typos < n {
            return None;
        }
        let (score, end_col) = self.smith_waterman(haystack);
        let exact = haystack.iter().copied().eq(self.text.chars());
        Some(Found {
            score: if exact {
                score.saturating_add(EXACT_MATCH_BONUS)
            } else {
                score
            },
            end_col,
            exact,
        })
    }

    /// Smith-Waterman with affine gaps, as frizbee scores one haystack.
    fn smith_waterman(&self, haystack: &[char]) -> (u16, usize) {
        let n = self.chars.len();
        let m = haystack.len();
        let mut previous = vec![0u16; m + 1];
        let mut previous_match = vec![false; m + 1];
        let mut current = vec![0u16; m + 1];
        let mut current_match = vec![false; m + 1];
        let bonus: Vec<u16> = (0..m)
            .map(|j| {
                let mut bonus = 0;
                if j == 0 {
                    bonus += PREFIX_BONUS;
                } else if is_delimiter(haystack[j - 1]) && !is_delimiter(haystack[j]) {
                    bonus += DELIMITER_BONUS;
                }
                bonus
            })
            .collect();
        let open_extra = GAP_OPEN_PENALTY - GAP_EXTEND_PENALTY;
        let (mut best, mut best_col) = (0u16, 0usize);
        for i in 1..=n {
            let needle_char = self.chars[i - 1];
            current[0] = 0;
            current_match[0] = false;
            for j in 1..=m {
                let matched = fold(haystack[j - 1]) == needle_char;
                let mut diagonal = previous[j - 1];
                if matched {
                    diagonal =
                        diagonal.saturating_add(MATCH_SCORE + MISMATCH_PENALTY + bonus[j - 1]);
                }
                let diagonal = diagonal.saturating_sub(MISMATCH_PENALTY);
                let up = previous[j].saturating_sub(
                    GAP_EXTEND_PENALTY + if previous_match[j] { open_extra } else { 0 },
                );
                let left = current[j - 1].saturating_sub(
                    GAP_EXTEND_PENALTY + if current_match[j - 1] { open_extra } else { 0 },
                );
                current[j] = diagonal.max(up).max(left);
                current_match[j] = matched;
                if i == n && current[j] > best {
                    best = current[j];
                    best_col = j - 1;
                }
            }
            std::mem::swap(&mut previous, &mut current);
            std::mem::swap(&mut previous_match, &mut current_match);
        }
        (best, best_col)
    }
}

/// Primary weight of a character in ICU's root collation: spaces and
/// punctuation, then symbols, then digits, then letters.
fn primary(c: char) -> (u8, u32) {
    const PUNCTUATION: &str = "\t\n\r _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    if let Some(index) = PUNCTUATION.find(c) {
        return (0, index as u32);
    }
    if c.is_ascii_digit() {
        return (2, c as u32);
    }
    if c.is_alphabetic() {
        return (3, base_letter(fold(c)) as u32);
    }
    if c.is_ascii() {
        return (1, c as u32);
    }
    (4, c as u32)
}

/// The unaccented letter for Latin-1 and common Latin Extended-A letters;
/// ICU compares accents only after the letters themselves.
fn base_letter(c: char) -> char {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => 'i',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        _ => c,
    }
}

fn digit_run(chars: &[char], start: usize) -> usize {
    chars[start..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count()
}

/// `String.prototype.localeCompare` in the default (ICU root) locale, with
/// `numeric` comparing digit runs by value.
pub fn locale_compare(left: &str, right: &str, numeric: bool) -> Ordering {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if numeric && a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (run_a, run_b) = (digit_run(&a, i), digit_run(&b, j));
            let digits_a: String = a[i..i + run_a].iter().collect::<String>();
            let digits_b: String = b[j..j + run_b].iter().collect::<String>();
            let (trim_a, trim_b) = (
                digits_a.trim_start_matches('0'),
                digits_b.trim_start_matches('0'),
            );
            let order = trim_a
                .len()
                .cmp(&trim_b.len())
                .then_with(|| trim_a.cmp(trim_b));
            if order != Ordering::Equal {
                return order;
            }
            i += run_a;
            j += run_b;
            continue;
        }
        let order = primary(a[i]).cmp(&primary(b[j]));
        if order != Ordering::Equal {
            return order;
        }
        i += 1;
        j += 1;
    }
    let order = (a.len() - i).cmp(&(b.len() - j));
    if order != Ordering::Equal {
        return order;
    }
    // Secondary: an unaccented letter before an accented one.
    for (x, y) in a.iter().zip(b.iter()) {
        let (x, y) = (fold(*x), fold(*y));
        if x != y {
            match (base_letter(x) == x, base_letter(y) == y) {
                (true, false) => return Ordering::Less,
                (false, true) => return Ordering::Greater,
                _ => {}
            }
        }
    }
    // Tertiary: lowercase before uppercase at the first difference in case.
    for (x, y) in a.iter().zip(b.iter()) {
        if x != y {
            match (x.is_lowercase(), y.is_lowercase()) {
                (true, false) => return Ordering::Less,
                (false, true) => return Ordering::Greater,
                _ => {}
            }
        }
    }
    left.cmp(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(query: &str, paths: &[&str]) -> Vec<String> {
        let query = Query::parse(query);
        let mut scored: Vec<(i32, &str)> = paths
            .iter()
            .filter_map(|path| query.score(path, false).map(|score| (score, *path)))
            .collect();
        scored.sort_by(|left, right| right.0.cmp(&left.0).then(left.1.cmp(right.1)));
        scored
            .into_iter()
            .map(|(_, path)| path.to_owned())
            .collect()
    }

    const FIXTURE: [&str; 10] = [
        "README.md",
        "apps/web/src/button.css",
        "apps/web/src/main.tsx",
        "docs/README.md",
        "package.json",
        "packages/shared/src/searchRanking.ts",
        "src/components/Button.tsx",
        "src/components/ButtonGroup.tsx",
        "src/index.ts",
        "src/utils.ts",
    ];

    #[test]
    fn typo_tolerance_matches_fff_counts() {
        // Totals fff 0.11 reports for the same fixture (see the task log).
        assert_eq!(rank("index.ts", &FIXTURE), ["src/index.ts"]);
        assert_eq!(
            rank("src/comp", &FIXTURE),
            [
                "src/components/Button.tsx",
                "src/components/ButtonGroup.tsx"
            ]
        );
        assert_eq!(rank("xyz", &FIXTURE).len(), 4);
        assert_eq!(rank("ab", &FIXTURE).len(), 10);
    }

    #[test]
    fn filename_matches_rank_first() {
        let ranked = rank("main", &FIXTURE);
        assert_eq!(ranked[0], "apps/web/src/main.tsx");
        let ranked = rank("rdm", &FIXTURE);
        assert_eq!(&ranked[..2], ["README.md", "docs/README.md"]);
    }

    #[test]
    fn parses_constraints() {
        let query = Query::parse("*.ts !util");
        assert!(!query.is_fuzzy());
        assert!(query.admits("src/index.ts", false));
        assert!(!query.admits("src/utils.ts", false));
        assert!(!query.admits("src/index.tsx", false));
        let query = Query::parse("src/*.tsx");
        assert!(query.admits("src/components/Button.tsx", false));
        assert!(Query::parse("src/").directories_only);
    }

    #[test]
    fn collates_like_icu() {
        let mut names = vec!["b", "B", "a-b", "a_b", "a.b", "a10", "a2", "Z", "_x", "1"];
        names.sort_by(|l, r| locale_compare(l, r, false));
        assert_eq!(
            names,
            ["_x", "1", "a_b", "a-b", "a.b", "a10", "a2", "b", "B", "Z"]
        );
        names.sort_by(|l, r| locale_compare(l, r, true));
        assert_eq!(
            names,
            ["_x", "1", "a_b", "a-b", "a.b", "a2", "a10", "b", "B", "Z"]
        );
        // Node 22's ICU order for the same paths.
        let mut paths = vec![
            "src/a.ts", "src-b/x", "src/A.ts", "src_b", "src.c", "Src/z", "src/a/b", "src/a-b",
            "src/a b", "src/ä", "src/a~", "src/a$", "src/a@", "src/a#",
        ];
        paths.sort_by(|l, r| locale_compare(l, r, false));
        assert_eq!(
            paths,
            [
                "src_b", "src-b/x", "src.c", "src/ä", "src/a b", "src/a-b", "src/a.ts", "src/A.ts",
                "src/a@", "src/a/b", "src/a#", "src/a~", "src/a$", "Src/z"
            ]
        );
    }
}
