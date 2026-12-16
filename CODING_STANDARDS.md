# Coding standards

Judgement rules for review. Anything a tool can check belongs in CI instead (`ci/README.md`).

- **Docs stay true.** A change that departs from a line in `docs/` (`architecture.md`,
  `decisions.md`, `invariants.md`, the behaviors) updates that line in the same PR. A new decision
  gets the next D-number in `decisions.md`, or the one its milestone's PRD issue assigned; an
  overturned one is marked superseded, not deleted.
  The issue that planned the work is not updated after it closes.
- **Assertions can fail.** For each new or changed assertion, the reviewer names the defect it
  catches and the nearest defect it lets through. One that no defect can fail is deleted; one
  looser than its case allows is tightened: when the test knows the exact expected value, the
  assertion compares to it, not `>=`, "non-decreasing" or "is some". Generalizing a shared test
  helper keeps each existing caller's assertions as strict as before.
- **Test checks land red.** A new check in a test is shown failing against the defect named for
  it (a one-line change to the code under test, then reverted), and the PR says which change
  turned it red. `ci/red.sh` applies the change, requires the failure, and only the failure, to
  name the check, restores the file and prints the PR's table row. The other way round, each
  condition the change adds to the code under test (every SQL conjunct, every error branch, each
  `?` included, its error mapped to another outcome) is dropped once: a survivor gets a test, or
  the PR says why no test can see it. Before review, `ci/survivors.sh -- <command>` drops each
  changed `?` and `.map_err(..)?`, and each SQL `AND`, `ORDER BY`, `MIN` and `MAX`, and prints the
  survivors' rows for the PR; a `WHERE`'s first or only conjunct is still dropped by hand.
- **Interleavings are named.** For a decision made from more than one read (a row and the clock,
  two rows, a row and a lock), the reviewer states what another call can commit between the reads,
  and names the lock, the transaction or the test that closes it. A gap nothing closes is a defect.
  A test of an interleaving waits for an event at the contested step (`ironflowx-store`'s
  `tests/writes` shows a writer's `BEGIN IMMEDIATE`), never for a length of silence, and stays red
  with the second party 350 ms late. A PR that adds or changes a test with a wait, a barrier, a
  spawned task or a real-time bound records `ci/stable.sh`'s row for it, 1000 runs under load by
  default. One that fails there is fixed to wait for an event or given a bound a loaded machine
  meets, never a lower `P`; when the bound is a documented promise, the failure is a product
  finding.
- **Inner waits end first.** A bound on a wait that holds other bounded waits (a thread's, a child
  process's, a poll loop's) is longer than the sum of their bounds, a wait a loop repeats counted
  each time and the cleanup after each counted too, with the margin a loaded machine needs. The
  inner wait then fails first, with its own message, and stops what it started; an outer bound that
  ends first leaves that running. A comment at the outer bound states the sum.
- **A test's processes end with it.** A test that starts a process gives it to a guard as soon as
  `spawn` returns, before anything that can panic, and waits for it with a bound. The guard kills
  and reaps it however the test ends, a panic included, from its `Drop`. The guard does not panic,
  since a panic in `Drop` while a panic unwinds aborts the test binary; it waits with a bound for
  anything it did not kill, and writes to stderr a kill that fails or a process that does not end.
  When the process can start processes of its own, the test starts it in a process group of its own
  and the guard kills the group: killing the child alone leaves the child's children running
  (`ironflowx-operations`' `tests/secrets.rs` shows `Group`).
- **Claims say how they are known.** A finding, or a line of a PR, that a test cannot pass or that
  something never happens is marked *run* or *read*. A probe that met no error says how many times
  it tried.
- **Checks prove themselves.** A new CI check lands with a fixture that triggers every pattern it
  claims to catch, and `must-reject.sh` asserts it fails for that reason, not any failure.
- **Rules are probed at their edges.** For code or a CI check that accepts or refuses input, the
  reviewer runs each limit's boundary (max, max+1, escaped forms) and the dependency features a
  downstream build can switch on, rather than reading the tests. For a CI check, that means
  throwaway fixtures that try to get past it, and legitimate cases it should still pass. The
  review lists every bypass tried and its outcome. A CI check, or a test that searches files and
  output for a secret, stops accidents, not evasion: a bypass that gets through one is a defect to
  fix in this PR, whatever an older check shares the gap, if a contributor would plausibly write it
  without trying to get past the check. Any other bypass that gets through one is listed in a code
  comment on that check, and the PR shows this repo does not have it. Code the check wrongly
  refuses is listed and shown absent the same way; if this repo has it, the check is fixed in this
  PR. A bypass that gets through anything else, product code included, is a defect to fix in this
  PR. If the author and a reviewer, or two reviewers, disagree on which kind a bypass is, the
  maintainer decides.
- **Limits leave with proof.** A change that deletes a documented limit, caveat or failure cause
  includes a test showing it no longer happens. Without one, the line stays.
- **Tables are tested by row.** For each table in `architecture.md` that maps an input or a state
  to an outcome (the Open table, the Errors table), every row has a test that produces that state
  and checks the outcome.
- **Refusals say what is true.** Test each refusal's hint, and each message that tells the caller
  what to change, for what it says, not only its kind. Every scope, operation, field or next step
  it names must exist in the code.
- **A value or list has one source.** A cap, a set of names or a count is defined once. Text that
  states it (a message, a doc comment, a `.proto` option) is built from that source, or a test
  fails when the two differ; a test that only repeats the text's literal does not. A PR that
  changes the value or list greps `docs/`, `GLOSSARY.md`, the READMEs, the comments, the messages
  and the `.proto` files for text that states it, and updates each.
- **A rollback claim names its builds.** A line of a PR or of `docs/` that says an older or a newer
  build opens, refuses or survives what this change writes names each build (version or SHA) it
  was run against. A build it was not run against is listed as not checked.
- **A platform's fixture is red on that platform.** A fixture or check that can fail on one
  platform only (Linux, say) is built and shown red there, in a container if need be, before the
  last review round. CI is not the first place it runs.
- **Docs state the condition.** A doc line that says when something holds states the condition
  itself, not a list of the cases outside it: the list is wrong at the next case added.
- **Normalizers are compared old against new.** A fix that normalizes input before it compares or
  matches is run, old code and new, over inputs made to differ (tabs, non-breaking spaces,
  metadata, mixed case), and the PR lists each input whose outcome changed.
