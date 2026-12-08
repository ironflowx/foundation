//! `--protocol-doc <protocol.md> <architecture.md>`: `ci/protocol-doc.sh`'s check (#399).
//! `protocol.md`'s obligations have a row for each answer an executor can get, read from the
//! descriptor set `ironflowx-proto` exports, and for each refusal reason of kind `Conflict` or
//! `Unavailable` in `architecture.md`'s "Refusal reasons" table.

use prost_reflect::{DescriptorPool, Kind, MessageDescriptor};

const SERVICE: &str = "ironflowx.v1.ExecutionService";
/// The kinds whose reasons each need a row: what a caller must handle by reason, not by kind
/// alone.
const KINDS: [&str; 2] = ["Conflict", "Unavailable"];

type Result<T> = std::result::Result<T, String>;

/// Each `(method, answer)` an executor can get: every variant of a real oneof of the method's
/// response; for a response without one, each of its fields, a repeated message field standing
/// for that message's answers (a heartbeat's items).
fn answers(set: &[u8]) -> Result<Vec<(String, String)>> {
    let pool = DescriptorPool::decode(set).map_err(|e| e.to_string())?;
    let service = pool
        .get_service_by_name(SERVICE)
        .ok_or_else(|| format!("the set holds no {SERVICE}"))?;
    let mut found = Vec::new();
    for method in service.methods() {
        for answer in message_answers(&method.output()) {
            found.push((method.name().to_owned(), answer));
        }
    }
    Ok(found)
}

fn message_answers(message: &MessageDescriptor) -> Vec<String> {
    let oneofs: Vec<_> = message.oneofs().filter(|o| !o.is_synthetic()).collect();
    if !oneofs.is_empty() {
        return oneofs
            .iter()
            .flat_map(|o| o.fields().map(|f| f.name().to_owned()))
            .collect();
    }
    message
        .fields()
        .flat_map(|f| match f.kind() {
            Kind::Message(item) if f.is_list() => message_answers(&item),
            _ => vec![f.name().to_owned()],
        })
        .collect()
}

/// The reasons of `KINDS` in the table under `### Refusal reasons`, as `(kind, reason)`.
fn reasons(architecture: &str) -> Result<Vec<(String, String)>> {
    let rows = table_after(architecture, "### Refusal reasons")
        .ok_or("no table under '### Refusal reasons'")?;
    let mut found = Vec::new();
    for row in rows {
        let [_, reason, rule] = row.as_slice() else {
            return Err(format!("a reasons row without three cells: {row:?}"));
        };
        let Some(reason) = names(reason).into_iter().next() else {
            return Err(format!("a reasons row naming no reason: {row:?}"));
        };
        let rule = names(rule);
        if let Some(kind) = KINDS.iter().find(|k| rule.contains(&k.to_string())) {
            found.push((kind.to_string(), reason));
        }
    }
    Ok(found)
}

/// The obligations' rows: those of every table from `<a id="obligations"></a>` to the next `## `
/// heading after the section's own, as `(call's names, answer's names)`.
fn obligations(protocol: &str) -> Result<Vec<(Vec<String>, Vec<String>)>> {
    let mut lines = protocol
        .lines()
        .skip_while(|l| l.trim() != r#"<a id="obligations"></a>"#);
    lines.next().ok_or(r#"no <a id="obligations"></a>"#)?;
    let mut lines = lines.skip_while(|l| l.trim().is_empty());
    match lines.next() {
        Some(heading) if heading.starts_with("## ") => {}
        _ => return Err("no \"## \" heading after <a id=\"obligations\"></a>".into()),
    }
    let mut rows = Vec::new();
    let mut header = true;
    for line in lines.take_while(|l| !l.starts_with("## ")) {
        let Some(cells) = cells(line) else {
            header = true;
            continue;
        };
        // A table's first row is its header, its second the separator.
        if header
            || cells
                .iter()
                .all(|c| c.chars().all(|c| c == '-' || c == ':'))
        {
            header = false;
            continue;
        }
        let [call, answer, _] = cells.as_slice() else {
            return Err(format!("an obligations row without three cells: {cells:?}"));
        };
        rows.push((names(call), names(answer)));
    }
    if rows.is_empty() {
        return Err("no obligations rows".into());
    }
    Ok(rows)
}

/// The body rows of the first table in the section under `heading`, before the next heading.
fn table_after(text: &str, heading: &str) -> Option<Vec<Vec<String>>> {
    let rows: Vec<_> = text
        .lines()
        .skip_while(|l| l.trim() != heading)
        .skip(1)
        .take_while(|l| !l.starts_with('#'))
        .skip_while(|l| cells(l).is_none())
        .map_while(cells)
        .skip(2)
        .collect();
    (!rows.is_empty()).then_some(rows)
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
    for (method, answer) in answers {
        let covered = rows
            .iter()
            .any(|(call, said)| call.first() == Some(&method) && said.first() == Some(&answer));
        if !covered {
            missing.push(format!(
                "{protocol_path} has no obligations row for {method}'s answer `{answer}` \
                 (Call `{method}`, Answer `{answer}` first)"
            ));
        }
    }
    for (kind, reason) in reasons {
        let covered = rows
            .iter()
            .any(|(_, said)| said.first() == Some(&kind) && said[1..].contains(&reason));
        if !covered {
            missing.push(format!(
                "{protocol_path} has no obligations row for the {kind} reason `{reason}` \
                 (Answer `{kind}`, `{reason}`)"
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
    fn the_exported_set_answers_every_execution_method() {
        let found = answers(ironflowx_proto::wire::FILE_DESCRIPTOR_SET).unwrap();
        let has = |m: &str, a: &str| found.contains(&(m.to_owned(), a.to_owned()));
        assert!(has("BeginStep", "sleeping"));
        assert!(has("ClaimRun", "claim"));
        assert!(has("Heartbeat", "error"));
        assert!(has("ReleaseRun", "due_at"));
        assert!(!has("Heartbeat", "results"));
    }
}
