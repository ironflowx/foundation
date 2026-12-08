## Agent skills

### Issue tracker

Issues and specs live as GitHub issues on `ironflowx/foundation`, through the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default labels: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` at the root, and one `docs/decisions.md` numbered across milestones. See `docs/agents/domain.md`.

### Docs

Milestone plans (PRDs, specs, slices) live in GitHub issues: one tracking issue per milestone, titled with the milestone (e.g. #34 "0.1 Ledger"), holds the PRD and a status checklist, with its specs or slices as sub-issues (a slice goes under its spec when there is one). The tracking issue lives in the repo that holds most of its tickets, so a milestone that is mostly app work, like Contract (ironflowx/ironflow#67), is tracked in `ironflowx/ironflow`. `docs/` describes the system as it is now, by topic, never in per-milestone folders. A PR that changes behavior, an interface or a decision updates `docs/` in the same PR. See `docs/README.md`.

## CI

Before you push: `ci/check.sh` (or `git config core.hooksPath .githooks`). Changing a crate's dependencies or public API, adding a crate, or adding an operation, a scope, an error kind or a field to a type the app builds (a possible app pair, D122): read `ci/README.md`.

## Review

Writing or reviewing a change: apply `CODING_STANDARDS.md`; its red, stable and *run*/*read* evidence is the author's to produce. Diff against `origin/main` after `git fetch`; a local `main` may be stale. Each reviewer runs in its own worktree: `ci/red.sh` mutates source. A PR has one reviewer, the latest Astra at high effort, on every axis, in a new session each round. Rounds end at the first with no must-fix on code, and at the fourth; a change made after the last round is checked on its own before it merges. When one codex instance fails (a 400), rerun on the other; when Astra's usage is exhausted, Gemini 4 Neon at xhigh effort reviews in its place, through opencode or antigravity.

## Retros

A lesson a tool can check becomes a CI check with a fixture; any other lesson becomes a rule in `CODING_STANDARDS.md`. After a slice merges: tick the tracking issue and leave the handoff comment (`docs/agents/issue-tracker.md`).
