use super::{Result, Rule};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use ra_ap_rustc_lexer::{FrontmatterAllowed, TokenKind, tokenize};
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

fn rust_block(kind: &CodeBlockKind<'_>) -> bool {
    let CodeBlockKind::Fenced(info) = kind else {
        return true;
    };
    // rustdoc permits parenthesized explanations and CSS classes in braces.
    let mut flags = String::new();
    let mut end = None;
    for ch in info.chars() {
        if let Some(close) = end {
            if close == ch {
                end = None;
            }
        } else if ch == '(' || ch == '{' {
            end = Some(if ch == '(' { ')' } else { '}' });
            flags.push(' ');
        } else {
            flags.push(ch);
        }
    }
    let mut explicit = false;
    let mut other_language = false;
    for flag in flags.split([',', ' ', '\t']).filter(|s| !s.is_empty()) {
        match flag {
            "custom" => return false,
            "rust" => explicit = true,
            "ignore" | "no_run" | "should_panic" | "compile_fail" | "test_harness"
            | "standalone_crate" | "edition2015" | "edition2018" | "edition2021"
            | "edition2024" => {}
            s if s.starts_with("ignore-") => {}
            s if s.len() == 5
                && s.starts_with('E')
                && s[1..].bytes().all(|b| b.is_ascii_digit()) => {}
            _ => other_language = true,
        }
    }
    explicit || !other_language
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

// CommonMark supplies both the example text (without list/quote prefixes) and its source range.
fn markdown(rule: Rule, source: &str, mut found: impl FnMut(usize)) {
    let newlines: Vec<_> = source.match_indices('\n').map(|(i, _)| i).collect();
    let mut code = String::new();
    let mut locations = Vec::new();
    let mut active = false;
    for (event, range) in Parser::new(source).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => active = rust_block(&kind),
            Event::Text(text) if active => {
                let first = newlines.partition_point(|i| *i < range.start);
                locations.extend((first..).take(text.lines().count()));
                for line in text.split_inclusive('\n') {
                    let (body, end) = line.strip_suffix('\n').map_or((line, ""), |b| (b, "\n"));
                    code.push_str(unhide(body));
                    code.push_str(end);
                }
            }
            Event::End(TagEnd::CodeBlock) if active => {
                identifiers(rule, &code, |n| found(locations[n]));
                active = false;
                code.clear();
                locations.clear();
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct Docs {
    markdown: String,
    source_lines: Vec<usize>,
    unreadable: Vec<usize>,
    // The byte ranges of `markdown` a cfg_attr contributes, and how many cfg_attrs enclose the
    // attribute being read.
    optional: Vec<Range<usize>>,
    in_cfg: usize,
    // For the maker rule, the same text with a block doc's line-leading `*` kept, and its ranges.
    kept: String,
    kept_optional: Vec<Range<usize>>,
}

impl Docs {
    fn append(&mut self, text: &str, line: usize, source_height: usize) {
        self.append_as(text, text, line, source_height);
    }

    // `kept` has as many lines as `text`.
    fn append_as(&mut self, text: &str, kept: &str, line: usize, source_height: usize) {
        let (start, kept_start) = (self.markdown.len(), self.kept.len());
        for (i, chunk) in text.split('\n').enumerate() {
            self.markdown.push_str(chunk);
            self.markdown.push('\n');
            self.source_lines.push(line + i.min(source_height));
        }
        for chunk in kept.split('\n') {
            self.kept.push_str(chunk);
            self.kept.push('\n');
        }
        if self.in_cfg > 0 {
            self.optional.push(start..self.markdown.len());
            self.kept_optional.push(kept_start..self.kept.len());
        }
    }

    fn finish(&mut self, rule: Rule, found: &mut Vec<usize>) {
        if rule == Rule::Maker {
            // Both readings of a block doc's `*`, the more of the two counts per line.
            let mut counts = std::collections::BTreeMap::<usize, (usize, usize)>::new();
            raw_paths(&self.markdown, &self.optional, |n| {
                counts.entry(n).or_default().0 += 1;
            });
            raw_paths(&self.kept, &self.kept_optional, |n| {
                counts.entry(n).or_default().1 += 1;
            });
            for (n, (stripped, kept)) in counts {
                found.extend(std::iter::repeat_n(
                    self.source_lines[n],
                    stripped.max(kept),
                ));
            }
        } else {
            markdown(rule, &self.markdown, |n| found.push(self.source_lines[n]));
        }
        self.markdown.clear();
        self.source_lines.clear();
        self.optional.clear();
        self.kept.clear();
        self.kept_optional.clear();
    }
}

// cfg_attr(predicate, attr, ...) can contribute doc attributes even in a disabled feature.
// A `doc =` value other than one string literal (a macro, a parameter, another literal) is not
// read: its line goes to `unreadable`, which a rule may refuse.
fn attribute(docs: &mut Docs, attr: &[Token<'_>]) -> Result<()> {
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
            Some((text, lit)) => docs.append(&text, lit.line, lit.height),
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
        docs.in_cfg += 1;
        for (i, token) in args.iter().enumerate() {
            match token.kind {
                TokenKind::OpenParen | TokenKind::OpenBrace | TokenKind::OpenBracket => depth += 1,
                TokenKind::CloseParen | TokenKind::CloseBrace | TokenKind::CloseBracket => {
                    depth -= 1
                }
                TokenKind::Comma if depth == 0 => {
                    if let Some(start) = start {
                        attribute(docs, &args[start..i])?;
                    }
                    start = Some(i + 1);
                }
                _ => {}
            }
        }
        if let Some(start) = start {
            attribute(docs, &args[start..])?;
        }
        docs.in_cfg -= 1;
    }
    Ok(())
}

/// Pushes each match in a doc example to `found`, and returns the lines of `doc =` values it cannot
/// read.
fn doc_examples(rule: Rule, source: &str, found: &mut Vec<usize>) -> Result<Vec<usize>> {
    let mut docs = Docs::default();
    let mut tokens = tokens(source)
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
        .peekable();
    while let Some(Token {
        kind,
        text,
        line: first,
        height,
    }) = tokens.next()
    {
        match kind {
            TokenKind::LineComment { doc_style: Some(_) } => {
                let content = &text[3..];
                docs.append(content.strip_prefix(' ').unwrap_or(content), first, height);
            }
            TokenKind::BlockComment {
                doc_style: Some(_),
                terminated: true,
            } => {
                for (i, line) in text[3..text.len() - 2].split('\n').enumerate() {
                    let s = line.trim_start().strip_prefix('*').unwrap_or(line);
                    docs.append_as(s.strip_prefix(' ').unwrap_or(s), line, first + i, 0);
                }
            }
            TokenKind::Pound => {
                tokens.next_if(|t| t.kind == TokenKind::Bang);
                if tokens
                    .next_if(|t| t.kind == TokenKind::OpenBracket)
                    .is_some()
                {
                    let mut attr = Vec::new();
                    let mut depth = 1;
                    for token in tokens.by_ref() {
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
                    attribute(&mut docs, &attr)?;
                } else if rule != Rule::Maker {
                    docs.finish(rule, found);
                }
            }
            // The maker rule reads a file's docs as one text, since rustdoc joins an item's outer
            // and inner docs.
            _ if rule != Rule::Maker && !docs.markdown.is_empty() => docs.finish(rule, found),
            _ => {}
        }
    }
    docs.finish(rule, found);
    Ok(docs.unreadable)
}

/// The lines of a Rust file's matches in code alone, outside its doc examples.
pub(super) fn code(rule: Rule, source: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    identifiers(rule, source, |line| lines.push(line + 1));
    lines
}

/// The lines of a file's matches, and of the `doc =` values it cannot read.
pub(super) fn matches(rule: Rule, path: &Path, source: &str) -> Result<(Vec<usize>, Vec<usize>)> {
    let mut lines = Vec::new();
    let mut unreadable = Vec::new();
    if path.extension().is_some_and(|s| s == "md") {
        markdown(rule, source, |line| lines.push(line + 1));
    } else {
        identifiers(rule, source, |line| lines.push(line + 1));
        if rule.reads_docs() {
            unreadable = doc_examples(rule, source, &mut lines)?;
            lines.sort_unstable();
        }
    }
    Ok((lines, unreadable))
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

/// The lines of each `include!` whose file the walk may not read: any but one of a string literal
/// naming a `.rs` file, which the walk reads where it lies under a root, and exactly
/// `concat!(env!("OUT_DIR"), "<…>.rs")`, a build script's generated code. An off feature hides
/// an included file from clippy, and the walk reads only `.rs` files.
pub(super) fn unreadable_includes(source: &str) -> Vec<usize> {
    let names_rust_file = |t: &Token<'_>| string_value(t).is_some_and(|s| s.ends_with(".rs"));
    let mut tokens = code_tokens(source).peekable();
    let mut lines = Vec::new();
    while let Some(token) = tokens.next() {
        if !(matches!(token.kind, TokenKind::Ident | TokenKind::RawIdent)
            && token.text.strip_prefix("r#").unwrap_or(token.text) == "include"
            && tokens.next_if(|t| t.kind == TokenKind::Bang).is_some())
        {
            continue;
        }
        let open = tokens.next_if(|t| {
            matches!(
                t.kind,
                TokenKind::OpenParen | TokenKind::OpenBrace | TokenKind::OpenBracket
            )
        });
        if open.is_none() {
            lines.push(token.line);
            continue;
        }
        let mut args = Vec::new();
        let mut depth = 1;
        for t in tokens.by_ref() {
            match t.kind {
                TokenKind::OpenParen | TokenKind::OpenBrace | TokenKind::OpenBracket => depth += 1,
                TokenKind::CloseParen | TokenKind::CloseBrace | TokenKind::CloseBracket => {
                    depth -= 1
                }
                _ => {}
            }
            if depth == 0 {
                break;
            }
            args.push(t);
        }
        let generated = |args: &[Token<'_>]| {
            let [head @ .., file, close] = args else {
                return false;
            };
            head.iter().map(|t| t.text).collect::<String>() == r#"concat!(env!("OUT_DIR"),"#
                && names_rust_file(file)
                && close.text == ")"
        };
        let allowed = match args.as_slice() {
            [file] => names_rust_file(file),
            args => generated(args),
        };
        if !allowed {
            lines.push(token.line);
        }
    }
    lines
}

/// The lines of each attribute that holds a macro variable (`#[$meta]`, `#![$m]`,
/// `#[cfg_attr(x, $m)]`), or whose brackets one supplies (`# $attr`): a macro may forward a doc
/// value through it, which no `doc =` here shows.
pub(super) fn macro_attributes(source: &str) -> Vec<usize> {
    let mut tokens = code_tokens(source).peekable();
    let mut lines = Vec::new();
    while let Some(token) = tokens.next() {
        if token.kind != TokenKind::Pound {
            continue;
        }
        tokens.next_if(|t| t.kind == TokenKind::Bang);
        if tokens.next_if(|t| t.kind == TokenKind::Dollar).is_some() {
            if lines.last() != Some(&token.line) {
                lines.push(token.line);
            }
            continue;
        }
        if tokens
            .next_if(|t| t.kind == TokenKind::OpenBracket)
            .is_none()
        {
            continue;
        }
        let mut depth = 1;
        let mut forwarded = false;
        for t in tokens.by_ref() {
            match t.kind {
                TokenKind::OpenBracket => depth += 1,
                TokenKind::CloseBracket => depth -= 1,
                TokenKind::Dollar => forwarded = true,
                _ => {}
            }
            if depth == 0 {
                break;
            }
        }
        if forwarded && lines.last() != Some(&token.line) {
            lines.push(token.line);
        }
    }
    lines
}
