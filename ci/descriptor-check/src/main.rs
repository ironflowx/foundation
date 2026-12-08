//! OPR-9: the `ExecutionService` descriptor is byte for byte foundation's at `v0.5.0`, but for
//! the additions 0.6 lists.
//!
//! Usage: `descriptor-check <v0.5.0 proto root> (--exported | <proto root>...)`
//!
//! `--exported` checks `ironflowx_proto::wire::FILE_DESCRIPTOR_SET`, the set the proto crate's
//! build script compiled and its wire code carries, or the file `DESCRIPTOR_CHECK_EXPORTED` names
//! in its place; proto roots, a compilation of them: the fixtures. A set a descriptor pool would
//! refuse (a file twice, an import missing, a symbol twice, a name unresolved) is refused.
//! `--write-defective <dir>` writes the defective exports `purity` serves in its place.
//!
//! TMR-11, for every message of the published set, not only what `ExecutionService` reaches:
//! `--fields <v0.5.0 proto root> <committed> <proto root>...` lists every field and extension of
//! every `.proto` file under the roots (`field_lines`) and fails unless the list is `committed`'s
//! and holds every one of `v0.5.0`'s; `--write-fields <committed> <proto root>...` writes it, and
//! refuses when a line already there is gone (`ci/proto-fields.sh`).
//!
//! Compiles `ironflowx/v1/execution.proto` from each side with protox, the compiler
//! `ironflowx-proto`'s build script uses, without source info, so comments and positions do not
//! count. The candidate's include roots are searched in order, so a fixture can hold only its own
//! `execution.proto`. Then:
//!
//! - `execution.proto`'s file descriptor (its service, its methods and their options, its
//!   messages, imports and file options) must be the reference's, byte for byte, but for `ADDED`
//!   and `NEW`: the fields and messages added after `v0.5.0` that the 0.6 PRD's "Amends" table
//!   lists, each exactly as it is encoded today, a field last in its message, any of them absent
//!   but a field in a oneof another addition brings, which comes only with that one, and a field
//!   whose encoding names a oneof's index after one another addition brings (`timeout_seconds`'s
//!   synthetic oneof follows `sleep`), which also comes only with that one: without it the index
//!   shifts, and the message differs;
//! - so must every message and enum of another file that its messages reach, transitively
//!   (`Claim.event` reaches `Event`, which reaches `Timestamp`), but for `ADDED`; and each such
//!   type must stay in its file, whose name, package, options, syntax and edition must stand:
//!   proto2 or another file option changes a type too;
//! - every extension a file declares, the custom options among them, must stand: the descriptors
//!   carry their values by number, so `summary` turned to `bytes` would change what they mean.
//!   New extensions may come.
//!
//! The descriptors are compared as protox encodes them, parsed only far enough to name what
//! differs: custom options (`cli`, `summary`, `example`) are extensions, which a decode into
//! `prost-types` would drop.
//!
//! Exits 0 when they match, 1 with one line per difference, 2 when it cannot compare, a set a
//! pool would refuse among them.
//!
//! `--protocol-doc <protocol.md> <architecture.md>`: `ci/protocol-doc.sh`'s check that the
//! protocol's obligations have a row for each answer of the exported set and each `Conflict` or
//! `Unavailable` reason (#399); `protocol_doc` writes out its rules.

use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

mod protocol_doc;

const FILE: &str = "ironflowx/v1/execution.proto";

/// A field added after `v0.5.0` by a decision the 0.6 PRD's "Amends" table lists, to a message
/// of `FILE` or of a type it reaches.
struct Added {
    /// The message's full name.
    message: &'static str,
    number: u64,
    name: &'static str,
    /// Its `FieldDescriptorProto` as protox encodes it, in hex: any change to it (its type, its
    /// label, its JSON name, its oneof) is a change to the shape, and the message then differs.
    encoded: &'static str,
    /// The `OneofDescriptorProto` of a oneof it brings, in hex, which no other field may share;
    /// `None` for a field in no oneof, or in one the reference has. A proto3 `optional` field
    /// brings its synthetic oneof (`_<name>`) either way.
    oneof: Option<&'static str>,
}

const ADDED: [Added; 5] = [
    // T5: `optional uint32 timeout_seconds = 8 [json_name = "timeout_seconds"]`, last, with its
    // synthetic oneof after `sleep` and `_input`; it comes off before the sleep fields.
    Added {
        message: ".ironflowx.v1.BeginStepRequest",
        number: 8,
        name: "timeout_seconds",
        encoded: "0a0f74696d656f75745f7365636f6e647318082001280d4802520f74696d656f75745f7365636f6e6473880101",
        oneof: Some("0a105f74696d656f75745f7365636f6e6473"),
    },
    // T4: `google.protobuf.Timestamp sleep_until = 7 [json_name = "sleep_until"]`, in the oneof
    // `sleep` that `sleep_seconds` brings, so it comes off before that one.
    Added {
        message: ".ironflowx.v1.BeginStepRequest",
        number: 7,
        name: "sleep_until",
        encoded: "0a0b736c6565705f756e74696c18072001280b321a2e676f6f676c652e70726f746f6275662e54696d657374616d704800520b736c6565705f756e74696c",
        oneof: None,
    },
    // T4: `oneof sleep { uint32 sleep_seconds = 6 [json_name = "sleep_seconds"]; }`, its 1st oneof.
    Added {
        message: ".ironflowx.v1.BeginStepRequest",
        number: 6,
        name: "sleep_seconds",
        encoded: "0a0d736c6565705f7365636f6e647318062001280d4800520d736c6565705f7365636f6e6473",
        oneof: Some("0a05736c656570"),
    },
    // T4: `Sleeping sleeping = 5`, in the oneof `answer`.
    Added {
        message: ".ironflowx.v1.BeginStepResponse",
        number: 5,
        name: "sleeping",
        encoded: "0a08736c656570696e6718052001280b32162e69726f6e666c6f77782e76312e536c656570696e6748005208736c656570696e67",
        oneof: None,
    },
    // T9: `optional google.protobuf.Timestamp timeout_at = 2 [json_name = "timeout_at"]`.
    Added {
        message: ".ironflowx.v1.StepRun",
        number: 2,
        name: "timeout_at",
        encoded: "0a0a74696d656f75745f617418022001280b321a2e676f6f676c652e70726f746f6275662e54696d657374616d704800520a74696d656f75745f6174880101",
        oneof: Some("0a0b5f74696d656f75745f6174"),
    },
];

/// A message added to `FILE` after `v0.5.0` that the 0.6 PRD's "Amends" table lists, with its
/// `DescriptorProto` as protox encodes it, in hex.
struct New {
    name: &'static str,
    encoded: &'static str,
}

const NEW: [New; 1] = [
    // T4: `message Sleeping { google.protobuf.Timestamp due_at = 1 [json_name = "due_at"]; }`
    New {
        name: "Sleeping",
        encoded: "0a08536c656570696e6712320a066475655f617418012001280b321a2e676f6f676c652e70726f746f6275662e54696d657374616d7052066475655f6174",
    },
];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

type Result<T> = std::result::Result<T, String>;

/// One field of an encoded message: its number, its whole encoding (tag included) and, for a
/// length-delimited field, its payload.
#[derive(Clone)]
struct Field<'a> {
    number: u64,
    raw: &'a [u8],
    payload: Option<&'a [u8]>,
}

fn varint(bytes: &[u8], at: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at).ok_or("a varint runs past its message")?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err("a varint is longer than ten bytes".into())
}

fn fields(bytes: &[u8]) -> Result<Vec<Field<'_>>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        let tag = varint(bytes, &mut at)?;
        let payload = match tag & 7 {
            0 => {
                varint(bytes, &mut at)?;
                None
            }
            1 => {
                at += 8;
                None
            }
            2 => {
                let len = usize::try_from(varint(bytes, &mut at)?).map_err(|e| e.to_string())?;
                let end = at.checked_add(len).ok_or("a length overflows")?;
                let payload = bytes.get(at..end).ok_or("a field runs past its message")?;
                at = end;
                Some(payload)
            }
            5 => {
                at += 4;
                None
            }
            wire => return Err(format!("wire type {wire} is not one a descriptor uses")),
        };
        let raw = bytes
            .get(start..at)
            .ok_or("a field runs past its message")?;
        out.push(Field {
            number: tag >> 3,
            raw,
            payload,
        });
    }
    Ok(out)
}

/// The payloads of every length-delimited field `number` of a message.
fn payloads(bytes: &[u8], number: u64) -> Result<Vec<&[u8]>> {
    Ok(fields(bytes)?
        .into_iter()
        .filter(|f| f.number == number)
        .filter_map(|f| f.payload)
        .collect())
}

fn string(bytes: &[u8], number: u64) -> Result<String> {
    let found = payloads(bytes, number)?;
    let last = found.last().copied().unwrap_or_default();
    String::from_utf8(last.to_vec()).map_err(|e| e.to_string())
}

fn uint(bytes: &[u8], number: u64) -> Result<Option<u64>> {
    let mut found = None;
    for f in fields(bytes)?.into_iter().filter(|f| f.number == number) {
        let mut at = 0;
        let mut tag_and_value = f.raw;
        varint(tag_and_value, &mut at)?;
        tag_and_value = &tag_and_value[at..];
        at = 0;
        found = Some(varint(tag_and_value, &mut at)?);
    }
    Ok(found)
}

/// A compiled `execution.proto` and every type of every file it imports, by full name.
struct Side {
    file: Vec<u8>,
    /// Full name ("`.package.Message`") → (defining file, encoded descriptor).
    types: BTreeMap<String, (String, Vec<u8>)>,
    /// File name → what of the file bears on every type in it: its name, package, options, syntax
    /// and edition (`HEADER`), so a type cannot move to a proto2 file, or to a file with other
    /// options, unseen. Its imports and its other types may change.
    headers: BTreeMap<String, Vec<u8>>,
    /// Full name → encoded descriptor of each extension a file declares: the custom options
    /// (`cli`, `summary`, `example`, `json_text`), whose values the descriptors carry by number.
    extensions: BTreeMap<String, Vec<u8>>,
}

/// The fields of a file descriptor that bear on every type in it.
const HEADER: [u64; 5] = [1, 2, 8, 12, 14];

fn compile(roots: &[String]) -> Result<Side> {
    let set = protox::Compiler::new(roots)
        .map_err(|e| format!("{roots:?}: {e}"))?
        .include_imports(true)
        .include_source_info(false)
        .open_files([FILE])
        .map_err(|e| format!("{roots:?}: {e:?}"))?
        .encode_file_descriptor_set();
    side(&set).map_err(|e| format!("{roots:?}: {e}"))
}

/// A side from an encoded `FileDescriptorSet`, each file's source info (field 9) dropped.
fn side(set: &[u8]) -> Result<Side> {
    let mut file = None;
    let mut types = BTreeMap::new();
    let mut headers = BTreeMap::new();
    let mut extensions = BTreeMap::new();
    // What a descriptor pool an executor builds from the set refuses: a file twice, an import
    // the set lacks. Each would let a declaration here be another than the one compared.
    let mut names = BTreeSet::new();
    let mut imports = Vec::new();
    for proto in payloads(set, 1)? {
        let name = string(proto, 1)?;
        if !names.insert(name.clone()) {
            return Err(format!("the set holds {name} twice"));
        }
        for dependency in payloads(proto, 3)? {
            let dependency = std::str::from_utf8(dependency).map_err(|e| e.to_string())?;
            imports.push((name.clone(), dependency.to_owned()));
        }
        let package = string(proto, 2)?;
        let prefix = if package.is_empty() {
            String::new()
        } else {
            format!(".{package}")
        };
        for message in payloads(proto, 4)? {
            add_message(&name, &prefix, message, &mut types)?;
        }
        for e in payloads(proto, 5)? {
            types.insert(
                format!("{prefix}.{}", string(e, 1)?),
                (name.clone(), e.to_vec()),
            );
        }
        for e in payloads(proto, 7)? {
            extensions.insert(format!("{prefix}.{}", string(e, 1)?), e.to_vec());
        }
        let proto: Vec<u8> = fields(proto)?
            .into_iter()
            .filter(|f| f.number != 9)
            .flat_map(|f| f.raw.to_vec())
            .collect();
        let proto = proto.as_slice();
        let header: Vec<u8> = fields(proto)?
            .into_iter()
            .filter(|f| HEADER.contains(&f.number))
            .flat_map(|f| f.raw.to_vec())
            .collect();
        headers.insert(name.clone(), header);
        if name == FILE {
            file = Some(proto.to_vec());
        }
    }
    if let Some((name, dependency)) = imports.iter().find(|(_, d)| !names.contains(d)) {
        return Err(format!("{name} imports {dependency}, which the set lacks"));
    }
    // The rest a pool refuses: a symbol declared twice, a name nothing it imports declares.
    prost_reflect::DescriptorPool::decode(set)
        .map_err(|e| format!("a descriptor pool refuses the set: {e}"))?;
    let file = file.ok_or_else(|| format!("the set holds no {FILE}"))?;
    Ok(Side {
        file,
        types,
        headers,
        extensions,
    })
}

fn add_message(
    file: &str,
    prefix: &str,
    message: &[u8],
    types: &mut BTreeMap<String, (String, Vec<u8>)>,
) -> Result<()> {
    let full = format!("{prefix}.{}", string(message, 1)?);
    for nested in payloads(message, 3)? {
        add_message(file, &full, nested, types)?;
    }
    for e in payloads(message, 4)? {
        types.insert(
            format!("{full}.{}", string(e, 1)?),
            (file.into(), e.to_vec()),
        );
    }
    types.insert(full, (file.into(), message.to_vec()));
    Ok(())
}

/// The types `FILE`'s messages and methods name, and every type those name, transitively.
fn reached(side: &Side) -> Result<BTreeSet<String>> {
    let mut todo: Vec<String> = side
        .types
        .iter()
        .filter(|(_, (f, _))| f == FILE)
        .map(|(n, _)| n.clone())
        .collect();
    for service in payloads(&side.file, 6)? {
        for method in payloads(service, 2)? {
            todo.push(string(method, 2)?);
            todo.push(string(method, 3)?);
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(name) = todo.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some((_, bytes)) = side.types.get(&name) else {
            continue;
        };
        // A message's fields (2) and the fields of its nested types (3), at any depth.
        let mut messages = vec![bytes.as_slice()];
        while let Some(message) = messages.pop() {
            for field in payloads(message, 2)? {
                let target = string(field, 6)?;
                if !target.is_empty() {
                    todo.push(target);
                }
            }
            messages.extend(payloads(message, 3)?);
        }
    }
    Ok(seen)
}

/// The `OneofDescriptorProto` protox encodes for a proto3 `optional` field: its name, `_field`.
fn synthetic_oneof(field: &str) -> Vec<u8> {
    let name = format!("_{field}");
    let mut encoded = vec![0x0a, u8::try_from(name.len()).expect("a short name")];
    encoded.extend_from_slice(name.as_bytes());
    encoded
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

/// `message` without the field `added` names, and the oneof it brings: `None` when it has no
/// field of that name and number. The field must be encoded as `added.encoded` says, and be the
/// message's last field; the oneof it brings must be as pinned and hold no other field, and the
/// oneofs after it are renumbered, as they were before it came. When any of that is not so,
/// `message` is returned whole, and differs from the reference.
fn without(message: &[u8], added: &Added) -> Result<Option<Vec<u8>>> {
    let (number, name) = (added.number, added.name);
    let all = fields(message)?;
    let mut dropped = None;
    for (i, f) in all.iter().enumerate() {
        let field = f.payload.unwrap_or_default();
        if f.number == 2 && string(field, 1)? == name && uint(field, 3)? == Some(number) {
            if hex(field) != added.encoded {
                return Ok(Some(message.to_vec()));
            }
            dropped = Some(i);
        }
    }
    let Some(dropped) = dropped else {
        return Ok(None);
    };
    // Added last, and kept last: a field moved after it changes the order.
    if all.iter().skip(dropped + 1).any(|f| f.number == 2) {
        return Ok(Some(message.to_vec()));
    }
    let field = all[dropped].payload.unwrap_or_default();
    let brings = if uint(field, 17)? == Some(1) {
        Some(synthetic_oneof(name))
    } else {
        added.oneof.map(unhex)
    };
    let oneofs: Vec<usize> = (0..all.len()).filter(|&i| all[i].number == 8).collect();
    let oneof = match brings {
        None => None,
        Some(pinned) => {
            let index = uint(field, 9)?;
            let at = index
                .and_then(|k| usize::try_from(k).ok())
                .and_then(|k| oneofs.get(k).copied());
            let shared = all.iter().enumerate().any(|(i, f)| {
                i != dropped
                    && f.number == 2
                    && uint(f.payload.unwrap_or_default(), 9).ok().flatten() == index
            });
            match (index, at) {
                // Nothing but its name: an option on it would change the descriptor.
                (Some(index), Some(at))
                    if !shared && all[at].payload == Some(pinned.as_slice()) =>
                {
                    Some((index, at))
                }
                _ => return Ok(Some(message.to_vec())),
            }
        }
    };
    let mut out = Vec::new();
    for (i, f) in all.iter().enumerate() {
        if i == dropped || oneof.is_some_and(|(_, at)| at == i) {
            continue;
        }
        let payload = f.payload.unwrap_or_default();
        let index = if f.number == 2 {
            uint(payload, 9)?
        } else {
            None
        };
        match (oneof, index) {
            (Some((gone, _)), Some(k)) if k > gone => {
                let renumbered = edited(payload, |g| {
                    Ok(Some(if g.number == 9 {
                        tagged_varint(9, k - 1)
                    } else {
                        g.raw.to_vec()
                    }))
                })?;
                out.extend(delimited(2, &renumbered));
            }
            _ => out.extend_from_slice(f.raw),
        }
    }
    Ok(Some(out))
}

/// `FILE`'s descriptor without the additions `ADDED` and `NEW` list in its own messages.
fn allowed(file: &[u8]) -> Result<Vec<u8>> {
    let package = string(file, 2)?;
    edited(file, |f| {
        let payload = f.payload.unwrap_or_default();
        if f.number != 4 {
            return Ok(Some(f.raw.to_vec()));
        }
        let name = string(payload, 1)?;
        if NEW
            .iter()
            .any(|n| n.name == name && n.encoded == hex(payload))
        {
            return Ok(None);
        }
        let full = format!(".{package}.{name}");
        let mut message = payload.to_vec();
        for added in ADDED.iter().filter(|a| a.message == full) {
            if let Some(rest) = without(&message, added)? {
                message = rest;
            }
        }
        Ok(Some(delimited(4, &message)))
    })
}

/// A message's fields keyed for a diff: entries of `named` fields by their name, the rest by
/// number and their count among fields of that number ("field 3 #2", the second import).
fn keyed<'a>(bytes: &'a [u8], named: &[(u64, &str)]) -> Result<Vec<(String, Field<'a>)>> {
    let mut out = Vec::new();
    let mut seen: BTreeMap<u64, usize> = BTreeMap::new();
    for f in fields(bytes)? {
        let count = seen.entry(f.number).or_default();
        *count += 1;
        let key = match named.iter().find(|(n, _)| *n == f.number) {
            Some((_, what)) => format!("{what} {}", string(f.payload.unwrap_or_default(), 1)?),
            None => format!("field {} #{count}", f.number),
        };
        out.push((key, f));
    }
    Ok(out)
}

/// One line per item new, gone, changed or moved between `old` and `new`.
fn diff(context: &str, old: &[(String, Field<'_>)], new: &[(String, Field<'_>)]) -> Vec<String> {
    let mut out = Vec::new();
    let old_map: BTreeMap<_, _> = old.iter().map(|(k, f)| (k.as_str(), f.raw)).collect();
    let new_map: BTreeMap<_, _> = new.iter().map(|(k, f)| (k.as_str(), f.raw)).collect();
    for (key, _) in old {
        if !new_map.contains_key(key.as_str()) {
            out.push(format!("{context}: {key} is gone"));
        }
    }
    for (key, raw) in new {
        match old_map.get(key.as_str()) {
            None => out.push(format!("{context}: {key} is new")),
            Some(was) if *was != raw.raw => out.push(format!("{context}: {key} differs")),
            Some(_) => {}
        }
    }
    let common = |side: &[(String, Field<'_>)], other: &BTreeMap<&str, &[u8]>| -> Vec<String> {
        side.iter()
            .map(|(k, _)| k.clone())
            .filter(|k| other.contains_key(k.as_str()))
            .collect()
    };
    if out.is_empty() && common(old, &new_map) != common(new, &old_map) {
        out.push(format!("{context}: the order differs"));
    }
    if out.is_empty() && old.len() != new.len() {
        out.push(format!("{context}: an entry repeats"));
    }
    out
}

/// The payload of the entry keyed `key`, or nothing.
fn pick<'a>(side: &[(String, Field<'a>)], key: &str) -> &'a [u8] {
    side.iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, f)| f.payload)
        .unwrap_or_default()
}

fn compare(reference: &Side, candidate: &Side) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let named = [(4, "message"), (5, "enum"), (6, "service")];
    let old = keyed(&reference.file, &named)?;
    let file = allowed(&candidate.file)?;
    let new = keyed(&file, &named)?;
    for line in diff(FILE, &old, &new) {
        // A changed service names its changed methods too.
        if let Some(service) = line
            .strip_suffix(" differs")
            .and_then(|l| l.split("service ").nth(1))
        {
            let key = format!("service {service}");
            let methods = [(2, "rpc")];
            let (o, n) = (
                keyed(pick(&old, &key), &methods)?,
                keyed(pick(&new, &key), &methods)?,
            );
            found.extend(diff(&format!("{FILE}: service {service}"), &o, &n));
        }
        found.push(line);
    }
    if !found.is_empty() {
        // The file's own types differ: the reached set would repeat them.
        found.push(format!(
            "{FILE} is not byte for byte v0.5.0's, but for the additions 0.6 lists (OPR-9)"
        ));
        return Ok(found);
    }
    let (old_reached, new_reached) = (reached(reference)?, reached(candidate)?);
    for name in old_reached.union(&new_reached) {
        let in_file = |side: &Side| side.types.get(name).is_some_and(|(f, _)| f == FILE);
        if in_file(reference) || in_file(candidate) {
            continue;
        }
        let (old, new) = (reference.types.get(name), candidate.types.get(name));
        let old_bytes = old
            .filter(|_| old_reached.contains(name))
            .map(|(_, b)| b.clone());
        let mut new_bytes = new
            .filter(|_| new_reached.contains(name))
            .map(|(_, b)| b.clone());
        if let Some(bytes) = &mut new_bytes {
            for added in ADDED.iter().filter(|a| a.message == name) {
                if let Some(rest) = without(bytes, added)? {
                    *bytes = rest;
                }
            }
        }
        match (old_bytes, new_bytes) {
            (Some(_), None) => found.push(format!("{name}: no longer reached")),
            (None, Some(_)) => found.push(format!("{name}: newly reached")),
            (Some(o), Some(n)) if o != n => found.push(format!("{name}: differs")),
            (Some(_), Some(_)) => {
                let file_of = |side: &Side| {
                    let file = side
                        .types
                        .get(name)
                        .map(|(f, _)| f.clone())
                        .unwrap_or_default();
                    let header = side.headers.get(&file).cloned().unwrap_or_default();
                    (file, header)
                };
                let ((old_file, old_header), (new_file, new_header)) =
                    (file_of(reference), file_of(candidate));
                if old_file != new_file {
                    found.push(format!("{name}: moved from {old_file} to {new_file}"));
                } else if old_header != new_header {
                    found.push(format!("{name}: its file {new_file} differs in its header"));
                }
            }
            _ => {}
        }
    }
    // The custom options are read by number, so their definitions must stand. New ones may come.
    for (name, old) in &reference.extensions {
        match candidate.extensions.get(name) {
            None => found.push(format!("extension {name}: is gone")),
            Some(new) if new != old => found.push(format!("extension {name}: differs")),
            Some(_) => {}
        }
    }
    if !found.is_empty() {
        found.push(format!(
            "a type {FILE} reaches is not byte for byte v0.5.0's, but for the additions 0.6 lists \
             (OPR-9)"
        ));
    }
    Ok(found)
}

fn put(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).expect("seven bits") | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("seven bits"));
}

/// A varint field `number` holding `value`, encoded.
fn tagged_varint(number: u64, value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    put(&mut out, number << 3);
    put(&mut out, value);
    out
}

/// A length-delimited field `number` holding `payload`, encoded.
fn delimited(number: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    put(&mut out, number << 3 | 2);
    put(&mut out, u64::try_from(payload.len()).expect("a length"));
    out.extend_from_slice(payload);
    out
}

/// `message` with each field `edit` maps to `Some` re-encoded as that, and each it maps to `None`
/// dropped. It sees each field's number and payload; a field it does not touch it returns whole.
fn edited(
    message: &[u8],
    mut edit: impl FnMut(&Field<'_>) -> Result<Option<Vec<u8>>>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for f in fields(message)? {
        if let Some(raw) = edit(&f)? {
            out.extend(raw);
        }
    }
    Ok(out)
}

/// `message` with the length-delimited field `number` whose name (its field 1) is `name` passed
/// through `edit`, and every other field as it was.
fn edited_named(
    message: &[u8],
    number: u64,
    name: &str,
    mut edit: impl FnMut(&[u8]) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    edited(message, |f| match f.payload {
        Some(payload) if f.number == number && string(payload, 1)? == name => {
            Ok(Some(delimited(number, &edit(payload)?)))
        }
        _ => Ok(Some(f.raw.to_vec())),
    })
}

/// Writes into `dir` sets made from the exported one, each of which `--exported` must refuse when
/// served in its place (`DESCRIPTOR_CHECK_EXPORTED`):
///
/// - `without-options.binpb`: the set a decode into `prost-types` and back leaves, without the
///   custom options it does not know;
/// - `without-dependency.binpb`: without `google/protobuf/descriptor.proto`, which `options.proto`
///   imports;
/// - `duplicate-file.binpb`: with a copy of `execution.proto` before it whose `ClaimRun` is
///   renamed;
///
/// and, edited byte by byte, so the custom options stay:
///
/// - `duplicate-symbol.binpb`: with a copy of `event.proto` under another name, so `Event` is
///   declared twice;
/// - `unresolved-import.binpb`: with `options.proto`'s import of `descriptor.proto` dropped, the
///   file still in the set, so `MethodOptions` resolves to nothing;
/// - `oneof-options.binpb`: with options, empty, on `Event`'s synthetic `_content_type` oneof,
///   which `v0.5.0` has without.
fn write_defective(dir: &str) -> Result<()> {
    use prost::Message;
    let exported = ironflowx_proto::wire::FILE_DESCRIPTOR_SET;
    let write_bytes = |name: &str, bytes: &[u8]| {
        let path = format!("{dir}/{name}");
        std::fs::write(&path, bytes).map_err(|e| format!("{path}: {e}"))
    };
    let set = prost_types::FileDescriptorSet::decode(exported).map_err(|e| e.to_string())?;
    let write =
        |name: &str, set: &prost_types::FileDescriptorSet| write_bytes(name, &set.encode_to_vec());
    write("without-options.binpb", &set)?;
    let mut lacking = set.clone();
    lacking
        .file
        .retain(|f| f.name() != "google/protobuf/descriptor.proto");
    write("without-dependency.binpb", &lacking)?;
    let mut twice = set.clone();
    let at = twice
        .file
        .iter()
        .position(|f| f.name() == FILE)
        .ok_or_else(|| format!("the set holds no {FILE}"))?;
    let mut copy = twice.file[at].clone();
    for method in copy.service.iter_mut().flat_map(|s| s.method.iter_mut()) {
        if method.name() == "ClaimRun" {
            method.name = Some("TakeRun".into());
        }
    }
    twice.file.insert(at, copy);
    write("duplicate-file.binpb", &twice)?;

    let event = "ironflowx/v1/event.proto";
    let copy = payloads(exported, 1)?
        .into_iter()
        .find(|file| string(file, 1).is_ok_and(|name| name == event))
        .ok_or_else(|| format!("the set holds no {event}"))?;
    let copy = edited(copy, |f| {
        Ok(Some(match f.number {
            1 => delimited(1, b"ironflowx/v1/event_copy.proto"),
            _ => f.raw.to_vec(),
        }))
    })?;
    let mut symbol = exported.to_vec();
    symbol.extend(delimited(1, &copy));
    write_bytes("duplicate-symbol.binpb", &symbol)?;
    let unresolved =
        edited_named(exported, 1, "ironflowx/v1/options.proto", |file| {
            edited(file, |f| {
                Ok((f.number != 3
                    || f.payload != Some(b"google/protobuf/descriptor.proto".as_slice()))
                .then(|| f.raw.to_vec()))
            })
        })?;
    write_bytes("unresolved-import.binpb", &unresolved)?;
    let oneof = edited_named(exported, 1, event, |file| {
        edited_named(file, 4, "Event", |message| {
            edited_named(message, 8, "_content_type", |oneof| {
                Ok([oneof, delimited(2, &[]).as_slice()].concat())
            })
        })
    })?;
    write_bytes("oneof-options.binpb", &oneof)
}

/// Every `.proto` file under `roots`, by its path from its root, each once.
fn proto_files(roots: &[std::path::PathBuf]) -> Result<BTreeSet<String>> {
    fn walk(
        root: &std::path::Path,
        dir: &std::path::Path,
        out: &mut BTreeSet<String>,
    ) -> Result<()> {
        for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                walk(root, &path, out)?;
            } else if path.extension().is_some_and(|x| x == "proto") {
                let relative = path.strip_prefix(root).map_err(|e| e.to_string())?;
                // A proto file's name is text: one not UTF-8 is refused, not read as another.
                let name = relative
                    .to_str()
                    .ok_or_else(|| format!("{}: not a UTF-8 name", path.display()))?;
                out.insert(name.to_owned());
            }
        }
        Ok(())
    }
    let mut out = BTreeSet::new();
    for root in roots {
        walk(root, root, &mut out)?;
    }
    Ok(out)
}

/// TMR-11: one line for each field of each message (nested ones included) and each extension
/// declared in a file of `owned`: its message (an extension's, the one it extends), number, name
/// (an extension's, in full), label, type (a named type with its kind, `map` for a map's entry, so
/// a message turned enum or a map turned list differs), JSON name quoted, the oneof it is in,
/// whether it is a proto3 `optional`, whether it has presence (proto2 or proto3 alike; a singular
/// extension always has), and whether it is an extension, ordered by message and number. Field
/// options do not count: OPR-9 compares them for what executors read. Imports from outside the
/// roots, the well-known types, do not count either. A file of editions, whose presence its
/// features set, is refused.
fn field_lines(set: &[u8], owned: &BTreeSet<String>) -> Result<Vec<String>> {
    use prost::Message;
    use prost_types::field_descriptor_proto::{Label, Type};
    use prost_types::{DescriptorProto, FieldDescriptorProto, OneofDescriptorProto};
    type Lines = Vec<(String, i32, String)>;
    /// What of a field's file and set its line reads: its map entries, and whether it is proto2.
    struct Context<'a> {
        maps: &'a BTreeSet<String>,
        proto2: bool,
    }
    fn line(
        owner: &str,
        name: &str,
        f: &FieldDescriptorProto,
        oneofs: &[OneofDescriptorProto],
        context: &Context<'_>,
    ) -> String {
        let label = f.label().as_str_name().trim_start_matches("LABEL_");
        let kind = match f.r#type() {
            Type::Message if context.maps.contains(f.type_name()) => "map".to_owned(),
            other => other
                .as_str_name()
                .trim_start_matches("TYPE_")
                .to_lowercase(),
        };
        let r#type = match f.type_name() {
            "" => kind,
            named => format!("{kind} {named}"),
        };
        let mut line = format!(
            "{owner} {} {name} {} {type} json={:?}",
            f.number(),
            label.to_lowercase(),
            f.json_name()
        );
        if let Some(oneof) = f
            .oneof_index
            .and_then(|i| oneofs.get(usize::try_from(i).ok()?))
        {
            line.push_str(&format!(" oneof={}", oneof.name()));
        }
        if f.proto3_optional() {
            line.push_str(" proto3_optional");
        }
        let presence = f.label() != Label::Repeated
            && (context.proto2
                || f.proto3_optional()
                || f.oneof_index.is_some()
                || f.extendee.is_some()
                || matches!(f.r#type(), Type::Message | Type::Group));
        if presence {
            line.push_str(" presence");
        }
        line
    }
    fn extensions(
        scope: &str,
        declared: &[FieldDescriptorProto],
        context: &Context<'_>,
        out: &mut Lines,
    ) {
        for f in declared {
            let name = format!("{scope}.{}", f.name());
            let line = line(f.extendee(), &name, f, &[], context) + " extension";
            out.push((f.extendee().to_owned(), f.number(), line));
        }
    }
    fn add(prefix: &str, message: &DescriptorProto, context: &Context<'_>, out: &mut Lines) {
        let full = format!("{prefix}.{}", message.name());
        for nested in &message.nested_type {
            add(&full, nested, context, out);
        }
        extensions(&full, &message.extension, context, out);
        for f in &message.field {
            let line = line(&full, f.name(), f, &message.oneof_decl, context);
            out.push((full.clone(), f.number(), line));
        }
    }
    fn map_entries(prefix: &str, message: &DescriptorProto, maps: &mut BTreeSet<String>) {
        let full = format!("{prefix}.{}", message.name());
        for nested in &message.nested_type {
            map_entries(&full, nested, maps);
        }
        if message.options.as_ref().is_some_and(|o| o.map_entry()) {
            maps.insert(full);
        }
    }
    let prefix = |package: &str| match package {
        "" => String::new(),
        package => format!(".{package}"),
    };
    let set = prost_types::FileDescriptorSet::decode(set).map_err(|e| e.to_string())?;
    let mut maps = BTreeSet::new();
    for file in &set.file {
        for message in &file.message_type {
            map_entries(&prefix(file.package()), message, &mut maps);
        }
    }
    let mut out = Vec::new();
    for file in set.file.iter().filter(|f| owned.contains(f.name())) {
        let proto2 = match file.syntax() {
            "" | "proto2" => true,
            "proto3" => false,
            other => return Err(format!("{}: syntax {other} is not read", file.name())),
        };
        let context = Context {
            maps: &maps,
            proto2,
        };
        let prefix = prefix(file.package());
        extensions(&prefix, &file.extension, &context, &mut out);
        for message in &file.message_type {
            add(&prefix, message, &context, &mut out);
        }
    }
    out.sort();
    Ok(out.into_iter().map(|(_, _, line)| line).collect())
}

/// The field lines of every `.proto` file under the roots, each root searched in order.
fn fields_of(roots: &[String]) -> Result<Vec<String>> {
    // Absolute, in order: protox opens a name that is also a path under a relative root as that
    // root's file, so a fixture's `crates/ironflowx-proto/proto/...` would stand for another.
    // Kept as paths: a root that is not UTF-8 read as text would name another directory.
    let roots = roots
        .iter()
        .map(|root| std::fs::canonicalize(root).map_err(|e| format!("{root}: {e}")))
        .collect::<Result<Vec<_>>>()?;
    let roots = roots.as_slice();
    let owned = proto_files(roots)?;
    let set = protox::Compiler::new(roots)
        .map_err(|e| format!("{roots:?}: {e}"))?
        .include_imports(true)
        .include_source_info(false)
        .open_files(&owned)
        .map_err(|e| format!("{roots:?}: {e:?}"))?
        .encode_file_descriptor_set();
    field_lines(&set, &owned).map_err(|e| format!("{roots:?}: {e}"))
}

const FIELDS_HEADER: &str = "\
# TMR-11: every field and extension of every message of the published proto set
# (crates/ironflowx-proto/proto), one per line: message, number, name, label, type (`map` for a
# map's entry), JSON name, its oneof, whether it is a proto3 `optional`, whether it has presence,
# whether it is an extension. ci/proto-fields.sh, in purity, fails when the proto's fields are not
# these, and when a field of v0.5.0 is not here as it was. A field added is added here in the same
# change: run ci/proto-fields.sh --write, which only adds. A field listed here stays as it is:
# changing or dropping a line is a change by hand, with the maintainer's word.
";

/// The lines of `committed` but its comments, in order, or none when it does not exist.
fn committed_lines(committed: &str) -> Result<Vec<String>> {
    match std::fs::read_to_string(committed) {
        Ok(text) => Ok(text
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_owned)
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{committed}: {e}")),
    }
}

/// `--write-fields`: writes the candidate's lines to `committed`, refusing when a line already
/// there is not among them: a listed field is pinned, and only a hand edit changes it.
fn write_fields(committed: &str, candidate: &[String]) -> Result<()> {
    let lines = fields_of(candidate)?;
    let new: BTreeSet<&String> = lines.iter().collect();
    let gone: Vec<String> = committed_lines(committed)?
        .into_iter()
        .filter(|l| !new.contains(l))
        .collect();
    if !gone.is_empty() {
        return Err(format!(
            "it only adds, and these listed fields are gone or changed in the proto:\n{}\nput each \
             back as it was: a published client decodes by number; drop or change a line by hand \
             only with the maintainer's word",
            gone.join("\n")
        ));
    }
    let text = format!("{FIELDS_HEADER}{}\n", lines.join("\n"));
    // Written whole beside it, then renamed over it: a write that fails leaves the file as it was.
    // The temporary is removed on an error returned; a process killed mid-write leaves it behind.
    let temporary = format!("{committed}.{}.tmp", std::process::id());
    std::fs::write(&temporary, text)
        .and_then(|()| std::fs::rename(&temporary, committed))
        .map_err(|e| {
            let _ = std::fs::remove_file(&temporary);
            format!("{committed}: {e}")
        })
}

/// `--fields`: the lines of `v0.5.0` missing from the candidate's, and the lines in one of the
/// candidate and `committed` but not the other.
fn check_fields(reference: &str, committed: &str, candidate: &[String]) -> Result<Vec<String>> {
    let old: BTreeSet<String> = fields_of(&[reference.to_owned()])?.into_iter().collect();
    let lines = fields_of(candidate)?;
    let new: BTreeSet<&String> = lines.iter().collect();
    let listed = committed_lines(committed)?;
    let pinned: BTreeSet<&String> = listed.iter().collect();
    let mut found = Vec::new();
    let gone: Vec<&&String> = pinned.difference(&new).collect();
    let added: Vec<&&String> = new.difference(&pinned).collect();
    for line in &gone {
        found.push(format!("not in the proto: {line}"));
    }
    for line in &added {
        found.push(format!("not in {committed}: {line}"));
    }
    if !gone.is_empty() {
        found.push(format!(
            "a field {committed} lists keeps its number, name, label and type: put it back as it \
             was; drop or change its line by hand only with the maintainer's word"
        ));
    } else if !added.is_empty() {
        found.push(format!(
            "a field is new: if it is meant, run ci/proto-fields.sh --write and commit {committed} \
             with it"
        ));
    } else if listed != lines {
        found.push(format!(
            "{committed} is not as ci/proto-fields.sh --write writes it: run it"
        ));
    }
    let gone: Vec<String> = old
        .iter()
        .filter(|l| !new.contains(l))
        .map(|line| format!("v0.5.0's field is gone or changed: {line}"))
        .collect();
    if !gone.is_empty() {
        found.extend(gone);
        found.push(
            "a field of v0.5.0 keeps its number, name, label and type: a published client decodes \
             by number, so put it back as it was"
                .into(),
        );
    }
    Ok(found)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, committed, roots @ ..] = args.as_slice()
        && flag == "--write-fields"
        && !roots.is_empty()
    {
        return match write_fields(committed, roots) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("proto-fields: cannot write {committed}: {e}");
                ExitCode::from(2)
            }
        };
    }
    if let [flag, reference, committed, candidate @ ..] = args.as_slice()
        && flag == "--fields"
        && !candidate.is_empty()
    {
        return match check_fields(reference, committed, candidate) {
            Ok(found) if found.is_empty() => {
                println!(
                    "proto-fields: the proto's fields are {committed}'s, and v0.5.0's are among them"
                );
                ExitCode::SUCCESS
            }
            Ok(found) => {
                for line in found {
                    println!("proto-fields: {line}");
                }
                ExitCode::from(1)
            }
            Err(e) => {
                eprintln!("proto-fields: cannot compare: {e}");
                ExitCode::from(2)
            }
        };
    }
    if let [flag, protocol, architecture] = args.as_slice()
        && flag == "--protocol-doc"
    {
        return match protocol_doc::check(
            ironflowx_proto::wire::FILE_DESCRIPTOR_SET,
            protocol,
            architecture,
        ) {
            Ok(missing) if missing.is_empty() => {
                println!(
                    "protocol-doc: {protocol} has a row for every answer, and for every {} \
                     reason {architecture} lists",
                    protocol_doc::kinds_text()
                );
                ExitCode::SUCCESS
            }
            Ok(missing) => {
                for line in missing {
                    println!("protocol-doc: {line}");
                }
                ExitCode::from(1)
            }
            Err(e) => {
                eprintln!("protocol-doc: cannot check: {e}");
                ExitCode::from(2)
            }
        };
    }
    if let [flag, path] = args.as_slice()
        && flag == "--write-defective"
    {
        return match write_defective(path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("execution-descriptor: cannot write {path}: {e}");
                ExitCode::from(2)
            }
        };
    }
    let usage = "usage: descriptor-check <v0.5.0 proto root> (--exported | <proto root>...), \
                 descriptor-check --fields <v0.5.0 proto root> <committed> <proto root>..., \
                 descriptor-check --write-fields <committed> <proto root>..., \
                 descriptor-check --write-defective <dir>, or \
                 descriptor-check --protocol-doc <protocol.md> <architecture.md>";
    let [reference, candidate @ ..] = args.as_slice() else {
        eprintln!("{usage}");
        return ExitCode::from(2);
    };
    if candidate.is_empty() {
        eprintln!("{usage}");
        return ExitCode::from(2);
    }
    let run = || -> Result<Vec<String>> {
        let reference = compile(std::slice::from_ref(reference))?;
        // What executors are given: the set `ironflowx-proto`'s build script compiled, which its
        // wire code serves, not another compilation of the same files.
        // `DESCRIPTOR_CHECK_EXPORTED` names a file served in its place, so `purity` can show
        // this path refusing a defective export.
        let candidate = match candidate {
            [flag] if flag == "--exported" => match std::env::var("DESCRIPTOR_CHECK_EXPORTED") {
                Ok(path) => {
                    let set = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                    side(&set).map_err(|e| format!("{path}: {e}"))?
                }
                Err(_) => side(ironflowx_proto::wire::FILE_DESCRIPTOR_SET)
                    .map_err(|e| format!("ironflowx_proto::wire::FILE_DESCRIPTOR_SET: {e}"))?,
            },
            roots => compile(roots)?,
        };
        compare(&reference, &candidate)
    };
    match run() {
        Ok(found) if found.is_empty() => {
            println!(
                "execution-descriptor: {FILE} and the types it reaches are v0.5.0's, but for the \
                 additions 0.6 lists"
            );
            ExitCode::SUCCESS
        }
        Ok(found) => {
            for line in found {
                println!("execution-descriptor: {line}");
            }
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("execution-descriptor: cannot compare: {e}");
            ExitCode::from(2)
        }
    }
}
