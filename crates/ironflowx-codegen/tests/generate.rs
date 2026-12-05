//! What the generator writes, and each thing it refuses.

use std::path::Path;

/// The proto's own directory, for the custom options.
const PROTO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ironflowx-proto/proto");

/// The descriptor set of `body`, in a file of its own that has the custom options.
fn compile(body: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let file = format!(
        "syntax = \"proto3\";\npackage t;\nimport \"ironflowx/v1/options.proto\";\n\
         import \"google/protobuf/timestamp.proto\";\n\
         import \"google/protobuf/duration.proto\";\n{body}"
    );
    std::fs::write(dir.path().join("t.proto"), file).unwrap();
    protox::Compiler::new([dir.path(), Path::new(PROTO)])
        .unwrap()
        .include_imports(true)
        .open_file("t.proto")
        .unwrap()
        .encode_file_descriptor_set()
}

fn generate(body: &str) -> Result<String, String> {
    let out = tempfile::tempdir().unwrap();
    ironflowx_codegen::generate(&compile(body), out.path()).map_err(|e| e.to_string())?;
    Ok(std::fs::read_to_string(out.path().join("cli.rs")).unwrap())
}

/// A method `Do` with these options, whose request and answer have these fields.
fn method(options: &str, request: &str, answer: &str) -> String {
    format!(
        "service S {{ rpc Do(Req) returns (Ans) {{ {options} }} }}\n\
         message Req {{ {request} }}\nmessage Ans {{ {answer} }}"
    )
}

const CLI: &str = r#"option (ironflowx.v1.cli) = "do";"#;
const SUMMARY: &str = r#"option (ironflowx.v1.summary) = "Do it";"#;
const EXAMPLE: &str = r#"option (ironflowx.v1.example) = "{}";"#;

fn example(json: &str) -> String {
    format!("{CLI} {SUMMARY} option (ironflowx.v1.example) = {json:?};")
}

/// SRV-2: all four custom options reach the generator. An answer's oneof is a `oneOf` of its
/// members, and an `optional` field, a synthetic oneof, is none.
#[test]
fn a_method_becomes_a_command() {
    let body = r#"
        service S {
          rpc EmitAll(Req) returns (Ans) {
            option (ironflowx.v1.cli) = "events emit-all";
            option (ironflowx.v1.summary) = "Say \"hi\"";
            option (ironflowx.v1.example) = "{\"at\": \"2026-01-02T03:04:05Z\", \"data\": \"{\\\"id\\\":1}\"}";
          }
        }
        message Req {
          optional google.protobuf.Timestamp at = 1;
          optional string data = 2 [(ironflowx.v1.json_text) = true];
          repeated Item items = 3;
          string name = 4;
          message Item { int32 big = 1; bool on = 2; uint32 small = 3; }
        }
        message Ans {
          string id = 1;
          bool duplicate = 2;
          int32 version = 3;
          optional string label = 4;
          repeated Part parts = 5;
          optional Part part = 6;
          google.protobuf.Timestamp at = 7;
          repeated string texts = 8 [(ironflowx.v1.json_text) = true];
          oneof result { string ok = 9; Empty error = 10; }
        }
        message Part { repeated string names = 1; uint32 n = 2; int32 m = 3; }
        message Empty {}
    "#;
    let input = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","additionalProperties":false,"properties":{"at":{"format":"date-time","not":{"pattern":"^0000-"},"pattern":"^[0-9]{4}-[0-9]{2}-[0-9]{2}T(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\\.[0-9]{1,3}0{0,6})?(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$","type":"string"},"data":{"contentMediaType":"application/json","type":"string"},"items":{"items":{"additionalProperties":false,"properties":{"big":{"maximum":2147483647,"minimum":-2147483648,"type":"integer"},"on":{"type":"boolean"},"small":{"maximum":4294967295,"minimum":0,"type":"integer"}},"type":"object"},"type":"array"},"name":{"type":"string"}},"type":"object"}"#;
    let output = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","additionalProperties":false,"oneOf":[{"required":["ok"]},{"required":["error"]}],"properties":{"at":{"format":"date-time","not":{"pattern":"^0000-"},"pattern":"^[0-9]{4}-[0-9]{2}-[0-9]{2}T(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\\.[0-9]{1,3}0{0,6})?(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$","type":"string"},"duplicate":{"type":"boolean"},"error":{"additionalProperties":false,"properties":{},"type":"object"},"id":{"type":"string"},"label":{"type":"string"},"ok":{"type":"string"},"part":{"additionalProperties":false,"properties":{"m":{"maximum":2147483647,"minimum":-2147483648,"type":"integer"},"n":{"maximum":4294967295,"minimum":0,"type":"integer"},"names":{"items":{"type":"string"},"type":"array"}},"required":["names","n","m"],"type":"object"},"parts":{"items":{"additionalProperties":false,"properties":{"m":{"maximum":2147483647,"minimum":-2147483648,"type":"integer"},"n":{"maximum":4294967295,"minimum":0,"type":"integer"},"names":{"items":{"type":"string"},"type":"array"}},"required":["names","n","m"],"type":"object"},"type":"array"},"texts":{"items":true,"type":"array"},"version":{"maximum":2147483647,"minimum":-2147483648,"type":"integer"}},"required":["id","duplicate","version","parts","texts"],"type":"object"}"#;
    let expected = r#"// @generated by ironflowx-codegen from the proto.

/// Every method of the proto.
pub(crate) const COMMANDS: &[Command] = &[
    Command { path: "events emit-all", summary: "Say \"hi\"", rpc: "t.S/EmitAll", input: INPUT, output: OUTPUT, example: "{\"at\":\"2026-01-02T03:04:05Z\",\"data\":\"{\\\"id\\\":1}\"}", request: &[Field { name: "at", kind: Kind::Text, list: false, default: None }, Field { name: "data", kind: Kind::JsonText, list: false, default: None }, Field { name: "items", kind: Kind::Message(&[Field { name: "big", kind: Kind::Text, list: false, default: Some("0") }, Field { name: "on", kind: Kind::Bool, list: false, default: Some("false") }, Field { name: "small", kind: Kind::Text, list: false, default: Some("0") }]), list: true, default: Some("[]") }, Field { name: "name", kind: Kind::Text, list: false, default: Some("\"\"") }], answer: &[Field { name: "id", kind: Kind::Text, list: false, default: Some("\"\"") }, Field { name: "duplicate", kind: Kind::Bool, list: false, default: Some("false") }, Field { name: "version", kind: Kind::Text, list: false, default: Some("0") }, Field { name: "label", kind: Kind::Text, list: false, default: None }, Field { name: "parts", kind: Kind::Message(&[Field { name: "names", kind: Kind::Text, list: true, default: Some("[]") }, Field { name: "n", kind: Kind::Text, list: false, default: Some("0") }, Field { name: "m", kind: Kind::Text, list: false, default: Some("0") }]), list: true, default: Some("[]") }, Field { name: "part", kind: Kind::Message(&[Field { name: "names", kind: Kind::Text, list: true, default: Some("[]") }, Field { name: "n", kind: Kind::Text, list: false, default: Some("0") }, Field { name: "m", kind: Kind::Text, list: false, default: Some("0") }]), list: false, default: None }, Field { name: "at", kind: Kind::Text, list: false, default: None }, Field { name: "texts", kind: Kind::JsonText, list: true, default: Some("[]") }, Field { name: "ok", kind: Kind::Text, list: false, default: None }, Field { name: "error", kind: Kind::Message(&[]), list: false, default: None }], refusal: |v| serde_json::from_value::<wire::Req>(v).err() },
];

/// Calls the operation of `command` with `request`, in wire JSON: its answer, likewise.
pub(crate) async fn call(command: &str, client: &Client, cx: &Call, request: &str) -> Result<serde_json::Value, OpError> {
    Ok(match command {
        "events emit-all" => {
            let request: wire::Req = serde_json::from_str(request).map_err(|e| undecoded(&e))?;
            let request = request.try_into()?;
            let answer = wire::Ans::from(client.emit_all(cx, request).await?);
            serde_json::to_value(answer)
        }
        other => unreachable!("{other} is not in COMMANDS"),
    }
    .expect("a wire message is JSON"))
}
"#;
    assert_eq!(
        generate(body).unwrap(),
        expected
            .replace("INPUT", &format!("{input:?}"))
            .replace("OUTPUT", &format!("{output:?}"))
    );
}

/// Each number's schema and default.
#[test]
fn every_kind_of_number_is_known() {
    let options = format!("{CLI} {SUMMARY} {EXAMPLE}");
    use serde_json::json;
    for (kinds, accepted, refused, default) in [
        (
            ["int32", "sint32", "sfixed32"],
            [json!(i32::MIN), json!(i32::MAX)],
            [json!(-2147483649_i64), json!(2147483648_i64)],
            "0",
        ),
        (
            ["uint32", "fixed32", "uint32"],
            [json!(0), json!(u32::MAX)],
            [json!(-1), json!(4294967296_u64)],
            "0",
        ),
        (
            ["int64", "sint64", "sfixed64"],
            [json!("-9223372036854775808"), json!("9223372036854775807")],
            [json!("-9223372036854775809"), json!("9223372036854775808")],
            r#"\"0\""#,
        ),
        (
            ["uint64", "fixed64", "uint64"],
            [json!("0"), json!("18446744073709551615")],
            [json!("-1"), json!("18446744073709551616")],
            r#"\"0\""#,
        ),
    ] {
        for kind in kinds {
            let field = format!("{kind} n = 1;");
            let code = generate(&method(&options, &field, &field)).unwrap();
            let (_, schemas) = code.split_once("input: ").unwrap();
            let (input, _) = schemas.split_once(", output: ").unwrap();
            let input: String = serde_json::from_str(input).unwrap();
            let input = serde_json::from_str(&input).unwrap();
            let validator = jsonschema::validator_for(&input).unwrap();
            for value in &accepted {
                assert!(validator.is_valid(&json!({"n": value})), "{kind}: {value}");
            }
            for value in &refused {
                assert!(!validator.is_valid(&json!({"n": value})), "{kind}: {value}");
            }
            let field = format!(
                r#"&[Field {{ name: "n", kind: Kind::Text, list: false, default: Some("{default}") }}]"#
            );
            let both = format!("request: {field}, answer: {field}, ");
            assert!(code.contains(&both), "{kind}: {code}");
        }
    }
}

#[test]
fn a_method_without_an_option_is_refused() {
    for (options, why) in [
        (format!("{SUMMARY} {EXAMPLE}"), "has no (ironflowx.v1.cli)"),
        (format!("{CLI} {EXAMPLE}"), "has no (ironflowx.v1.summary)"),
        (format!("{CLI} {SUMMARY}"), "has no (ironflowx.v1.example)"),
        (
            format!(r#"option (ironflowx.v1.cli) = " "; {SUMMARY} {EXAMPLE}"#),
            "has no (ironflowx.v1.cli)",
        ),
        (
            format!(r#"{CLI} option (ironflowx.v1.summary) = ""; {EXAMPLE}"#),
            "has no (ironflowx.v1.summary)",
        ),
        (example(" "), "has no (ironflowx.v1.example)"),
        (
            format!(r#"{CLI} option (ironflowx.v1.summary) = "a\nb"; {EXAMPLE}"#),
            "its (ironflowx.v1.summary) is not one line",
        ),
    ] {
        let refused = generate(&method(&options, "", "")).unwrap_err();
        assert_eq!(refused, format!("t.S.Do: {why}"));
    }
}

/// Custom options that no file of the set defines are no options.
#[test]
fn a_method_of_a_set_without_the_options_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = "syntax = \"proto3\"; package t; message M {} service S { rpc Do(M) returns (M); }";
    std::fs::write(dir.path().join("t.proto"), file).unwrap();
    let set = protox::Compiler::new([dir.path()])
        .unwrap()
        .open_file("t.proto")
        .unwrap()
        .encode_file_descriptor_set();
    let refused = ironflowx_codegen::generate(&set, dir.path()).unwrap_err();
    assert_eq!(refused.to_string(), "t.S.Do: has no (ironflowx.v1.cli)");
}

#[test]
fn a_command_is_kebab_case_words() {
    for command in [
        "Do", "do it ", " do", "do  it", "-do", "do-", "do--it", "do -it", "do --it", "do_it",
        "do\tit", "dö",
    ] {
        let options = format!("option (ironflowx.v1.cli) = {command:?}; {SUMMARY} {EXAMPLE}");
        let refused = generate(&method(&options, "", "")).unwrap_err();
        let why = "t.S.Do: its (ironflowx.v1.cli) is not kebab-case words";
        assert_eq!(refused, why, "{command}");
    }
    for command in ["do", "do it", "emit-batch", "a b-c d"] {
        let options = format!("option (ironflowx.v1.cli) = {command:?}; {SUMMARY} {EXAMPLE}");
        let code = generate(&method(&options, "", "")).unwrap();
        assert!(code.contains(&format!("path: {command:?},")), "{code}");
    }
}

#[test]
fn two_methods_with_clashing_commands_are_refused() {
    let both = |one: &str, two: &str| {
        let options =
            |cli: &str| format!("option (ironflowx.v1.cli) = {cli:?}; {SUMMARY} {EXAMPLE}");
        generate(&format!(
            "service S {{ rpc One(M) returns (M) {{ {} }} rpc TwoTwo(M) returns (M) {{ {} }} }}\n\
             message M {{}}",
            options(one),
            options(two)
        ))
    };
    for (one, two) in [
        ("do", "do"),
        ("do", "do it"),
        ("do it", "do"),
        ("do it", "do it"),
        ("do it", "do it now"),
    ] {
        let why = "two_two: its command clashes with that of one";
        assert_eq!(both(one, two).unwrap_err(), why, "{one}, {two}");
    }
    for (one, two) in [("do", "do-it"), ("do it", "do at"), ("do it", "redo it")] {
        assert!(both(one, two).is_ok(), "{one}, {two}");
    }
}

/// SRV-12.
#[test]
fn an_example_its_schema_refuses_is_refused() {
    let request = r#"
        string name = 1;
        optional bool on = 2;
        repeated string tags = 3;
        Inner inner = 4;
        google.protobuf.Timestamp at = 5;
        int64 big = 6;
        uint32 count = 7;
        uint64 large = 8;
        int32 small = 9;
        oneof one { string left = 10; string right = 11; }
        message Inner { string id = 1; }
    "#;
    for good in [
        "{}",
        r#"{"name":"","on":true,"tags":[],"inner":{},"big":"-9","count":0,"large":"0","small":-1}"#,
        r#"{"tags":["a"],"inner":{"id":"x"},"at":"2026-01-02T03:04:05.678Z","count":4294967295}"#,
        r#"{"big":"9223372036854775807","large":"18446744073709551615","right":"a"}"#,
        r#"{"big":"-9223372036854775808","at":"0001-01-01T00:00:00Z"}"#,
        r#"{"at":"9999-12-31T23:59:59.999Z"}"#,
        r#"{"at":"2026-01-02T03:04:05.67800+02:00"}"#,
        r#"{"at":"2026-01-02T03:04:05.678000000+02:00"}"#,
        r#"{"big":"0009223372036854775807","large":"00018446744073709551615"}"#,
    ] {
        let body = method(&example(good), request, "");
        assert!(generate(&body).is_ok(), "{good}");
    }
    for bad in [
        "[]",
        "null",
        r#"{"nam":"a"}"#,
        r#"{"name":1}"#,
        r#"{"name":null}"#,
        r#"{"on":"true"}"#,
        r#"{"tags":"a"}"#,
        r#"{"tags":[1]}"#,
        r#"{"inner":{"i":"x"}}"#,
        r#"{"inner":{"id":1}}"#,
        r#"{"at":"yesterday"}"#,
        r#"{"at":"2026-01-02T03:04:05.6789Z"}"#,
        r#"{"at":"2026-01-02T03:04:05.000000001-01:00"}"#,
        r#"{"big":9}"#,
        r#"{"big":"9.5"}"#,
        r#"{"count":-1}"#,
        r#"{"count":4294967296}"#,
        r#"{"large":"-1"}"#,
        r#"{"small":2147483648}"#,
        r#"{"small":-2147483649}"#,
        r#"{"big":"9223372036854775808"}"#,
        r#"{"big":"-9223372036854775809"}"#,
        r#"{"large":"18446744073709551616"}"#,
        r#"{"at":"0000-01-01T00:00:00Z"}"#,
        r#"{"big":"0009223372036854775808"}"#,
        r#"{"at":"2000-01-01T00:00:00.0000000000Z"}"#,
        r#"{"at":"2000-01-01t00:00:00Z"}"#,
        r#"{"at":"2000-01-01T00:00:00z"}"#,
    ] {
        let refused = generate(&method(&example(bad), request, "")).unwrap_err();
        let why = "t.S.Do: its (ironflowx.v1.example) fails its schema: ";
        assert!(refused.starts_with(why), "{bad}: {refused}");
    }
    // The decoder still checks the cardinality of a oneof.
    let bad = r#"{"left":"a","right":"b"}"#;
    let refused = generate(&method(&example(bad), request, "")).unwrap_err();
    let why = "t.S.Do: its (ironflowx.v1.example) is no request: ";
    assert!(refused.starts_with(why), "{bad}: {refused}");
    let refused = generate(&method(&example("{"), "", "")).unwrap_err();
    let why = "t.S.Do: its (ironflowx.v1.example) is not JSON: ";
    assert!(refused.starts_with(why), "{refused}");
}

/// D78.
#[test]
fn a_field_is_spelled_one_way() {
    let options = format!("{CLI} {SUMMARY} {EXAMPLE}");
    for (field, name, json_name) in [
        ("string key_id = 1;", "key_id", "keyId"),
        (
            r#"string key_id = 1 [json_name = "keyId"];"#,
            "key_id",
            "keyId",
        ),
        (
            r#"string key_id = 1 [json_name = "key_Id"];"#,
            "key_id",
            "key_Id",
        ),
        ("string a_1 = 1;", "a_1", "a1"),
        ("string keyId = 1;", "keyId", "keyId"),
        (
            r#"string label = 1 [json_name = "Label"];"#,
            "label",
            "Label",
        ),
    ] {
        // In a request, an answer, and a message neither names.
        for (body, message) in [
            (method(&options, field, ""), "Req"),
            (method(&options, "", field), "Ans"),
            (
                format!("{} message Other {{ {field} }}", method(&options, "", "")),
                "Other",
            ),
            (
                method(&options, "", &format!("message In {{ {field} }}")),
                "Ans.In",
            ),
        ] {
            let why = format!("t.{message}.{name}: its json_name, {json_name}, is not snake_case");
            assert_eq!(generate(&body).unwrap_err(), why);
        }
    }
    let good = r#"string key_id = 1 [json_name = "key_id"]; string label2 = 2;"#;
    assert!(generate(&method(&options, good, good)).is_ok());
}

/// A type that has no schema and no default here is refused, never left out.
#[test]
fn a_type_the_generator_does_not_know_is_refused() {
    let options = format!("{CLI} {SUMMARY} {EXAMPLE}");
    for field in [
        "double f = 1;",
        "float f = 1;",
        "bytes f = 1;",
        "E f = 1; enum E { ZERO = 0; }",
        "map<string, string> f = 1;",
        "repeated bytes f = 1;",
        "google.protobuf.Duration f = 1;",
    ] {
        let why = "the generator does not know the type";
        for (body, at) in [
            (method(&options, field, ""), "t.Req.f"),
            (method(&options, "", field), "t.Ans.f"),
        ] {
            let refused = generate(&body).unwrap_err();
            assert!(refused.starts_with(&format!("{at}: {why} ")), "{refused}");
        }
    }
    let field = "bool f = 1 [(ironflowx.v1.json_text) = true];";
    let refused = generate(&method(&options, field, "")).unwrap_err();
    assert_eq!(refused, "t.Req.f: JSON text is a string");
}

#[test]
fn what_is_no_descriptor_set_and_where_nothing_can_be_written_are_refused() {
    let out = tempfile::tempdir().unwrap();
    let refused = ironflowx_codegen::generate(b"\x01", out.path()).unwrap_err();
    assert!(refused.to_string().starts_with("descriptor set: "));
    let set = compile("");
    assert!(ironflowx_codegen::generate(&set, out.path()).is_ok());
    let refused = ironflowx_codegen::generate(&set, &out.path().join("none")).unwrap_err();
    assert!(refused.to_string().contains("none/cli.rs: "), "{refused}");
}

/// Every schema that names a key's scopes lists all four, `execute` included (D107), and no other
/// schema has an enum: the input of `CreateKey`, a `KeyInfo` in the output of `CreateKey` and
/// `ListKeys`, and `Whoami`'s output.
#[test]
fn a_schema_of_scopes_names_all_four() {
    let set = protox::Compiler::new([Path::new(PROTO)])
        .unwrap()
        .include_imports(true)
        .open_files(["ironflowx/v1/key.proto", "ironflowx/v1/identity.proto"])
        .unwrap()
        .encode_file_descriptor_set();
    let out = tempfile::tempdir().unwrap();
    ironflowx_codegen::generate(&set, out.path()).unwrap();
    let cli = std::fs::read_to_string(out.path().join("cli.rs")).unwrap();
    let scopes = r#"\"scopes\":{\"items\":{\"enum\":[\"read\",\"write\",\"admin\",\"execute\"],\"type\":\"string\"},\"type\":\"array\"}"#;
    // Each command is one line: its input schema, then its output schema, then its example.
    let counts = |path: &str| {
        let line = cli
            .lines()
            .find(|l| l.contains(&format!("Command {{ path: \"{path}\"")))
            .unwrap_or_else(|| panic!("{path}: {cli}"));
        let input = &line[line.find(", input: ").unwrap()..line.find(", output: ").unwrap()];
        let output = &line[line.find(", output: ").unwrap()..line.find(", example: ").unwrap()];
        let enums = |s: &str| s.matches(r#"\"enum\""#).count();
        (
            input.matches(scopes).count(),
            enums(input),
            output.matches(scopes).count(),
            enums(output),
        )
    };
    assert_eq!(counts("keys create"), (1, 1, 1, 1));
    assert_eq!(counts("keys list"), (0, 0, 1, 1));
    assert_eq!(counts("keys revoke"), (0, 0, 0, 0));
    assert_eq!(counts("whoami"), (0, 0, 1, 1));
}

/// SRV-12: every method of the whole proto generates, its example checked against its schema;
/// each answer of several shapes is a `oneOf` of them, and a `bool` request field is a `Bool`
/// field, which the CLI takes as a bare flag.
#[test]
fn the_whole_proto_generates() {
    let files = [
        "environment",
        "error",
        "event",
        "execution",
        "function",
        "identity",
        "key",
        "run",
    ]
    .map(|f| format!("ironflowx/v1/{f}.proto"));
    let set = protox::Compiler::new([Path::new(PROTO)])
        .unwrap()
        .include_imports(true)
        .open_files(files)
        .unwrap()
        .encode_file_descriptor_set();
    let out = tempfile::tempdir().unwrap();
    ironflowx_codegen::generate(&set, out.path()).unwrap();
    let cli = std::fs::read_to_string(out.path().join("cli.rs")).unwrap();
    let line = |path: &str| {
        cli.lines()
            .find(|l| l.contains(&format!("Command {{ path: \"{path}\"")))
            .unwrap_or_else(|| panic!("{path}: {cli}"))
            .to_owned()
    };
    let begin = line("executions begin-step");
    let shapes = r#"\"oneOf\":[{\"required\":[\"run\"]},{\"required\":[\"completed\"]},{\"required\":[\"ended\"]},{\"required\":[\"failed\"]},{\"required\":[\"sleeping\"]}]"#;
    assert!(begin.contains(shapes), "{begin}");
    assert!(
        begin.contains(
            r#"Field { name: "once", kind: Kind::Bool, list: false, default: Some("false") }"#
        ),
        "{begin}"
    );
    // T4: the CLI takes a sleep as `--sleep-seconds` or `--sleep-until`, each a value it parses
    // as the wire's JSON, with no default.
    for field in ["sleep_seconds", "sleep_until"] {
        let whole =
            format!(r#"Field {{ name: "{field}", kind: Kind::Text, list: false, default: None }}"#);
        assert!(begin.contains(&whole), "{field}: {begin}");
    }
    // T9: a begin's `--timeout-seconds` and a put's `--step-timeout-seconds`, with no default.
    for (path, field) in [
        ("executions begin-step", "timeout_seconds"),
        ("functions put", "step_timeout_seconds"),
    ] {
        let whole =
            format!(r#"Field {{ name: "{field}", kind: Kind::Text, list: false, default: None }}"#);
        assert!(line(path).contains(&whole), "{field}: {}", line(path));
    }
    let complete = line("executions complete-step");
    assert!(
        complete
            .contains(r#"\"oneOf\":[{\"required\":[\"completed\"]},{\"required\":[\"failed\"]}]"#),
        "{complete}"
    );
    let output = |path: &str| -> serde_json::Value {
        let line = line(path);
        let start = line.find(", output: ").unwrap() + ", output: ".len();
        let literal = &line[start..line.find(", example: ").unwrap()];
        let text: String = serde_json::from_str(literal).unwrap();
        serde_json::from_str(&text).unwrap()
    };
    // A recorded step outcome holds an error or output. The error code may be absent.
    for path in [
        "executions begin-step",
        "executions complete-step",
        "executions fail-step",
    ] {
        let schema = output(path);
        let failed = &schema["properties"]["failed"];
        assert_eq!(failed["required"], serde_json::json!(["error"]), "{path}");
        assert_eq!(
            failed["properties"]["error"]["required"],
            serde_json::json!(["message"]),
            "{path}"
        );
        let completed = &schema["properties"]["completed"]["required"];
        assert_eq!(completed, &serde_json::json!(["output"]), "{path}");
    }
    for (path, answers) in [
        ("executions fail-step", vec!["retry", "failed", "completed"]),
        ("executions fail", vec!["retry", "ended"]),
    ] {
        let schema = output(path);
        let shapes: Vec<_> = answers
            .into_iter()
            .map(|field| serde_json::json!({"required": [field]}))
            .collect();
        assert_eq!(schema["oneOf"], serde_json::json!(shapes), "{path}");
        assert_eq!(
            schema["properties"]["retry"]["required"],
            serde_json::json!(["due_at"]),
            "{path}"
        );
    }
    let fail = line("executions fail");
    assert!(
        fail.contains(r#"Field { name: "final", kind: Kind::Bool, list: false, default: None }"#),
        "{fail}"
    );
    // A page's limit is at least 1, as the wire mapping reads it.
    for list in ["events list", "keys list", "functions list", "runs list"] {
        let limit = r#"\"limit\":{\"maximum\":4294967295,\"minimum\":1,\"type\":\"integer\"}"#;
        assert!(line(list).contains(limit), "{list}: {}", line(list));
    }
    let get = line("events get");
    assert!(
        get.contains(
            r#"\"oneOf\":[{\"required\":[\"event_id\"]},{\"required\":[\"idempotency_key\"]}]"#
        ),
        "{get}"
    );
    assert!(
        line("events list")
            .contains(r#"Field { name: "name", kind: Kind::Text, list: false, default: None }"#),
        "{}",
        line("events list"),
    );
    // A heartbeat's result is a renewal or an error.
    let heartbeat = line("executions heartbeat");
    let results = r#"\"oneOf\":[{\"required\":[\"renewed\"]},{\"required\":[\"error\"]}]"#;
    assert!(heartbeat.contains(results), "{heartbeat}");
    // A run's status is one of the four, in a list's filter and in what it lists; an event ID
    // filter that does not parse lists none, so it has no pattern to refuse it by.
    let runs = line("runs list");
    let statuses = r#"\"enum\":[\"queued\",\"running\",\"completed\",\"failed\"]"#;
    assert_eq!(runs.matches(statuses).count(), 2, "{runs}");
    // A listed run's ID is a run ID, as `GetRun`'s is.
    let run_id = r#"\"run_id\":{\"pattern\":\"^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$\",\"type\":\"string\"}"#;
    assert!(runs.contains(run_id), "{runs}");
    // A listed run's event ID is an event ID, unlike the filter's, and its creation time is always
    // there, as the client reads it.
    let event_id = run_id.replace("run_id", "event_id");
    assert!(runs.contains(&event_id), "{runs}");
    let required = r#"\"required\":[\"run_id\",\"function\",\"code\",\"status\",\"created_at\",\"created_by\""#;
    assert!(runs.contains(required), "{runs}");
    // A code label filter is a string, as a put's label is: the rules refuse one outside them.
    let filter = r#"\"code\":{\"type\":\"string\"},\"cursor\":{\"type\":\"string\"},\"event_id\":{\"type\":\"string\"}"#;
    assert!(runs.contains(filter), "{runs}");
    // A start's input is JSON text, and its key a string.
    let fork = line("runs fork");
    let (request, response) = fork.split_once(", output: ").unwrap();
    assert!(request.contains(run_id), "{request}");
    assert!(
        response
            .split_once(", example: ")
            .unwrap()
            .0
            .contains(run_id),
        "{response}"
    );
    let start = line("runs start");
    assert!(
        start.contains(r#"\"idempotency_key\":{\"type\":\"string\"}"#),
        "{start}"
    );
    // A fork's key is a string too, in the start's key space.
    assert!(
        request.contains(r#"\"idempotency_key\":{\"type\":\"string\"}"#),
        "{request}"
    );
    // A journal entry has one of twelve kinds. The request names the run by ID.
    let journal = line("runs journal");
    let kinds = r#"\"oneOf\":[{\"required\":[\"created\"]},{\"required\":[\"claimed\"]},{\"required\":[\"released\"]},{\"required\":[\"step_began\"]},{\"required\":[\"step_completed\"]},{\"required\":[\"step_failed\"]},{\"required\":[\"body_failed\"]},{\"required\":[\"completed\"]},{\"required\":[\"failed\"]},{\"required\":[\"forked\"]},{\"required\":[\"carried\"]},{\"required\":[\"relabelled\"]}]"#;
    assert!(journal.contains(kinds), "{journal}");
    assert!(journal.contains(run_id), "{journal}");
    assert!(journal.contains(&event_id), "{journal}");
    // A journal entry's time and maker are always printed, and so is each field a kind always
    // has; a retried step failure's due time is not.
    for required in [
        r#"\"required\":[\"number\",\"at\",\"by\"]"#,
        r#"\"required\":[\"execution\",\"lease_until\",\"lost_lease\"]"#,
        r#"\"required\":[\"execution\",\"due_at\"]"#,
        r#"\"required\":[\"execution\",\"position\",\"error\",\"attempt\",\"final\"]"#,
        r#"\"required\":[\"execution\",\"error\",\"attempt\",\"due_at\"]"#,
        r#"\"required\":[\"execution\",\"position\",\"output\"]"#,
        r#"\"required\":[\"execution\",\"output\"]"#,
        r#"\"required\":[\"execution\",\"error\",\"body_failures\"]"#,
        r#"\"required\":[\"from\",\"to\"]"#,
    ] {
        assert!(journal.contains(required), "{required}: {journal}");
    }
    // A relabel prints the run it answers and whether it changed; its request's run ID is an ID,
    // as `GetRun`'s is, and `if_unheld` a bare flag.
    let relabel = line("runs relabel");
    assert!(
        relabel.contains(r#"\"required\":[\"run\",\"changed\"]"#),
        "{relabel}"
    );
    let input = &relabel[relabel.find(", input: ").unwrap()..relabel.find(", output: ").unwrap()];
    assert!(input.contains(run_id), "{input}");
    assert!(
        input.contains(r#"\"if_unheld\":{\"type\":\"boolean\"}"#),
        "{input}"
    );
    assert!(
        relabel.contains(
            r#"Field { name: "if_unheld", kind: Kind::Bool, list: false, default: Some("false") }"#
        ),
        "{relabel}"
    );
    // An explanation always prints its run, status, reason, label and nexts, and each fact only
    // when it is set; its run ID is an ID, as its request's and its fork source's are, and its
    // status one of a run's.
    let explain = line("runs explain");
    assert!(
        explain.contains(r#"\"required\":[\"run_id\",\"status\",\"reason\",\"code\",\"next\"]"#),
        "{explain}"
    );
    assert_eq!(explain.matches(run_id).count(), 3, "{explain}");
    assert!(
        explain.contains(r#"\"enum\":[\"queued\",\"running\",\"completed\",\"failed\"]"#),
        "{explain}"
    );
    // A next prints its request as the object a client takes, and a scope a key can hold.
    let next = &output("runs explain")["properties"]["next"]["items"];
    let relabel = serde_json::json!({
        "operation": "RelabelRun",
        "request": {"run_id": "0190b5f0-0000-7000-8000-000000000001", "code": "v2", "if_unheld": true},
        "scope": "write",
        "effect": "moves the run",
    });
    assert!(jsonschema::is_valid(next, &relabel), "{next}");
    type Spoil = fn(&mut serde_json::Value);
    let spoils: [(&str, Spoil); 3] = [
        ("an array", |n| n["request"] = serde_json::json!([])),
        ("another scope", |n| n["scope"] = "everything".into()),
        ("no request", |n| {
            n.as_object_mut().unwrap().remove("request");
        }),
    ];
    for (why, spoil) in spoils {
        let mut bad = relabel.clone();
        spoil(&mut bad);
        assert!(!jsonschema::is_valid(next, &bad), "{why}: {next}");
    }
    // One command per method of the proto: 9 of 0.3, 14 of 0.4, and the journal, fork, relabel
    // and explain of 0.5.
    assert_eq!(cli.matches("    Command { path: ").count(), 27);
}

/// What a door sends of the embedder's call (D121): `Whoami`'s output still requires `key_id`,
/// as a door's answer always holds one, and a key's `created_by` is a key ID or an embedder.
#[test]
fn a_creator_is_a_key_or_an_embedder_and_whoami_names_its_key() {
    let set = protox::Compiler::new([Path::new(PROTO)])
        .unwrap()
        .include_imports(true)
        .open_files(["ironflowx/v1/key.proto", "ironflowx/v1/identity.proto"])
        .unwrap()
        .encode_file_descriptor_set();
    let out = tempfile::tempdir().unwrap();
    ironflowx_codegen::generate(&set, out.path()).unwrap();
    let cli = std::fs::read_to_string(out.path().join("cli.rs")).unwrap();
    let output = |path: &str| -> serde_json::Value {
        let line = cli
            .lines()
            .find(|l| l.contains(&format!("Command {{ path: \"{path}\"")))
            .unwrap_or_else(|| panic!("{path}: {cli}"));
        let start = line.find(", output: ").unwrap() + ", output: ".len();
        let literal = &line[start..line.find(", example: ").unwrap()];
        // The schema is a Rust string literal, whose escapes here are JSON's.
        let text: String = serde_json::from_str(literal).unwrap();
        serde_json::from_str(&text).unwrap()
    };
    let whoami = output("whoami");
    assert_eq!(
        whoami["required"],
        serde_json::json!(["key_id", "scopes", "environment"])
    );
    let keys = output("keys list");
    let created_by = &keys["properties"]["keys"]["items"]["properties"]["created_by"];
    let valid = |text: &str| jsonschema::is_valid(created_by, &serde_json::json!(text));
    let key = "0190b5f0-0000-7000-8000-000000000001";
    for (text, ok) in [
        (key.to_owned(), true),
        ("embedder:app é".to_owned(), true),
        (format!("embedder:{}", "a".repeat(128)), true),
        (format!("key:{key}"), false),
        ("embedder:".to_owned(), false),
        ("app".to_owned(), false),
    ] {
        assert_eq!(valid(&text), ok, "{text}");
    }
}

/// An answer with two oneofs must hold one member of each: neither group's constraint is lost.
#[test]
fn an_answer_of_two_oneofs_holds_one_of_each() {
    let body = method(
        &format!("{CLI} {SUMMARY} {EXAMPLE}"),
        "",
        "oneof x { string a = 1; string b = 2; } oneof y { string c = 3; string d = 4; }",
    );
    let cli = generate(&body).unwrap();
    let both = r#"\"allOf\":[{\"oneOf\":[{\"required\":[\"a\"]},{\"required\":[\"b\"]}]},{\"oneOf\":[{\"required\":[\"c\"]},{\"required\":[\"d\"]}]}]"#;
    assert!(cli.contains(both), "{cli}");
    assert!(
        !cli.contains(r#"\"oneOf\":[{\"required\":[\"c\"]},{\"required\":[\"d\"]}],"#),
        "{cli}"
    );
}
