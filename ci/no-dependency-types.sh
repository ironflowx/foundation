#!/usr/bin/env bash
# Usage: ci/no-dependency-types.sh <public-api snapshot...>
# Fails if a public API names a type from outside std and this workspace: the log's types stay
# private to ironflowx-cell (architecture.md, "Depends on"), and neither the read store, the runtime
# nor the wire's libraries may leak through a signature or a trait impl, where a version bump
# becomes a breaking change. The Axum Router is allowed where the door returns routes or the
# host helper takes the host's router.
# A re-export's line does not say whose type it is, so each is named here: ours. Not caught: one of
# those names pointed at a dependency's type; a public alias of one
# (`pub type ironflowx::Store = ironflowx_store::ControlPlane`); and a module of ours whose function
# returns one, since every path of this workspace is allowed.
set -euo pipefail
crates=$(cd "$(dirname "$0")/../crates" && printf '%s|' * | tr - _)
# perl: the path's root is what no path and no name precedes. Its $ARGV is perl's.
# shellcheck disable=SC2016
found=$(CRATES=${crates%|} perl -ne '
  my $line = $_;
  if (/^pub (use|extern crate) /
      && !/^pub use ironflowx::(cell|core|operations)$/
      && !/^pub use ironflowx::proto::<<ironflowx_proto::\*>>$/
      && !/^pub use ironflowx_cell::(Emit|Event|EventPage|EventSubmission|ItemOutcome|Refusal)$/
      && !/^pub use ironflowx_cell::(Begun|Claim|Command|Definition|ExecutionOutcome|Function)$/
      && !/^pub use ironflowx_cell::(Explanation|FunctionPage|JournalEntry|JournalKind|JournalPage|ListedError|Next|Origin|QueuedBecause|Reason|Run|RunEnd|RunError|RunFilter|RunPage|RunSummary|Status)$/
      && !/^pub use ironflowx_execution::(EngineEmit|Error|Event|NewEvent|PageBudget|Refusal)$/
      && !/^pub use ironflowx_operations::(Fault|FireLimit|HostClock|LedgerState|OpenError|RecoverError|SeedState|StoreError)$/
      && !/^pub use ironflowx_proto::limits$/) {
    print "$ARGV:$.: $_";
    next;
  }
  $line =~ s/-> axum::routing::Router$// if /^pub fn ironflowx_doors::(router|rpc_routes|probe_routes)</;
  $line =~ s{
    ^(pub[ ]fn[ ]ironflowx_host::serve\(ironflowx_operations::Engine,[ ]std::net::tcp::TcpListener)
    ,[ ]axum::routing::Router(?=,[ ])
  }{$1}x;
  while ($line =~ /(?<![\w:])([a-z_]\w*)::/g) {
    next if $1 =~ /^(core|alloc|std|$ENV{CRATES})$/;
    print "$ARGV:$.: $_";
    last;
  }
  close ARGV if eof' "$@")
if [ -n "$found" ]; then
  echo "public API naming a dependency's type (wrap it in a private type), or a re-export that" \
    "$0 does not name:"
  echo "$found"
  exit 1
fi
