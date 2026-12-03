//! OPR-9: the `ExecutionService` descriptor is byte for byte foundation's at `v0.4.0`.
//!
//! Usage: `descriptor-check <v0.4.0 proto root> (--exported | <proto root>...)`
//!
//! `--exported` checks `ironflowx_proto::wire::FILE_DESCRIPTOR_SET`, the set the proto crate's
//! build script compiled and its wire code carries, or the file `DESCRIPTOR_CHECK_EXPORTED` names
//! in its place; proto roots, a compilation of them: the fixtures. A set a descriptor pool would
//! refuse (a file twice, an import missing, a symbol twice, a name unresolved) is refused.
//! `--write-defective <dir>` writes the defective exports `purity` serves in its place.
//!
//! Compiles `ironflowx/v1/execution.proto` from each side with protox, the compiler
//! `ironflowx-proto`'s build script uses, without source info, so comments and positions do not
//! count. The candidate's include roots are searched in order, so a fixture can hold only its own
//! `execution.proto`. Then:
//!
//! - `execution.proto`'s file descriptor (its service, its methods and their options, its
//!   messages, imports and file options) must be the reference's, byte for byte;
//! - so must every message and enum of another file that its messages reach, transitively
//!   (`Claim.event` reaches `Event`, which reaches `Timestamp`), but for `EXEMPT`: the fields
//!   added after `v0.4.0` by decisions that predate OPR-9, each of which must still be there,
//!   last, as it is encoded today; and each such type must stay in its file, whose name, package,
//!   options, syntax and edition must stand: proto2 or another file option changes a type too;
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

use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

const FILE: &str = "ironflowx/v1/execution.proto";

/// A field added to a reached type after `v0.4.0`, by a decision that predates OPR-9.
struct Exempt {
    message: &'static str,
    number: u64,
    name: &'static str,
    why: &'static str,
    /// Its `FieldDescriptorProto` as protox encodes it, in hex: any change to it (its type, its
    /// label, its JSON name) is a change to the shape, and the message then differs.
    encoded: &'static str,
}

const EXEMPT: [Exempt; 2] = [
    // `optional string content_type = 9 [json_name = "content_type"]`, the 4th oneof (synthetic).
    Exempt {
        message: ".ironflowx.v1.Event",
        number: 9,
        name: "content_type",
        why: "D138",
        encoded: "0a0c636f6e74656e745f747970651809200128094803520c636f6e74656e745f74797065880101",
    },
    // `optional string reason = 4`, the 2nd oneof (synthetic).
    Exempt {
        message: ".ironflowx.v1.ErrorInfo",
        number: 4,
        name: "reason",
        why: "D134",
        encoded: "0a06726561736f6e18042001280948015206726561736f6e880101",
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

/// `message` without the field `exempt` names: `None` when it has no field of that name and number.
/// The field must be encoded as `exempt.encoded` says; a proto3 `optional` field also brings its
/// synthetic oneof (`_<name>`), which goes with it and must be the last oneof, so no other field's
/// `oneof_index` changes. When either is not so, `message` is returned whole, and differs from
/// the reference.
/// The `OneofDescriptorProto` protox encodes for a proto3 `optional` field: its name, `_field`.
fn synthetic_oneof(field: &str) -> Vec<u8> {
    let name = format!("_{field}");
    let mut encoded = vec![0x0a, u8::try_from(name.len()).expect("a short name")];
    encoded.extend_from_slice(name.as_bytes());
    encoded
}

fn without(message: &[u8], exempt: &Exempt) -> Result<Option<Vec<u8>>> {
    let (number, name) = (exempt.number, exempt.name);
    let all = fields(message)?;
    let mut synthetic = None;
    let mut dropped = None;
    for (i, f) in all.iter().enumerate() {
        let field = f.payload.unwrap_or_default();
        if f.number == 2 && string(field, 1)? == name && uint(field, 3)? == Some(number) {
            if hex(field) != exempt.encoded {
                return Ok(Some(message.to_vec()));
            }
            dropped = Some(i);
            if uint(field, 17)? == Some(1) {
                synthetic = uint(field, 9)?;
            }
        }
    }
    let Some(dropped) = dropped else {
        return Ok(None);
    };
    // Added last, and kept last: a field moved after it changes the order.
    if all.iter().skip(dropped + 1).any(|f| f.number == 2) {
        return Ok(Some(message.to_vec()));
    }
    let oneofs: Vec<usize> = (0..all.len()).filter(|&i| all[i].number == 8).collect();
    let oneof = match synthetic {
        None => None,
        Some(index) => {
            let at = usize::try_from(index)
                .ok()
                .and_then(|k| oneofs.get(k).copied());
            match at {
                // Last, and nothing but its name: an option on it would change the descriptor.
                Some(at)
                    if Some(&at) == oneofs.last()
                        && all[at].payload == Some(synthetic_oneof(name).as_slice()) =>
                {
                    Some(at)
                }
                _ => return Ok(Some(message.to_vec())),
            }
        }
    };
    let mut out = Vec::new();
    for (i, f) in all.iter().enumerate() {
        if i != dropped && Some(i) != oneof {
            out.extend_from_slice(f.raw);
        }
    }
    Ok(Some(out))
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
    let new = keyed(&candidate.file, &named)?;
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
        found.push(format!("{FILE} is not byte for byte v0.4.0's (OPR-9)"));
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
        if let (Some(bytes), Some(exempt)) = (&new_bytes, EXEMPT.iter().find(|e| e.message == name))
        {
            let (number, field, why) = (exempt.number, exempt.name, exempt.why);
            match without(bytes, exempt)? {
                Some(rest) => new_bytes = Some(rest),
                None => {
                    found.push(format!(
                        "{name}: its field {field} = {number} ({why}) is gone"
                    ));
                    continue;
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
            "a type {FILE} reaches is not byte for byte v0.4.0's (OPR-9)"
        ));
    }
    Ok(found)
}

/// A length-delimited field `number` holding `payload`, encoded.
fn delimited(number: u64, payload: &[u8]) -> Vec<u8> {
    fn put(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push(u8::try_from(value & 0x7f).expect("seven bits") | 0x80);
            value >>= 7;
        }
        out.push(u8::try_from(value).expect("seven bits"));
    }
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
/// - `oneof-options.binpb`: with options, empty, on `Event`'s synthetic `_content_type` oneof.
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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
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
    let usage = "usage: descriptor-check <v0.4.0 proto root> (--exported | <proto root>...), or \
                 descriptor-check --write-defective <dir>";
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
            println!("execution-descriptor: {FILE} and the types it reaches are v0.4.0's");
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
