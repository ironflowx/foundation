//! `--protocol-doc <protocol.md> <architecture.md>`: `ci/protocol-doc.sh`'s check (#399).
//! `protocol.md`'s obligations have a row for each answer an executor can get, read from the
//! descriptor set `ironflowx-proto` exports, and for each refusal reason of kind `Conflict` or
//! `Unavailable` (`REASONED_KINDS`) in `architecture.md`'s "Refusal reasons" table.
//!
//! The docs are read as they render: HTML comments and fenced code blocks are left out, and a
//! line a reader could take for a table row, or one GitHub would render as one, but that the
//! check would not read as one, is refused rather than skipped.

use prost_reflect::{DescriptorPool, Kind, MessageDescriptor};

const SERVICE: &str = "ironflowx.v1.ExecutionService";
/// The kinds whose reasons each need a row: what a caller must handle by reason, not by kind
/// alone. Every text that names them says `Conflict` or `Unavailable`, as `kinds_text` builds it;
/// `every_text_names_the_reasoned_kinds` fails when one does not.
pub const REASONED_KINDS: [&str; 2] = ["Conflict", "Unavailable"];
const OBLIGATIONS: &str = r#"<a id="obligations"></a>"#;
const REASONS: &str = "### Refusal reasons";

type Result<T> = std::result::Result<T, String>;

/// `REASONED_KINDS` as the texts that state them write it: `` `Conflict` or `Unavailable` ``.
pub fn kinds_text() -> String {
    let kinds: Vec<_> = REASONED_KINDS.iter().map(|k| format!("`{k}`")).collect();
    kinds.join(" or ")
}

/// An answer an executor can get from `method`; an `item` one is an answer of a repeated field's
/// message, one per item (a heartbeat's lease).
#[derive(Debug, PartialEq)]
struct Answer {
    method: String,
    item: bool,
    name: String,
}

impl Answer {
    /// The Call cell of its row, its anchor taken out: `` `Heartbeat` item ``.
    fn call(&self) -> String {
        let item = if self.item { " item" } else { "" };
        format!("`{}`{item}", self.method)
    }
}

/// A refusal reason of one of `REASONED_KINDS`.
struct Reason {
    kind: &'static str,
    name: String,
}

/// An obligations row: its Call cell without its anchor, and its Answer cell.
struct Row {
    call: String,
    answer: String,
}

/// Every answer of `SERVICE`'s methods: each variant of a real oneof of the method's response;
/// for a response without one, each of its fields, a repeated message field standing for that
/// message's answers, as items.
fn answers(set: &[u8]) -> Result<Vec<Answer>> {
    let pool = DescriptorPool::decode(set).map_err(|e| e.to_string())?;
    let service = pool
        .get_service_by_name(SERVICE)
        .ok_or_else(|| format!("the set holds no {SERVICE}"))?;
    Ok(service
        .methods()
        .flat_map(|method| message_answers(method.name(), &method.output(), false))
        .collect())
}

fn message_answers(method: &str, message: &MessageDescriptor, item: bool) -> Vec<Answer> {
    let answer = |name: &str| Answer {
        method: method.to_owned(),
        item,
        name: name.to_owned(),
    };
    // A proto3 `optional` field's synthetic oneof is no choice between answers.
    let oneofs: Vec<_> = message.oneofs().filter(|o| !o.is_synthetic()).collect();
    if !oneofs.is_empty() {
        return oneofs
            .iter()
            .flat_map(|o| o.fields().map(|f| answer(f.name())))
            .collect();
    }
    message
        .fields()
        .flat_map(|f| match f.kind() {
            Kind::Message(of) if f.is_list() => message_answers(method, &of, true),
            _ => vec![answer(f.name())],
        })
        .collect()
}

/// The reasons of `REASONED_KINDS` in the tables under `REASONS`: every reason a row names, under
/// every kind its Rule names as a word, in any case, backticked or not.
fn reasons(architecture: &str) -> Result<Vec<Reason>> {
    let lines = rendered(architecture);
    let section = lines
        .iter()
        .skip_while(|l| l.trim() != REASONS)
        .skip(1)
        .take_while(|l| !l.starts_with('#'));
    let rows = table_rows(section.map(String::as_str))?;
    if rows.is_empty() {
        return Err(format!("no table under '{REASONS}'"));
    }
    let mut found = Vec::new();
    for row in rows {
        let [_, reasons, rule] = row.as_slice() else {
            return Err(format!("a reasons row without three cells: {row:?}"));
        };
        let reasons = names(reasons);
        if reasons.is_empty() {
            return Err(format!("a reasons row naming no reason: {row:?}"));
        }
        let words: Vec<_> = rule.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        for kind in REASONED_KINDS {
            if words.iter().any(|w| w.eq_ignore_ascii_case(kind)) {
                found.extend(reasons.iter().map(|name| Reason {
                    kind,
                    name: name.clone(),
                }));
            }
        }
    }
    Ok(found)
}

/// The obligations' rows: those of every table from `OBLIGATIONS`' section heading to the next
/// `## ` heading.
fn obligations(protocol: &str) -> Result<Vec<Row>> {
    let lines = rendered(protocol);
    let mut lines = lines.iter().skip_while(|l| l.trim() != OBLIGATIONS);
    lines.next().ok_or(format!("no {OBLIGATIONS}"))?;
    let mut lines = lines.skip_while(|l| l.trim().is_empty());
    match lines.next() {
        Some(heading) if heading.starts_with("## ") => {}
        _ => return Err(format!("no \"## \" heading after {OBLIGATIONS}")),
    }
    let mut rows = Vec::new();
    for cells in table_rows(
        lines
            .take_while(|l| !l.starts_with("## "))
            .map(String::as_str),
    )? {
        let [call, answer, _] = cells.as_slice() else {
            return Err(format!("an obligations row without three cells: {cells:?}"));
        };
        // The anchor that starts a Call cell: `<a id="..."></a>`.
        let call = match call.strip_prefix("<a id=") {
            Some(rest) => rest.split_once("</a>").map_or(call.as_str(), |(_, c)| c),
            None => call,
        };
        rows.push(Row {
            call: call.trim().to_owned(),
            answer: answer.clone(),
        });
    }
    if rows.is_empty() {
        return Err("no obligations rows".into());
    }
    Ok(rows)
}

/// `text`'s lines as they render, one for one: an HTML comment's text and a fenced code block's
/// lines are blanked.
fn rendered(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    let mut comment = false;
    for line in text.lines() {
        if let Some(mark) = fence {
            if line.trim_start().starts_with(mark) {
                fence = None;
            }
            out.push(String::new());
            continue;
        }
        let mut kept = String::new();
        let mut rest = line;
        loop {
            if comment {
                let Some(end) = rest.find("-->") else { break };
                comment = false;
                rest = &rest[end + 3..];
            }
            match rest.find("<!--") {
                Some(start) => {
                    kept.push_str(&rest[..start]);
                    comment = true;
                    rest = &rest[start + 4..];
                }
                None => {
                    kept.push_str(rest);
                    break;
                }
            }
        }
        let opens = kept.trim_start();
        if let Some(mark) = ["```", "~~~"].into_iter().find(|m| opens.starts_with(m)) {
            fence = Some(mark);
            kept.clear();
        }
        out.push(kept);
    }
    out
}

/// The body rows of every table among `lines`, each table's header and separator left out. A
/// table is refused when its rows are not each `| ... |` on a line of its own, followed by a blank
/// line: GitHub renders a row without its closing `|`, a table without outer pipes, and a line
/// right after a table as one of its rows.
fn table_rows<'a>(lines: impl Iterator<Item = &'a str>) -> Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();
    for line in lines.chain([""]) {
        let trimmed = line.trim();
        if trimmed.starts_with('|') {
            let cells = cells(trimmed)
                .ok_or_else(|| format!("a table row without its closing `|`: {trimmed}"))?;
            table.push(cells);
            continue;
        }
        if trimmed.contains('|') && trimmed.chars().all(|c| "|-: ".contains(c)) {
            return Err(format!("a table without its outer `|`s: {trimmed}"));
        }
        if table.is_empty() {
            continue;
        }
        if !trimmed.is_empty() {
            return Err(format!(
                "a line right after a table, which renders as its row; leave a blank line \
                 before it: {trimmed}"
            ));
        }
        let separator = table.get(1).is_some_and(|row| {
            row.iter()
                .all(|c| !c.is_empty() && c.chars().all(|c| c == '-' || c == ':'))
        });
        if !separator {
            return Err(format!(
                "a table without a header and separator: {:?}",
                table[0]
            ));
        }
        rows.extend(table.drain(..).skip(2));
    }
    Ok(rows)
}

/// A table row's cells, trimmed; `None` for a line that is not `| ... |`.
fn cells(line: &str) -> Option<Vec<String>> {
    let inner = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(|c| c.trim().to_owned()).collect())
}

/// The names a cell's backticked spans start with, in order: `run { attempt }` is `run`.
fn names(cell: &str) -> Vec<String> {
    cell.split('`')
        .skip(1)
        .step_by(2)
        .map(|span| {
            span.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>()
        })
        .filter(|name| !name.is_empty())
        .collect()
}

/// What `protocol` lacks, one line each.
pub fn check(set: &[u8], protocol_path: &str, architecture_path: &str) -> Result<Vec<String>> {
    let read = |path: &str| std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"));
    let rows = obligations(&read(protocol_path)?).map_err(|e| format!("{protocol_path}: {e}"))?;
    let reasons =
        reasons(&read(architecture_path)?).map_err(|e| format!("{architecture_path}: {e}"))?;
    let answers = answers(set).map_err(|e| format!("the exported descriptor set: {e}"))?;
    let mut missing = Vec::new();
    for answer in answers {
        // The Call is exactly the method's, and the Answer starts with the answer's name: a row
        // for a case of a call (`BeginStep` with a sleep), or for an answer's absence (No
        // `claim`), does not stand for the answer.
        let call = answer.call();
        let covered = rows.iter().any(|row| {
            row.call == call
                && row.answer.starts_with('`')
                && names(&row.answer).first() == Some(&answer.name)
        });
        if !covered {
            missing.push(format!(
                "{protocol_path} has no obligations row for {}'s answer `{}` (Call {call}, \
                 Answer starting `{}`)",
                answer.method, answer.name, answer.name
            ));
        }
    }
    for reason in reasons {
        let covered = rows
            .iter()
            .any(|row| names(&row.answer) == [reason.kind, reason.name.as_str()]);
        if !covered {
            missing.push(format!(
                "{protocol_path} has no obligations row for the {} reason `{}` (Answer `{}`, \
                 `{}`)",
                reason.kind, reason.name, reason.kind, reason.name
            ));
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "<a id=\"obligations\"></a>\n\n## Answers\n\n";
    const TABLE: &str = "| Call | Answer | Do |\n|---|---|---|\n";

    /// `(method, item, name)` of each answer, sorted: the order says nothing.
    fn listed(found: &[Answer]) -> Vec<(&str, bool, &str)> {
        let mut listed: Vec<_> = found
            .iter()
            .map(|a| (a.method.as_str(), a.item, a.name.as_str()))
            .collect();
        listed.sort();
        listed
    }

    fn sorted<'a>(mut expected: Vec<(&'a str, bool, &'a str)>) -> Vec<(&'a str, bool, &'a str)> {
        expected.sort();
        expected
    }

    fn refusal(result: Result<impl Sized>) -> String {
        match result {
            Ok(_) => panic!("accepted"),
            Err(e) => e,
        }
    }

    #[test]
    fn a_cells_names_are_its_spans_first_words() {
        assert_eq!(names("No `claim`"), ["claim"]);
        assert_eq!(names("`run { attempt, timeout_at }`"), ["run"]);
        assert_eq!(names("`Conflict`, `run_held`"), ["Conflict", "run_held"]);
        assert_eq!(names("Any call naming a lease"), Vec::<String>::new());
    }

    /// Against `docs/protocol.md`'s obligations table, which lists each by hand.
    #[test]
    fn the_exported_set_answers_as_the_protocol_lists() {
        let found = answers(ironflowx_proto::wire::FILE_DESCRIPTOR_SET).unwrap();
        assert_eq!(
            listed(&found),
            sorted(vec![
                ("ClaimRun", false, "claim"),
                ("BeginStep", false, "run"),
                ("BeginStep", false, "completed"),
                ("BeginStep", false, "failed"),
                ("BeginStep", false, "ended"),
                ("BeginStep", false, "sleeping"),
                ("CompleteStep", false, "completed"),
                ("CompleteStep", false, "failed"),
                ("FailStep", false, "retry"),
                ("FailStep", false, "failed"),
                ("FailStep", false, "completed"),
                ("CompleteRun", false, "ended"),
                ("FailRun", false, "retry"),
                ("FailRun", false, "ended"),
                ("Heartbeat", true, "renewed"),
                ("Heartbeat", true, "error"),
                ("ReleaseRun", false, "due_at"),
            ])
        );
    }

    /// A proto3 `optional` beside a real oneof, and alone: its synthetic oneof is no answer, but
    /// a response without a real oneof answers with the field.
    #[test]
    fn a_synthetic_oneof_is_no_choice_of_answers() {
        let root = std::env::temp_dir().join(format!("protocol-doc-{}", std::process::id()));
        let dir = root.join("ironflowx/v1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("execution.proto"),
            r#"syntax = "proto3";
package ironflowx.v1;
service ExecutionService {
  rpc Choose(Empty) returns (Chosen);
  rpc Wait(Empty) returns (Waited);
}
message Empty {}
message Chosen {
  oneof answer { Empty yes = 1; Empty no = 2; }
  optional uint32 hint = 3;
}
message Waited { optional uint32 due = 1; }
"#,
        )
        .unwrap();
        let set = protox::Compiler::new([&root])
            .unwrap()
            .include_imports(true)
            .open_files(["ironflowx/v1/execution.proto"])
            .unwrap()
            .encode_file_descriptor_set();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            listed(&answers(&set).unwrap()),
            sorted(vec![
                ("Choose", false, "yes"),
                ("Choose", false, "no"),
                ("Wait", false, "due")
            ])
        );
    }

    #[test]
    fn a_kind_counts_in_any_case_and_each_one_named() {
        let architecture = "### Refusal reasons\n\n| Operation | Reason | Rule |\n|---|---|---|\n\
            | `a` | `low` | a conflict |\n| `b` | `both` | `Conflict`, then `Unavailable` |\n\
            | `c` | `none` | `Invalid` |\n";
        let found: Vec<_> = reasons(architecture)
            .unwrap()
            .into_iter()
            .map(|r| (r.kind, r.name))
            .collect();
        assert_eq!(
            found,
            [
                ("Conflict", "low".to_owned()),
                ("Conflict", "both".to_owned()),
                ("Unavailable", "both".to_owned())
            ]
        );
    }

    #[test]
    fn comments_and_fenced_blocks_are_not_read() {
        let protocol = format!(
            "{HEAD}{TABLE}| `A` | `a` | Do |\n\n<!--\n{TABLE}| `B` | `b` | Do |\n-->\n\n\
             ```\n{TABLE}| `C` | `c` | Do |\n```\n\n~~~\n| `D` | `d` |\n~~~\n\n\
             {TABLE}| `E` | `e` | Do | <!-- | `F` | `f` | Do | -->\n"
        );
        let calls: Vec<_> = obligations(&protocol)
            .unwrap()
            .into_iter()
            .map(|r| r.call)
            .collect();
        assert_eq!(calls, ["`A`", "`E`"]);
    }

    #[test]
    fn the_obligations_must_be_there() {
        let e = refusal(obligations(&format!(
            "## Answers\n\n{TABLE}| `A` | `a` | Do |\n"
        )));
        assert_eq!(e, r#"no <a id="obligations"></a>"#);
        let e = refusal(obligations(&format!(
            "<a id=\"obligations\"></a>\n\n{TABLE}| `A` | `a` | Do |\n"
        )));
        assert_eq!(e, r###"no "## " heading after <a id="obligations"></a>"###);
        let e = refusal(obligations(&format!("{HEAD}{TABLE}\n## Next\n")));
        assert_eq!(e, "no obligations rows");
    }

    #[test]
    fn a_row_it_cannot_read_is_refused() {
        let e = refusal(obligations(&format!("{HEAD}{TABLE}| `A` | `a` |\n")));
        assert!(
            e.starts_with("an obligations row without three cells"),
            "{e}"
        );
        let e = refusal(obligations(&format!("{HEAD}{TABLE}| `A` | `a` | Do\n")));
        assert_eq!(e, "a table row without its closing `|`: | `A` | `a` | Do");
        let e = refusal(obligations(&format!(
            "{HEAD}Call | Answer | Do\n---|---|---\n`A` | `a` | Do\n"
        )));
        assert_eq!(e, "a table without its outer `|`s: ---|---|---");
        let e = refusal(obligations(&format!(
            "{HEAD}{TABLE}| `A` | `a` | Do |\n`B` and `b`\n"
        )));
        assert!(e.starts_with("a line right after a table"), "{e}");
        let e = refusal(obligations(&format!("{HEAD}| `A` | `a` | Do |\n\n")));
        assert!(
            e.starts_with("a table without a header and separator"),
            "{e}"
        );
        let e = refusal(reasons(
            "### Refusal reasons\n\n| Operation | Reason | Rule |\n|---|---|---|\n\
             | `a` | none | `Conflict` |\n",
        ));
        assert!(e.starts_with("a reasons row naming no reason"), "{e}");
    }

    /// "A value or list has one source": each text that states `REASONED_KINDS` writes them as
    /// `kinds_text` does.
    #[test]
    fn every_text_names_the_reasoned_kinds() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let kinds = kinds_text();
        for path in [
            "ci/protocol-doc.sh",
            "ci/doc-pins.sh",
            "ci/README.md",
            ".github/workflows/ci.yml",
            "docs/protocol.md",
            "ci/descriptor-check/src/main.rs",
            "ci/descriptor-check/src/protocol_doc.rs",
        ] {
            let text = std::fs::read_to_string(root.join(path)).unwrap();
            let joined = text.replace("\n//! ", " ").replace("\n# ", " ");
            assert!(joined.contains(&kinds), "{path} does not say {kinds}");
        }
    }
}
