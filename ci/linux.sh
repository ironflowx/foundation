#!/usr/bin/env bash
# Usage: ci/linux.sh <commit> <command> [<arg>...]
# Runs <command> on Linux in a copy of <commit>'s tree, to show a check red or green there from
# another OS (CODING_STANDARDS.md, "A platform's fixture is red on that platform"). Needs docker.
# The container runs the rust image of rust-toolchain.toml's channel, with jq added for
# ci/doc-pins.sh. The copy gets each file's time of extraction, not its commit time, so Cargo
# rebuilds what <commit> changed: with commit times, an older commit's sources look older than a
# newer commit's build, and Cargo keeps that build. The build and Cargo's registry stay in the
# volumes ironflowx-linux-target and ironflowx-linux-cargo for the next run; remove them with
# `docker volume rm` to start cold. The container and the copy end with the command.
set -euo pipefail
[ $# -ge 2 ] || { echo "usage: ci/linux.sh <commit> <command> [<arg>...]"; exit 2; }
commit=$1
shift
cd "$(dirname "$0")/.."
git rev-parse -q --verify "$commit^{commit}" >/dev/null ||
  { echo "linux: '$commit' names no commit"; exit 2; }
channel=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
[ -n "$channel" ] || { echo "linux: rust-toolchain.toml names no channel"; exit 2; }
image=ironflowx-linux:$channel
# Docker keeps the layer, so only the first run for a channel installs jq.
printf 'FROM rust:%s\nRUN apt-get update && apt-get install -y --no-install-recommends jq \\\n  && rm -rf /var/lib/apt/lists/*\n' \
  "$channel" | docker build -q -t "$image" - >/dev/null
# The tree comes on stdin, so no copy is left on this machine.
# shellcheck disable=SC2016 # the container's shell expands it
git archive "$commit" | docker run --rm -i \
  -v ironflowx-linux-target:/target -v ironflowx-linux-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target "$image" \
  bash -c 'mkdir /src && tar -x -m -C /src && cd /src && exec "$@"' linux "$@"
