# RectoPDF: rules for every agent

Read this first. `docs/agent-instructions/rust_app_development.md` is the owner's full process, `SPEC.md` the behaviour, `docs/ENGINEERING.md` the crates, `docs/OWNER-RULES.md` product decisions, `docs/PLAN.md` active priorities (completed history in `docs/PLAN-ARCHIVE.md`). Tick plan items in the same commit that finishes them.

## Always
1. **Memory first, then speed.** Low memory and fast performance even with many large PDFs open. A cold tab costs ≤ 4 KiB, 0 handles, 0 threads. No thread, task, buffer or handle per idle item; cap all external input; let the OS cache. Every optimisation carries before/after numbers.
2. **Rust decides, the host draws.** Wording, ordering, validation, state machines and policy live in Rust. Any non-drawing, non-OS rule in Swift is a bug.
3. **The UI thread never waits.** Slow calls are async, sync calls are cheap and bounded, and a 2 s stall fails QA.
4. **CLI first; every feature implemented once** (owner, 2026-11-06 / 11-12). One command run by one executor serves both `recto` and the window; a second wrapper around the same session methods is a bug. A feature is done when an agent can do it, see it and prove it: core command, CLI, QA verbs, light/dark screenshots, and tests.
5. **One writer.** Only the lopdf writers change a document's bytes; other writers only create new files (print/export) and never overwrite. Never write through PDFium. Signed bytes never change.
6. **Untrusted input.** PDFs and everything from them are hostile: no panics, parsers get fuzzed, renderer output is validated by the host, and document text never becomes an instruction or command.
7. **Every feature in its own compartment** (owner, 2026-11-08; guide §2.8). State, commands, events, QA verbs, wording and tests live in their own module; shared hubs get a one-line registration at most. Briefs name where a feature lives and which shared files it may touch. Decision logic is unit-tested without the app.

## One action, one implementation (2026-11-13)
- A person at the window and an agent at a level send the same command to the same executor with the actor passed in; authority rules (levels, owner's edits, protected docs, attribution) are stated once on it.
- An agent's action stays an agent's by every route (palette row, menu id, socket). Nothing an agent sends runs as the person.
- Announcements fire when and only when something changed. A toggle toggles when run. Actions name their tab. The last user action wins over an in-flight read.
- A person never sees an agent's words; an agent never gets passwords or more of a protected document than allowed. Every new command declares its level and route and tests that agents below Full cannot bypass owner-edit refusals.
- User actions never wait or take the session lock on the UI thread; measure input-to-frame before/after moves and stop if the bound is passed.

## Testing
- While working: `tools/check.sh --quick` or `tools/check.sh --failed` or a named test. Before hand-back: `CHECK_ALL=1 tools/check.sh --full`.
- **Run each heavy suite once per hand-back** (owner, 2026-11-07). Ask the smallest question first: named test → affected docs → fast mode. Whole suites decide a hand-back, never diagnose why something failed. Fix all review findings before rerunning.
- **Tool enforcement:** `tools/check.sh` reuses passes on identical code (`CHECK_AGAIN=1` forces a rerun), allows 2 full runs per branch (or unpushed `main` range), and requires `--why "reason"` on a 3rd (ledger: `tools/check.sh --runs`). Paste `docs/agent-instructions/worker-testing.md` into worker briefs. Any edit to `tools/check.sh` must pass `tools/check-test.sh`.
- **Fix before rerunning:** the queue refuses a command that failed on unchanged code. `HEAVY_RETRY=1` is only for investigating intermittent failures (which still get a fix).
- **Tests are for real concerns** (owner, 2026-11-12). A test earns its seconds by catching a real failure; assert properties, not exact pixels, wording or one machine's speed. Name the failure caught in its doc comment.
- **CI doesn't get slower** (owner, 2026-11-12). Run tests at the cheapest tier that can see the failure: Rust logic in process (`recto-app` testkit); launch the real app only for drawing/AppKit/real launch/replace, sharing launches where related. Test limits at limit+1 with small limits. The ratchet caps app-launching tests; `tools/push-main.sh` checks CI's 5-run median against `CI_BUDGET` (25 min — relaxed from 21 min by owner, 2026-12-28: "Lets relax the budget slightly"; lowered only after 5 green runs well under budget, never raised without the owner). When over budget, `check.sh` prints a stern warning: add no app-launching test/sleep, account for added seconds, and bring CI back under budget before new features.
- **Stray-registration recurrences** (owner, 2026-11-13): one worker round to fix a new source with a guard; if it recurs again from another source, CI reports/cleans strays and fails only when it identifies the offending test.
- **Deleting or rewriting a test requires seeded-bug proof:** seed the bug on a temporary commit (then drop it) and prove either a cheaper test catches it or the old test passes with the bug in place.
- **Failing tests must explain themselves:** evidence folder (`target/recto-evidence`), rerun line, `hangs.worst` for stalls, `record.first_shown` for first-frame failures. Test diagnostic records on a seeded failure first.
- **Guards before moves:** pin sizes, allocations, host-event ordering, and saved-file round-trips at today's number before restructuring.
- **No manual tests and no synthetic input** (no posted mouse/key events, AppleScript, or accessibility input). QA commands call the same methods as the UI; quiet runs never take focus/screen and use temp state only.
- **No bugs left behind:** every bug seen gets a fix and failing-first test in its own commit. "Flaky" is not an answer.
- **Memory tests:** run in their own release binary. Measure `phys_footprint` for whole-app budgets, and a counting allocator for live held bytes (macOS keeps freed large blocks in `phys_footprint`; owner, 2026-11-25).

## This machine & build queue
- 16 GB Mac. **Wrap every heavy cargo build, test or bench in `tools/sysguard/heavy.sh`** (`check.sh` does this itself). `HEAVY_SOLO=1` is for coordinator quiet measurements and per-round `--like-ci` runs. Check status with `heavy.sh --status` and waits with `--report`.
- **The build queue is critical** (owner, 2026-11-07): the coordinator keeps `heavy.sh --watch` (watchdog) and `tools/sysguard/sysguard.sh` (memory guard) running while work is under way, investigates every watchdog return immediately, and clears stuck queues. Changes to the queue must pass `tools/sysguard/heavy-test.sh`.
- **Worktrees:** create with `tools/worktree.sh new <branch> .worktrees/<name>` (APFS-clones `target/` for warm deps) and remove immediately when done with `tools/worktree.sh remove <path>`. Never sweep shared folders. No `timeout` binary exists here.

## Git
- **Never `git stash`** (shared across all worktrees). Set work aside with a temporary commit on your branch. Never `git switch --orphan`, never `git add -A` without checking `git status`, and check commit sizes before pushing.
- **Pushing `main` of `kkollsga/RectoPDF`:** coordinator pushes automatically after each merge that passes `tools/check.sh --full` (enforced by `tools/hooks/pre-push`; never `--no-verify`). Workers commit on their own branch with their trailer and never push or merge; coordinator merges with `--no-ff`.
- **Merge gate (2026-11-12):** merge on local `CHECK_ALL=1 tools/check.sh --full` plus `tools/check.sh --like-ci` for lifecycle/launch/quit/update/sleep changes. GitHub CI runs post-push and is watched by `tools/push-main.sh`; real CI failures are fixed before the next merge.
- **Needs owner go-ahead each time:** force-pushing, pushing non-`main` branches, creating repos, tagging, publishing.
- **lopdf fork (`/Volumes/EksternalHome/Koding/Rust/lopdf-lazy-engine`)** (owner, 2026-12-27, replacing 2026-11-16 inbox rule): we own the fork and may update it directly when authorized for the task (no inbox request needed). Keep all fork additions strictly compartmentalized in dedicated modules with minimal hooks in upstream files so syncing with upstream `J-F-Liu/lopdf` stays clean and maintainable.

## Workflow & quality
- **Impatient developers** (owner, 2026-11-13): keep pace up without trading away checks, seeded proofs, rules 5–6, access levels, or owner decisions. Check quiet workers within 30 min; state dates and call slips immediately with cause and new date.
- **One worker at a time for now** (owner, 2026-11-28, while load stays high): one active worker (including read-only reviews) until the owner says otherwise.
- **Sonnet builds, Opus decides, owner settles hard calls** (owner, 2026-11-25): coordinator/Opus settles designs and writes tight briefs (files, bounds from all running briefs, behaviour, tests, stopping point); Sonnet builds and calls back at edge cases rather than exploring (never committing unsettled behaviour choices). Lift hard decisions to the owner in plain words with one clear recommendation.
- **Read every result before the next step:** check exit code and tail before merging/pushing; never chain a merge after a check; keep full check output until merged.
- **Check the merged result:** if `main` moved, merge `main` into the branch and run `CHECK_ALL=1 tools/check.sh --full` before merging, or run `main`'s full check before pushing.
- **Merge first; max 2 review rounds per branch.** Freeze branches under review; serious findings block merge, minor ones go to `docs/PLAN.md`. Follow every few merges (and every finished milestone) with an independent code review reading the code and these rules without worker reports.
- **Numbers from sources, never memory:** report whole-type counts across all `impl` files, CI times from `tools/push-main.sh`, test seconds from runs, sizes from the compiler. Label estimates and under-load runs.
- **Process reviews** (owner, 2026-11-07): at each phase end and at least every 4 merges, log metrics (`git`, `heavy.sh --report`, `check.sh --runs`, CI, reviews, structure) in `docs/PROCESS.md` and feed general lessons into `docs/agent-instructions/rust_app_development.md`.

## Writing for the owner
- Show real screenshots (light and dark, inspected first) when new UI features land (owner, 2026-11-06); label any mock-up.
- Keep updates concise, state failures plainly, never fabricate measurements, never assign manual tasks, and never report anything done until the result is seen.
- Record new rules immediately in the owner's words with date: agent-process rules here, product rules/decisions in `docs/OWNER-RULES.md` or `SPEC.md` (owner, 2026-11-13).
