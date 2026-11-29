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
case $runs in '' | *[!0-9]* | 0*) echo "stable: RUNS must be a whole number above 0"; exit 2 ;; esac
case $p in '' | *[!0-9]* | 0*) echo "stable: P must be a whole number above 0"; exit 2 ;; esac

# Parallel cargo calls would wait on its build lock: the binary runs alone.
bin=$(cargo test --locked -p "$package" --test "$target" --no-run --message-format=json |
  jq -r --arg t "$target" \
    'select(.reason == "compiler-artifact" and .target.name == $t) | .executable // empty') || {
  echo "stable: cannot build $package's test target $target"
  exit 2
}
[ -n "$bin" ] || { echo "stable: cannot build $package's test target $target"; exit 2; }

command="ci/stable.sh $package $target${*:+ $*}"
[ -n "${BEHAVIORS_TAG:-}" ] && command="BEHAVIORS_TAG=$BEHAVIORS_TAG $command"
dir=$(mktemp -d)
# The workers too, so an interrupt stops them. shortcut: a PID file can name a run that just
# ended, whose PID the system may reuse; upgrade if a stray kill is ever seen.
# shellcheck disable=SC2046 # one PID a word
trap 'kill $(jobs -p) $(cat "$dir"/*.pid 2>/dev/null) 2>/dev/null; rm -rf "$dir"' EXIT

if ! output=$("$bin" "$@" 2>&1); then
  echo "$output"
  echo "stable: the first run failed, so '$command' cannot be checked"
  exit 2
fi
if ! grep -qE '^test result: ok\. 1 passed;|^behaviors: [1-9][0-9]* tagged scenarios passed$' \
  <<<"$output"; then
  echo "$output"
  echo "stable: '$command' ran no test or more than one"
  exit 2
fi

# Each worker claims the next run number with mkdir, which only one caller can win.
worker() {
  local w=$1 next=2
  shift
  while [ ! -d "$dir/failed" ]; do
    while [ "$next" -le "$runs" ] && ! mkdir "$dir/run.$next" 2>/dev/null; do
      next=$((next + 1))
    done
    [ "$next" -le "$runs" ] || return 0
    "$bin" "$@" >"$dir/$next.out" 2>&1 &
    echo $! >"$dir/$w.pid"
    if wait $!; then
      rm -f "$dir/$next.out" "$dir/$w.pid"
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
echo "| \`$command\` | $runs at P=$p | stable |"
