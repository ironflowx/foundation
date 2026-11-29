use super::{Result, Rule};
use ra_ap_rustc_lexer::{FrontmatterAllowed, TokenKind, tokenize};
use std::path::Path;

fn identifiers(rule: Rule, source: &str, mut found: impl FnMut(usize)) {
    let mut offset = 0;
    let mut line = 0;
    let mut colons = 0;
    for token in tokenize(source, FrontmatterAllowed::No) {
        let text = &source[offset..offset + token.len as usize];
        offset += text.len();
        let name = text.strip_prefix("r#").unwrap_or(text);
        match token.kind {
            TokenKind::Colon => colons += 1,
            TokenKind::Whitespace
            | TokenKind::LineComment { .. }
            | TokenKind::BlockComment { .. } => {}
            TokenKind::Ident | TokenKind::RawIdent => {
                let banned = match rule {
                    Rule::Clock => name == "from_event_clock",
                    Rule::Key => name == "key" && colons == 2,
                    Rule::Digest => matches!(name, "from_stored" | "to_stored"),
                    Rule::Engine => name == "engine_event",
                };
                if banned {
                    found(line);
                }
                colons = 0;
            }
            _ => colons = 0,
        }
        line += text.bytes().filter(|b| *b == b'\n').count();
    }
}

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};

fn rust_block(kind: &CodeBlockKind<'_>) -> bool {
    let CodeBlockKind::Fenced(info) = kind else {
        return true;
    };
    info.split([',', ' ', '\t'])
        .filter(|s| !s.is_empty())
        .all(|s| {
            matches!(
                s,
                "rust"
                    | "ignore"
                    | "no_run"
                    | "should_panic"
                    | "compile_fail"
                    | "test_harness"
                    | "standalone_crate"
            ) || s.starts_with("ignore-")
                || matches!(
                    s,
                    "edition2015" | "edition2018" | "edition2021" | "edition2024"
                )
                || (s.len() == 5
                    && s.starts_with('E')
                    && s[1..].bytes().all(|b| b.is_ascii_digit()))
        })
}

// CommonMark supplies both the example text (without list/quote prefixes) and its source range.
fn markdown(source: &str, mut found: impl FnMut(usize)) {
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
                code.push_str(&text);
            }
            Event::End(TagEnd::CodeBlock) if active => {
                identifiers(Rule::Engine, &code, |n| found(locations[n]));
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
}

impl Docs {
    fn append(&mut self, text: &str, line: usize, source_height: usize) {
        for (i, chunk) in text.split('\n').enumerate() {
            self.markdown.push_str(chunk);
            self.markdown.push('\n');
            self.source_lines.push(line + i.min(source_height));
        }
    }

    fn finish(&mut self, found: &mut Vec<usize>) {
        markdown(&self.markdown, |n| found.push(self.source_lines[n]));
        self.markdown.clear();
        self.source_lines.clear();
    }
}

fn doc_examples(source: &str, found: &mut Vec<usize>) -> Result<()> {
    let mut offset = 0;
    let mut line = 1;
    let mut docs = Docs::default();
    // Collect adjacent doc comments and literal doc attributes on the same item.
    let mut tokens = tokenize(source, FrontmatterAllowed::No)
        .filter_map(|token| {
            let text = &source[offset..offset + token.len as usize];
            let first = line;
            offset += text.len();
            let height = text.bytes().filter(|b| *b == b'\n').count();
            line += height;
            match token.kind {
                TokenKind::Whitespace
                | TokenKind::LineComment { doc_style: None }
                | TokenKind::BlockComment {
                    doc_style: None, ..
                } => None,
                kind => Some((kind, text, first, height)),
            }
        })
        .peekable();
    while let Some((kind, text, first, height)) = tokens.next() {
        match kind {
            TokenKind::LineComment { doc_style: Some(_) } => {
                let content = &text[3..];
                docs.append(content.strip_prefix(' ').unwrap_or(content), first, height);
            }
            TokenKind::BlockComment {
                doc_style: Some(_),
                terminated: true,
            } => {
                for (i, s) in text[3..text.len() - 2].split('\n').enumerate() {
                    let s = s.trim_start().strip_prefix('*').unwrap_or(s);
                    docs.append(s.strip_prefix(' ').unwrap_or(s), first + i, 0);
                }
            }
            TokenKind::Pound => {
                tokens.next_if(|t| t.1 == "!");
                if tokens.next_if(|t| t.1 == "[").is_some()
                    && tokens.next_if(|t| t.1 == "doc").is_some()
                    && tokens.next_if(|t| t.1 == "=").is_some()
                    && let Some((_, literal, first, height)) =
                        tokens.next_if(|t| matches!(t.0, TokenKind::Literal { .. }))
                    && tokens.next_if(|t| t.1 == "]").is_some()
                {
                    docs.append(
                        &syn::parse_str::<syn::LitStr>(literal)?.value(),
                        first,
                        height,
                    );
                } else if !docs.markdown.is_empty() {
                    docs.finish(found);
                }
            }
            _ if !docs.markdown.is_empty() => docs.finish(found),
            _ => {}
        }
    }
    docs.finish(found);
    Ok(())
}

pub(super) fn matches(rule: Rule, path: &Path, source: &str) -> Result<Vec<usize>> {
    let mut lines = Vec::new();
    if path.extension().is_some_and(|s| s == "md") {
        markdown(source, |line| lines.push(line + 1));
    } else {
        identifiers(rule, source, |line| lines.push(line + 1));
        if rule == Rule::Engine {
            doc_examples(source, &mut lines)?;
            lines.sort_unstable();
        }
    }
    Ok(lines)
}
