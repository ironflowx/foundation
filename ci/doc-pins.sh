#!/usr/bin/env bash
# Usage: ci/doc-pins.sh
# The doc-pins job: the docs name only the segment-log version Cargo.toml pins, every published
# crate and every requirement on one is at the workspace version, and each check still rejects
# its fixture and passes the cases it must; docs/protocol.md has a row for each answer and reason.
set -euo pipefail
cd "$(dirname "$0")/.."
ci/check-pins.sh crates/ironflowx-cell/Cargo.toml docs crates README.md GLOSSARY.md
ci/must-reject.sh "ci/fixtures/stale-pin/doc.md:3:" "ci/fixtures/stale-pin/doc.md:5:" -- \
  ci/check-pins.sh ci/fixtures/stale-pin/Cargo.toml ci/fixtures/stale-pin/doc.md
ci/check-versions.sh .
ci/must-reject.sh "release.sh reads version 0.5.0," "b is at 0.5.0," \
  "ci/published: z is listed as published, but" "b is published, but" "[workspace.dependencies] requires a 0.5.0," \
  "[workspace.dependencies] requires c 0.5.0," "[workspace.dependencies] requires c 0.4.0," \
  "b requires a ^0.5.0," "b requires a from git," "a requires b from git," \
  "a requires c by path alone," "b requires c by path alone," "e requires a ^0.5," \
  "g requires a ^0.4," "f requires a from git," "'y z' is not one crate name" \
  "a is listed more than once" "requires a 0.6.0,<0.6.4," "a requires a *," "c requires a *," \
  "requires a 0.6.0+," "b requires b *," "examples/h/Cargo.toml: [workspace.dependencies] requires a *," \
  $'requires a =\t0.6.0,' "requires a 0 .6.0," \
  "requires a =0.6.0+build," $'requires a 0.6.0\t,' "a requires c *," \
  "newest release section is '## 0.5.0'," -- \
  ci/check-versions.sh ci/fixtures/stale-version
# The listed a is published: the one "listed as published" line must be z's, not one per a too.
found=$(ci/check-versions.sh ci/fixtures/stale-version || [ $? -eq 1 ])
listed=$(grep -c "is listed as published, but" <<<"$found" || [ $? -eq 1 ])
[ "$listed" = 1 ] ||
  { echo "doc-pins: stale-version has $listed 'listed as published' lines, not z's alone"; exit 1; }
ci/must-reject.sh "no [workspace.package] version" -- ci/check-versions.sh ci/fixtures/versions-unset
ci/must-reject.sh "newest release section is '## 0.6.0'," -- \
  ci/check-versions.sh ci/fixtures/versions-bare-heading
ci/must-reject.sh "newest release section is '## 0.6.0 -   '," -- \
  ci/check-versions.sh ci/fixtures/versions-blank-title
ci/must-reject.sh "newest release section is '## 0.6.0 -'," -- \
  ci/check-versions.sh ci/fixtures/versions-dash-only
ci/must-reject.sh "version 0.6.0+build has build metadata," -- \
  ci/check-versions.sh ci/fixtures/versions-build-metadata
ci/check-versions.sh ci/fixtures/versions-ok
# #399: docs/protocol.md has an obligations row for each answer, and each `Conflict` or
# `Unavailable` reason.
cargo test --quiet --locked --manifest-path ci/descriptor-check/Cargo.toml protocol_doc
ci/protocol-doc.sh
ci/protocol-doc.sh ci/fixtures/protocol-doc/ok
ci/must-reject.sh "for ClaimRun's answer \`claim\`" "for BeginStep's answer \`run\`" \
  "for BeginStep's answer \`sleeping\`" "for Heartbeat's answer \`error\`" \
  "for ReleaseRun's answer \`due_at\`" "for the Conflict reason \`run_held\`" \
  "for the Unavailable reason \`draining\`" "for the Unavailable reason \`lease_taken\`" \
  "for the Unavailable reason \`engine_full\`" "for the Conflict reason \`run_moved\`" \
  "for the Unavailable reason \`engine_busy\`" -- ci/protocol-doc.sh ci/fixtures/protocol-doc/missing
ci/must-reject.sh "no table under '### Refusal reasons'" -- \
  ci/protocol-doc.sh ci/fixtures/protocol-doc/no-reasons
