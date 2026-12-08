//! `--protocol-doc <protocol.md> <architecture.md>`: `ci/protocol-doc.sh`'s check (#399).
//! `protocol.md`'s obligations have a row for each answer an executor can get, read from the
//! descriptor set `ironflowx-proto` exports, and for each refusal reason of kind `Conflict` or
//! `Unavailable` in `architecture.md`'s "Refusal reasons" table.

use prost_reflect::{DescriptorPool, Kind, MessageDescriptor};

const SERVICE: &str = "ironflowx.v1.ExecutionService";
/// The kinds whose reasons each need a row: what a caller must handle by reason, not by kind
/// alone.
pub const REASONED_KINDS: [&str; 2] = ["Conflict", "Unavailable"];
const OBLIGATIONS: &str = r#"<a id="obligations"></a>"#;
const REASONS: &str = "### Refusal reasons";

type Result<T> = std::result::Result<T, String>;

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
    let mut found = Vec::new();
    for method in service.methods() {
        for (item, name) in message_answers(&method.output(), false) {
            found.push(Answer {
                method: method.name().to_owned(),
                item,
                name,
            });
        }
    }
    Ok(found)
}

fn message_answers(message: &MessageDescriptor, item: bool) -> Vec<(bool, String)> {
    let oneofs: Vec<_> = message.oneofs().filter(|o| !o.is_synthetic()).collect();
    if !oneofs.is_empty() {
        return oneofs
            .iter()
            .flat_map(|o| o.fields().map(|f| (item, f.name().to_owned())))
            .collect();
    }
    message
        .fields()
        .flat_map(|f| match f.kind() {
            Kind::Message(of) if f.is_list() => message_answers(&of, true),
            _ => vec![(item, f.name().to_owned())],
        })
        .collect()
}

/// The reasons of `REASONED_KINDS` in the tables under `REASONS`: every reason a row names whose
/// Rule names the kind, as a word, backticked or not.
fn reasons(architecture: &str) -> Result<Vec<Reason>> {
    let section = architecture
        .lines()
        .skip_while(|l| l.trim() != REASONS)
        .skip(1)
        .take_while(|l| !l.starts_with('#'));
    let rows = table_rows(section)?;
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
        let mut words = rule.split(|c: char| !c.is_ascii_alphanumeric());
        let Some(kind) = words.find_map(|w| REASONED_KINDS.into_iter().find(|k| *k == w)) else {
            continue;
        };
        found.extend(reasons.into_iter().map(|name| Reason { kind, name }));
    }
    Ok(found)
}

/// The obligations' rows: those of every table from `OBLIGATIONS`' section heading to the next
/// `## ` heading.
fn obligations(protocol: &str) -> Result<Vec<Row>> {
    let mut lines = protocol.lines().skip_while(|l| l.trim() != OBLIGATIONS);
    lines.next().ok_or(format!("no {OBLIGATIONS}"))?;
    let mut lines = lines.skip_while(|l| l.trim().is_empty());
    match lines.next() {
        Some(heading) if heading.starts_with("## ") => {}
        _ => return Err(format!("no \"## \" heading after {OBLIGATIONS}")),
    }
    let mut rows = Vec::new();
    for cells in table_rows(lines.take_while(|l| !l.starts_with("## ")))? {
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

/// The body rows of every table among `lines`, each table's header and separator left out.
fn table_rows<'a>(lines: impl Iterator<Item = &'a str>) -> Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut table = Vec::new();
    for line in lines.chain([""]) {
        if let Some(cells) = cells(line) {
            table.push(cells);
            continue;
        }
        if table.is_empty() {
            continue;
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

/// A table row's cells, trimmed; `None` for a line outside a table.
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

    #[test]
    fn a_cells_names_are_its_spans_first_words() {
        assert_eq!(names("No `claim`"), ["claim"]);
        assert_eq!(names("`run { attempt, timeout_at }`"), ["run"]);
        assert_eq!(names("`Conflict`, `run_held`"), ["Conflict", "run_held"]);
        assert_eq!(names("Any call naming a lease"), Vec::<String>::new());
    }

    #[test]
    fn the_exported_set_answers_with_oneof_variants_fields_and_items() {
        let found = answers(ironflowx_proto::wire::FILE_DESCRIPTOR_SET).unwrap();
        let has = |method: &str, item: bool, name: &str| {
            found.contains(&Answer {
                method: method.to_owned(),
                item,
                name: name.to_owned(),
            })
        };
        assert!(has("BeginStep", false, "sleeping"));
        assert!(has("ClaimRun", false, "claim"));
        assert!(has("Heartbeat", true, "error"));
        assert!(has("ReleaseRun", false, "due_at"));
        assert!(!has("Heartbeat", false, "results"));
    }
}
