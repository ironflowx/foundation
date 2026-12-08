use super::Rule;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ra_ap_rustc_lexer::{DocStyle, FrontmatterAllowed, TokenKind, tokenize};
use std::ops::Range;
use std::path::Path;

#[derive(Clone, Copy)]
struct Token<'a> {
    kind: TokenKind,
    text: &'a str,
    line: usize,
    height: usize,
}

fn tokens(source: &str) -> impl Iterator<Item = Token<'_>> {
    let mut offset = 0;
    let mut line = 1;
    tokenize(source, FrontmatterAllowed::No).map(move |token| {
        let text = &source[offset..offset + token.len as usize];
        let height = text.bytes().filter(|b| *b == b'\n').count();
        let result = Token {
            kind: token.kind,
            text,
            line,
            height,
        };
        offset += text.len();
        line += height;
        result
    })
}

fn identifiers(rule: Rule, source: &str, mut found: impl FnMut(usize)) {
    let mut colons = 0;
    // A `::engine` counts unless a path goes on after it, as in `base64::engine::general_purpose`.
    let mut pending = None;
    for token in tokens(source) {
        let name = token.text.strip_prefix("r#").unwrap_or(token.text);
        match token.kind {
            TokenKind::Colon => colons += 1,
            TokenKind::Whitespace
            | TokenKind::LineComment { .. }
            | TokenKind::BlockComment { .. } => {}
            TokenKind::Ident | TokenKind::RawIdent => {
                // Only `::` and a name go on with the path; `::<>` does not.
                if let Some(line) = pending.take()
                    && colons != 2
                {
                    found(line);
                }
                let banned = match rule {
                    Rule::Clock => name == "from_event_clock",
                    Rule::Key => name == "key" && colons == 2,
                    Rule::Digest => matches!(name, "from_stored" | "to_stored"),
                    Rule::Engine => name == "engine_event",
                    Rule::Maker => {
                        if name == "engine" && colons == 2 {
                            pending = Some(token.line - 1);
                        }
                        false
                    }
                };
                if banned {
                    found(token.line - 1);
                }
                colons = 0;
            }
            _ => {
                if let Some(line) = pending.take() {
                    found(line);
                }
                colons = 0;
            }
        }
    }
    if let Some(line) = pending {
        found(line);
    }
}

/// Whether a code block is a Rust example. In item docs rustdoc reads an edition spelled
/// `rust2018` as an edition; in a standalone Markdown file it reads it as an unknown tag.
fn rust_block(kind: &CodeBlockKind<'_>, items: bool) -> bool {
    let CodeBlockKind::Fenced(info) = kind else {
        return true;
    };
    // A tag string rustdoc cannot parse makes the block no test.
    let Some(tags) = lang_tokens(info) else {
        return false;
    };
    // As rustdoc 1.100's `LangString::parse`: an unknown tag makes the block another language's,
    // unless `rust` says Rust, or a Rust tag after it does (`no_run` only with no unknown tag
    // before it, undoing an earlier `rust` otherwise; `compile_fail` only with no unknown tag
    // before it, keeping an earlier `rust`); `custom` makes it no test; an edition, as
    // `edition…` or `rust2018`, says neither. An error code is unknown on a stable toolchain.
    let mut rust = false;
    let mut other = false;
    let mut custom = false;
    for tag in tags {
        match tag {
            "should_panic" | "no_run" | "ignore" => rust = !other,
            s if s.starts_with("ignore-") => rust = !other,
            "rust" => rust = true,
            "custom" => custom = true,
            "test_harness" | "compile_fail" | "standalone_crate" => rust |= !other,
            s if s.starts_with("edition") => {}
            s if items
                && s.strip_prefix("rust")
                    .is_some_and(|e| matches!(e, "2015" | "2018" | "2021" | "2024" | "future")) => {
            }
            _ => other = true,
        }
    }
    !custom && (!other || rust)
}

/// A fence's language tags, as rustdoc 1.100's `TagIterator` reads them, or `None` where it
/// reports an error. Tags split on `,`, spaces and tabs; a quoted tag is one tag; a parenthesized
/// note ends the tag before it; a `{..}` block of classes and `key=value`s drops the tag before it.
fn lang_tokens(data: &str) -> Option<Vec<&str>> {
    let leading = |c: char| matches!(c, '_' | '-' | ':') || c.is_ascii_alphanumeric();
    let bare = |c: char| leading(c) || ".!#$%&*+/;<>?@^|~".contains(c);
    let separator = |c: char| matches!(c, ' ' | ',' | '\t');
    let mut chars = data.char_indices().peekable();
    // A quoted string's end, past its closing quote.
    let string = |chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>| {
        chars.find(|(_, c)| *c == '"').map(|(pos, _)| pos)
    };
    // A bare token's end; reaching the end of the tags is an error.
    let token = |chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>| loop {
        match chars.peek() {
            Some(&(pos, c)) if !bare(c) => return Some(pos),
            Some(_) => {
                chars.next();
            }
            None => return None,
        }
    };
    // What may follow a class or a value.
    let after = |chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>| match chars.peek() {
        Some(&(_, c)) => (c == '}' || separator(c) || c == '(').then_some(()),
        None => Some(()),
    };
    let mut tokens = Vec::new();
    let mut in_block = false;
    loop {
        while chars.next_if(|(_, c)| separator(*c)).is_some() {}
        let Some(&(start, _)) = chars.peek() else {
            return (!in_block).then_some(tokens);
        };
        if in_block {
            let (pos, c) = chars.next()?;
            if c == '}' {
                in_block = false;
            } else if c == '.' {
                let end = token_or_end(&mut chars, bare, data.len());
                if end == pos + 1 {
                    return None;
                }
                after(&mut chars)?;
            } else if c == '"' || leading(c) {
                let key_end = if c == '"' {
                    string(&mut chars)?
                } else {
                    token(&mut chars)?
                };
                if key_end == pos + usize::from(c == '"') {
                    return None;
                }
                if chars.next()?.1 != '=' {
                    return None;
                }
                let (value, c) = chars.next()?;
                let value_end = match c {
                    '"' => string(&mut chars)?,
                    c if bare(c) => token(&mut chars)?,
                    _ => return None,
                };
                if value_end == value + usize::from(c == '"') {
                    return None;
                }
                after(&mut chars)?;
            } else {
                return None;
            }
            continue;
        }
        loop {
            let Some((pos, c)) = chars.next() else {
                tokens.push(&data[start..]);
                break;
            };
            if c == '"' {
                if pos != start {
                    return None;
                }
                let end = string(&mut chars)?;
                if chars
                    .peek()
                    .is_some_and(|&(_, c)| c != '{' && !separator(c) && c != '(')
                {
                    return None;
                }
                tokens.push(&data[start + 1..end]);
            } else if c == '{' {
                in_block = true;
            } else if separator(c) || c == '(' {
                if c == '(' {
                    chars.find(|(_, c)| *c == ')')?;
                }
                if pos != start {
                    tokens.push(&data[start..pos]);
                }
            } else if (pos == start && leading(c)) || (pos != start && bare(c)) {
                continue;
            } else {
                return None;
            }
            break;
        }
    }
}

/// A class name's end: the first character past `chars` that is no bare one, or `end`.
fn token_or_end(
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
    bare: impl Fn(char) -> bool,
    end: usize,
) -> usize {
    while let Some(&(pos, c)) = chars.peek() {
        if !bare(c) {
            return pos;
        }
        chars.next();
    }
    end
}

// The maker rule reads doc text raw, with no model of how rustdoc builds an example from it:
// whatever its fences, indent, quotes, owners or cfg_attr branches, each `engine` that ends a `::`
// path anywhere in it counts, by line, prose included (D165). `optional` holds the byte ranges a
// cfg_attr contributes, which rustdoc may or may not see.
fn raw_paths(text: &str, optional: &[Range<usize>], mut found: impl FnMut(usize)) {
    let starts =
        (0..text.len()).filter(|&i| text.is_char_boundary(i) && text[i..].starts_with("::"));
    for start in starts {
        if let Some(at) = path_end(text, start + 2, start, optional) {
            found(text[..at].matches('\n').count());
        }
    }
}

/// Where an `engine` that ends the path of the `::` at `origin` starts, reading on from `from`.
/// Fail closed: reaching a cfg_attr fragment after `origin`, or a comment spanning one's start,
/// counts as a match, since rustdoc may or may not see it.
fn path_end(text: &str, from: usize, origin: usize, optional: &[Range<usize>]) -> Option<usize> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let starts_in = |a: usize, b: usize| {
        optional
            .iter()
            .any(|r| r.start > origin && r.start < b && r.end > a)
    };
    let mut rest = &text[from..];
    // Whitespace, a hidden line's `#`, a block quote's `>`, a block doc's line-leading `*` and
    // comments may stand between `::` and the name.
    loop {
        rest = rest
            .trim_start_matches(|c: char| c.is_whitespace() || c == '#' || c == '>' || c == '*');
        let at = text.len() - rest.len();
        if starts_in(at, at + 1) {
            return Some(at);
        }
        let next = if let Some(line) = rest.strip_prefix("//") {
            line.find('\n').map_or("", |n| &line[n..])
        } else if rest.starts_with("/*") {
            past_block_comment(rest)
        } else {
            break;
        };
        if starts_in(at, text.len() - next.len()) {
            return Some(at);
        }
        rest = next;
    }
    let rest = rest.strip_prefix("r#").unwrap_or(rest);
    let at = text.len() - rest.len();
    let tail = rest
        .strip_prefix("engine")
        .filter(|t| !t.starts_with(ident))?;
    // Only a path that goes on in the same line passes, as `base64::engine::general_purpose`.
    let on = |t: &str| t.trim_start_matches([' ', '\t']).to_owned();
    let goes_on = on(tail)
        .strip_prefix("::")
        .is_some_and(|t| on(t).starts_with(|c: char| c.is_alphabetic() || c == '_'));
    (!goes_on).then_some(at)
}

/// What follows the block comment `text` starts with, nested ones included.
fn past_block_comment(text: &str) -> &str {
    let mut depth = 0;
    let mut i = 0;
    while i < text.len() {
        if text[i..].starts_with("/*") {
            depth += 1;
            i += 2;
        } else if text[i..].starts_with("*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return &text[i..];
            }
        } else {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    ""
}

/// A line of a Rust example as rustdoc compiles it: a hidden line (`# `, or `#` and whitespace)
/// without its marker, and `##` as `#`, so a path split across hidden lines still reads as one.
fn unhide(line: &str) -> &str {
    let trimmed = line.trim_start();
    if trimmed.trim_end() == "#" {
        ""
    } else if trimmed.starts_with("##") {
        &trimmed[1..]
    } else {
        trimmed.strip_prefix("# ").unwrap_or(line)
    }
}

/// The Markdown extensions rustdoc 1.100 parses docs with (`main_body_opts`); a footnote's
/// examples are tests too.
fn rustdoc_options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_SMART_PUNCTUATION
}

// CommonMark supplies both the example text (without list/quote prefixes) and its source range.
// `each` gets a Rust example's code, as rustdoc compiles it, and each of its lines' source line.
fn examples(source: &str, items: bool, mut each: impl FnMut(&str, &[usize])) {
    let newlines: Vec<_> = source.match_indices('\n').map(|(i, _)| i).collect();
    let mut code = String::new();
    let mut locations = Vec::new();
    let mut active = false;
    for (event, range) in Parser::new_ext(source, rustdoc_options()).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => active = rust_block(&kind, items),
            Event::Text(text) if active => {
                // A text event may hold part of a line (a block quote's tab splits one): a
                // location is a line's, where it starts.
                let first = newlines.partition_point(|i| *i < range.start);
                for (n, line) in text.split_inclusive('\n').enumerate() {
                    if code.is_empty() || code.ends_with('\n') {
                        locations.push(first + n);
                    }
                    let (body, end) = line.strip_suffix('\n').map_or((line, ""), |b| (b, "\n"));
                    code.push_str(unhide(body));
                    code.push_str(end);
                }
            }
            Event::End(TagEnd::CodeBlock) if active => {
                each(&code, &locations);
                active = false;
                code.clear();
                locations.clear();
            }
            _ => {}
        }
    }
}

/// Each match in a Rust example, and each file the example loads (an `include!`, a `#[path]` or a
/// `mod` file), which no walk resolves.
fn markdown(rule: Rule, source: &str, items: bool, mut found: impl FnMut(usize)) {
    examples(source, items, |code, locations| {
        if rule != Rule::Maker {
            identifiers(rule, code, |n| found(locations[n]));
        }
        for load in loads(code).0 {
            found(locations[load.line - 1]);
        }
    });
}

/// How many cfg atoms one item's docs may hold: each is read both holding and not, so the check
/// reads 2^n texts. More is refused as a doc value it cannot read.
const MAX_OPTIONAL: usize = 10;

/// One doc attribute's text, as rustc hands it to rustdoc: a doc comment's (sugared) or a
/// `doc =` value's.
struct Fragment {
    sugared: bool,
    lines: Vec<String>,
    source: Vec<usize>,
    // Its attribute's first line, which cleaning may leave no line of its own.
    line: usize,
    // The predicates of the cfg_attrs it sits in, outermost first; it is there where all hold.
    conditions: Vec<Cfg>,
    // For the maker rule, each source line raw: with a block doc's leading `*` stripped and kept.
    raw: Vec<(String, String, usize)>,
}

#[derive(Default)]
struct Docs {
    fragments: Vec<Fragment>,
    unreadable: Vec<usize>,
    // The lines of item heads after docs it cannot read (`Body::Unread`).
    heads: Vec<usize>,
    // The predicates of the cfg_attrs that enclose the attribute being read.
    conditions: Vec<Cfg>,
    // Whether an inner doc was read since the last item's docs ended.
    inner: bool,
    // The first line of the attribute being read.
    attribute: usize,
}

/// One reading of an item's docs as rustdoc unindents them: by the least indent of a non-blank
/// line, a `doc =` value's counted one more where both kinds mix. With each line's source line.
fn render(fragments: &[&Fragment]) -> (String, Vec<usize>) {
    let add = usize::from(fragments.windows(2).any(|w| w[0].sugared != w[1].sugared));
    let blank = |line: &str| line.chars().all(char::is_whitespace);
    let min = fragments
        .iter()
        .flat_map(|f| {
            f.lines.iter().filter(|l| !blank(l)).map(|l| {
                l.chars().take_while(|c| matches!(c, ' ' | '\t')).count()
                    + if f.sugared { 0 } else { add }
            })
        })
        .min()
        .unwrap_or(0);
    let mut text = String::new();
    let mut source = Vec::new();
    for fragment in fragments {
        let indent = if !fragment.sugared && min > 0 {
            min - add
        } else {
            min
        };
        for (line, at) in fragment.lines.iter().zip(&fragment.source) {
            text.push_str(if blank(line) { line } else { &line[indent..] });
            text.push('\n');
            source.push(*at);
        }
    }
    (text, source)
}

/// A doc string as rustc's `beautify_doc_string` hands it to rustdoc, line by line, each with
/// its index among `data`'s lines: a first line of stars, or none, and a last of stars go; where
/// every line's first non-blank is a `*` in one column, the blanks before it go, and for a block
/// doc a lone `*`, or one before a space or a `*`, too.
fn beautify(data: &str, block: bool) -> Vec<(&str, usize)> {
    if !data.contains('\n') {
        return vec![(data, 0)];
    }
    let all: Vec<_> = data.lines().collect();
    let stars = |l: &str| l.chars().all(|c| c == '*');
    let start = usize::from(all.first().is_some_and(|l| stars(l)));
    let mut end = all.len();
    if end > start && !all[end - 1].is_empty() && stars(all[end - 1]) {
        end -= 1;
    }
    let lines = &all[start..end];
    // The horizontal trim reads a block doc's lines past its blank ends, and past its first
    // line unless that starts with a `*`.
    let read = if block {
        let mut i = lines
            .first()
            .map_or(0, |l| usize::from(!l.trim_start().starts_with('*')));
        let mut j = lines.len();
        while i < j && lines[i].trim().is_empty() {
            i += 1;
        }
        while j > i && lines[j - 1].trim().is_empty() {
            j -= 1;
        }
        &lines[i..j]
    } else {
        lines
    };
    let horizontal = (|| {
        let mut column = usize::MAX;
        for line in read {
            for (j, c) in line.chars().enumerate() {
                if j > column || !"* \t".contains(c) {
                    return None;
                }
                if c == '*' {
                    if column == usize::MAX {
                        column = j;
                    } else if column != j {
                        return None;
                    }
                    break;
                }
            }
            if column >= line.len() {
                return None;
            }
        }
        Some(&read.first()?[..column])
    })();
    lines
        .iter()
        .enumerate()
        .map(|(i, &line)| {
            let mut line = line;
            if let Some(tmp) = horizontal.and_then(|h| line.strip_prefix(h)) {
                line = tmp;
                if block && (line == "*" || line.starts_with("* ") || line.starts_with("**")) {
                    line = &line[1..];
                }
            }
            (line, start + i)
        })
        .collect()
}

/// The source line of each line of a string literal's value, from the literal's first line: an
/// escaped newline (`\n`, `\x0a`, `\u{a}`) breaks a line where it stands, and an escaped line
/// end joins two, past the whitespace after it. A value line is where its first character is, so
/// one an escaped line end opens starts past it.
fn value_lines(literal: &str, line: usize) -> Vec<usize> {
    let mut at = line;
    let mut lines = vec![line];
    let raw = literal.starts_with('r');
    let mut chars = literal.chars().skip_while(|c| *c != '"').skip(1).peekable();
    // Whether the value line last opened has no character yet.
    let mut fresh = true;
    while let Some(c) = chars.next() {
        let mut broke = false;
        match c {
            '\\' if !raw => match chars.next() {
                Some('n') => broke = true,
                Some('x') => {
                    let code: String = chars.by_ref().take(2).collect();
                    broke = u32::from_str_radix(&code, 16) == Ok(10);
                }
                Some('u') => {
                    let code: String = chars.by_ref().take_while(|c| *c != '}').collect();
                    let code = code.trim_start_matches('{').replace('_', "");
                    broke = u32::from_str_radix(&code, 16) == Ok(10);
                }
                Some(end @ ('\n' | '\r')) => {
                    if end == '\r' {
                        chars.next_if_eq(&'\n');
                    }
                    at += 1;
                    // Rust skips these four, and no other whitespace (a U+00A0 stays).
                    while let Some(c) = chars.next_if(|c| matches!(c, ' ' | '\t' | '\n' | '\r')) {
                        at += usize::from(c == '\n');
                    }
                    if fresh {
                        *lines.last_mut().unwrap() = at;
                    }
                    continue;
                }
                _ => {}
            },
            '\n' => {
                at += 1;
                lines.push(at);
                fresh = true;
                continue;
            }
            _ => {}
        }
        if broke {
            lines.push(at);
        }
        fresh = broke;
    }
    lines
}

/// A cfg predicate, read as rustc reads one: atoms (`alt`, `feature = "x"`) joined by `all`,
/// `any` and `not`. An atom is named by what it means, so `r#alt` is `alt` and `r"x"` is `"x"`;
/// `true` is an empty `all`, which holds, and `false` an empty `any`, which does not.
#[derive(Clone)]
enum Cfg {
    Atom(String),
    Not(Box<Cfg>),
    All(Vec<Cfg>),
    Any(Vec<Cfg>),
}

impl Cfg {
    fn parse(tokens: &[Token<'_>]) -> Cfg {
        let bare = |t: &Token<'_>| t.text.strip_prefix("r#").unwrap_or(t.text).to_owned();
        // A string is read by its value, from its source with each line end `\n` alone, as rustc
        // reads it, before escapes (`"a\r\nb"` keeps its `\r`). An identifier is read as
        // spelled, not in NFC, so `café` spelled two ways is two atoms (`ci/README.md`).
        let value = |t: &Token<'_>| {
            let folded = Token {
                text: &t.text.replace("\r\n", "\n"),
                ..*t
            };
            string_value(&folded).map(|v| format!("{v:?}"))
        };
        let text = || {
            tokens
                .iter()
                .map(|t| value(t).unwrap_or_else(|| bare(t)))
                .collect::<Vec<_>>()
                .join(" ")
        };
        match tokens {
            [t] if t.text == "true" => return Cfg::All(Vec::new()),
            [t] if t.text == "false" => return Cfg::Any(Vec::new()),
            _ => {}
        }
        let [name, open, args @ .., close] = tokens else {
            return Cfg::Atom(text());
        };
        if open.kind != TokenKind::OpenParen || close.kind != TokenKind::CloseParen {
            return Cfg::Atom(text());
        }
        let parts: Vec<_> = split(args)
            .into_iter()
            .filter(|p| !p.is_empty())
            .map(Cfg::parse)
            .collect();
        match (bare(name).as_str(), parts.as_slice()) {
            ("not", [part]) => Cfg::Not(Box::new(part.clone())),
            ("all", _) => Cfg::All(parts),
            ("any", _) => Cfg::Any(parts),
            _ => Cfg::Atom(text()),
        }
    }

    fn atoms<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Cfg::Atom(atom) => out.push(atom),
            Cfg::Not(part) => part.atoms(out),
            Cfg::All(parts) | Cfg::Any(parts) => parts.iter().for_each(|p| p.atoms(out)),
        }
    }

    fn holds(&self, atom: &impl Fn(&str) -> bool) -> bool {
        match self {
            Cfg::Atom(name) => atom(name),
            Cfg::Not(part) => !part.holds(atom),
            Cfg::All(parts) => parts.iter().all(|p| p.holds(atom)),
            Cfg::Any(parts) => parts.iter().any(|p| p.holds(atom)),
        }
    }
}

/// An attribute's arguments, split at its top-level commas.
fn split<'a, 't>(args: &'a [Token<'t>]) -> Vec<&'a [Token<'t>]> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, token) in args.iter().enumerate() {
        match token.kind {
            TokenKind::OpenParen | TokenKind::OpenBrace | TokenKind::OpenBracket => depth += 1,
            TokenKind::CloseParen | TokenKind::CloseBrace | TokenKind::CloseBracket => depth -= 1,
            TokenKind::Comma if depth == 0 => {
                parts.push(&args[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&args[start..]);
    parts
}

impl Docs {
    /// One doc fragment: its string `data`, whose lines sit at `source`; a block doc's `body` is
    /// the comment as written, for the maker rule.
    fn append(
        &mut self,
        sugared: bool,
        block: Option<&str>,
        data: &str,
        source: &[usize],
        line: usize,
    ) {
        let at = |i: usize| source[i.min(source.len() - 1)];
        let (lines, at_lines): (Vec<_>, Vec<_>) = if data.is_empty() {
            (vec![String::new()], vec![at(0)])
        } else {
            beautify(data, block.is_some())
                .into_iter()
                .map(|(l, i)| (l.to_owned(), at(i)))
                .unzip()
        };
        let raw = match block {
            Some(body) => body
                .split('\n')
                .enumerate()
                .map(|(i, l)| {
                    let stripped = l.trim_start().strip_prefix('*').unwrap_or(l);
                    (stripped.to_owned(), l.to_owned(), at(i))
                })
                .collect(),
            None => data
                .split('\n')
                .enumerate()
                .map(|(i, l)| (l.to_owned(), l.to_owned(), at(i)))
                .collect(),
        };
        self.fragments.push(Fragment {
            sugared,
            lines,
            source: at_lines,
            line,
            conditions: self.conditions.clone(),
            raw,
        });
    }

    /// An outer doc after an inner one starts the next item's docs.
    fn style(&mut self, rule: Rule, inner: bool, found: &mut Vec<usize>) {
        if !inner && self.inner {
            self.finish(rule, found);
        }
        self.inner |= inner;
    }

    fn finish(&mut self, rule: Rule, found: &mut Vec<usize>) {
        let fragments = std::mem::take(&mut self.fragments);
        self.inner = false;
        if rule == Rule::Maker {
            maker_paths(&fragments, found);
        }
        // A cfg atom holds or not in a build, for every predicate it is in.
        let mut atoms = Vec::new();
        for condition in fragments.iter().flat_map(|f| &f.conditions) {
            condition.atoms(&mut atoms);
        }
        atoms.sort_unstable();
        atoms.dedup();
        if atoms.len() > MAX_OPTIONAL {
            let first = fragments.iter().find(|f| !f.conditions.is_empty());
            self.unreadable.extend(first.map(|f| f.line));
            return;
        }
        // Each combination of atoms is a text rustdoc may read; a match in any counts.
        let mut lines = std::collections::BTreeSet::new();
        for mask in 0..1usize << atoms.len() {
            let atom = |a: &str| mask & 1 << atoms.binary_search(&a).unwrap() != 0;
            let chosen: Vec<_> = fragments
                .iter()
                .filter(|f| f.conditions.iter().all(|c| c.holds(&atom)))
                .collect();
            let (text, source) = render(&chosen);
            markdown(rule, &text, true, |n| {
                lines.insert(source[n]);
            });
        }
        found.extend(lines);
    }
}

/// The maker rule's raw reading of one item's docs (`raw_paths`), both readings of a block doc's
/// `*`, the more of the two counting per line.
fn maker_paths(fragments: &[Fragment], found: &mut Vec<usize>) {
    let mut text = String::new();
    let mut kept = String::new();
    let mut optional = Vec::new();
    let mut kept_optional = Vec::new();
    let mut source: Vec<usize> = Vec::new();
    for fragment in fragments {
        let (start, kept_start) = (text.len(), kept.len());
        for (line, kept_line, at) in &fragment.raw {
            text.push_str(line);
            text.push('\n');
            kept.push_str(kept_line);
            kept.push('\n');
            source.push(*at);
        }
        if !fragment.conditions.is_empty() {
            optional.push(start..text.len());
            kept_optional.push(kept_start..kept.len());
        }
    }
    let mut counts = std::collections::BTreeMap::<usize, (usize, usize)>::new();
    raw_paths(&text, &optional, |n| counts.entry(n).or_default().0 += 1);
    raw_paths(&kept, &kept_optional, |n| {
        counts.entry(n).or_default().1 += 1
    });
    for (n, (stripped, kept)) in counts {
        found.extend(std::iter::repeat_n(source[n], stripped.max(kept)));
    }
}

// cfg_attr(predicate, attr, ...) can contribute doc attributes even in a disabled feature.
// A `doc =` value other than one string literal (a macro, a parameter, another literal) is not
// read: its line goes to `unreadable`, which a rule may refuse.
fn attribute(docs: &mut Docs, attr: &[Token<'_>]) {
    // `r#doc` and `r#cfg_attr` name the same attributes.
    let bare = |t: &Token<'_>| t.text.strip_prefix("r#").unwrap_or(t.text) == "doc";
    if let [name, eq, value @ ..] = attr
        && bare(name)
        && eq.kind == TokenKind::Eq
    {
        let text = match value {
            [lit] if matches!(lit.kind, TokenKind::Literal { .. }) => {
                syn::parse_str::<syn::LitStr>(lit.text)
                    .ok()
                    .map(|s| (s.value(), lit))
            }
            _ => None,
        };
        match text {
            Some((text, lit)) => {
                let lines = value_lines(lit.text, lit.line);
                docs.append(false, None, &text, &lines, docs.attribute);
            }
            None => docs.unreadable.push(name.line),
        }
    }
    if let [name, open, args @ .., close] = attr
        && name.text.strip_prefix("r#").unwrap_or(name.text) == "cfg_attr"
        && open.kind == TokenKind::OpenParen
        && close.kind == TokenKind::CloseParen
    {
        let mut depth = 0;
        let mut start = None;
        for (i, token) in args.iter().enumerate() {
            match token.kind {
                TokenKind::OpenParen | TokenKind::OpenBrace | TokenKind::OpenBracket => depth += 1,
                TokenKind::CloseParen | TokenKind::CloseBrace | TokenKind::CloseBracket => {
                    depth -= 1
                }
                TokenKind::Comma if depth == 0 => {
                    match start {
                        Some(start) => attribute(docs, &args[start..i]),
                        None => docs.conditions.push(Cfg::parse(&args[..i])),
                    }
                    start = Some(i + 1);
                }
                _ => {}
            }
        }
        if let Some(start) = start {
            attribute(docs, &args[start..]);
            docs.conditions.pop();
        }
    }
}

/// The keywords strict in every edition that an item's head may hold, but those a path may open
/// with (`crate`, `self`, `super`, `Self`): none names a macro. One strict or reserved in some
/// editions only (`async`, `dyn`, `gen`) may name a macro in another, as a weak one (`union`) may
/// in any; a reserved one (`abstract`) no item holds.
const KEYWORDS: &[&str] = &[
    "as", "break", "const", "continue", "else", "enum", "extern", "false", "fn", "for", "if",
    "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "static",
    "struct", "trait", "true", "type", "unsafe", "use", "where", "while",
];

/// What follows an item's outer docs.
enum Body {
    /// A body that opens with inner docs, at this token: rustdoc joins them to the outer docs.
    Inner(usize),
    /// No body whose inner docs join the outer ones.
    None,
    /// A head a macro variable opens before `::`, which may be a keyword (`$k` as `impl`: its
    /// body's inner docs, a macro may supply them, join the outer ones) or a path's first name
    /// (`$m` as a crate's: a macro call, whose docs end with it), or a macro repetition opens
    /// or ends.
    /// The check does not tell an item's head from a field's, a match arm's or a macro matcher's.
    Unread,
}

/// What the item at `at`, a token of `tokens`, has after its outer docs, as an inline `mod`'s
/// body may open with inner docs.
fn inner_body(tokens: &[Token<'_>], at: usize) -> Body {
    // In an item's head a `;` or `{` that is not its end sits in a delimited group, as an array
    // type's length, or in generics, as a const argument's braces. A `<` or `>` in a group is no
    // generic's (`{ 1 < 2 }`, `ty!(1 < 2)`), and `->` closes nothing. A macro's braces
    // (`-> ty! { u8 }`) are a group too.
    // A macro call (`generate! {}`, `crate::m! {}`, `$crate::$m! {}`, `macro_rules! m {}`) has
    // no body rustdoc reads docs in: a path, names joined by `::`, then `!`. A name is one token,
    // or a macro variable's two (`$m`). A path opens with `::`, a `$` or a name no keyword but
    // `crate`, `self`, `super` and `Self` is, so `impl ty!()` and `impl ::api::ty!()` are a
    // type's, and two names side by side no path. A macro variable but `$crate` before `::` may
    // be either (`$k ::api::ty!()`), so that head is refused, whatever its body: a macro may
    // supply that too.
    let kind = |k: usize| tokens.get(at + k).map(|t| t.kind);
    // `::` is two `:` side by side; `$f: ::u8` holds a field's `:` and a path's `::`.
    let joint = |k: usize| match (tokens.get(at + k), tokens.get(at + k + 1)) {
        (Some(a), Some(b)) => {
            a.kind == TokenKind::Colon
                && b.kind == TokenKind::Colon
                && a.text.as_ptr().wrapping_add(a.text.len()) == b.text.as_ptr()
        }
        _ => false,
    };
    let name = |k: usize| {
        if kind(k) == Some(TokenKind::Dollar) {
            k + 1
        } else {
            k
        }
    };
    let head = &tokens[at];
    // So is a repetition (`$(#[allow($l)])? $k ::api::W $body`): what it holds, an attribute
    // before the head or the item itself, the check does not read. So are docs a repetition's
    // `)` ends (`$(/// ..\n#[allow($l)])? $k ::api::W $body`), a `$(` read as one wherever it
    // is (`stringify!($(/// ..))`). Docs another group's end closes have no item
    // (`stringify!(/// ..)`): no body after the group joins them. A `}` ends the search below.
    if head.kind == TokenKind::CloseParen {
        let mut depth = 0usize;
        for j in (0..at).rev() {
            match tokens[j].kind {
                TokenKind::CloseParen => depth += 1,
                TokenKind::OpenParen if depth > 0 => depth -= 1,
                TokenKind::OpenParen if j > 0 && tokens[j - 1].kind == TokenKind::Dollar => {
                    return Body::Unread;
                }
                TokenKind::OpenParen => break,
                _ => {}
            }
        }
    }
    if matches!(head.kind, TokenKind::CloseParen | TokenKind::CloseBracket) {
        return Body::None;
    }
    if head.kind == TokenKind::Dollar
        && tokens
            .get(at + 1)
            .is_some_and(|t| t.kind == TokenKind::OpenParen || (t.text != "crate" && joint(2)))
    {
        return Body::Unread;
    }
    let opens = match head.kind {
        TokenKind::Ident => !KEYWORDS.contains(&head.text),
        TokenKind::RawIdent | TokenKind::Dollar => true,
        _ => joint(0),
    };
    let mut k = name(if joint(0) { 2 } else { 0 });
    while joint(k + 1) {
        k = name(k + 3);
    }
    if opens && kind(k + 1) == Some(TokenKind::Bang) {
        return Body::None;
    }
    let mut groups = 0usize;
    let mut generics = 0usize;
    for (i, token) in tokens.iter().enumerate().skip(at) {
        let arrow = i > 0 && tokens[i - 1].kind == TokenKind::Minus;
        let invoked = i > 1
            && tokens[i - 1].kind == TokenKind::Bang
            && matches!(tokens[i - 2].kind, TokenKind::Ident | TokenKind::RawIdent);
        match token.kind {
            TokenKind::OpenBrace if groups == 0 && generics == 0 && !invoked => {
                let inner = match tokens.get(i + 1).map(|t| t.kind) {
                    Some(
                        TokenKind::LineComment {
                            doc_style: Some(style),
                        }
                        | TokenKind::BlockComment {
                            doc_style: Some(style),
                            ..
                        },
                    ) => style == DocStyle::Inner,
                    Some(TokenKind::Pound) => {
                        tokens.get(i + 2).is_some_and(|t| t.kind == TokenKind::Bang)
                    }
                    _ => false,
                };
                return if inner {
                    Body::Inner(i + 1)
                } else {
                    Body::None
                };
            }
            TokenKind::OpenParen | TokenKind::OpenBracket | TokenKind::OpenBrace => groups += 1,
            TokenKind::CloseParen | TokenKind::CloseBracket | TokenKind::CloseBrace
                if groups > 0 =>
            {
                groups -= 1
            }
            TokenKind::Lt if groups == 0 => generics += 1,
            TokenKind::Gt if groups == 0 && !arrow => generics = generics.saturating_sub(1),
            TokenKind::Semi | TokenKind::CloseBrace if groups == 0 && generics == 0 => {
                return Body::None;
            }
            _ => {}
        }
    }
    Body::None
}

/// Pushes each match in a doc example to `found`, and returns the lines of `doc =` values it cannot
/// read and of item heads it cannot read after docs.
fn doc_examples(rule: Rule, source: &str, found: &mut Vec<usize>) -> (Vec<usize>, Vec<usize>) {
    let mut docs = Docs::default();
    let tokens: Vec<_> = tokens(source)
        .filter(|t| {
            !matches!(
                t.kind,
                TokenKind::Whitespace
                    | TokenKind::LineComment { doc_style: None }
                    | TokenKind::BlockComment {
                        doc_style: None,
                        ..
                    }
            )
        })
        .collect();
    let mut i = 0;
    while let Some(&Token {
        kind,
        text,
        line: first,
        height,
    }) = tokens.get(i)
    {
        i += 1;
        match kind {
            TokenKind::LineComment {
                doc_style: Some(style),
            } => {
                docs.style(rule, style == DocStyle::Inner, found);
                docs.append(true, None, &text[3..], &[first], first);
            }
            TokenKind::BlockComment {
                doc_style: Some(style),
                terminated: true,
            } => {
                docs.style(rule, style == DocStyle::Inner, found);
                let body = &text[3..text.len() - 2];
                let source: Vec<_> = (first..=first + height).collect();
                docs.append(true, Some(body), body, &source, first);
            }
            TokenKind::Pound => {
                let inner = tokens.get(i).is_some_and(|t| t.kind == TokenKind::Bang);
                i += usize::from(inner);
                if tokens
                    .get(i)
                    .is_some_and(|t| t.kind == TokenKind::OpenBracket)
                {
                    i += 1;
                    let mut attr = Vec::new();
                    let mut depth = 1;
                    while let Some(&token) = tokens.get(i) {
                        i += 1;
                        match token.kind {
                            TokenKind::OpenBracket => depth += 1,
                            TokenKind::CloseBracket => depth -= 1,
                            _ => {}
                        }
                        if depth == 0 {
                            break;
                        }
                        attr.push(token);
                    }
                    docs.style(rule, inner, found);
                    docs.attribute = first;
                    attribute(&mut docs, &attr);
                } else {
                    docs.finish(rule, found);
                }
            }
            // Only an item's outer docs join the inner docs that open its body.
            _ if !docs.fragments.is_empty() => {
                match (!docs.inner).then(|| inner_body(&tokens, i - 1)) {
                    Some(Body::Inner(body)) => i = body,
                    Some(Body::Unread) => {
                        docs.heads.push(first);
                        docs.finish(rule, found);
                    }
                    Some(Body::None) | None => docs.finish(rule, found),
                }
            }
            _ => {}
        }
    }
    docs.finish(rule, found);
    (docs.unreadable, docs.heads)
}

/// The lines of a Rust file's matches in code alone, outside its doc examples.
pub(super) fn code(rule: Rule, source: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    identifiers(rule, source, |line| lines.push(line + 1));
    lines
}

/// The lines of a file's matches, of the `doc =` values it cannot read, and of the item heads after
/// docs it cannot read.
pub(super) fn matches(rule: Rule, path: &Path, source: &str) -> Matches {
    let mut lines = Vec::new();
    let mut unreadable = (Vec::new(), Vec::new());
    if path.extension().is_some_and(|s| s == "md") {
        markdown(rule, source, false, |line| lines.push(line + 1));
    } else {
        identifiers(rule, source, |line| lines.push(line + 1));
        if rule.reads_docs() {
            unreadable = doc_examples(rule, source, &mut lines);
        }
    }
    lines.sort_unstable();
    Matches {
        lines,
        values: unreadable.0,
        heads: unreadable.1,
    }
}

/// What `matches` finds in a file.
pub(super) struct Matches {
    pub(super) lines: Vec<usize>,
    pub(super) values: Vec<usize>,
    pub(super) heads: Vec<usize>,
}

/// A file's tokens without whitespace and comments, docs included.
fn code_tokens(source: &str) -> impl Iterator<Item = Token<'_>> {
    tokens(source).filter(|t| {
        !matches!(
            t.kind,
            TokenKind::Whitespace | TokenKind::LineComment { .. } | TokenKind::BlockComment { .. }
        )
    })
}

/// A string literal's value, if `token` is one.
fn string_value(token: &Token<'_>) -> Option<String> {
    matches!(token.kind, TokenKind::Literal { .. })
        .then(|| syn::parse_str::<syn::LitStr>(token.text).ok())
        .flatten()
        .map(|s| s.value())
}

/// Each attribute, `#[..]` or `#![..]`, with its line and the tokens inside its brackets; a `#`
/// that a macro variable follows (`# $attr`) gives that variable alone.
fn attributes(source: &str) -> Vec<(usize, Vec<Token<'_>>)> {
    let mut tokens = code_tokens(source).peekable();
    let mut found = Vec::new();
    while let Some(token) = tokens.next() {
        if token.kind != TokenKind::Pound {
            continue;
        }
        tokens.next_if(|t| t.kind == TokenKind::Bang);
        if let Some(dollar) = tokens.next_if(|t| t.kind == TokenKind::Dollar) {
            found.push((token.line, vec![dollar]));
            continue;
        }
        if tokens
            .next_if(|t| t.kind == TokenKind::OpenBracket)
            .is_none()
        {
            continue;
        }
        let mut body = Vec::new();
        let mut depth = 1;
        for t in tokens.by_ref() {
            match t.kind {
                TokenKind::OpenBracket => depth += 1,
                TokenKind::CloseBracket => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                break;
            }
            body.push(t);
        }
        found.push((token.line, body));
    }
    found
}

/// The attributes an attribute's tokens apply: itself, or what a `cfg_attr` may apply, nested
/// ones included.
fn fragments<'a, 't>(body: &'a [Token<'t>]) -> Vec<&'a [Token<'t>]> {
    let [name, open, args @ .., close] = body else {
        return vec![body];
    };
    if name.text.strip_prefix("r#").unwrap_or(name.text) != "cfg_attr"
        || open.kind != TokenKind::OpenParen
        || close.kind != TokenKind::CloseParen
    {
        return vec![body];
    }
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, token) in args.iter().enumerate() {
        match token.kind {
            TokenKind::OpenParen | TokenKind::OpenBrace | TokenKind::OpenBracket => depth += 1,
            TokenKind::CloseParen | TokenKind::CloseBrace | TokenKind::CloseBracket => depth -= 1,
            TokenKind::Comma if depth == 0 => {
                parts.push(&args[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&args[start..]);
    // The first part is the predicate.
    parts.into_iter().skip(1).flat_map(fragments).collect()
}

/// Whether an attribute's tokens are what a macro variable supplies whole (`$meta`), not a
/// matcher's binding (`$meta:meta`), which takes an attribute and puts it nowhere by itself.
fn forwards(fragment: &[Token<'_>]) -> bool {
    let binding = matches!(fragment, [_, _, colon, _] if colon.kind == TokenKind::Colon);
    fragment
        .first()
        .is_some_and(|t| t.kind == TokenKind::Dollar)
        && !binding
}

/// The lines of each attribute a macro variable supplies whole (`#[$meta]`, `#![$m]`,
/// `#[cfg_attr(x, $m)]`, `# $attr`): a macro may forward a doc value through it, which no
/// `doc =` here shows.
pub(super) fn macro_attributes(source: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    for (line, body) in attributes(source) {
        if fragments(&body).iter().any(|f| forwards(f)) {
            lines.push(line);
        }
    }
    lines
}

/// A `#[path]`'s file, `None` for any value but one string literal (`path = "<file>"`), or
/// `None` again (outside) for any other attribute.
fn path_value(fragment: &[Token<'_>]) -> Option<Option<String>> {
    let [first, rest @ ..] = fragment else {
        return None;
    };
    (first.text.strip_prefix("r#").unwrap_or(first.text) == "path").then(|| match rest {
        [_, lit] => string_value(lit),
        _ => None,
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Load {
    Include,
    Path,
    Module,
}

/// An inline module a load sits in: by name, by a `#[path]` naming its directory, or by an
/// attribute a macro fills in, which may be a `#[path]`.
#[derive(Clone, PartialEq, Debug)]
pub(super) enum Frame {
    Name(String),
    Dir(String),
    Unknown,
}

/// A file a Rust file loads: `include!`'s path, `#[path]`'s or a `mod`'s name, or `None` where
/// the check cannot read it; and the inline modules around it, outermost first.
#[derive(Debug)]
pub(super) struct Loaded {
    pub(super) line: usize,
    pub(super) load: Load,
    pub(super) file: Option<String>,
    pub(super) frames: Vec<Frame>,
}

/// Each file `source` loads. An `include!` gives the path of its one string literal (a trailing
/// comma allowed), or `None` for anything else, but exactly `concat!(env!("OUT_DIR"), "<...>.rs")`,
/// a build script's generated code, which is left out; `use std::include as other` renames the
/// macro past this check, so gives `None`. A `mod NAME;` gives each `#[path]` on it (`cfg_attr`'s
/// included: an off feature hides the module from clippy), or `None` where a macro fills in an
/// attribute there, or else its name.
/// The `include` at `tokens[i - 1]`: where reading goes on, and the load it makes, if any: its
/// file, or `None` where the check cannot read it.
fn include(tokens: &[Token<'_>], mut i: usize, in_use: bool) -> (usize, Option<Option<String>>) {
    let delimiter = |t: &Token<'_>| {
        matches!(
            t.kind,
            TokenKind::OpenParen | TokenKind::OpenBrace | TokenKind::OpenBracket
        )
    };
    // `use std::include as inc;` renames the macro; outside a `use` it is a cast.
    if tokens.get(i).is_some_and(|t| t.text == "as") {
        return (i, in_use.then_some(None));
    }
    if tokens.get(i).is_none_or(|t| t.kind != TokenKind::Bang) {
        return (i, None);
    }
    i += 1;
    if tokens.get(i).is_none_or(|t| !delimiter(t)) {
        return (i, Some(None));
    }
    i += 1;
    let mut args = Vec::new();
    let mut depth = 1;
    while let Some(&t) = tokens.get(i) {
        i += 1;
        if delimiter(&t) {
            depth += 1;
        } else if matches!(
            t.kind,
            TokenKind::CloseParen | TokenKind::CloseBrace | TokenKind::CloseBracket
        ) {
            depth -= 1;
        }
        if depth == 0 {
            break;
        }
        args.push(t);
    }
    if args.last().is_some_and(|t| t.kind == TokenKind::Comma) {
        args.pop();
    }
    let generated = |args: &[Token<'_>]| {
        let [head @ .., file, close] = args else {
            return false;
        };
        head.iter().map(|t| t.text).collect::<String>() == r#"concat!(env!("OUT_DIR"),"#
            && string_value(file).is_some_and(|s| Path::new(&s).extension() == Some("rs".as_ref()))
            && close.text == ")"
    };
    let file = match args.as_slice() {
        [file] => Some(string_value(file)),
        args if generated(args) => None,
        _ => Some(None),
    };
    (i, file)
}

/// Each file `source` loads, and whether a file-level `#![path]` makes the file own its
/// directory, as rustc reads one: `Some(true)` in every build, `Some(false)` in some.
pub(super) fn loads(source: &str) -> (Vec<Loaded>, Option<bool>) {
    // rustc reads a file past a byte order mark and a shebang line, neither of which is an item.
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let source = &source[ra_ap_rustc_lexer::strip_shebang(source).unwrap_or(0)..];
    let tokens: Vec<_> = code_tokens(source).collect();
    let mut found = Vec::new();
    // One entry per open brace: an inline module's frame, or `None`.
    let mut braces: Vec<Option<Frame>> = Vec::new();
    // The `#[path]`s and the attribute a macro fills in on the item being read.
    let mut paths: Vec<(usize, Option<String>)> = Vec::new();
    let mut forwarded = None;
    // Whether a `#[path]` on that item is there in every build.
    let mut always = false;
    let mut in_use = false;
    let ident = |t: &Token<'_>| matches!(t.kind, TokenKind::Ident | TokenKind::RawIdent);
    let mut owns = None;
    // Whether only attributes have been read since the file or an inline module's body began: its
    // own inner ones are there, and none after its first item or in a macro's input
    // (`stringify!(#![path = "x"])`) is its.
    let mut start = true;
    let mut i = 0;
    while let Some(&token) = tokens.get(i) {
        i += 1;
        let frames = || braces.iter().flatten().cloned().collect::<Vec<_>>();
        start &= token.kind == TokenKind::Pound;
        let name = token.text.strip_prefix("r#").unwrap_or(token.text);
        match token.kind {
            TokenKind::Pound => {
                let inner = tokens.get(i).is_some_and(|t| t.kind == TokenKind::Bang);
                i += usize::from(inner);
                if tokens.get(i).is_some_and(|t| t.kind == TokenKind::Dollar) {
                    // `# $attr`
                    i += 1;
                    forwarded = Some(token.line);
                    continue;
                }
                if tokens
                    .get(i)
                    .is_none_or(|t| t.kind != TokenKind::OpenBracket)
                {
                    continue;
                }
                i += 1;
                let mut body = Vec::new();
                let mut depth = 1;
                while let Some(&t) = tokens.get(i) {
                    i += 1;
                    match t.kind {
                        TokenKind::OpenBracket => depth += 1,
                        TokenKind::CloseBracket => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    body.push(t);
                }
                // An attribute's value may hold an `include!` (`#[doc = include!("x")]`).
                let mut k = 0;
                while let Some(t) = body.get(k) {
                    k += 1;
                    if matches!(t.kind, TokenKind::Ident | TokenKind::RawIdent)
                        && t.text.strip_prefix("r#").unwrap_or(t.text) == "include"
                    {
                        let (_, file) = include(&body, k, false);
                        if let Some(file) = file {
                            found.push(Loaded {
                                line: t.line,
                                load: Load::Include,
                                file,
                                frames: Vec::new(),
                            });
                        }
                    }
                }
                // A `#[path]` a cfg_attr supplies may be absent, and the module then loads as its
                // name says.
                let conditional = body
                    .first()
                    .is_some_and(|t| t.text.strip_prefix("r#").unwrap_or(t.text) == "cfg_attr");
                // An inline module's inner `#![path]` names its directory; with an outer one too, a
                // conditional one, or one a macro may fill in, it is unknown.
                if inner {
                    if start
                        && braces.is_empty()
                        && fragments(&body).iter().any(|f| path_value(f).is_some())
                    {
                        owns = Some(owns.unwrap_or(false) || !conditional);
                    }
                    if let Some(Some(frame)) = braces.last_mut().filter(|_| start) {
                        for fragment in fragments(&body) {
                            let path = path_value(fragment);
                            if forwards(fragment) || path.is_some() {
                                *frame = match (&*frame, path) {
                                    (Frame::Name(_), Some(Some(dir))) if !conditional => {
                                        Frame::Dir(dir)
                                    }
                                    _ => Frame::Unknown,
                                };
                            }
                        }
                    }
                    continue;
                }
                for fragment in fragments(&body) {
                    if forwards(fragment) {
                        forwarded = Some(token.line);
                    } else if let Some(file) = path_value(fragment) {
                        paths.push((token.line, file));
                        always |= !conditional;
                    }
                }
            }
            TokenKind::Semi => {
                paths.clear();
                always = false;
                forwarded = None;
                in_use = false;
            }
            TokenKind::OpenBrace => {
                braces.push(None);
                paths.clear();
                always = false;
                forwarded = None;
            }
            TokenKind::CloseBrace => {
                braces.pop();
            }
            TokenKind::Ident if token.text == "use" => in_use = true,
            TokenKind::Ident if token.text == "mod" => {
                // `mod NAME;` or `mod NAME {`, NAME perhaps a macro variable.
                let (module, after) = match (tokens.get(i), tokens.get(i + 1)) {
                    // rustc normalizes a name to NFC before it names a file; a name this check
                    // cannot normalize is read as one it cannot name.
                    (Some(n), _) if ident(n) => (
                        Some(n.text.strip_prefix("r#").unwrap_or(n.text)).filter(|m| m.is_ascii()),
                        i + 1,
                    ),
                    (Some(d), Some(n)) if d.kind == TokenKind::Dollar && ident(n) => (None, i + 2),
                    _ => continue,
                };
                match tokens.get(after).map(|t| t.kind) {
                    Some(TokenKind::Semi) => {
                        let frames = frames();
                        if let Some(line) = forwarded {
                            found.push(Loaded {
                                line,
                                load: Load::Path,
                                file: None,
                                frames,
                            });
                        } else {
                            if !always {
                                found.push(Loaded {
                                    line: token.line,
                                    load: Load::Module,
                                    file: module.map(str::to_owned),
                                    frames: frames.clone(),
                                });
                            }
                            for (line, file) in paths.drain(..) {
                                found.push(Loaded {
                                    line,
                                    load: Load::Path,
                                    file,
                                    frames: frames.clone(),
                                });
                            }
                        }
                    }
                    Some(TokenKind::OpenBrace) => {
                        let frame = match (forwarded, paths.as_slice(), module) {
                            (None, [], Some(module)) => Frame::Name(module.to_owned()),
                            (None, [(_, Some(dir))], _) if always => Frame::Dir(dir.clone()),
                            _ => Frame::Unknown,
                        };
                        braces.push(Some(frame));
                        start = true;
                    }
                    _ => continue,
                }
                i = after + 1;
                paths.clear();
                always = false;
                forwarded = None;
            }
            TokenKind::Ident | TokenKind::RawIdent if name == "include" => {
                let (next, file) = include(&tokens, i, in_use);
                i = next;
                if let Some(file) = file {
                    found.push(Loaded {
                        line: token.line,
                        load: Load::Include,
                        file,
                        frames: Vec::new(),
                    });
                }
            }
            _ => {}
        }
    }
    (found, owns)
}
