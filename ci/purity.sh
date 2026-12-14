#!/usr/bin/env bash
# Usage: ci/purity.sh
# LED-15, D17, D36 and D165: the pure crates' dependency allowlists, the SequencedTime constructor
# outside the ledger, SubmitAs::key outside the credentials crate, Grant::submit_as and
# SubmitAs::engine outside the engine, engine_event outside event and execution rules (RUN-14),
# the key digest codec outside the control plane (TEN-4), every crate-wide ban in every
# clippy.toml; the doors' engine crates
# (SRV-1); what the generator refuses (SRV-2, SRV-12); the crash test's fault points in no
# published build; the licence text in every published crate's package; ci/red.sh, which records
# test checks landing red; ci/stable.sh, which runs a test many times under load; ci/app-ref.sh,
# which reads the app branch conformance tests (D122); ci/survivors.sh, which mutates changed `?`s
# and SQL (D129); ExecutionService's descriptor as v0.5.0's, but for 0.6's additions (OPR-9);
# every field of the published proto set as ci/descriptor-check/fields.txt lists it, v0.5.0's among
# them (TMR-11); docs/protocol.md's obligations, a row for each answer and `Conflict` or
# `Unavailable` reason (#399); and each check rejecting its fixture. The clippy job enforces the
# call bans on the real crates.
set -euo pipefail
cd "$(dirname "$0")/.."

ci/check-deps.sh crates/ironflowx-core/Cargo.toml ci/purity/ironflowx-core.allow
ci/check-deps.sh crates/ironflowx-events/Cargo.toml ci/purity/ironflowx-events.allow
ci/check-deps.sh crates/ironflowx-authz/Cargo.toml ci/purity/ironflowx-authz.allow
ci/check-deps.sh crates/ironflowx-execution/Cargo.toml ci/purity/ironflowx-execution.allow
cargo test --locked --manifest-path ci/ban-check/Cargo.toml
ci/no-event-clock-outside-ledger.sh crates
ci/no-key-attribution.sh .
ci/no-engine-attribution.sh .
# A path that goes on after `::engine`, a field, a comment, a literal and doc values it reads in
# full pass, and so does the doors' doc, a raw string inside cfg_attr.
ci/no-engine-attribution.sh ci/fixtures/engine-attribution-allowed
ci/no-engine-attribution.sh crates/ironflowx-doors
ci/clippy-bans.sh .
ci/no-digest-codec.sh crates
ci/no-engine-event.sh .
# Comments and doc prose may name the constructor, a doc example may call another, and an
# `include!` of a `.rs` file or of OUT_DIR's generated code passes.
ci/no-key-attribution.sh ci/fixtures/key-attribution-in-comment
ci/no-engine-deps.sh crates/ironflowx-doors/Cargo.toml crates/ironflowx-proto/Cargo.toml
# A dev-dependency does not ship.
ci/no-engine-deps.sh ci/fixtures/engine-dep/allowed/Cargo.toml
ci/no-fault-points.sh crates
# The allowed route passes, and was checked: a skipped crate would pass too.
forwarded=$(ci/no-fault-points.sh ci/fixtures/fault-points-forwarded)
grep -qF "checked: ci/fixtures/fault-points-forwarded/forwards/Cargo.toml" <<<"$forwarded" || {
  echo "$forwarded"
  echo "purity: ci/fixtures/fault-points-forwarded/forwards was not checked"
  exit 1
}
ci/crate-licenses.sh . LICENSE
# A published crate with the licence copied, linked or named by `license-file` passes, and was
# checked; an unpublished one without it passes.
licensed=$(ci/crate-licenses.sh ci/fixtures/crate-licenses-ok ci/fixtures/crate-licenses-ok/LICENSE) || {
  echo "$licensed"
  exit 1
}
for crate in copied symlinked license-file; do
  grep -qx "checked: $crate" <<<"$licensed" || {
    echo "$licensed"
    echo "purity: ci/fixtures/crate-licenses-ok/$crate was not checked"
    exit 1
  }
done

# The patterns quote clippy's messages, backticks included, so they stay in single quotes.
# shellcheck disable=SC2016
{
  ci/must-reject.sh "dependency not allowed: getrandom" -- \
    ci/check-deps.sh ci/fixtures/forbidden-dep/Cargo.toml ci/purity/ironflowx-core.allow
  ci/must-reject.sh "dependency not allowed: getrandom" -- \
    ci/check-deps.sh ci/fixtures/forbidden-dep/Cargo.toml ci/purity/ironflowx-authz.allow
  ci/must-reject.sh "dependency not allowed: getrandom" -- \
    ci/check-deps.sh ci/fixtures/forbidden-dep/Cargo.toml ci/purity/ironflowx-execution.allow
  # A dependency behind a feature counts: a dependent can turn the feature on.
  # And one of wasm32 only, which the wasm job builds.
  for allow in ci/purity/ironflowx-{core,events,authz,execution}.allow; do
    for fixture in forbidden-dep-optional forbidden-dep-wasm; do
      ci/must-reject.sh "dependency not allowed: getrandom" -- \
        ci/check-deps.sh "ci/fixtures/$fixture/Cargo.toml" "$allow"
    done
  done
  ci/must-reject.sh \
    'disallowed method `ironflowx_authz::KeyDigest::to_stored`' \
    'disallowed method `ironflowx_authz::KeyDigest::from_stored`' -- \
    cargo clippy --locked --manifest-path ci/fixtures/digest-codec-outside-store/Cargo.toml -- -D warnings
  ci/must-reject.sh \
    "ci/fixtures/digest-codec-outside-store/src/lib.rs:7:" \
    "ci/fixtures/digest-codec-outside-store/src/lib.rs:11:" -- \
    ci/no-digest-codec.sh ci/fixtures/digest-codec-outside-store
  ci/must-reject.sh \
    'disallowed method `std::time::SystemTime::now`' \
    'disallowed method `std::fs::read`' \
    'disallowed method `std::path::Path::exists`' \
    'disallowed type `std::net::TcpStream`' \
    'disallowed method `std::thread::spawn`' \
    'disallowed method `std::thread::scope`' \
    'disallowed method `getrandom::u64`' \
    'disallowed type `std::collections::HashMap`' \
    'use of `println!`' \
    'disallowed method `std::env::vars_os`' \
    'disallowed method `std::env::temp_dir`' \
    'disallowed method `std::env::home_dir`' \
    'disallowed method `std::env::current_exe`' \
    'disallowed method `std::env::args`' \
    'disallowed method `std::env::args_os`' \
    'disallowed method `std::process::id`' \
    'disallowed method `std::os::unix::process::parent_id`' \
    'disallowed method `std::thread::current`' \
    'disallowed method `std::thread::Thread::id`' \
    'disallowed type `std::thread::ThreadId`' \
    'disallowed type `std::thread::Thread`' \
    'disallowed type `std::thread::JoinHandle`' \
    'disallowed type `std::thread::Scope`' \
    'disallowed type `std::thread::ScopedJoinHandle`' \
    'disallowed method `std::thread::JoinHandle::thread`' \
    'disallowed method `std::thread::ScopedJoinHandle::thread`' \
    'disallowed method `std::thread::available_parallelism`' -- \
    cargo clippy --locked --manifest-path ci/fixtures/forbidden-call/Cargo.toml -- -D warnings
  # The same calls under execution rules' copy of the bans (LED-15, extended).
  ci/must-reject.sh \
    'disallowed method `std::time::SystemTime::now`' \
    'disallowed method `std::fs::read`' \
    'disallowed method `std::path::Path::exists`' \
    'disallowed type `std::net::TcpStream`' \
    'disallowed method `std::thread::spawn`' \
    'disallowed method `std::thread::scope`' \
    'disallowed method `getrandom::u64`' \
    'disallowed type `std::collections::HashMap`' \
    'use of `println!`' \
    'disallowed method `std::env::vars_os`' \
    'disallowed method `std::env::temp_dir`' \
    'disallowed method `std::env::home_dir`' \
    'disallowed method `std::env::current_exe`' \
    'disallowed method `std::env::args`' \
    'disallowed method `std::env::args_os`' \
    'disallowed method `std::process::id`' \
    'disallowed method `std::os::unix::process::parent_id`' \
    'disallowed method `std::thread::current`' \
    'disallowed method `std::thread::Thread::id`' \
    'disallowed type `std::thread::ThreadId`' \
    'disallowed type `std::thread::Thread`' \
    'disallowed type `std::thread::JoinHandle`' \
    'disallowed type `std::thread::Scope`' \
    'disallowed type `std::thread::ScopedJoinHandle`' \
    'disallowed method `std::thread::JoinHandle::thread`' \
    'disallowed method `std::thread::ScopedJoinHandle::thread`' \
    'disallowed method `std::thread::available_parallelism`' -- \
    cargo clippy --locked --manifest-path ci/fixtures/forbidden-call-execution/Cargo.toml -- -D warnings
  # TMR-10: `due` takes the writer's times; one that reads the host clock is refused.
  ci/must-reject.sh 'disallowed method `std::time::SystemTime::now`' -- \
    cargo clippy --locked --manifest-path ci/fixtures/due-reads-clock/Cargo.toml -- -D warnings
  ci/must-reject.sh \
    "engine-dep/direct/Cargo.toml: engine crate: 'ironflowx-operations'" \
    "engine-dep/renamed/Cargo.toml: engine crate: 'ironflowx-cell'" \
    "engine-dep/optional/Cargo.toml: engine crate: 'ironflowx-store'" \
    "engine-dep/target-only/Cargo.toml: engine crate: 'ironflowx-authz'" \
    "engine-dep/at-build/Cargo.toml: engine crate: 'ironflowx-events'" \
    "engine-dep/through/Cargo.toml: engine crate: 'ironflowx-operations'" \
    "engine-dep/facade/Cargo.toml: engine crate: 'ironflowx'" \
    "engine-dep/generator/Cargo.toml: linked at run time: 'ironflowx-codegen'" -- \
    ci/no-engine-deps.sh ci/fixtures/engine-dep/{direct,renamed,optional,target-only,at-build,through,facade,generator}/Cargo.toml
  # Each refusal fails a build of its own; the package that has no fault builds.
  cargo test -q --locked -p accepted --manifest-path ci/fixtures/codegen/Cargo.toml
  ci/must-reject.sh \
    "no_cli.EventService.Emit: has no (ironflowx.v1.cli)" \
    "no_summary.EventService.Emit: has no (ironflowx.v1.summary)" \
    "no_example.EventService.Emit: has no (ironflowx.v1.example)" \
    "bad_example.EventService.Emit: its (ironflowx.v1.example) fails its schema: " \
    "no_json_name.EmitRequest.event_name: its json_name, eventName, is not snake_case" -- \
    cargo build --locked --keep-going --workspace --manifest-path ci/fixtures/codegen/Cargo.toml
  ci/must-reject.sh "incompatible with previous forbid" -- \
    cargo clippy --locked --manifest-path ci/fixtures/allow-past-ban/Cargo.toml -- -D warnings
  ci/must-reject.sh 'disallowed method `ironflowx_core::SequencedTime::from_event_clock`' -- \
    cargo clippy --locked --manifest-path ci/fixtures/sequenced-time-outside-ledger/Cargo.toml -- -D warnings
  ci/must-reject.sh \
    "ci/fixtures/sequenced-time-outside-ledger/src/lib.rs" \
    "ci/fixtures/sequenced-time-outside-ledger/escaped/aliased.rs:6:" \
    "ci/fixtures/sequenced-time-outside-ledger/escaped/aliased.rs:11:" -- \
    ci/no-event-clock-outside-ledger.sh ci/fixtures/sequenced-time-outside-ledger
  # An exempt file holds one use, its helper's: a second is reported.
  ci/must-reject.sh "crates/ironflowx-execution/tests/rules.rs: 2 uses, beyond its one helper" -- \
    sh -c 'cd ci/fixtures/sequenced-time-twice && ../../no-event-clock-outside-ledger.sh crates'
  # Short messages put each finding's place and lint in one line.
  ci/must-reject.sh \
    'src/lib.rs:9:5: error: use of a disallowed method `ironflowx_events::engine_event`' \
    'src/lib.rs:13:5: error: use of a disallowed method `ironflowx_events::engine_event`' \
    'src/lib.rs:17:28: error: use of a disallowed method `ironflowx_events::engine_event`' -- \
    cargo clippy --locked --message-format=short \
    --manifest-path ci/fixtures/engine-event-outside-execution/Cargo.toml -- -D warnings
  ci/must-reject.sh \
    "engine-event-outside-execution/src/lib.rs:5:" \
    "engine-event-outside-execution/src/lib.rs:9:" \
    "engine-event-outside-execution/src/lib.rs:17:" \
    "engine-event-outside-execution/src/lib.rs:23:" \
    "engine-event-outside-execution/src/lib.rs:29:" \
    "engine-event-outside-execution/included.rs:2:" \
    "engine-event-outside-execution/included.md:4:" -- \
    ci/no-engine-event.sh ci/fixtures/engine-event-outside-execution
  ci/must-reject.sh \
    "crates/ironflowx-core/clippy.toml: missing the ironflowx_core::SubmitAs::key ban" \
    "crates/ironflowx-cell/clippy.toml: missing the ironflowx_events::engine_event ban" \
    "crates/ironflowx-store/.clippy.toml: missing the ironflowx_events::engine_event ban" \
    "crates/ironflowx-operations/clippy.toml: missing the ironflowx_events::engine_event ban" \
    "crates/ironflowx-doors/clippy.toml: missing the ironflowx_events::engine_event ban" \
    "crates/ironflowx-proto/clippy.toml: missing the ironflowx_events::engine_event ban" \
    "crates/ironflowx-cell/clippy.toml: missing the ironflowx_core::SubmitAs::key ban" \
    "crates/ironflowx-cell/clippy.toml: missing the ironflowx_core::SubmitAs::engine ban" \
    "crates/ironflowx-events/clippy.toml: missing the ironflowx_core::SequencedTime::from_event_clock ban" \
    "crates/ironflowx-authz/clippy.toml: its bans differ" \
    "crates/ironflowx-execution/clippy.toml: its bans differ" \
    "examples/embed/clippy.toml: missing the ironflowx_core::SubmitAs::engine ban" \
    "examples/clippy.toml: missing the ironflowx_core::SubmitAs::engine ban" \
    "crates/ironflowx-operations/clippy.toml: carries the ironflowx_core::SubmitAs::engine ban it is exempt from" \
    "ci/tool/clippy.toml: missing the ironflowx_core::SubmitAs::engine ban" -- \
    ci/clippy-bans.sh ci/fixtures/missing-ban
  ci/must-reject.sh \
    "crates/ironflowx-operations: no Clippy config, so it inherits the ironflowx_core::SubmitAs::engine ban" \
    "crates/ironflowx-operations: no Clippy config, so it inherits the ironflowx_authz::Grant::submit_as ban" -- \
    ci/clippy-bans.sh ci/fixtures/exempt-without-config
  ci/must-reject.sh 'disallowed method `ironflowx_core::SubmitAs::key`' -- \
    cargo clippy --locked --manifest-path ci/fixtures/key-attribution-outside-authz/Cargo.toml -- -D warnings
  ci/must-reject.sh 'disallowed method `ironflowx_authz::Grant::submit_as`' -- \
    cargo clippy --locked --manifest-path ci/fixtures/grant-attribution-outside-engine/Cargo.toml -- -D warnings
  ci/must-reject.sh 'disallowed method `ironflowx_core::SubmitAs::engine`' -- \
    cargo clippy --locked --manifest-path ci/fixtures/engine-attribution-outside-engine/Cargo.toml -- -D warnings
  ci/must-reject.sh \
    "ci/fixtures/key-attribution-outside-authz/src/lib.rs" \
    "ci/fixtures/key-attribution-outside-authz/escaped/aliased.rs" \
    "ci/fixtures/key-attribution-outside-authz/escaped/self_key.rs" -- \
    ci/no-key-attribution.sh ci/fixtures/key-attribution-outside-authz
  ci/must-reject.sh \
    "key-attribution-in-docs/lib.rs:5: //!" \
    "key-attribution-in-docs/lib.rs:9: ///" \
    "key-attribution-in-docs/lib.rs:14:  *" \
    "key-attribution-in-docs/lib.rs:20: /// #" \
    "key-attribution-in-docs/lib.rs:24: #[cfg_attr" \
    "key-attribution-in-docs/lib.rs:28: ///" -- \
    ci/no-key-attribution.sh ci/fixtures/key-attribution-in-docs
  ci/must-reject.sh \
    "key-attribution-unreadable/lib.rs:3: a doc value this check cannot read" \
    "key-attribution-unreadable/lib.rs:4: a doc value this check cannot read" \
    "key-attribution-unreadable/lib.rs:6: a doc value this check cannot read" -- \
    ci/no-key-attribution.sh ci/fixtures/key-attribution-unreadable
  for check in no-key-attribution no-engine-attribution no-engine-event; do
    ci/must-reject.sh "attribution-forwarded-meta/lib.rs:6: an attribute a macro fills in" -- \
      "ci/$check.sh" ci/fixtures/attribution-forwarded-meta
  done
  for check in no-key-attribution no-engine-attribution no-engine-event \
    no-event-clock-outside-ledger no-digest-codec; do
    ci/must-reject.sh \
      "attribution-included-file/lib.rs:6: an include! this check cannot read" \
      "attribution-included-file/lib.rs:8: an include! this check cannot read" \
      "attribution-included-file/lib.rs:10: a #[path] this check cannot read" \
      "attribution-included-file/lib.rs:12: an include! this check cannot read" \
      "attribution-included-file/lib.rs:13: a #[path] this check cannot read" -- \
      "ci/$check.sh" ci/fixtures/attribution-included-file
  done
  ci/must-reject.sh \
    "engine-attribution-outside-engine/escaped/in_core.rs:5:" \
    "engine-attribution-outside-engine/escaped/in_core.rs:14:" \
    "engine-attribution-outside-engine/escaped/doc_example.rs:3:" \
    "engine-attribution-outside-engine/escaped/hidden_split.rs:4:" \
    "engine-attribution-outside-engine/escaped/hidden_blank.rs:5:" \
    "engine-attribution-outside-engine/escaped/raw_name.rs:2:" \
    "engine-attribution-outside-engine/escaped/indented_raw.rs:6:" \
    "engine-attribution-outside-engine/escaped/exclusive_cfg.rs:5:" \
    "engine-attribution-outside-engine/escaped/fence_tags.rs:4:" \
    "engine-attribution-outside-engine/escaped/fence_tags.rs:8:" \
    "engine-attribution-outside-engine/escaped/conditional_raw.rs:5:" \
    "engine-attribution-outside-engine/escaped/indented_split.rs:7:" \
    "engine-attribution-outside-engine/escaped/doc_owners.rs:4:" \
    "engine-attribution-outside-engine/escaped/turbofish.rs:3:" \
    "engine-attribution-outside-engine/escaped/turbofish.rs:6:" \
    "engine-attribution-outside-engine/escaped/comment_split.rs:3:" \
    "engine-attribution-outside-engine/escaped/comment_split.rs:5:" \
    "engine-attribution-outside-engine/escaped/quoted.rs:4:" \
    "engine-attribution-outside-engine/escaped/cfg_path_end.rs:4: #[cfg_attr(" \
    "engine-attribution-outside-engine/escaped/cfg_comment.rs:4: #[doc = \"let by" \
    "engine-attribution-outside-engine/escaped/module_docs.rs:5:     //! engine();" \
    "engine-attribution-outside-engine/escaped/block_doc.rs:5: */ engine();" \
    "engine-attribution-outside-engine/src/lib.rs:7:" -- \
    ci/no-engine-attribution.sh ci/fixtures/engine-attribution-outside-engine
  ci/must-reject.sh \
    "engine-attribution-unreadable/lib.rs:3: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:5: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:7: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:9: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:11: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:13: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:15: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:17: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:21: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:25: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:27: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:29: a doc value this check cannot read" \
    "engine-attribution-unreadable/lib.rs:31: a doc value this check cannot read" \
    -- ci/no-engine-attribution.sh ci/fixtures/engine-attribution-unreadable
  ci/must-reject.sh "src/lib.rs:1: a doc value this check cannot read" -- \
    sh -c 'cd ci/fixtures/engine-attribution-in-docs && ../../no-engine-attribution.sh .'
  ci/must-reject.sh "crates/ironflowx-core/src/who.rs: 2 uses in its docs, beyond its one" -- \
    sh -c 'cd ci/fixtures/engine-attribution-twice && ../../no-engine-attribution.sh crates'
  ci/must-reject.sh "crates/ironflowx-core/src/who.rs:14:" -- \
    sh -c 'cd ci/fixtures/engine-attribution-in-who && ../../no-engine-attribution.sh crates'
  ci/must-reject.sh \
    "on-by-default/Cargo.toml: published crate can enable __fault-points on on-by-default" \
    "through-dependency/Cargo.toml: published crate can enable __fault-points on ironflowx-cell" \
    "opt-in/Cargo.toml: published crate can enable __fault-points on ironflowx-cell" \
    "default-forwards/Cargo.toml: published crate can enable __fault-points on ironflowx-cell" \
    "own-feature/Cargo.toml: published crate can enable __fault-points on own-feature" \
    "implicit-optional/Cargo.toml: published crate can enable __fault-points on ironflowx-cell" \
    "metadata-publish/Cargo.toml: published crate can enable __fault-points on ironflowx-cell" \
    "weak-debug/Cargo.toml: published crate can enable __fault-points on ironflowx-cell" \
    "target-only/Cargo.toml: published crate can enable __fault-points on ironflowx-cell" -- \
    ci/no-fault-points.sh ci/fixtures/fault-points
  licenses=ci/fixtures/crate-licenses
  ci/must-reject.sh \
    "crate 'missing': no LICENSE in its package" \
    "crate 'excluded': no LICENSE in its package" \
    "crate 'include-list': no LICENSE in its package" \
    "crate 'nested': no LICENSE in its package" \
    "crate 'path-member': no LICENSE in its package" \
    "crate 'lowercase': no LICENSE in its package" \
    "crate 'license-dir': no LICENSE in its package" \
    "crate 'inherited': no LICENSE in its package" \
    "crate 'other-text': its packaged LICENSE is not the text of $licenses/LICENSE" \
    "crate 'license-file-other': its packaged LICENSE is not the text of $licenses/LICENSE" \
    "crate 'readme-other': its packaged LICENSE is not the text of $licenses/LICENSE" -- \
    ci/crate-licenses.sh "$licenses" "$licenses/LICENSE"
  ci/must-reject.sh "$licenses/absent: no licence to compare with" -- \
    ci/crate-licenses.sh "$licenses" "$licenses/absent"
  # A workspace with nothing published has nothing to check: a wrong <dir>, not a pass.
  ci/must-reject.sh "ci/fixtures/crate-licenses-none: no published crate" -- \
    ci/crate-licenses.sh ci/fixtures/crate-licenses-none "$licenses/LICENSE"
}

# An exempt file with no use, or with its helper's one, passes.
(cd ci/fixtures/sequenced-time-exempt-ok && ../../no-event-clock-outside-ledger.sh crates) || {
  echo "purity: ci/no-event-clock-outside-ledger.sh refuses ci/fixtures/sequenced-time-exempt-ok"
  exit 1
}

# ci/no-engine-event.sh matches the name alone: the fixture's longer one passes.
# Captured first: under pipefail the check's own failure would hide the match.
events=$(ci/no-engine-event.sh ci/fixtures/engine-event-outside-execution || true)
if grep -qF count_engine_events <<<"$events"; then
  echo "purity: ci/no-engine-event.sh refuses a longer name, count_engine_events"
  exit 1
fi
# ci/clippy-bans.sh counts a ban written path="..." whose reason holds a #: the operations fixture
# carries every other ban so.
bans=$(ci/clippy-bans.sh ci/fixtures/missing-ban || true)
if grep -F "ironflowx-operations/clippy.toml: missing" <<<"$bans" | grep -vF "ironflowx_events::engine_event" >/dev/null; then
  echo "$bans"
  echo "purity: ci/clippy-bans.sh misses a ban in ci/fixtures/missing-ban/crates/ironflowx-operations"
  exit 1
fi

# ci/must-reject.sh takes a pattern in one line of the output, no fewer, no more and no other's.
ci/must-reject.sh "with 'BadType' in 0 lines" -- \
  ci/must-reject.sh BadType -- sh -c 'echo BadOther; exit 1'
ci/must-reject.sh "with 'BadType' in 2 lines" -- \
  ci/must-reject.sh BadType -- sh -c 'echo BadType; echo BadTypeHolder; exit 1'
ci/must-reject.sh "with 'BadTypeHolder' only in another pattern's line" -- \
  ci/must-reject.sh BadType BadTypeHolder -- sh -c 'echo BadTypeHolder; exit 1'
ci/must-reject.sh "passed, but it must reject" -- ci/must-reject.sh BadType -- echo BadType

# ci/red.sh passes only on a failure that names its pattern, of a command that without the defect
# passes and does not print it, and restores the file every time, with a new mtime: one it kept
# would leave cargo using the build that had the defect in.
red=ci/fixtures/red
before=$(mktemp)
sleep 1
ci/red.sh "$red/value.txt" 's/ok/no/' "thread 'value_is_ok'" -- "$red/check.sh" >/dev/null
[ "$red/value.txt" -nt "$before" ] || {
  echo "purity: ci/red.sh restored $red/value.txt with its old mtime"
  exit 1
}
rm -f "$before"
ci/must-reject.sh "changed nothing" -- ci/red.sh "$red/value.txt" 's/absent/no/' x -- "$red/check.sh"
ci/must-reject.sh "still passes" -- ci/red.sh "$red/value.txt" 's/ok/OK/' x -- true
ci/must-reject.sh "failed without 'other_test'" -- \
  ci/red.sh "$red/value.txt" 's/ok/no/' other_test -- "$red/check.sh"
ci/must-reject.sh "a passing run prints 'value_is_ok'" -- \
  ci/red.sh "$red/value.txt" 's/ok/no/' value_is_ok -- "$red/check.sh"
ci/must-reject.sh "fails without the defect" -- \
  ci/red.sh "$red/value.txt" 's/ok/no/' x -- sh -c 'echo x; exit 1'
grep -qx ok "$red/value.txt" || {
  echo "purity: ci/red.sh did not restore $red/value.txt"
  exit 1
}

# ci/stable.sh, run in its fixture, exits <code> with <pattern> in its output.
stable_exits() {
  local code=$1 pattern=$2 output got=0
  shift 2
  output=$(cd ci/fixtures/stable && "$@" 2>&1) || got=$?
  if [ "$got" != "$code" ] || ! grep -qF -- "$pattern" <<<"$output"; then
    echo "$output"
    echo "purity: '$*' in ci/fixtures/stable exits $got, not $code with '$pattern'"
    exit 1
  fi
}
stable=../../stable.sh
# The row for a test that passes every run, the same runs exactly, some at once, leaving no
# temporary directory.
runs=$(mktemp -d)
tmp=$(mktemp -d)
# shellcheck disable=SC2016 # the backticks are the row's
stable_exits 0 '| `ci/stable.sh stable-fixture runs --exact overlaps` | 9 at P=4 | stable |' \
  env STABLE_FIXTURE_DIR="$runs" TMPDIR="$tmp" RUNS=9 P=4 $stable stable-fixture runs --exact overlaps
done=$(find "$runs" -name 'done.*' | wc -l)
[ "$done" -eq 9 ] || { echo "purity: ci/stable.sh ran overlaps $((done)) times, not 9"; exit 1; }
[ -e "$runs/overlapped" ] || { echo "purity: ci/stable.sh ran overlaps none at once"; exit 1; }
[ -z "$(ls -A "$tmp")" ] || { echo "purity: ci/stable.sh left $tmp full"; exit 1; }
rm -rf "$runs" "$tmp"
# 1000 runs, twice the CPUs at once, by default; a tagged behaviors run's line, with its tag.
# shellcheck disable=SC2016 # the backticks are the row's
stable_exits 0 "| \`ci/stable.sh stable-fixture runs --exact always_passes\` | 1000 at P=$((2 * \
  $(getconf _NPROCESSORS_ONLN))) | stable |" $stable stable-fixture runs --exact always_passes
# shellcheck disable=SC2016 # the backticks are the row's
stable_exits 0 '| `BEHAVIORS_TAG=@X ci/stable.sh stable-fixture tagged` | 3 at P=2 | stable |' \
  env BEHAVIORS_TAG=@X RUNS=3 P=2 $stable stable-fixture tagged
# `--lib`: a unit test in the library's own test binary.
# shellcheck disable=SC2016 # the backticks are the row's
stable_exits 0 '| `ci/stable.sh stable-fixture --lib --exact tests::passes_in_the_lib` | 3 at P=2 | stable |' \
  env RUNS=3 P=2 $stable stable-fixture --lib --exact tests::passes_in_the_lib
# `FEATURES`: the target is built with them, and its row says so; without them the test is not
# there, which cannot be checked.
# shellcheck disable=SC2016 # the backticks are the row's
stable_exits 0 '| `FEATURES=extra ci/stable.sh stable-fixture runs --exact passes_with_the_feature` | 3 at P=2 | stable |' \
  env FEATURES=extra RUNS=3 P=2 $stable stable-fixture runs --exact passes_with_the_feature
stable_exits 2 "ran no test or more than one" \
  env RUNS=3 P=2 $stable stable-fixture runs --exact passes_with_the_feature
# At the seventh run's failure it prints that run's output and starts no more runs: each worker
# can have started one later run, which sleeps 30 s unless the helper kills it. The seventh fails
# only once it has seen a sleeper (saw_sleeper), so the kill is always needed.
runs=$(mktemp -d)
start=$(date +%s)
stable_exits 1 "the seventh run fails" env STABLE_FIXTURE_DIR="$runs" RUNS=200 P=4 \
  $stable stable-fixture runs --exact fails_on_the_seventh
took=$(($(date +%s) - start))
started=$(find "$runs" -name 'run.*' | wc -l)
saw=no
[ -e "$runs/saw_sleeper" ] && saw=yes
rm -rf "$runs"
[ "$started" -le 10 ] || {
  echo "purity: ci/stable.sh started $((started)) runs, not at most 10"
  exit 1
}
[ "$saw" = yes ] || {
  echo "purity: ci/stable.sh's seventh run failed before any sleeper started"
  exit 1
}
[ "$took" -lt 20 ] || { echo "purity: ci/stable.sh took ${took}s to stop"; exit 1; }
stable_exits 2 "usage:" $stable stable-fixture
stable_exits 2 "cannot build stable-fixture's test target nope" $stable stable-fixture nope
stable_exits 2 "the first run failed" \
  env -u STABLE_FIXTURE_DIR $stable stable-fixture runs --exact fails_on_the_seventh
# A name of no test, and no name, which runs all four.
stable_exits 2 "ran no test or more than one" $stable stable-fixture runs --exact always_passe
runs=$(mktemp -d)
stable_exits 2 "ran no test or more than one" \
  env STABLE_FIXTURE_DIR="$runs" $stable stable-fixture runs
rm -rf "$runs"
# A run that cannot open its output file (the first run makes 2.out a directory) cannot check,
# and leaves no temporary directory.
tmp=$(mktemp -d)
stable_exits 2 "could not open its output file" env STABLE_BLOCK_TMP="$tmp" TMPDIR="$tmp" RUNS=3 \
  P=1 $stable stable-fixture runs --exact blocks_second_output
[ -z "$(ls -A "$tmp")" ] || { echo "purity: ci/stable.sh left $tmp full"; exit 1; }
rm -rf "$tmp"
# A wc that fails, or prints other than one count that fits, cannot check; it is never stable.
wc_dir=$(mktemp -d)
cat >"$wc_dir/wc" <<'EOF'
#!/bin/sh
cat >/dev/null
printf '%s\n' "$STABLE_WC_OUT"
exit "${STABLE_WC_CODE:-0}"
EOF
chmod +x "$wc_dir/wc"
wc_exits() {
  stable_exits 2 "$1" env PATH="$wc_dir:$PATH" STABLE_WC_OUT="$2" STABLE_WC_CODE="${3:-0}" RUNS=2 \
    P=1 $stable stable-fixture runs --exact always_passes
}
wc_exits "cannot count the runs that passed" 1 1
wc_exits "cannot count the runs that passed" abc
wc_exits "cannot count the runs that passed" "0 1"
wc_exits "cannot count the runs that passed" $'1\n1'
wc_exits "cannot count the runs that passed" 01
wc_exits "100000000000000000000000 of the 1 runs after the first passed" 100000000000000000000000
rm -rf "$wc_dir"
for value in 0 01 x 1000000000; do
  stable_exits 2 "RUNS must be" env RUNS=$value $stable stable-fixture runs --exact always_passes
  stable_exits 2 "P must be" env P=$value $stable stable-fixture runs --exact always_passes
done

# ci/app-ref.sh: one fixture per refusal, and a branch read as its full ref (D122).
app=ci/fixtures/app-ref
ci/must-reject.sh "$app/missing is missing" -- ci/app-ref.sh "$app/missing"
for case in empty newline-only; do
  ci/must-reject.sh "$app/$case is empty" -- ci/app-ref.sh "$app/$case"
done
for case in two-lines two-lines-no-newline blank-line; do
  ci/must-reject.sh "$app/$case has 2 lines" -- ci/app-ref.sh "$app/$case"
done
for case in crlf trailing-space bom nul latin1; do
  ci/must-reject.sh "$app/$case holds a byte other than" -- ci/app-ref.sh "$app/$case"
done
ci/must-reject.sh "$app/dots is not a name git takes for a branch: 'main..other'" -- ci/app-ref.sh "$app/dots"
# The full ref, of a branch that is not main and holds every kind of byte allowed; the real file
# may name any branch (a paired PR's).
# Assigned first, so the reader's exit status counts.
read_ref=$(ci/app-ref.sh "$app/pair-branch") || {
  echo "purity: ci/app-ref.sh failed on $app/pair-branch"
  exit 1
}
[ "$read_ref" = refs/heads/pair/Runs-214_a.b ] || {
  echo "purity: ci/app-ref.sh does not read $app/pair-branch as refs/heads/pair/Runs-214_a.b"
  exit 1
}
read_ref=$(ci/app-ref.sh) || {
  echo "purity: ci/app-ref.sh failed on ci/app-ref"
  exit 1
}
[ "$read_ref" = "refs/heads/$(cat ci/app-ref)" ] || {
  echo "purity: ci/app-ref.sh does not read ci/app-ref"
  exit 1
}

# OPR-9: ExecutionService's descriptor is v0.5.0's, byte for byte, but for the additions 0.6 lists.
# Each fixture is the proto crate's
# file of today with one edit, in a root of its own searched first, so a fixture never hides a
# legitimate change to the rest of the file; an edit that no longer applies fails here.
proto=crates/ironflowx-proto/proto
desc=$(mktemp -d)
edit() {
  local root="$desc/$1" file=$2
  mkdir -p "$root/ironflowx/v1"
  perl -0pe "$3" "$proto/ironflowx/v1/$file" >"$root/ironflowx/v1/$file"
  if cmp -s "$proto/ironflowx/v1/$file" "$root/ironflowx/v1/$file"; then
    echo "purity: the OPR-9 fixture $1 no longer changes $file"
    exit 1
  fi
}
rejects() {
  local case=$1
  shift
  ci/must-reject.sh "$@" -- ci/execution-descriptor.sh "$desc/$case" "$proto"
}
# The patterns quote the proto, `$1` included, so they stay in single quotes.
# shellcheck disable=SC2016
{
  edit added-rpc execution.proto \
    's/(  rpc ReleaseRun\()/  rpc PeekRun(ReleaseRunRequest) returns (ReleaseRunResponse);\n$1/'
  edit added-service execution.proto \
    's/\z/\nservice ShadowService {\n  rpc Peek(ClaimRunRequest) returns (ClaimRunResponse);\n}\n/'
  edit changed-summary execution.proto \
    's/"Claim one due run of the functions named/"Claim a due run of the functions named/'
  edit reordered-rpcs execution.proto \
    's/(  rpc CompleteRun\(.*?\n  \}\n)((?:  \/\/[^\n]*\n)*)(  rpc FailRun\(.*?\n  \}\n)/$3$2$1/s'
  edit claim-field execution.proto 's/(  Event event = 9;\n)/$1  optional string source = 10;\n/'
  edit added-import execution.proto \
    's/(import "ironflowx\/v1\/run.proto";\n)/$1import "ironflowx\/v1\/key.proto";\n/'
  edit file-option execution.proto 's/(package ironflowx.v1;\n)/$1\noption deprecated = true;\n/'
  # Types of other files that the service reaches: Claim.event, and RunError.step at two removes;
  # the file a reached type is in; the custom options' definitions.
  edit event-field event.proto \
    's/(  optional string content_type = 9 \[json_name = "content_type"\];\n)/$1  optional string forked_from = 10;\n/'
  edit step-ref run.proto \
    's/(message StepRef \{\n  uint32 position = 1;\n  string name = 2;\n)/$1  uint32 attempt = 3;\n/'
  edit reached-file-option error.proto \
    's/(package ironflowx.v1;\n)/$1\noption java_package = "com.example";\n/'
  edit extension-type options.proto 's/optional string summary = 50002;/optional bytes summary = 50002;/'
  # The additions 0.6 lists pass as they are, where they are, and only so; any other fails.
  edit unlisted-in-oneof execution.proto \
    's/(    google.protobuf.Timestamp sleep_until = 7 [^\n]*\n)/$1    uint32 nap_until = 9;\n/'
  edit unlisted-after execution.proto \
    's/(    google.protobuf.Timestamp sleep_until = 7 [^\n]*\n  \}\n)/$1  string note = 9;\n/'
  edit unlisted-answer execution.proto 's/(    Sleeping sleeping = 5;\n)/$1    StepRun again = 6;\n/'
  edit unlisted-message execution.proto 's/\z/\nmessage Napping {\n  uint32 seconds = 1;\n}\n/'
  edit added-renumbered execution.proto 's/sleep_seconds = 6 /sleep_seconds = 9 /'
  edit added-retyped execution.proto 's/uint32 sleep_seconds = 6/uint64 sleep_seconds = 6/'
  edit until-renumbered execution.proto 's/sleep_until = 7 /sleep_until = 9 /'
  edit until-retyped execution.proto 's/google.protobuf.Timestamp sleep_until = 7/string sleep_until = 7/'
  edit timeout-renumbered execution.proto 's/timeout_seconds = 8 /timeout_seconds = 9 /'
  edit timeout-retyped execution.proto 's/optional uint32 timeout_seconds = 8/optional uint64 timeout_seconds = 8/'
  edit timeout-at-renumbered execution.proto 's/timeout_at = 2 /timeout_at = 3 /'
  # `timeout_seconds` without `sleep`: its synthetic oneof's index shifts, so it comes only with it.
  edit timeout-without-sleep execution.proto \
    's/(?:  \/\/[^\n]*\n)*  oneof sleep \{\n.*?\n  \}\n//s; s/(?:    \/\/[^\n]*\n)*    Sleeping sleeping = 5;\n//; s/message Sleeping \{\n.*?\n\}\n\n//s'
  # Each addition out of its oneof: both, and `sleep_until` alone after it.
  edit added-out-of-oneof execution.proto \
    's/  oneof sleep \{\n(.*?\n)  \}\n/$1/s'
  edit until-out-of-oneof execution.proto \
    's/((?:    \/\/[^\n]*\n)*    google.protobuf.Timestamp sleep_until = 7 [^\n]*\n)  \}\n/  }\n$1/'
  edit new-message-changed execution.proto \
    's/(message Sleeping \{\n(?:  \/\/[^\n]*\n)*  google.protobuf.Timestamp due_at = 1 [^\n]*\n)/$1  string why = 2;\n/'
  # What it passes: a comment and a blank line; a field no execution message reaches; a new option.
  edit comment execution.proto 's/\A/\/\/ A comment and a blank line are not the descriptor.\n\n/'
  # The highest field number there is, which no field of ours takes.
  edit unreached event.proto 's/(message EmitRequest \{\n)/$1  optional string extra = 536870911;\n/'
  # StepRef moved to a file of its own, which run.proto imports publicly: the same message.
  edit moved-type run.proto \
    's/message StepRef \{\n  uint32 position = 1;\n  string name = 2;\n\}\n//; s/(import "ironflowx\/v1\/options.proto";\n)/$1import public "ironflowx\/v1\/step_ref.proto";\n/'
  printf '%s\n' 'syntax = "proto3";' 'package ironflowx.v1;' \
    'message StepRef {' '  uint32 position = 1;' '  string name = 2;' '}' \
    >"$desc/moved-type/ironflowx/v1/step_ref.proto"
  edit new-option options.proto \
    's/\z/\nextend google.protobuf.MethodOptions {\n  optional string other = 50099;\n}\n/'
  # 0.5's shape: every addition may be absent.
  edit without-additions execution.proto \
    's/(?:  \/\/[^\n]*\n)*  oneof sleep \{\n.*?\n  \}\n//s; s/(?:    \/\/[^\n]*\n)*    Sleeping sleeping = 5;\n//; s/message Sleeping \{\n.*?\n\}\n\n//s;
    s/(?:  \/\/[^\n]*\n)*  optional uint32 timeout_seconds = 8[^\n]*\n//;
    s/(?:  \/\/[^\n]*\n)*  optional google.protobuf.Timestamp timeout_at = 2[^\n]*\n//'
}
ci/execution-descriptor.sh
for case in comment unreached new-option without-additions; do
  ci/execution-descriptor.sh "$desc/$case" "$proto"
done
# Timestamp, reached through Claim.lease_until, vendored as protox has it, passes; as proto2, with
# the same fields and options, it does not: only its file's syntax tells them apart.
committed=ci/fixtures/execution-descriptor
ci/execution-descriptor.sh "$committed/timestamp-proto3" "$proto"
ci/must-reject.sh \
  ".google.protobuf.Timestamp: its file google/protobuf/timestamp.proto differs in its header" -- \
  ci/execution-descriptor.sh "$committed/timestamp-proto2" "$proto"
# With no root it checks the set the proto crate exports; each defective export, served in its
# place, is refused there: one a build script decoded into prost-types and encoded again, which
# has lost the custom options; one without an import's file; one with execution.proto twice; one
# with Event declared in two files; one whose options.proto lost its import of descriptor.proto;
# one with options on content_type's synthetic oneof, which v0.5.0 has without
# (ci/descriptor-check).
cargo run --quiet --locked --manifest-path ci/descriptor-check/Cargo.toml -- \
  --write-defective "$desc"
exported() {
  DESCRIPTOR_CHECK_EXPORTED="$desc/$1.binpb" ci/must-reject.sh "$2" -- ci/execution-descriptor.sh
}
exported without-options "service ExecutionService: rpc ClaimRun differs"
exported without-dependency \
  "ironflowx/v1/options.proto imports google/protobuf/descriptor.proto, which the set lacks"
exported duplicate-file "the set holds ironflowx/v1/execution.proto twice"
exported duplicate-symbol \
  "a descriptor pool refuses the set: name 'ironflowx.v1.EmitRequest' is already defined"
exported unresolved-import \
  "a descriptor pool refuses the set: name 'google.protobuf.MethodOptions' is not defined"
exported oneof-options ".ironflowx.v1.Event: differs"
rejects added-rpc "service ExecutionService: rpc PeekRun is new"
rejects added-service "service ShadowService is new"
rejects changed-summary "service ExecutionService: rpc ClaimRun differs"
rejects reordered-rpcs "service ExecutionService: the order differs"
rejects claim-field "execution.proto: message Claim differs"
rejects added-import "execution.proto: field 3 #6 is new"
rejects file-option "execution.proto: field 8 #1 is new"
rejects event-field ".ironflowx.v1.Event: differs"
rejects step-ref ".ironflowx.v1.StepRef: differs"
rejects reached-file-option \
  ".ironflowx.v1.ErrorInfo: its file ironflowx/v1/error.proto differs in its header"
rejects extension-type "extension .ironflowx.v1.summary: differs"
rejects unlisted-in-oneof "execution.proto: message BeginStepRequest differs"
rejects unlisted-after "execution.proto: message BeginStepRequest differs"
rejects unlisted-answer "execution.proto: message BeginStepResponse differs"
rejects unlisted-message "execution.proto: message Napping is new"
rejects added-renumbered "execution.proto: message BeginStepRequest differs"
rejects added-retyped "execution.proto: message BeginStepRequest differs"
rejects added-out-of-oneof "execution.proto: message BeginStepRequest differs"
rejects until-renumbered "execution.proto: message BeginStepRequest differs"
rejects timeout-renumbered "execution.proto: message BeginStepRequest differs"
rejects timeout-retyped "execution.proto: message BeginStepRequest differs"
rejects timeout-at-renumbered "execution.proto: message StepRun differs"
rejects timeout-without-sleep "execution.proto: message BeginStepRequest differs"
rejects until-retyped "execution.proto: message BeginStepRequest differs"
rejects until-out-of-oneof "execution.proto: message BeginStepRequest differs"
rejects new-message-changed "execution.proto: message Sleeping is new"
rejects moved-type ".ironflowx.v1.StepRef: moved from ironflowx/v1/run.proto to ironflowx/v1/step_ref.proto"

# #399: docs/protocol.md has an obligations row for each answer, each `Conflict` or `Unavailable`
# reason, and each of those kinds without a reason (the rules: ci/descriptor-check's
# protocol_doc, whose unit tests run first). `ok` has every row in each shape a row takes;
# `missing` names each row it lacks; `no-reasons`, whose reasons heading is renamed, is refused
# rather than checked against nothing.
cargo test --quiet --locked --manifest-path ci/descriptor-check/Cargo.toml protocol_doc
ci/protocol-doc.sh
ci/protocol-doc.sh ci/fixtures/protocol-doc/ok
ci/must-reject.sh "for ClaimRun's answer \`claim\`" "for BeginStep's answer \`run\`" \
  "for BeginStep's answer \`sleeping\`" "for Heartbeat's answer \`error\`" \
  "for ReleaseRun's answer \`due_at\`" "for the Conflict reason \`run_held\`" \
  "for the Conflict reason \`run_ended\`" "for the Unavailable reason \`draining\`" \
  "for the Unavailable reason \`lease_taken\`" "for the Unavailable reason \`engine_full\`" \
  "for the Conflict reason \`run_moved\`" "for the Unavailable reason \`engine_busy\`" \
  "for a refusal of kind Unavailable without a reason" -- \
  ci/protocol-doc.sh ci/fixtures/protocol-doc/missing
ci/must-reject.sh "no table under '### Refusal reasons'" -- \
  ci/protocol-doc.sh ci/fixtures/protocol-doc/no-reasons

# TMR-11: every field and extension of every message the proto set publishes is
# ci/descriptor-check/fields.txt's, and v0.5.0's are among them as they were. Run.deadline (0.6),
# which ExecutionService does not reach, renumbered, retyped, removed, renamed and made implicit;
# a 0.5 field's label and JSON name; a JSON name that spells the rest of a line; a field added,
# nested, in a file nothing imports and in one under google/: each refused against the file.
fields=ci/descriptor-check/fields.txt
deadline='.ironflowx.v1.Run 20 deadline optional message .google.protobuf.Timestamp json="deadline"'
leases='.ironflowx.v1.Run 15 lost_leases'
# The patterns quote the proto, `$1` included, so they stay in single quotes.
# shellcheck disable=SC2016
{
  edit deadline-renumbered run.proto 's/(Timestamp deadline = )20;/${1}72;/'
  edit deadline-retyped run.proto 's/google.protobuf.Timestamp (deadline = 20;)/string $1/'
  edit deadline-removed run.proto 's/  optional google.protobuf.Timestamp deadline = 20;\n//'
  edit deadline-renamed run.proto 's/(Timestamp )deadline( = 20;)/${1}deadline_at$2/'
  edit deadline-implicit run.proto 's/optional (google.protobuf.Timestamp deadline = 20;)/$1/'
  edit leases-repeated run.proto 's/  uint32 (lost_leases = 15 )/  repeated uint32 $1/'
  edit leases-json run.proto 's/(lost_leases = 15 \[json_name = )"lost_leases"/$1"lostLeases"/'
  edit json-spells-line function.proto \
    's/optional (uint32 max_attempts = 4 \[json_name = )"max_attempts"/$1"max_attempts oneof=_max_attempts proto3_optional"/'
  # The highest field number there is, which no field of ours takes.
  edit field-added run.proto 's/(Timestamp deadline = 20;\n)/$1  optional string note = 536870911;\n/'
  edit nested-added run.proto 's/(Timestamp deadline = 20;\n)/$1  message Inner {\n    string x = 1;\n  }\n/'
  # A field of v0.5.0 renumbered, with the file written from it: refused for v0.5.0 alone.
  edit v05-renumbered run.proto 's/(  uint32 lost_leases = )15 /${1}75 /'
  # Proto2: each singular field has presence, as a proto3 `optional` has.
  edit environment-proto2 environment.proto \
    's/syntax = "proto3";/syntax = "proto2";/; s/^  (string|google\.protobuf\.Timestamp) /  optional $1 /mg'
}
for case in unimported google extension3; do
  mkdir -p "$desc/$case/ironflowx/v1" "$desc/$case/google/protobuf"
done
printf '%s\n' 'syntax = "proto3";' 'package ironflowx.v1;' 'message Extra {' '  string x = 1;' '}' \
  >"$desc/unimported/ironflowx/v1/extra.proto"
printf '%s\n' 'syntax = "proto3";' 'package google.protobuf;' 'message Independent {' \
  '  string x = 1;' '}' >"$desc/google/google/protobuf/independent.proto"
# A file whose path under its root starts with the proto's own relative root is that file, not
# the proto's.
mkdir -p "$desc/nested-root/$proto/ironflowx/v1"
printf '%s\n' 'syntax = "proto3";' 'package review;' 'message PathProbe {' '  string note = 1;' '}' \
  >"$desc/nested-root/$proto/ironflowx/v1/run.proto"
# A singular proto3 extension has presence; a repeated one has none.
printf '%s\n' 'syntax = "proto3";' 'package ironflowx.v1;' 'import "google/protobuf/descriptor.proto";' \
  'extend google.protobuf.FieldOptions {' '  string note = 51111;' '  repeated string notes = 51112;' '}' \
  >"$desc/extension3/ironflowx/v1/extra_options.proto"
ci/proto-fields.sh
ci/proto-fields.sh "$desc/comment" "$proto"
not_listed="not in $fields:"
reject() {
  local case=$1
  shift
  ci/must-reject.sh "$@" -- ci/proto-fields.sh "$desc/$case" "$proto"
}
reject deadline-renumbered "not in the proto: $deadline" \
  "$not_listed .ironflowx.v1.Run 72 deadline optional message" \
  "a field $fields lists keeps its number, name, label and type"
reject deadline-retyped "not in the proto: $deadline" \
  "$not_listed .ironflowx.v1.Run 20 deadline optional string json=\"deadline\""
reject deadline-removed "not in the proto: $deadline" "keeps its number, name, label and type"
reject deadline-renamed "not in the proto: $deadline" "$not_listed .ironflowx.v1.Run 20 deadline_at"
reject deadline-implicit "not in the proto: $deadline" "$not_listed $deadline"
reject leases-repeated "not in the proto: $leases optional" "$not_listed $leases repeated uint32"
reject leases-json "not in the proto: $leases optional" "$not_listed $leases optional uint32 json=\"lostLeases\""
reject json-spells-line \
  "$not_listed .ironflowx.v1.PutFunctionRequest 4 max_attempts optional uint32 json=\"max_attempts oneof"
reject field-added "$not_listed .ironflowx.v1.Run 536870911 note optional string json=\"note\"" \
  "a field is new: if it is meant, run ci/proto-fields.sh --write and commit $fields"
reject nested-added "$not_listed .ironflowx.v1.Run.Inner 1 x optional string"
reject unimported "$not_listed .ironflowx.v1.Extra 1 x optional string"
reject google "$not_listed .google.protobuf.Independent 1 x optional string"
reject nested-root "$not_listed .review.PathProbe 1 note optional string json=\"note\""
# A root through a link to a directory whose name is not UTF-8 is read there, not at a sibling
# its lossy text names; and a .proto file whose name is not UTF-8 is refused, not read as the
# sibling its lossy text names. A filesystem that refuses such a name with "Illegal byte sequence",
# as macOS's does, skips both; any other failure to make them fails.
raw="$desc/non-utf8/raw-"$'\377'
if made=$(LC_ALL=C mkdir -p "$raw/ironflowx/v1" 2>&1); then
  printf '%s\n' 'syntax = "proto3";' 'package review;' 'message PathProbe {' '  string note = 1;' '}' \
    >"$raw/ironflowx/v1/path_probe.proto"
  mkdir "$desc/non-utf8/raw-"$'\357\277\275'
  ln -s "raw-"$'\377' "$desc/non-utf8/link"
  ci/must-reject.sh "$not_listed .review.PathProbe 1 note optional string" -- \
    ci/proto-fields.sh "$desc/non-utf8/link" "$proto"
  names="$desc/non-utf8-names/review"
  mkdir -p "$names"
  printf '%s\n' 'syntax = "proto3";' 'package review;' 'message NameProbe {' '  string note = 1;' '}' \
    >"$names/"$'\377'".proto"
  printf '%s\n' 'syntax = "proto3";' 'package review;' >"$names/"$'\357\277\275'".proto"
  ci/must-reject.sh "not a UTF-8 name" -- ci/proto-fields.sh "$desc/non-utf8-names" "$proto"
elif [[ $made == *": Illegal byte sequence" ]]; then
  echo "purity: $made; the fixtures of names that are not UTF-8 are skipped"
else
  echo "$made"
  echo "purity: cannot make the fixtures of names that are not UTF-8"
  exit 1
fi
reject extension3 \
  "$not_listed .google.protobuf.FieldOptions 51111 .ironflowx.v1.note optional string json=\"note\" presence extension" \
  "$not_listed .google.protobuf.FieldOptions 51112 .ironflowx.v1.notes repeated string json=\"notes\" extension"
reject environment-proto2 \
  "$not_listed .ironflowx.v1.Environment 2 name optional string json=\"name\" presence" \
  "v0.5.0's field is gone or changed: .ironflowx.v1.Environment 2 name optional string"
# --write only adds: a listed 0.6 field renumbered is refused, and the file is left as it was.
cp "$fields" "$desc/pins.txt"
PROTO_FIELDS="$desc/pins.txt" ci/must-reject.sh \
  "it only adds, and these listed fields are gone or changed in the proto:" -- \
  ci/proto-fields.sh --write "$desc/deadline-renumbered" "$proto"
cmp "$fields" "$desc/pins.txt"
# A write that fails leaves the file as it was: written whole beside it, then renamed over it.
# The same write without the limit adds Run.note, so the limited one fails for the limit alone.
check=$(cargo build --quiet --locked --manifest-path ci/descriptor-check/Cargo.toml \
  --message-format=json | jq -r 'select(.target.name? == "descriptor-check") | .executable // empty')
[ -x "$check" ] || {
  echo "purity: cargo names no descriptor-check binary to run under a file size limit"
  exit 1
}
cp "$fields" "$desc/unlimited.txt"
"$check" --write-fields "$desc/unlimited.txt" "$desc/field-added" "$proto"
grep -qF ".ironflowx.v1.Run 536870911 note " "$desc/unlimited.txt" || {
  echo "purity: --write without a limit did not add Run.note"
  exit 1
}
cp "$fields" "$desc/torn.txt"
if (
  ulimit -f 1
  "$check" --write-fields "$desc/torn.txt" \
    "$desc/field-added" "$proto"
) 2>/dev/null; then
  echo "purity: --write wrote past a file size limit"
  exit 1
fi
cmp "$fields" "$desc/torn.txt"
# A line twice: the file is as --write writes it, or refused.
{ cat "$fields"; tail -1 "$fields"; } >"$desc/twice.txt"
PROTO_FIELDS="$desc/twice.txt" ci/must-reject.sh \
  "$desc/twice.txt is not as ci/proto-fields.sh --write writes it" -- ci/proto-fields.sh
# A named type keeps its kind, a map is not a list of its entries, and an extension of a message
# of ours is a field of it, at file and message scope: each refused against a file written
# without it.
mkdir -p "$desc/kind-message/probe" "$desc/kind-enum/probe" "$desc/map/probe" "$desc/list/probe" \
  "$desc/plain/probe" "$desc/extended/probe"
printf '%s\n' 'syntax = "proto3";' 'package probe;' 'message Envelope {' '  State state = 1;' '}' \
  >"$desc/kind-message/probe/probe.proto"
cp "$desc/kind-message/probe/probe.proto" "$desc/kind-enum/probe/probe.proto"
printf '%s\n' 'message State {' '}' >>"$desc/kind-message/probe/probe.proto"
printf '%s\n' 'enum State {' '  STATE_ZERO = 0;' '}' >>"$desc/kind-enum/probe/probe.proto"
printf '%s\n' 'syntax = "proto2";' 'package probe;' 'message Envelope {' '  extensions 100 to 199;' '}' \
  >"$desc/plain/probe/probe.proto"
cp "$desc/plain/probe/probe.proto" "$desc/extended/probe/probe.proto"
printf '%s\n' 'message Namespace {' '}' >>"$desc/plain/probe/probe.proto"
printf '%s\n' 'extend Envelope {' '  optional string note = 100;' '}' 'message Namespace {' '  extend Envelope {' \
  '    optional bytes memo = 101;' '  }' '}' >>"$desc/extended/probe/probe.proto"
printf '%s\n' 'syntax = "proto3";' 'package probe;' 'message Outer {' '  map<string, int32> attr = 1;' '}' \
  >"$desc/map/probe/probe.proto"
printf '%s\n' 'syntax = "proto3";' 'package probe;' 'message Outer {' '  message AttrEntry {' \
  '    string key = 1;' '    int32 value = 2;' '  }' '  repeated AttrEntry attr = 1;' '}' >"$desc/list/probe/probe.proto"
PROTO_FIELDS="$desc/kind.txt" ci/proto-fields.sh --write "$desc/kind-message" "$proto"
PROTO_FIELDS="$desc/kind.txt" ci/must-reject.sh \
  "not in $desc/kind.txt: .probe.Envelope 1 state optional enum .probe.State" -- \
  ci/proto-fields.sh "$desc/kind-enum" "$proto"
PROTO_FIELDS="$desc/plain.txt" ci/proto-fields.sh --write "$desc/plain" "$proto"
PROTO_FIELDS="$desc/plain.txt" ci/must-reject.sh \
  "not in $desc/plain.txt: .probe.Envelope 100 .probe.note optional string json=\"note\" presence extension" \
  "not in $desc/plain.txt: .probe.Envelope 101 .probe.Namespace.memo optional bytes" -- \
  ci/proto-fields.sh "$desc/extended" "$proto"
PROTO_FIELDS="$desc/map.txt" ci/proto-fields.sh --write "$desc/map" "$proto"
PROTO_FIELDS="$desc/map.txt" ci/must-reject.sh \
  "not in $desc/map.txt: .probe.Outer 1 attr repeated message .probe.Outer.AttrEntry" -- \
  ci/proto-fields.sh "$desc/list" "$proto"
PROTO_FIELDS="$desc/v05-renumbered.txt" ci/proto-fields.sh --write "$desc/v05-renumbered" "$proto"
PROTO_FIELDS="$desc/v05-renumbered.txt" ci/must-reject.sh \
  "v0.5.0's field is gone or changed: $leases optional uint32" \
  "a field of v0.5.0 keeps its number, name, label and type" -- \
  ci/proto-fields.sh "$desc/v05-renumbered" "$proto"
# Refused for v0.5.0 alone: the file written from it matches.
v05=$(PROTO_FIELDS="$desc/v05-renumbered.txt" ci/proto-fields.sh "$desc/v05-renumbered" "$proto" || true)
if grep -q "not in" <<<"$v05"; then
  echo "purity: the v0.5.0 fixture is refused against the file, not for v0.5.0"
  exit 1
fi
rm -rf "$desc"

# ci/survivors.sh, against ci/fixtures/survivors: its exact mutants and what became of each, the
# file restored with a fresh mtime and no copy left; the changed lines alone of a git diff; and
# each way it cannot check.
# shellcheck disable=SC2016 # the backticks are the rows'
{
  fixture=ci/fixtures/survivors/src/lib.rs
  row() { printf '| `%s:%s` | `%s` | `%s` |' "$fixture" "$1" "$2" "$3"; }
  map_err='.map_err(\|e\| Error(e.to_string()))? -> .unwrap_or_default()'
  mutants="$(row 22 '.map_err(..)?' "$map_err")
$(row 28 '.map_err(..)?' "$map_err")
$(row 34 '?' 'wrapped(s)? -> wrapped(s).unwrap_or_default()')
$(row 40 AND 'AND due <= ?1 -> ')
$(row 40 AND 'AND kind = ?2 -> ')
$(row 40 'ORDER BY' 'ORDER BY due -> ')
$(row 45 MIN 'MIN(?1, ?5 - 1) -> (?1)')
$(row 45 MIN 'MIN(?1, ?5 - 1) -> (?5 - 1)')
$(row 50 MAX 'MAX(lease_until, ?1 + 1) -> (lease_until)')
$(row 50 MAX 'MAX(lease_until, ?1 + 1) -> (?1 + 1)')
$(row 58 AND "AND name = 'A AND B' -> ")
$(row 58 AND 'AND b = ?2 -> ')
$(row 58 MIN "MIN('a,b', x) -> ('a,b')")
$(row 58 MIN "MIN('a,b', x) -> (x)")
$(row 67 '?' 'number(s)? -> number(s).unwrap_or_default()')
$(row 83 '?' 'number(s)? -> number(s).unwrap_or_default()')"
  survived="$(row 28 '.map_err(..)?' "$map_err") survives |
$(row 40 AND 'AND kind = ?2 -> ') survives |
$(row 40 'ORDER BY' 'ORDER BY due -> ') survives |
$(row 45 MIN 'MIN(?1, ?5 - 1) -> (?1)') survives |
$(row 50 MAX 'MAX(lease_until, ?1 + 1) -> (?1 + 1)') survives |
$(row 58 AND 'AND b = ?2 -> ') survives |
$(row 58 MIN "MIN('a,b', x) -> ('a,b')") survives |
survivors: 7 survived, 8 killed, 1 unviable (16 mutants)"
}
# ci/survivors.sh exits <code> printing exactly <output>, or with <output> in a line and no
# survivor's row if <code> is 2.
survivors_exits() {
  local code=$1 expected=$2 output got=0
  shift 2
  output=$("$@" 2>&1) || got=$?
  if [ "$got" != "$code" ] || { [ "$code" = 2 ] && { ! grep -qF -- "$expected" <<<"$output" ||
    grep -q ' survives |$' <<<"$output"; }; } ||
    { [ "$code" != 2 ] && [ "$output" != "$expected" ]; }; then
    echo "$output"
    echo "purity: '$*' exits $got, not $code with:"
    echo "$expected"
    exit 1
  fi
}
survivors_exits 0 "$mutants" ci/survivors.sh --list "$fixture"
# The module lib.rs declares `#[cfg(test)] mod tests;` is a test item whole, named from inside src
# too.
survivors=$PWD/ci/survivors.sh
survivors_exits 0 "" ci/survivors.sh --list ci/fixtures/survivors/src/tests.rs
(cd ci/fixtures/survivors/src && survivors_exits 0 "" "$survivors" --list tests.rs)
lexed=$(mktemp -d)
mkdir "$lexed/src"
# A declaration in a comment or a string is not one.
printf '%s\n' '// #[cfg(test)] mod live;' '/* #[cfg(test)] mod live; */' \
  'const S: &str = "#[cfg(test)] mod live;";' 'pub mod live;' >"$lexed/src/lib.rs"
printf '%s\n' 'pub fn a() -> Option<u8> {' '    Some(b()?)' '}' >"$lexed/src/live.rs"
# shellcheck disable=SC2016 # the backticks are the row's
survivors_exits 0 "| \`$lexed/src/live.rs:2\` | \`?\` | \`b()? -> b().unwrap_or_default()\` |" \
  ci/survivors.sh --list "$lexed/src/live.rs"
# A test parameter or tuple field ends at its closing `)`; a method named like an item is no item.
printf '%s\n' 'fn real(a: u8, #[cfg(test)] _h: u8) -> Option<u8> {' '    f()?;' '    Some(a)' '}' \
  'struct S(u8, #[cfg(test)] u8);' 'fn after() -> Option<u8> { g()?; Some(0) }' \
  'fn arms(x: u8) -> Option<u8> {' '    match x {' '        #[cfg(test)]' \
  '        0 => a.union(b),' '        _ => h()?,' '    }' '}' >"$lexed/cfg.rs"
# shellcheck disable=SC2016 # the backticks are the rows'
survivors_exits 0 "| \`$lexed/cfg.rs:2\` | \`?\` | \`f()? -> f().unwrap_or_default()\` |
| \`$lexed/cfg.rs:6\` | \`?\` | \`g()? -> g().unwrap_or_default()\` |
| \`$lexed/cfg.rs:11\` | \`?\` | \`h()? -> h().unwrap_or_default()\` |" \
  ci/survivors.sh --list "$lexed/cfg.rs"
# A conjunct holds a whole `CASE .. END`, and ends before a JOIN's modifier, `DO UPDATE` and a `\`
# continuation.
# shellcheck disable=SC1003 # each `\` ends a line of the literal
printf '%s\n' \
  'f("SELECT 1 WHERE 1 AND CASE WHEN a = 1 AND b = 2 THEN 1 ELSE 0 END ORDER BY id");' \
  'f("SELECT 1 FROM a JOIN b ON a.id = b.id AND u.k = ?1 LEFT JOIN v ON v.id = a.id");' \
  'f("INSERT INTO t VALUES (1) ON CONFLICT(id) WHERE a = 1 AND b = 2 DO UPDATE SET a = 2");' \
  'f("SELECT 1 WHERE a = 1 \' '  AND b = 2 \' '  AND c = 3");' >"$lexed/sql.rs"
# shellcheck disable=SC2016 # the backticks are the rows'
survivors_exits 0 "| \`$lexed/sql.rs:1\` | \`AND\` | \`AND CASE WHEN a = 1 AND b = 2 THEN 1 ELSE 0 END -> \` |
| \`$lexed/sql.rs:1\` | \`AND\` | \`AND b = 2 -> \` |
| \`$lexed/sql.rs:1\` | \`ORDER BY\` | \`ORDER BY id -> \` |
| \`$lexed/sql.rs:2\` | \`AND\` | \`AND u.k = ?1 -> \` |
| \`$lexed/sql.rs:3\` | \`AND\` | \`AND b = 2 -> \` |
| \`$lexed/sql.rs:5\` | \`AND\` | \`AND b = 2 -> \` |
| \`$lexed/sql.rs:6\` | \`AND\` | \`AND c = 3 -> \` |" ci/survivors.sh --list "$lexed/sql.rs"
rm -rf "$lexed"
pristine=$(mktemp)
cp "$fixture" "$pristine"
tmp=$(mktemp -d)
sleep 1
survivors_exits 1 "$survived" env TMPDIR="$tmp" ci/survivors.sh "$fixture" -- \
  cargo test --locked --manifest-path ci/fixtures/survivors/Cargo.toml
cmp -s "$fixture" "$pristine" || { echo "purity: ci/survivors.sh did not restore $fixture"; exit 1; }
[ "$fixture" -nt "$pristine" ] || {
  echo "purity: ci/survivors.sh restored $fixture with its old mtime"
  exit 1
}
[ -z "$(ls -A "$tmp")" ] || { echo "purity: ci/survivors.sh left $tmp full"; exit 1; }
# Every mutant killed: none survives.
survivors_exits 0 "survivors: 0 survived, 16 killed, 0 unviable (16 mutants)" \
  ci/survivors.sh "$fixture" -- cmp -s "$fixture" "$pristine"
# A git diff's added lines, committed or not, under crates/*/src only, from the repository's top,
# with one file mutated at a time: the command passes only while at most one line is. A path git
# would quote but for core.quotePath, zé.rs, is read; one it quotes even so, m"q.rs, is skipped,
# its lines never read as the file's before it.
# Each multi-line SQL mutant one of whose lines changed is mutated; diff.interHunkContext fuses no
# hunks, so unchanged lines between them are not.
repo=$(mktemp -d)
(
  cd "$repo"
  git() { command git -c user.name=purity -c user.email=purity@example.invalid \
    -c commit.gpgsign=false "$@"; }
  git init -q
  git config diff.interHunkContext 3
  mkdir -p crates/x/src crates/x/tests crates/y/src
  printf '%s\n' 'fn a() -> Option<u8> {' '    let b = c()?;' '    Some(b)' '}' >crates/x/src/lib.rs
  sql() {
    printf '%s\n' 'fn q() -> Option<u8> {' '    let a = "SELECT MAX(x,' "      $1) FROM t\";" \
      '    let b = "SELECT 1 WHERE a = 1 AND' "      b = $2\";" \
      '    let c = "SELECT 1 ORDER BY a,' "      $3\";" "    let d = $4()?;" '    let e = e()?;' \
      '    let f = f()?;' '    let g = g()?;' "    let h = $5()?;" '    Some(0)' '}' >crates/x/src/sql.rs
  }
  sql y 2 b d h
  git add .
  git commit -qm base --no-verify
  git branch base
  printf '%s\n' 'fn a() -> Option<u8> {' '    let b = c()?;' '    let d = e()?;' '    Some(b)' '}' \
    >crates/x/src/lib.rs
  printf '%s\n' 'fn h() -> Option<u8> {' '    Some(i()?)' '}' >crates/y/src/lib.rs
  cp crates/y/src/lib.rs crates/x/tests/t.rs
  cp crates/y/src/lib.rs crates/x/src/zé.rs
  cp crates/y/src/lib.rs 'crates/x/src/m"q.rs'
  sql z 3 c dd hh
  git add .
  git commit -qm change --no-verify
  printf '%s\n' 'fn a() -> Option<u8> {' '    let b = c()?;' '    let d = e()?;' '    let f = g()?;' \
    '    Some(b)' '}' >crates/x/src/lib.rs
  cp crates/x/src/lib.rs crates/x/tests/t.rs
)
# shellcheck disable=SC2016 # the backticks are the rows'
changed='| `crates/x/src/lib.rs:3` | `?` | `e()? -> e().unwrap_or_default()` |
| `crates/x/src/lib.rs:4` | `?` | `g()? -> g().unwrap_or_default()` |
| `crates/x/src/sql.rs:2` | `MAX` | `MAX(x, z) -> (x)` |
| `crates/x/src/sql.rs:2` | `MAX` | `MAX(x, z) -> (z)` |
| `crates/x/src/sql.rs:4` | `AND` | `AND b = 3 -> ` |
| `crates/x/src/sql.rs:6` | `ORDER BY` | `ORDER BY a, c -> ` |
| `crates/x/src/sql.rs:8` | `?` | `dd()? -> dd().unwrap_or_default()` |
| `crates/x/src/sql.rs:12` | `?` | `hh()? -> hh().unwrap_or_default()` |
| `crates/x/src/zé.rs:2` | `?` | `i()? -> i().unwrap_or_default()` |
| `crates/y/src/lib.rs:2` | `?` | `i()? -> i().unwrap_or_default()` |'
survivors_exits 0 "$changed" sh -c "cd '$repo/crates/x' && BASE=base '$survivors' --list"
cp -R "$repo/crates" "$tmp/crates"
# shellcheck disable=SC2016 # the backticks are the rows'
survivors_exits 1 '| `crates/x/src/lib.rs:3` | `?` | `e()? -> e().unwrap_or_default()` | survives |
| `crates/x/src/lib.rs:4` | `?` | `g()? -> g().unwrap_or_default()` | survives |
| `crates/x/src/sql.rs:2` | `MAX` | `MAX(x, z) -> (x)` | survives |
| `crates/x/src/sql.rs:2` | `MAX` | `MAX(x, z) -> (z)` | survives |
| `crates/x/src/sql.rs:4` | `AND` | `AND b = 3 -> ` | survives |
| `crates/x/src/sql.rs:6` | `ORDER BY` | `ORDER BY a, c -> ` | survives |
| `crates/x/src/sql.rs:8` | `?` | `dd()? -> dd().unwrap_or_default()` | survives |
| `crates/x/src/sql.rs:12` | `?` | `hh()? -> hh().unwrap_or_default()` | survives |
| `crates/x/src/zé.rs:2` | `?` | `i()? -> i().unwrap_or_default()` | survives |
| `crates/y/src/lib.rs:2` | `?` | `i()? -> i().unwrap_or_default()` | survives |
survivors: 10 survived, 0 killed, 0 unviable (10 mutants)' \
  sh -c "cd '$repo' && BASE=base '$survivors' -- \
    sh -c 'test \"\$(cat crates/*/src/*.rs | grep -c unwrap_or_default)\" -le 1'"
diff -r "$repo/crates" "$tmp/crates" || {
  echo "purity: ci/survivors.sh did not restore $repo/crates"
  exit 1
}
rm -rf "$tmp/crates"
survivors_exits 2 "BASE 'nope' names no commit" sh -c "cd '$repo' && BASE=nope '$survivors' --list"
rm -rf "$repo"
survivors_exits 2 "usage:" ci/survivors.sh "$fixture"
survivors_exits 2 "usage:" ci/survivors.sh "$fixture" --
survivors_exits 2 "nope.rs is not a readable file" ci/survivors.sh --list nope.rs
survivors_exits 2 "fails with no mutant" ci/survivors.sh "$fixture" -- false
dir=$(mktemp -d)
# With no mutant, the command still runs, and its failure still cannot check.
printf '%s\n' 'pub fn none() {}' >"$dir/none.rs"
survivors_exits 2 "fails with no mutant" ci/survivors.sh "$dir/none.rs" -- false
# A file named like an option is a file; another file the command edits keeps its edit, since only
# the file holding a mutant is restored.
# shellcheck disable=SC2016 # $0 is the inner shell's
(cd "$dir" && cp "$OLDPWD/$fixture" ./-n.rs && survivors_exits 0 \
  "survivors: 0 survived, 16 killed, 0 unviable (16 mutants)" "$survivors" -n.rs none.rs -- \
  sh -c 'echo "// edited" >>none.rs && cmp -s -- -n.rs "$0"' "$OLDPWD/$fixture")
cmp -s "$dir/-n.rs" "$fixture" || { echo "purity: ci/survivors.sh did not restore $dir/-n.rs"; exit 1; }
grep -qx '// edited' "$dir/none.rs" || {
  echo "purity: ci/survivors.sh undid the command's edit of $dir/none.rs"
  exit 1
}
rm -rf "$dir"
dir=$(mktemp -d)
cp "$fixture" "$dir/target.rs"
cp "$fixture" "$dir/lib.rs"
ln -s target.rs "$dir/link.rs"
printf '%s\n' 'pub fn a() -> Option<u8> {' '    f()?;' '    Some(0)' '}' >"$dir/edit.rs"
cp "$dir/edit.rs" "$dir/first.rs"
# A link is refused, as is a file the baseline replaces with one, to the same bytes too, or edits,
# before the mutants of any file: a mutant would land in the file it names, or be of other text. A
# command that puts the file back over its mutant tested none. Each leaves no copy.
survivors_exits 2 "$dir/link.rs is a symbolic link" ci/survivors.sh "$dir/link.rs" -- true
# shellcheck disable=SC2016 # $0 is the inner shell's
survivors_exits 2 "$dir/lib.rs changed during the run" env TMPDIR="$tmp" ci/survivors.sh \
  "$dir/lib.rs" -- sh -c '[ -L "$0" ] || { rm "$0" && ln -s target.rs "$0"; }' "$dir/lib.rs"
cmp -s "$dir/target.rs" "$fixture" || { echo "purity: ci/survivors.sh wrote through $dir/lib.rs"; exit 1; }
# shellcheck disable=SC2016 # $0 is the inner shell's
survivors_exits 2 "$dir/edit.rs changed during the run" env TMPDIR="$tmp" ci/survivors.sh \
  "$dir/first.rs" "$dir/edit.rs" -- sh -c 'sed "s/f()/g()/" "$0" >"$0.new" && mv "$0.new" "$0"' "$dir/edit.rs"
rm "$dir/lib.rs"
cp "$fixture" "$dir/lib.rs"
survivors_exits 2 "$dir/lib.rs changed during the run" env TMPDIR="$tmp" ci/survivors.sh \
  "$dir/lib.rs" -- cp "$fixture" "$dir/lib.rs"
cmp -s "$dir/lib.rs" "$fixture" || { echo "purity: ci/survivors.sh changed $dir/lib.rs"; exit 1; }
[ -z "$(ls -A "$tmp")" ] || { echo "purity: ci/survivors.sh left $tmp full"; exit 1; }
rm -rf "$dir"
# A HUP, an INT or a TERM at the first mutant stops it, the file restored and no copy left. Its own
# process group, so the command's kill reaches it and nothing above; each signal's default action,
# so one ignored by the shell running this, as INT is in the background, is not ignored here.
for signal in HUP INT TERM; do
  dir=$(mktemp -d)
  cp "$fixture" "$dir/lib.rs"
  # shellcheck disable=SC2016 # $0 and $1 are the inner shell's
  survivors_exits 2 "" env TMPDIR="$tmp" perl -e \
    '$SIG{$_} = "DEFAULT" for qw(HUP INT TERM); setpgrp; exec @ARGV' ci/survivors.sh \
    "$dir/lib.rs" -- sh -c 'grep -q "s).unwrap_or_default" "$0" && kill "-$1" 0; exit 0' \
    "$dir/lib.rs" "$signal"
  cmp -s "$dir/lib.rs" "$fixture" || {
    echo "purity: ci/survivors.sh did not restore $dir/lib.rs at a $signal"
    exit 1
  }
  [ -z "$(ls -A "$tmp")" ] || { echo "purity: ci/survivors.sh left $tmp full at a $signal"; exit 1; }
  rm -rf "$dir"
done
rm -rf "$tmp" "$pristine"
# A file it cannot restore keeps its copy, named, and is left as it is: one the command makes a
# directory, a link to its mutant elsewhere or edits, or one a failing copy cannot put back (a cp
# on PATH that fails a copy from the numbered copies, so as root too).
cp_dir=$(mktemp -d)
cat >"$cp_dir/cp" <<EOF
#!/bin/sh
for arg; do from=\$to; to=\$arg; done
case \$from in */survivors.*/[0-9]*) echo "cp: refused" >&2; exit 1 ;; esac
exec $(command -v cp) "\$@"
EOF
chmod +x "$cp_dir/cp"
# shellcheck disable=SC2016 # $0 is the inner shell's
mutated='grep -q "s).unwrap_or_default" "$0"'
for case in directory link edit copy; do
  dir=$(mktemp -d)
  kept=$(mktemp -d)
  cp "$fixture" "$dir/lib.rs"
  path=$PATH
  case $case in
    directory) run=(sh -c "! $mutated || { rm \"\$0\" && mkdir \"\$0\"; }" "$dir/lib.rs") ;;
    link) run=(sh -c "[ -L \"\$0\" ] || ! $mutated || { mv \"\$0\" \"\$0.real\" &&
      ln -s lib.rs.real \"\$0\"; }" "$dir/lib.rs") ;;
    edit) run=(sh -c "! $mutated || echo '// edited' >>\"\$0\"" "$dir/lib.rs") ;;
    copy) path=$cp_dir:$PATH run=(true) ;;
  esac
  survivors_exits 2 "cannot restore $dir/lib.rs; its copy is $kept/survivors." \
    env TMPDIR="$kept" PATH="$path" ci/survivors.sh "$dir/lib.rs" -- "${run[@]}"
  cmp -s "$kept"/survivors.*/0 "$fixture" || {
    echo "purity: ci/survivors.sh did not keep the copy of $dir/lib.rs ($case)"
    exit 1
  }
  case $case in
    directory) [ -d "$dir/lib.rs" ] ;;
    link) [ -L "$dir/lib.rs" ] ;;
    edit) grep -qx '// edited' "$dir/lib.rs" ;;
    copy) ! cmp -s "$dir/lib.rs" "$fixture" ;;
  esac || { echo "purity: ci/survivors.sh changed $dir/lib.rs ($case)"; exit 1; }
  rm -rf "$dir" "$kept"
done
rm -rf "$cp_dir"
