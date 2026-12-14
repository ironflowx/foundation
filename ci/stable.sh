#!/usr/bin/env bash
# Usage: [RUNS=n] [P=n] [FEATURES=f] ci/stable.sh <package> <test-target|--lib> [args...]
# Runs one test RUNS times (1000 by default), P at once (twice the CPUs by default), and fails at
# the first failure (CODING_STANDARDS.md, "Interleavings are named"). The copies are the load. It
# builds the target, or with `--lib` the library's unit tests, once and runs its binary with
# <args>: `--exact <path::name>` for a #[test]; for a behaviors scenario, none, with
# BEHAVIORS_TAG=@<ID> set. One run goes first, alone, and must pass one test (libtest's
# `1 passed`) or the tagged behaviors scenarios, or it cannot check.
# Exits 0 stable, printing a row for the PR; 1 at a failure, printing that run's output; 2 when it
# cannot check.
# FEATURES, where set, are the package's features the target is built with, as `--features`.
# Zero failures in n runs puts the failure rate below about 3/n at 95% confidence.
set -uo pipefail
if [ $# -lt 2 ]; then
  echo "usage: [RUNS=n] [P=n] [FEATURES=f] ci/stable.sh <package> <test-target|--lib> [args...]"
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
# shortcut: `--lib` finds a library of the default crate type only; upgrade if one sets another.
build=(--test "$target") kind=test
[ "$target" = --lib ] && build=(--lib) kind=lib
[ -n "${FEATURES:-}" ] && build+=(--features "$FEATURES")
artifact=$(cargo test --locked -p "$package" "${build[@]}" --no-run \
  --message-format=json-render-diagnostics | jq -r --arg t "$target" --arg k "$kind" 'select(
    .reason == "compiler-artifact" and .profile.test and .target.kind == [$k]
    and ($k == "lib" or .target.name == $t)) | .manifest_path, .executable') \
  && [ -n "$artifact" ] || {
  echo "stable: cannot build $package's test target $target"
  exit 2
}
bin=${artifact#*$'\n'}
CARGO_MANIFEST_DIR=$(dirname "${artifact%%$'\n'*}")
export CARGO_MANIFEST_DIR
cd "$CARGO_MANIFEST_DIR" || exit 2
# shortcut: every run, the first too, is a job, which starts with SIGINT ignored, so a test that
# needs a child to die of SIGINT fails at run 1 (exit 2); no test here does. Upgrade if one does.

command="ci/stable.sh $package $target${*:+ $*}"
[ -n "${FEATURES:-}" ] && command="FEATURES=$FEATURES $command"
[ -n "${BEHAVIORS_TAG:-}" ] && command="BEHAVIORS_TAG=$BEHAVIORS_TAG $command"
# A template, since macOS ignores TMPDIR without one.
dir=$(mktemp -d "${TMPDIR:-/tmp}/stable.XXXXXX") || exit 2
# The workers too, so an interrupt stops them, and each worker kills its own run. shortcut: only
# the workers and the test binaries they started are killed, not a binary's own children, and a
# PID file or `$!` can name a run that just ended, whose PID the system may reuse; upgrade if a
# stray process or kill is ever seen.
# shellcheck disable=SC2046 # one PID a word
trap 'kill $(jobs -p) $(cat "$dir"/*.pid 2>/dev/null) 2>/dev/null; rm -rf "$dir"' EXIT
trap 'exit 2' INT TERM

# Run as a job and waited for, so a signal is not held until it ends. The output file is opened
# first, so a run that cannot save its output is not read as a failing test.
exec 3>"$dir/1.out" || exit 2
"$bin" "$@" >&3 2>&1 3>&- &
exec 3>&-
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

# Each worker claims the next run number by creating its file with noclobber (`set -C`, an
# O_EXCL open), which only one caller can win, unlike some mkdirs (uutils 0.10.0, Ubuntu 26.04),
# and marks each run that passed, so a claim that failed for another reason is counted, not
# skipped. The first failure is claimed the same way.
worker() {
  local w=$1 next=2
  shift
  trap 'kill $! 2>/dev/null; exit' TERM
  while :; do
    while [ "$next" -le "$runs" ] && ! (set -C; : >"$dir/run.$next") 2>/dev/null; do
      next=$((next + 1))
    done
    # After the claim, so a failure that came while this worker claimed starts no run.
    [ "$next" -le "$runs" ] && [ ! -e "$dir/failed" ] && [ ! -e "$dir/setup-failed" ] || return 0
    if ! exec 3>"$dir/$next.out"; then
      (set -C; : >"$dir/setup-failed") 2>/dev/null
      return 0
    fi
    "$bin" "$@" >&3 2>&1 3>&- &
    exec 3>&-
    echo $! >"$dir/$w.pid"
    if wait $!; then
      rm -f "$dir/$next.out" "$dir/$w.pid"
      : >"$dir/ok.$next"
    else
      rm -f "$dir/$w.pid"
      (set -C; printf '%s\n' "$next" >"$dir/failed") 2>/dev/null
      return 0
    fi
  done
}
# At most one worker per run left, so a P above RUNS starts none to spare.
workers=$p
[ "$workers" -ge "$runs" ] && workers=$((runs - 1))
for ((w = 1; w <= workers; w++)); do
  worker "$w" "$@" &
done
# Polled, not `wait -n`: macOS's bash 3.2 has none. A failure kills the runs still going.
while [ -n "$(jobs -rp)" ]; do
  if [ -e "$dir/failed" ] || [ -e "$dir/setup-failed" ]; then
    # shellcheck disable=SC2046 # one PID a word
    kill $(cat "$dir"/*.pid 2>/dev/null) 2>/dev/null
  fi
  sleep 0.2
done
wait
# Before failed: the stop after a setup failure kills runs, and each killed run writes failed.
if [ -e "$dir/setup-failed" ]; then
  echo "stable: a run could not open its output file, so '$command' cannot be checked"
  exit 2
fi
if [ -e "$dir/failed" ]; then
  k=$(cat "$dir/failed")
  cat "$dir/$k.out"
  echo "stable: failed at run $k of $runs (P=$p)"
  exit 1
fi
# Counted only if find and wc both succeed and give one number, compared as text so a count too
# long for test's -ne cannot overflow into a match: a broken count is never stable.
passed=$(find "$dir" -name 'ok.*' | wc -l) || {
  echo "stable: cannot count the runs that passed, so it cannot check"; exit 2; }
case $passed in *$'\n'*)
  echo "stable: cannot count the runs that passed, so it cannot check"; exit 2 ;; esac
if [[ $passed =~ ^[[:blank:]]*(0|[1-9][0-9]*)[[:blank:]]*$ ]]; then
  passed=${BASH_REMATCH[1]}
else
  echo "stable: cannot count the runs that passed, so it cannot check"; exit 2
fi
if [ "$passed" != "$((runs - 1))" ]; then
  echo "stable: $passed of the $((runs - 1)) runs after the first passed, so it cannot check"
  exit 2
fi
echo "| \`$command\` | $runs at P=$p | stable |"
