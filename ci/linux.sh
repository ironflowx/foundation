#!/usr/bin/env bash
# Usage: ci/linux.sh <commit> <command> [<arg>...]
# Runs <command> on Linux in a copy of <commit>'s tree, to show a check red or green there from
# another OS (CODING_STANDARDS.md, "A platform's fixture is red on that platform"). Needs docker.
# The container runs the rust image of the channel <commit>'s rust-toolchain.toml names, with jq
# added for ci/doc-pins.sh, and an init as PID 1, which reaps what the command leaves. The copy
# gets each file's time of extraction, not its commit time, so Cargo rebuilds what <commit>
# changed: with commit times, an older commit's sources look older than a newer commit's build,
# and Cargo keeps that build. The build and Cargo's registry stay in the volumes
# ironflowx-linux-target and ironflowx-linux-cargo for the next run; remove them with
# `docker volume rm` to start cold. A run cut short while docker creates its container can leave
# it created, holding the volumes: `docker ps -a --filter volume=ironflowx-linux-target` lists it,
# and `docker rm` removes it. One run at a time uses the volumes: `flock`, a process of its own
# that the command cannot reach, locks the target volume from before the extraction until the
# command ends, as a run that extracts first and builds after another run would take that run's
# build. The build is in a directory under the volume, so `cargo clean` leaves the volume and the
# lock. The container and the copy end with the command.
set -euo pipefail
[ $# -ge 2 ] || { echo "usage: ci/linux.sh <commit> <command> [<arg>...]"; exit 2; }
# The commit's ID, read once: a branch that moves during the run does not change what is copied.
commit=$(git rev-parse -q --verify "$1^{commit}") || { echo "linux: '$1' names no commit"; exit 2; }
shift
cd "$(dirname "$0")/.."
channel=$(git show "$commit:rust-toolchain.toml" | sed -n 's/^channel = "\(.*\)"$/\1/p')
[ -n "$channel" ] || { echo "linux: $commit's rust-toolchain.toml names no channel"; exit 2; }
image=ironflowx-linux:$channel
# Docker keeps the layer, so only the first run for a channel installs jq.
printf 'FROM rust:%s\nRUN apt-get update && apt-get install -y --no-install-recommends jq \\\n  && rm -rf /var/lib/apt/lists/*\n' \
  "$channel" | docker build -q -t "$image" - >/dev/null
# The tree comes on stdin, so no copy is left on this machine. `flock -o` closes the lock's
# descriptor in the command, and holds the lock until the command ends.
# shellcheck disable=SC2016 # the container's shell expands it
git archive "$commit" | docker run --rm -i --init \
  -v ironflowx-linux-target:/target -v ironflowx-linux-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target/build "$image" \
  flock -o /target bash -c 'mkdir /src && tar -x -m -C /src && cd /src && exec "$@"' linux "$@"
