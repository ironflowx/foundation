#!/usr/bin/env bash
# Usage: [RUNS=n] [P=n] ci/stable.sh <package> <test-target> [args...]
# Runs one test RUNS times (1000 by default), P at once (twice the CPUs by default), and fails at
# the first failure (CODING_STANDARDS.md, "Interleavings are named"). The copies are the load. It
# builds the target once and runs its binary with <args>: `--exact <path::name>` for a #[test];
# for a behaviors scenario, none, with BEHAVIORS_TAG=@<ID> set. One run goes first, alone, and must
# pass one test (libtest's `1 passed`) or the tagged behaviors scenarios, or it cannot check.
# Exits 0 stable, printing a row for the PR; 1 at a failure, printing that run's output; 2 when it
# cannot check.
# Zero failures in n runs puts the failure rate below about 3/n at 95% confidence.
set -uo pipefail
if [ $# -lt 2 ]; then
  echo "usage: [RUNS=n] [P=n] ci/stable.sh <package> <test-target> [args...]"
  exit 2
fi
package=$1 target=$2
shift 2
runs=${RUNS:-1000}
p=${P:-$((2 * $(getconf _NPROCESSORS_ONLN)))}
# At most 9 digits, so the arithmetic below cannot overflow.
case $runs in '' | *[!0-9]* | 0* | ??????????*)
  echo "stable: RUNS must be a whole number from 1 to 999999999"; exit 2 ;; esac
case $p in '' | *[!0-9]* | 0* | ??????????*)
  echo "stable: P must be a whole number from 1 to 999999999"; exit 2 ;; esac

command -v jq >/dev/null || { echo "stable: needs jq"; exit 2; }
# Parallel cargo calls would wait on its build lock: the binary runs alone, as cargo runs it, in
# its package's directory with CARGO_MANIFEST_DIR set. Diagnostics go to stderr, not into jq.
artifact=$(cargo test --locked -p "$package" --test "$target" --no-run \
  --message-format=json-render-diagnostics | jq -r --arg t "$target" 'select(.reason ==
    "compiler-artifact" and .target.name == $t and .target.kind == ["test"])
    | .manifest_path, .executable') && [ -n "$artifact" ] || {
  echo "stable: cannot build $package's test target $target"
  exit 2
}
bin=${artifact#*$'\n'}
CARGO_MANIFEST_DIR=$(dirname "${artifact%%$'\n'*}")
export CARGO_MANIFEST_DIR
cd "$CARGO_MANIFEST_DIR" || exit 2
# shortcut: runs after the first are jobs, which ignore SIGINT, so a test that needs a child to
# die of SIGINT fails from run 2; no test here does. Upgrade if one does.

command="ci/stable.sh $package $target${*:+ $*}"
[ -n "${BEHAVIORS_TAG:-}" ] && command="BEHAVIORS_TAG=$BEHAVIORS_TAG $command"
# A template, since macOS ignores TMPDIR without one.
dir=$(mktemp -d "${TMPDIR:-/tmp}/stable.XXXXXX") || exit 2
# The workers too, so an interrupt stops them. shortcut: a PID file can name a run that just
# ended, whose PID the system may reuse; upgrade if a stray kill is ever seen.
# shellcheck disable=SC2046 # one PID a word
trap 'kill $(jobs -p) $(cat "$dir"/*.pid 2>/dev/null) 2>/dev/null; rm -rf "$dir"' EXIT
trap 'exit 2' INT TERM

# Run as a job and waited for, so a signal is not held until it ends.
"$bin" "$@" >"$dir/1.out" 2>&1 &
echo $! >"$dir/0.pid"
wait $!
code=$?
rm -f "$dir/0.pid"
if [ "$code" -ne 0 ]; then
  cat "$dir/1.out"
  echo "stable: the first run failed, so '$command' cannot be checked"
  exit 2
fi
if ! grep -qE '^test result: ok\. 1 passed;|^behaviors: [1-9][0-9]* tagged scenarios passed$' \
  "$dir/1.out"; then
  cat "$dir/1.out"
  echo "stable: '$command' ran no test or more than one"
  exit 2
fi

# Each worker claims the next run number with mkdir, which only one caller can win, and marks
# each run that passed, so a claim that failed for another reason is counted, not skipped.
worker() {
  local w=$1 next=2
  shift
  while :; do
    while [ "$next" -le "$runs" ] && ! mkdir "$dir/run.$next" 2>/dev/null; do
      next=$((next + 1))
    done
    # After the claim, so a failure that came while this worker claimed starts no run.
    [ "$next" -le "$runs" ] && [ ! -d "$dir/failed" ] || return 0
    "$bin" "$@" >"$dir/$next.out" 2>&1 &
    echo $! >"$dir/$w.pid"
    if wait $!; then
      rm -f "$dir/$next.out" "$dir/$w.pid"
      : >"$dir/ok.$next"
    else
      rm -f "$dir/$w.pid"
      mkdir "$dir/failed" 2>/dev/null && echo "$next" >"$dir/failed/run"
      return 0
    fi
  done
}
for ((w = 1; w <= p; w++)); do
  worker "$w" "$@" &
done
# Polled, not `wait -n`: macOS's bash 3.2 has none. A failure kills the runs still going.
while [ -n "$(jobs -rp)" ]; do
  if [ -d "$dir/failed" ]; then
    # shellcheck disable=SC2046 # one PID a word
    kill $(cat "$dir"/*.pid 2>/dev/null) 2>/dev/null
  fi
  sleep 0.2
done
wait
if [ -d "$dir/failed" ]; then
  k=$(cat "$dir/failed/run")
  cat "$dir/$k.out"
  echo "stable: failed at run $k of $runs (P=$p)"
  exit 1
fi
passed=$(find "$dir" -name 'ok.*' | wc -l)
if [ "$passed" -ne $((runs - 1)) ]; then
  echo "stable: $((passed)) of the $((runs - 1)) runs after the first passed, so it cannot check"
  exit 2
fi
echo "| \`$command\` | $runs at P=$p | stable |"
