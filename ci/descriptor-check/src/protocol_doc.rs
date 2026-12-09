//! `--protocol-doc <protocol.md> <architecture.md>`: `ci/protocol-doc.sh`'s check (#399), and the
//! one place its rules are written out. `protocol.md`'s obligations, the tables from
//! `<a id="obligations"></a>`'s section heading to the next heading of its level or above, have:
//!
//! - a row for each answer an executor can get, read from the descriptor set `ironflowx-proto`
//!   exports, as OPR-9's check reads it: each variant of a real oneof of an `ExecutionService`
//!   method's response, or, for a response without one, each of its fields, a repeated message
//!   field standing for its message's answers, as items (a `Heartbeat` item's `renewed` and
//!   `error`). Its Call, its anchor aside, is exactly the method backticked, with ` item` for an
//!   item's, and its Answer starts with the answer's name backticked: a row for a case of a call
//!   (`BeginStep` with a sleep) or for an answer's absence (No `claim`) stands for no answer;
//! - a row for each answer `ABSENT` lists, given by leaving a field out: its Call is exactly the
//!   method, and its Answer `No` and the field backticked (No `claim`, a claim that found no run);
//! - a row for each refusal reason of kind `Conflict` or `Unavailable` (`REASONED_KINDS`) in every
//!   table under `### Refusal reasons` in `architecture.md`, before the next heading of its level
//!   or above: each reason a row names, under each kind its Rule names as a word, in any case,
//!   backticked or not. Its Answer names the kind and the reason, backticked, and nothing else,
//!   and its Call names, backticked, each operation of the reason's row (`relabel_run` is
//!   `RelabelRun`; a row `Same` has the operations of the row before it);
//! - a row for each of those kinds with no reason, or one a client does not know, which it
//!   handles by the kind ("fall back to the kind for missing or unfamiliar codes", architecture's
//!   Refusal reasons): an Answer that names the kind and nothing else backticked. An execution
//!   call's `Conflict` carries no reason (D106): that row is the one it meets.
//!
//! A row covers only when its Do cell says something. The docs are read as they render: HTML
//! comments and fenced code blocks are left out, a `\|` in a cell is a `|`, and a line a reader
//! could take for a table row, or one GitHub would render as one, but that the check would not
//! read as one, is refused rather than skipped: a row without its closing `|`, a table without
//! outer pipes, a line right after a table, a row indented as code or a list's text.
//!
//! It does not see: a row inside raw HTML other than a comment (a `<details>` block), which it
//! reads as a row; a heading written with `=` or `-` underlines, which does not end a section; and
//! whether a row's Do says the right thing.

use prost_reflect::{DescriptorPool, Kind, MessageDescriptor};

const SERVICE: &str = "ironflowx.v1.ExecutionService";
/// The kinds whose reasons each need a row: what a caller must handle by reason, not by kind
/// alone. Every text that names them says `Conflict` or `Unavailable`, as `kinds_text` builds it;
/// `every_text_names_the_reasoned_kinds` fails when one does not.
const REASONED_KINDS: [&str; 2] = ["Conflict", "Unavailable"];
/// `(method, field)`: an answer a method gives by leaving its field out. A claim that found no
/// run answers without `claim` ([Claim](../../docs/protocol.md#claim)); the descriptor cannot
/// tell that field from `CompleteRun`'s `ended`, which is always set.
/// `absent_answers_are_answers` fails when one is not an answer of the exported set.
const ABSENT: [(&str, &str); 1] = [("ClaimRun", "claim")];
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

/// A refusal reason of one of `REASONED_KINDS`, with the operations its row names, as methods.
struct Reason {
    kind: &'static str,
    name: String,
    methods: Vec<String>,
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

/// An operation as its method is named: `relabel_run` is `RelabelRun`.
fn method_name(operation: &str) -> String {
    operation
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or(String::new(), |first| {
                first.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect()
}

/// Whether `line` is a heading of `level` or above: `## x` is of level 2.
fn heading_at_most(line: &str, level: usize) -> bool {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    (1..=level).contains(&hashes) && line[hashes..].starts_with([' ', '\t'])
}

/// The reasons of `REASONED_KINDS` in the tables under `REASONS`: every reason a row names, under
/// every kind its Rule names as a word, in any case, backticked or not.
fn reasons(architecture: &str) -> Result<Vec<Reason>> {
    let lines = rendered(architecture);
    let section = lines
        .iter()
        .skip_while(|l| l.trim() != REASONS)
        .skip(1)
        .take_while(|l| !heading_at_most(l, 3));
    let rows = table_rows(section.map(String::as_str))?;
    if rows.is_empty() {
        return Err(format!("no table under '{REASONS}'"));
    }
    let mut found = Vec::new();
    let mut operations: Vec<String> = Vec::new();
    for row in rows {
        let [operation, reasons, rule] = row.as_slice() else {
            return Err(format!("a reasons row without three cells: {row:?}"));
        };
        if !operation.starts_with("Same") {
            operations = span_heads(operation);
        }
        let reasons = span_heads(reasons);
        if reasons.is_empty() {
            return Err(format!("a reasons row naming no reason: {row:?}"));
        }
        let words: Vec<_> = rule.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        for kind in REASONED_KINDS {
            if !words.iter().any(|w| w.eq_ignore_ascii_case(kind)) {
                continue;
            }
            if operations.is_empty() {
                return Err(format!("a {kind} reasons row naming no operation: {row:?}"));
            }
            found.extend(reasons.iter().map(|name| Reason {
                kind,
                name: name.clone(),
                methods: operations.iter().map(|o| method_name(o)).collect(),
            }));
        }
    }
    Ok(found)
}

/// The obligations' rows: those of every table from `OBLIGATIONS`' section heading to the next
/// heading of its level or above.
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
            .take_while(|l| !heading_at_most(l, 2))
            .map(String::as_str),
    )? {
        let [call, answer, what] = cells.as_slice() else {
            return Err(format!("an obligations row without three cells: {cells:?}"));
        };
        if what.is_empty() {
            return Err(format!(
                "an obligations row whose Do says nothing: {cells:?}"
            ));
        }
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
/// table is refused when its rows are not each `| ... |` on a line of its own, indented less than
/// four columns, followed by a blank line: GitHub renders a row without its closing `|`, a table
/// without outer pipes, and a line right after a table as one of its rows, and an indented row as
/// code or as a list's text.
fn table_rows<'a>(lines: impl Iterator<Item = &'a str>) -> Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();
    for line in lines.chain([""]) {
        let trimmed = line.trim();
        if trimmed.starts_with('|') {
            let indent = line.len() - line.trim_start().len();
            if indent >= 4 || line.starts_with('\t') {
                return Err(format!(
                    "an indented table row, which renders as code or a list's text: {trimmed}"
                ));
            }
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

/// A table row's cells, trimmed, each `\|` a `|`; `None` for a line that is not `| ... |`.
fn cells(line: &str) -> Option<Vec<String>> {
    let mut cells = vec![String::new()];
    let mut chars = line.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cells.last_mut()?.push('|');
                chars.next();
            }
            '|' => cells.push(String::new()),
            _ => cells.last_mut()?.push(c),
        }
    }
    // `| a | b |` splits into "", " a ", " b " and "": the outer pipes leave both ends empty.
    if cells.len() < 3 || !cells.first()?.is_empty() || !cells.last()?.trim().is_empty() {
        return None;
    }
    cells.pop();
    Some(cells.drain(1..).map(|c| c.trim().to_owned()).collect())
}

/// The names a cell's backticked spans start with, in order: `run { attempt }` is `run`.
fn span_heads(cell: &str) -> Vec<String> {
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
        let Answer { method, name, .. } = &answer;
        let call = answer.call();
        let covered = rows.iter().any(|row| {
            row.call == call
                && row.answer.starts_with('`')
                && span_heads(&row.answer).first() == Some(name)
        });
        if !covered {
            missing.push(format!(
                "{protocol_path} has no obligations row for {method}'s answer `{name}` \
                 (Call {call}, Answer starting `{name}`)"
            ));
        }
    }
    for (method, field) in ABSENT {
        let call = format!("`{method}`");
        let covered = rows.iter().any(|row| {
            row.call == call && row.answer.starts_with("No ") && span_heads(&row.answer) == [field]
        });
        if !covered {
            missing.push(format!(
                "{protocol_path} has no obligations row for {method} without `{field}` \
                 (Call {call}, Answer No `{field}`)"
            ));
        }
    }
    for kind in REASONED_KINDS {
        if !rows.iter().any(|row| span_heads(&row.answer) == [kind]) {
            missing.push(format!(
                "{protocol_path} has no obligations row for a refusal of kind {kind} without a \
                 reason it knows (Answer `{kind}`, no other code)"
            ));
        }
    }
    for Reason {
        kind,
        name,
        methods,
    } in reasons
    {
        let covered = rows.iter().any(|row| {
            let calls = span_heads(&row.call);
            span_heads(&row.answer) == [kind, name.as_str()]
                && methods.iter().all(|m| calls.contains(m))
        });
        if !covered {
            let calls = methods
                .iter()
                .map(|m| format!("`{m}`"))
                .collect::<Vec<_>>()
                .join(", ");
            missing.push(format!(
                "{protocol_path} has no obligations row for the {kind} reason `{name}` \
                 (Call naming {calls}, Answer `{kind}`, `{name}`)"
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
    const REASONS_HEAD: &str =
        "### Refusal reasons\n\n| Operation | Reason | Rule |\n|---|---|---|\n";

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

    /// A set compiled from one `ironflowx/v1/execution.proto` holding `proto`.
    fn compiled(proto: &str) -> Vec<u8> {
        let root = std::env::temp_dir().join(format!(
            "protocol-doc-{}-{}",
            std::process::id(),
            proto.len()
        ));
        let dir = root.join("ironflowx/v1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("execution.proto"), proto).unwrap();
        let set = protox::Compiler::new([&root])
            .unwrap()
            .include_imports(true)
            .open_files(["ironflowx/v1/execution.proto"])
            .unwrap()
            .encode_file_descriptor_set();
        std::fs::remove_dir_all(&root).unwrap();
        set
    }

    /// `check` over `protocol` and `architecture`, written to files, against the exported set.
    fn checked(protocol: &str, architecture: &str) -> Vec<String> {
        let dir = std::env::temp_dir().join(format!(
            "protocol-doc-check-{}-{}-{}",
            std::process::id(),
            protocol.len(),
            architecture.len()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (p, a) = (dir.join("protocol.md"), dir.join("architecture.md"));
        std::fs::write(&p, protocol).unwrap();
        std::fs::write(&a, architecture).unwrap();
        let found = check(
            ironflowx_proto::wire::FILE_DESCRIPTOR_SET,
            p.to_str().unwrap(),
            a.to_str().unwrap(),
        )
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let prefix = format!("{} has no obligations row for ", p.display());
        found
            .into_iter()
            .map(|l| l.strip_prefix(&prefix).unwrap_or(&l).to_owned())
            .collect()
    }

    /// Every row the exported set and `REASONS_HEAD`'s reasons below ask for, but those `drop`
    /// names by their Answer.
    fn table_without(drop: &[&str]) -> String {
        let rows = [
            "| `ClaimRun` | No `claim` | Claim again |",
            "| `ClaimRun` | `claim` | Run it |",
            "| `BeginStep` | `run` | Do it |",
            "| `BeginStep` | `completed` | Go on |",
            "| `BeginStep` | `failed` | Decide |",
            "| `BeginStep` | `ended` | Stop |",
            "| `BeginStep` | `sleeping` | Stop |",
            "| `CompleteStep` | `completed` | Go on |",
            "| `CompleteStep` | `failed` | Go on |",
            "| `FailStep` | `retry` | Stop |",
            "| `FailStep` | `failed` | Go on |",
            "| `FailStep` | `completed` | Go on |",
            "| `CompleteRun` | `ended` | Done |",
            "| `FailRun` | `retry` | Stop |",
            "| `FailRun` | `ended` | Done |",
            "| `Heartbeat` item | `renewed` | Go on |",
            "| `Heartbeat` item | `error` | Handle it |",
            "| `ReleaseRun` | `due_at` | Done |",
            "| Any call naming a lease | `Conflict` | Stop |",
            "| Any call | `Unavailable`, otherwise | Send again |",
            "| `RelabelRun` with `if_unheld` | `Conflict`, `run_held` | Wait |",
        ];
        let kept: Vec<_> = rows
            .into_iter()
            .filter(|row| {
                !drop
                    .iter()
                    .any(|d| row.split('|').nth(2).unwrap().trim() == *d)
            })
            .collect();
        format!("{HEAD}{TABLE}{}\n", kept.join("\n"))
    }

    const ARCHITECTURE: &str = "### Refusal reasons\n\n| Operation | Reason | Rule |\n\
        |---|---|---|\n| `get_run` | `other` | `Invalid` |\n| `relabel_run` | `x` | `Invalid` |\n\
        | Same | `run_held` | `Conflict` |\n";

    #[test]
    fn a_cells_names_are_its_spans_first_words() {
        assert_eq!(span_heads("No `claim`"), ["claim"]);
        assert_eq!(span_heads("`run { attempt, timeout_at }`"), ["run"]);
        assert_eq!(
            span_heads("`Conflict`, `run_held`"),
            ["Conflict", "run_held"]
        );
        assert_eq!(span_heads("Any call naming a lease"), Vec::<String>::new());
    }

    #[test]
    fn an_escaped_pipe_is_in_its_cell() {
        assert_eq!(
            cells(r"| `a \| b` | c\| |"),
            Some(vec!["`a | b`".to_owned(), "c|".to_owned()])
        );
        assert_eq!(cells(r"| a | b \|"), None);
        assert_eq!(cells("| a | b"), None);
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

    #[test]
    fn absent_answers_are_answers() {
        let found = answers(ironflowx_proto::wire::FILE_DESCRIPTOR_SET).unwrap();
        for (method, field) in ABSENT {
            assert!(
                found.iter().any(|a| a.method == method && a.name == field),
                "{method} has no answer {field}"
            );
        }
    }

    /// A proto3 `optional` beside a real oneof, and alone: its synthetic oneof is no answer, but
    /// a response without a real oneof answers with the field.
    #[test]
    fn a_synthetic_oneof_is_no_choice_of_answers() {
        let set = compiled(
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
        );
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
    fn a_set_without_the_service_is_refused() {
        let set = compiled("syntax = \"proto3\";\npackage ironflowx.v1;\nmessage Empty {}\n");
        assert_eq!(
            refusal(answers(&set)),
            "the set holds no ironflowx.v1.ExecutionService"
        );
    }

    #[test]
    fn a_kind_counts_in_any_case_and_each_one_named() {
        let architecture = format!(
            "{REASONS_HEAD}| `a_b` | `low` | a conflict |\n\
             | `b` | `both` | `Conflict`, then `Unavailable` |\n\
             | Same, but more | `same` | `Conflict` |\n| `c` | `none` | `Invalid` |\n"
        );
        let found: Vec<_> = reasons(&architecture)
            .unwrap()
            .into_iter()
            .map(|r| (r.kind, r.name, r.methods))
            .collect();
        let m = |s: &str| vec![s.to_owned()];
        assert_eq!(
            found,
            [
                ("Conflict", "low".to_owned(), m("AB")),
                ("Conflict", "both".to_owned(), m("B")),
                ("Unavailable", "both".to_owned(), m("B")),
                ("Conflict", "same".to_owned(), m("B")),
            ]
        );
    }

    /// The reasons end at the next heading of level 3 or above, not at a level 4 one.
    #[test]
    fn a_section_ends_at_its_level() {
        let architecture = format!(
            "{REASONS_HEAD}| `a` | `one` | `Conflict` |\n\n#### More\n\n\
             | Operation | Reason | Rule |\n|---|---|---|\n| `b` | `two` | `Conflict` |\n\n\
             ## Next\n\n| Operation | Reason | Rule |\n|---|---|---|\n| `c` | `three` | `Conflict` |\n"
        );
        let names: Vec<_> = reasons(&architecture)
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["one", "two"]);
        let protocol = format!(
            "{HEAD}{TABLE}| `A` | `a` | Do |\n\n### Sub\n\n{TABLE}| `B` | `b` | Do |\n\n\
             # Top\n\n{TABLE}| `C` | `c` | Do |\n"
        );
        let calls: Vec<_> = obligations(&protocol)
            .unwrap()
            .into_iter()
            .map(|r| r.call)
            .collect();
        assert_eq!(calls, ["`A`", "`B`"]);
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
        assert_eq!(
            e,
            r#"an obligations row without three cells: ["`A`", "`a`"]"#
        );
        let e = refusal(obligations(&format!("{HEAD}{TABLE}| `A` | `a` |  |\n")));
        assert_eq!(
            e,
            r#"an obligations row whose Do says nothing: ["`A`", "`a`", ""]"#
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
        assert_eq!(
            e,
            "a line right after a table, which renders as its row; leave a blank line before \
             it: `B` and `b`"
        );
        let e = refusal(obligations(&format!("{HEAD}| `A` | `a` | Do |\n\n")));
        assert_eq!(
            e,
            r#"a table without a header and separator: ["`A`", "`a`", "Do"]"#
        );
        let e = refusal(obligations(&format!(
            "{HEAD}{TABLE}| `A` | `a` | Do |\n\n    | `B` | `b` | Do |\n"
        )));
        assert_eq!(
            e,
            "an indented table row, which renders as code or a list's text: | `B` | `b` | Do |"
        );
        let e = refusal(reasons(&format!(
            "{REASONS_HEAD}| `a` | none | `Conflict` |\n"
        )));
        assert_eq!(
            e,
            r#"a reasons row naming no reason: ["`a`", "none", "`Conflict`"]"#
        );
        let e = refusal(reasons(&format!("{REASONS_HEAD}| `a` | `b` |\n")));
        assert_eq!(e, r#"a reasons row without three cells: ["`a`", "`b`"]"#);
        let e = refusal(reasons(&format!(
            "{REASONS_HEAD}| Same | `b` | `Conflict` |\n"
        )));
        assert_eq!(
            e,
            r#"a Conflict reasons row naming no operation: ["Same", "`b`", "`Conflict`"]"#
        );
    }

    #[test]
    fn every_row_asked_for_is_there() {
        assert_eq!(
            checked(&table_without(&[]), ARCHITECTURE),
            Vec::<String>::new()
        );
    }

    /// No `claim`, a kind alone and a reason's row each must be there, each under its own Call.
    #[test]
    fn each_row_it_asks_for_is_named_when_missing() {
        assert_eq!(
            checked(
                &table_without(&["No `claim`", "`Conflict`", "`Unavailable`, otherwise"]),
                ARCHITECTURE
            ),
            [
                "ClaimRun without `claim` (Call `ClaimRun`, Answer No `claim`)",
                "a refusal of kind Conflict without a reason it knows (Answer `Conflict`, no other \
                 code)",
                "a refusal of kind Unavailable without a reason it knows (Answer `Unavailable`, \
                 no other code)",
            ]
        );
        let elsewhere = table_without(&[]).replace("`RelabelRun` with", "`ClaimRun` with");
        assert_eq!(
            checked(&elsewhere, ARCHITECTURE),
            [
                "the Conflict reason `run_held` (Call naming `RelabelRun`, Answer `Conflict`, \
              `run_held`)"
            ]
        );
    }

    /// "A value or list has one source": each text that states `REASONED_KINDS` writes them as
    /// `kinds_text` does.
    #[test]
    fn every_text_names_the_reasoned_kinds() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let kinds = kinds_text();
        for path in [
            "ci/protocol-doc.sh",
            "ci/purity.sh",
            "ci/README.md",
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
