#!/usr/bin/env bash
# Usage: ci/check.sh [--from <text>]
# Runs every CI job but `soak` locally, in .github/workflows/ci.yml's order, and stops at the
# first failure. With --from, it starts at the first step whose `== ` line starts with <text>, so
# a failed step's line, copied with or without its `== `, goes on from that step without the ones
# before it. It fails if no step's line starts with <text>.
# The tools come from ci/install-tools.sh; actionlint, shellcheck and gh (logged in) from your
# package manager.
# Commit first: public-api compares the snapshots with git.
set -euo pipefail
cd "$(dirname "$0")/.."
from=
if [ $# -gt 0 ]; then
  [ $# -eq 2 ] && [ "$1" = --from ] && [ -n "${2#== }" ] ||
    { echo "usage: ci/check.sh [--from <text>]"; exit 2; }
  from=${2#== }
fi
# Each step's output is shown only if it fails, so a passing run stays a few lines long. A step
# before the one --from names is listed, not run.
step() {
  if [ -n "$from" ]; then
    case "$*" in
    "$from"*) from= ;;
    *)
      echo "-- skipped: $*"
      return 0
      ;;
    esac
  fi
  echo "== $*"
  local out
  out=$(mktemp)
  if ! "$@" >"$out" 2>&1; then
    cat "$out"
    rm -f "$out"
    exit 1
  fi
  rm -f "$out"
}
step cargo fmt --all --check
step sh -c 'ci/comment-width.sh crates examples ci/*.sh'
step ci/must-reject.sh "ci/fixtures/comment-width/long.sh:3:" "ci/fixtures/comment-width/long.rs:3:" \
  "ci/fixtures/comment-width/long.rs:4:" "ci/fixtures/comment-width/long.rs:5: 101 columns" -- \
  ci/comment-width.sh ci/fixtures/comment-width
step ci/comment-width.sh ci/fixtures/comment-width-ok
step cargo clippy --workspace --all-targets --locked -- -D warnings
step ci/no-protoc.sh cargo build --workspace --all-targets --locked
needs=ci/fixtures/needs-protoc
with_protoc() {
  local in=$PWD/$needs
  PATH="$in/has-protoc:$in/has-buf:$PATH" PROTOC="$in/has-protoc/protoc" \
    BUF="$in/has-buf/buf" "$@"
}
step with_protoc cargo build --locked --manifest-path "$needs/Cargo.toml"
step with_protoc ci/must-reject.sh "protoc did not run" "buf did not run" -- \
  ci/no-protoc.sh cargo build --locked --manifest-path "$needs/Cargo.toml"
# CI's seeded test budgets, whatever a replay left in the shell.
step env -u CRASH_SEED -u RUN_MODEL_SEED CRASH_KILLS=100 RUN_MODEL_CASES=8 \
  cargo test --workspace --locked
step env IRONFLOWX_FACADE_FEATURES=none cargo test -p ironflowx --locked --test features
step ci/no-facade-http.sh
step ci/must-reject.sh "dependency 'connectrpc'" "dependency 'http'" "dependency 'hyper'" \
  "dependency 'hyper-util'" "dependency 'rustls'" "dependency 'rustls-native-certs'" -- \
  ci/no-facade-http.sh --features client-tls
step env IRONFLOWX_FACADE_FEATURES=client cargo test -p ironflowx --locked --features client \
  --test features --example whoami
step env IRONFLOWX_FACADE_FEATURES=client-tls cargo test -p ironflowx --locked --features client-tls \
  --test features --example whoami
step env NO_CLIENT_TLS=1 cargo test -p ironflowx-proto --locked --test client
step cargo test -p ironflowx-proto --locked --test client --features client-tls,rustls/ring
step cargo test -p ironflowx-events --locked --features serde_json/arbitrary_precision
step cargo test -p ironflowx-proto --locked --all-features --test wire \
  --features serde_json/arbitrary_precision,serde_json/raw_value
step cargo deny check
step ci/purity.sh
step rustup target add wasm32-unknown-unknown
for crate in ironflowx-core ironflowx-events ironflowx-authz ironflowx-execution; do
  step cargo check --locked --target wasm32-unknown-unknown -p "$crate"
done
# ironflowx/ironflow's suite against this checkout, from a temporary fetch of the branch ci/app-ref
# names, as refs/heads/<branch> (D122); the build stays in target/conformance for the next run.
# One step, so --from cannot start at the suite with no fetch. Joined by &&: `set -e` does not
# stop a function that step runs in its `if`.
ironflow=$(mktemp -d)
trap 'rm -rf "$ironflow"' EXIT
conformance() {
  local app_ref
  app_ref=$(ci/app-ref.sh) || { echo "$app_ref"; return 1; }
  git -C "$ironflow" init -q &&
    git -C "$ironflow" fetch -q --depth 1 https://github.com/ironflowx/ironflow "$app_ref" &&
    git -C "$ironflow" checkout -q FETCH_HEAD &&
    env CARGO_TARGET_DIR="$PWD/target/conformance" "$ironflow/ci/conformance.sh" .
}
step conformance
step sh -c 'cd examples/embed && cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo run --locked && cargo run --locked --bin executor'
step sh -c 'cd examples/coffee-shop && cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked'
step ci/public-api.sh
step ci/doc-pins.sh
# clippy-macos's doc-pins steps, on macOS's bash 3.2, which a newer bash first on PATH would hide.
if [ "$(uname -s)" = Darwin ]; then
  step ci/must-reject.sh ": none[@]: unbound variable" -- \
    ci/bash32.sh ci/fixtures/bash32/empty-array.sh
  step ci/bash32.sh ci/doc-pins.sh
fi
step actionlint
step shellcheck -x ci/*.sh .githooks/*
step ci/required-checks.sh
[ -z "$from" ] || { echo "check: no step's line starts with '$from'"; exit 2; }
if [ $# -gt 0 ]; then
  echo "== the CI checks from '${2#== }' on passed"
else
  echo "== all CI checks passed"
fi
