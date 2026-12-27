#!/usr/bin/env bash
# check-test: proves tools/check.sh's rules in a throwaway repository, with stubs for cargo and the app, so no real build runs. A few seconds.
# The real heavy.sh runs on a throwaway lock, so the queue's refusals are the real ones. Run it after any change to tools/check.sh.
#
#   tools/check-test.sh
#
# One script, run as parts. The cases below are grouped into SEGMENTS (seg_A ... below the prologue), each of which builds its own throwaway repository from
# the prologue and carries state only inside itself: a segment's header says what it starts from, and a new case goes in the segment whose state it needs
# (or a new one). Run with no argument, the script starts every segment as a process of its own, CHECK_TEST_JOBS at a time (default 3: CI's cores), keeps each one's
# output in its own file, and prints them all, in order, whole. CHECK_TEST_SEGMENT=<name> runs one alone. The longest are first, so none starts last.
SEGMENTS="N1 J2 D K1 C N2 N3 J1 F B A L M I K2 G O P1 P2 P3 P4 P5 Q"
set -uo pipefail
SOURCE="$(cd "$(dirname "$0")/.." && pwd)"
if [ -z "${CHECK_TEST_SEGMENT:-}" ]; then
  seg_out=$(mktemp -d "${TMPDIR:-/tmp}/check-test-out.XXXXXX")
  trap 'rm -rf "$seg_out"' EXIT
  export SEG_OUT="$seg_out" SEG_SELF="$SOURCE/tools/check-test.sh"
  # Each segment: its own process, its own mktemp folder (repository, queue lock, stubs), so none shares a file with another.
  printf '%s\n' $SEGMENTS | xargs -P "${CHECK_TEST_JOBS:-3}" -I{} sh -c 'CHECK_TEST_SEGMENT={} bash "$SEG_SELF" > "$SEG_OUT/{}.out" 2>&1; echo $? > "$SEG_OUT/{}.rc"'
  bad=0
  for s in $SEGMENTS; do
    cat "$seg_out/$s.out" 2>/dev/null
    if [ "$(cat "$seg_out/$s.rc" 2>/dev/null)" != 0 ]; then echo "FAIL  segment $s did not pass (exit $(cat "$seg_out/$s.rc" 2>/dev/null || echo none)); its output is above"; bad=$((bad + 1)); fi
  done
  if [ "$bad" -gt 0 ]; then echo "$bad segment(s) failed."; exit 1; fi
  echo "All passed."
  exit 0
fi
X=$(mktemp -d "${TMPDIR:-/tmp}/check-test.XXXXXX")
trap 'rm -rf "$X"' EXIT
export HEAVY_LOCK="$X/lock" HEAVY_TESTING=1 MIN_FREE=0
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t GIT_CONFIG_GLOBAL=/dev/null
# Everything check.sh and the queue read from the environment, so a run on CI (CI, CHECK_PART, NEXTEST_PROFILE, GITHUB_*) or in a shell of someone's own makes no
# difference: the first full run of the three-part CI layout failed 119 cases because CHECK_PART=core leaked in. A case below runs a slice with them all set.
unset CHECK_ALL CHECK_BASE CHECK_AGAIN CHECK_PART HEAVY_RETRY HEAVY_SOLO HEAVY_PRIORITY HEAVY_CLASS CARGO_BUILD_JOBS CARGO_TARGET_DIR NEXTEST_PROFILE CI TMPDIR_CHECK
# ERE, as macOS's sed has no `\|` in a basic expression: written that way this loop unset nothing, and a run of this inside `check.sh --full` took its
# CHECK_RERUN=0 (2026-11-12), as one on CI would take its 4. What check.sh exports to its children is unset by name too.
unset CHECK_RERUN CHECK_RERUN_TESTS CHECK_RERUN_SECONDS CHECK_SLOW_SEED CHECK_EVIDENCE_ROOT CHECK_LIKE_CI CHECK_LIKE_CI_WRAP CHECK_STAGE CHECK_STAGE_JOBS LIKE_CI_LIMITS
for name in $(env | sed -nE 's/^((GITHUB|NEXTEST|CHECK|PUSH_MAIN|LIKE)_[A-Z0-9_]*)=.*/\1/p'); do case "$name" in CHECK_TEST_SLICE|CHECK_TEST_SEGMENT) ;; *) unset "$name" ;; esac; done
for name in $(env | sed -n 's/^\(RECTO_[A-Z0-9_]*\)=.*/\1/p'); do unset "$name"; done
fails=0
check() { # name, expected, actual
  if [ "$2" = "$3" ]; then echo "ok    $1"; else echo "FAIL  $1: expected [$2], got [$3]"; fails=$((fails + 1)); fi
}
has() { # name, text wanted, in what
  case "$3" in *"$2"*) echo "ok    $1" ;; *) echo "FAIL  $1: no [$2] in [$3]"; fails=$((fails + 1)) ;; esac
}

# Stubs: every step writes what it was asked to a log. STUB_FAIL fails the step whose line contains it, STUB_EXIT with what code, STUB_DURING runs during it.
mkdir "$X/bin"
cat > "$X/bin/cargo" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  "nextest --version") echo "nextest ${STUB_NEXTEST:-1}"; exit 0 ;;
  # beta depends on alpha, gamma on nothing: a change to alpha affects beta too.
  metadata*) echo '{"packages":[{"name":"alpha","dependencies":[]},{"name":"beta","dependencies":[{"name":"alpha","path":"/x"},{"name":"serde","path":null}]},{"name":"gamma","dependencies":[]}]}'; exit 0 ;;
esac
echo "$*" >> "$CALLS"
# With STUB_LIST, `nextest list` lists those tests, `binary name` a line, as the real one does with -T oneline.
if [ -n "${STUB_LIST:-}" ] && [[ "$*" == "nextest list "* ]]; then printf '%s\n' "$STUB_LIST"; exit 0; fi
# With STUB_JUNIT, a nextest run writes the JUnit the real one does: a core test, a process test (alpha::proc) and, in the slow stage, the same process test.
if [ -n "${STUB_JUNIT:-}" ] && [[ "$*" == "nextest run "* ]]; then
  mkdir -p target/nextest/default
  printf '<testsuites>\n<testsuite name="alpha">\n<testcase name="t1" classname="alpha" timestamp="2026-11-12T10:00:00.000+01:00" time="0.500"/>\n<testcase name="p1" classname="alpha::proc" timestamp="2026-11-12T10:00:01.000+01:00" time="1.500"/>\n</testsuite>\n</testsuites>\n' > target/nextest/default/junit.xml
fi
# With STUB_JUNIT_FAIL, the nextest run whose line has it fails one test, `flaky_one`, in its JUnit, and leaves its evidence as the harness would. A rerun of
# it (its line names the test by binary_id) fails while fewer than STUB_RERUN_FAILS reruns have, and passes after.
if [ -n "${STUB_JUNIT_FAIL:-}" ] && [[ "$*" == "nextest run "* ]] && { [[ "$*" == *"$STUB_JUNIT_FAIL"* ]] || [[ "$*" == *"${STUB_JUNIT_FAIL/binary(=/binary_id(=recto-cli::}"* ]]; }; then
  junit="target/nextest/${NEXTEST_PROFILE:-default}/junit.xml"
  mkdir -p "$(dirname "$junit")"
  verdict=fail
  if [[ "$*" == *"binary_id(="* ]]; then
    n=$(( $(cat "$CALLS.reruns" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$CALLS.reruns"
    [ "$n" -le "${STUB_RERUN_FAILS:-0}" ] || verdict=pass
  fi
  if [ "$verdict" = fail ]; then
    printf '<testsuites>\n<testsuite name="recto-cli::app">\n<testcase name="steady_one" classname="recto-cli::app" timestamp="2026-11-12T10:00:00.000+01:00" time="0.5"/>\n<testcase name="flaky_one" classname="recto-cli::app" timestamp="2026-11-12T10:00:00.000+01:00" time="1.0">\n<failure type="test failure">boom</failure>\n</testcase>\n</testsuite>\n</testsuites>\n' > "$junit"
    mkdir -p "$RECTO_EVIDENCE/recto-cli--app--flaky_one" && echo "tools/check.sh --like-ci 'binary_id(=recto-cli::app) & test(=flaky_one)' --jobs ${CHECK_STAGE_JOBS:-}" > "$RECTO_EVIDENCE/recto-cli--app--flaky_one/rerun.txt"
    exit 100
  fi
  printf '<testsuites>\n<testsuite name="recto-cli::app">\n<testcase name="flaky_one" classname="recto-cli::app" timestamp="2026-11-12T10:00:00.000+01:00" time="1.0"/>\n</testsuite>\n</testsuites>\n' > "$junit"
  exit 0
fi
# STUB_APP_HOOK runs while the app's tests do (the first app run of a check: the window, lifecycle or both tiers' nextest run of the app binary).
if [ -n "${STUB_APP_HOOK:-}" ] && { [[ "$*" == *"--test app "* ]] || [[ "$*" == *"binary(=app)"* ]]; } && [ -z "${RECTO_QA_SLOW:-}" ]; then bash -c "$STUB_APP_HOOK"; fi
[ -z "${RECTO_QA_SLOW:-}" ] || echo "$RECTO_QA_SLOW $*" >> "$CALLS.slow"
[[ "$*" != *"--test notices"* && "$*" != *"binary(=notices)"* ]] || echo "skip=${RECTO_SKIP_APP:-} require=${RECTO_REQUIRE_APP:-} $*" >> "$CALLS.bundle"
if [ -n "${STUB_DURING:-}" ] && [[ "$*" == "build --locked -p recto-render-service"* ]]; then bash -c "$STUB_DURING"; fi
if [ -n "${STUB_FAIL:-}" ] && [[ "$*" == *"$STUB_FAIL"* ]]; then exit "${STUB_EXIT:-100}"; fi
STUB
cat > "$X/bin/rustup" <<'STUB'
#!/usr/bin/env bash
echo x86_64-pc-windows-gnu
STUB
cat > "$X/bin/swift" <<'STUB'
#!/usr/bin/env bash
echo "swift ${STUB_SWIFT:-1}"
STUB
# taskpolicy, for --like-ci: says what it was asked, then runs the command after its options.
cat > "$X/bin/taskpolicy" <<'STUB'
#!/usr/bin/env bash
echo "taskpolicy $* profile=${NEXTEST_PROFILE:-}" >> "$CALLS.policy"
echo "solo=${HEAVY_SOLO:-}" >> "$CALLS.solo"
while [ $# -gt 0 ] && [ "$1" != cargo ]; do shift; done
exec "$@"
STUB
# gh, for tools/push-main.sh, which check.sh asks about main's CI: runs from STUB_GH_RUNS (none by default), a failed run's jobs, log and artifacts;
# STUB_GH_HANG never answers, STUB_GH_FAIL fails. Every case here uses it, so no case reaches GitHub.
cat > "$X/bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "gh $*" >> "$CALLS.gh"
[ -z "${STUB_GH_HANG:-}" ] || exec sleep 30
[ -z "${STUB_GH_FAIL:-}" ] || exit 1
case "$*" in
  # The runs a watch sees. Like GitHub (2026-11-13, run 43469313717), an answer filtered by --branch or --commit leaves out a run that isn't completed.
  # STUB_GH_SEQ: a folder of answers 1, 2, 3 ... one a call (the last stays), for a run that is queued, then running, then done.
  "run list"*)
    if [ -n "${STUB_GH_SEQ:-}" ]; then n=$(($(cat "$CALLS.seq" 2>/dev/null || echo 0) + 1)); echo $n > "$CALLS.seq"; [ -f "$STUB_GH_SEQ/$n" ] || n=$(ls "$STUB_GH_SEQ" | wc -l | tr -d ' '); j=$(cat "$STUB_GH_SEQ/$n")
    elif [ -f "$CALLS.gh-rerun" ] && [ -n "${STUB_GH_RUNS_AFTER:-}" ]; then j=$STUB_GH_RUNS_AFTER
    else j=${STUB_GH_RUNS:-[]}; fi
    case "$*" in *--branch*|*--commit*) j="[$(printf '%s' "$j" | tr -d '\n' | sed -E 's/^\[//; s/\]$//; s/\},\{/}\n{/g' | grep -Ev '"status":"(queued|in_progress|waiting|pending)"' | paste -sd, -)]" ;; esac
    printf '%s\n' "$j" ;;
  # How long a run's check job took, in seconds: nothing unless the case says (STUB_GH_CHECK_SECS).
  # Every job of the run, as `name conclusion seconds`: the check job's, the sandbox's (which is never the wall), and with STUB_GH_LIGHT=<conclusion>:<seconds> the light job.
  "run view"*"fromdate"*)
    if [ -n "${STUB_GH_CHECK_SECS:-}" ]; then
      printf 'check\t%s\t%s\nsandbox (macos-15)\tsuccess\t99999\n' "${STUB_GH_CHECK_CONCLUSION:-success}" "$STUB_GH_CHECK_SECS"
      # The light job is green and short unless the case says otherwise; STUB_GH_LIGHT=none leaves it out.
      light=${STUB_GH_LIGHT-success:100}
      [ "$light" = none ] || printf 'light\t%s\t%s\n' "${light%%:*}" "${light#*:}"
    fi ;;
  # A run's jobs: name, conclusion, steps, steps failed or cut off, id. By default a part that ran and failed; STUB_GH_JOBS for others.
  "run view"*"--json jobs"*"steps"*) printf "${STUB_GH_JOBS:-check (core)\tsuccess\t15\t0\t1\ncheck (lifecycle)\tfailure\t15\t1\t2\n}" ;;
  "run view"*"--json jobs"*) echo "check (lifecycle)" ;;
  "run rerun"*) touch "$CALLS.gh-rerun"; exit "${STUB_GH_RERUN_EXIT:-0}" ;;
  "api"*"annotations"*) echo "The job was not acquired by Runner of type hosted even after multiple attempts" ;;
  "run view"*"--log-failed"*) printf 'check (lifecycle)\tFull check, this part\t2026-11-12T11:50:03Z \033[31;1m        FAIL\033[0m [   8.3s] (2/2) recto-cli::registrations no_copy\ncheck (lifecycle)\tFull check, this part\t2026-11-12T11:50:04Z check:   recto-cli::registrations no_copy      failed 3 of 5\n' ;;
  "api"*) echo "check-logs-lifecycle-1 4096" ;;
esac
STUB
chmod +x "$X/bin/"*
export PATH="$X/bin:$PATH" CALLS="$X/calls" PUSH_MAIN_GH="$X/bin/gh" PUSH_MAIN_GH_TIMEOUT=2
: > "$CALLS"

git init -q --bare -b main "$X/origin.git"
git init -q -b main "$X/repo"
cd "$X/repo" || exit 1
mkdir -p tools/sysguard tools/hooks app crates/alpha/tests crates/alpha/src crates/beta/src crates/gamma/src docs
cp "$SOURCE/tools/check.sh" tools/check.sh
# The real rules, with this repository's own guards and tiers: alpha has a guard, gamma is what the lifecycle tier is about, beta is a window crate.
cp "$SOURCE/tools/check-scope.sh" tools/check-scope.sh
cp "$SOURCE/tools/check-times.sh" tools/check-times.sh
cp "$SOURCE/tools/check-rerun.sh" tools/check-rerun.sh
cp "$SOURCE/tools/push-main.sh" tools/push-main.sh
cp "$SOURCE/tools/check-like-ci.sh" tools/check-like-ci.sh
echo "fn p1() {}" > crates/alpha/tests/proc.rs
cat >> tools/check-scope.sh <<'SCOPE'
GUARD_TESTS='test(~guard_one) | test(~stale::)'
APP_BINARIES=''
PROCESS_BINARIES='alpha::proc'
LIFECYCLE_TESTS='test(~life_test)'
WINDOW_TESTS="test(~window_test) & !($LIFECYCLE_TESTS)"
WINDOW_CRATES='beta'
LIFECYCLE_PATHS='^app/|^crates/gamma/|^crates/beta/src/record\.rs$'
DOC_LINK_CRATES='alpha'
SCOPE
# The queue is the real one only where a case is about it (segment C: its refusal of a command that failed on unchanged code); everywhere else check.sh's
# two calls to it (the compile gate and the tests) go to a stand-in that runs the command, as the real one does for a command it lets through. The real
# one's own start-up (its slot arithmetic, ps and sysctl calls, named pipes and waits) cost about 0.7 s of the 1 s a stubbed full run took.
real_queue() { cp "$SOURCE/tools/sysguard/heavy.sh" tools/sysguard/heavy.sh; }
printf '#!/usr/bin/env bash\necho "solo=${HEAVY_SOLO:-} $*" >> "$CALLS.heavy"\nexec "$@"\n' > tools/sysguard/heavy.sh; chmod +x tools/sysguard/heavy.sh
cp "$SOURCE/tools/hooks/pre-push" tools/hooks/pre-push
printf '#!/usr/bin/env bash\n' > tools/pdfium.sh
# The ratchet has its own test (tools/ratchet-test.sh); here it, and the tools' tests, only log that they ran, and STUB_FAIL can fail them.
for tool in ratchet ratchet-test check-test; do
  printf '#!/usr/bin/env bash\necho %s >> "$CALLS"\n[ "${STUB_FAIL:-}" != %s ]\n' "$tool" "$tool" > "tools/$tool.sh"
  chmod +x "tools/$tool.sh"
done
printf '#!/usr/bin/env bash\necho app-build >> "$CALLS"\n[ "${STUB_FAIL:-}" != app-build ]\n' > app/build.sh
chmod +x tools/pdfium.sh tools/ratchet.sh app/build.sh
# The how-to pages' check (tools/doc-paths.sh) passes quietly, so it changes no count here; with STUB_FAIL=doc-paths it logs and fails.
printf '#!/usr/bin/env bash\n[ "${STUB_FAIL:-}" != doc-paths ] || { echo doc-paths >> "$CALLS"; exit 1; }\n' > tools/doc-paths.sh
chmod +x tools/doc-paths.sh
printf 'mod stale;\nfn guard_one() {}\n' > crates/alpha/src/lib.rs
echo one > crates/beta/src/lib.rs
echo "fn life_test() {}" > crates/gamma/src/lib.rs
echo "fn window_test() {}" >> crates/beta/src/lib.rs
echo notes > docs/notes.md
# As in the real repository: what the check and its tests write under target/ (JUnit, the evidence of failed tests) is never part of the tree.
echo "target/" > .gitignore
git add . && git commit -qm start
git remote add origin "$X/origin.git"
git push -q origin main
LEDGER=.git/recto-full-runs
PASSES=.git/recto-passes
CHECKED=.git/recto-checked
# A full run of everything, as CI and main have it, which is what most cases here are about. Selection has its own cases further down: sel_full.
full() { CHECK_ALL=1 tools/check.sh --full "$@" 2>&1; }
sel_full() { tools/check.sh --full "$@" 2>&1; }
ran() { local n; n=$(wc -l < "$CALLS" | tr -d ' '); : > "$CALLS"; echo "$n"; }
last_ledger_field() { tail -1 "$LEDGER" | cut -f"$1"; }
runs_in_ledger() { if [ -f "$LEDGER" ]; then wc -l < "$LEDGER" | tr -d ' '; else echo 0; fi; }
commit_code() { echo "$1" >> crates/alpha/src/lib.rs; git add . && git commit -qm "$1"; }
# Whether the pre-push hook lets this commit go up as main.
hook_accepts() { printf 'refs/heads/main %s refs/heads/main 0\n' "$(git rev-parse HEAD)" | tools/hooks/pre-push >/dev/null 2>&1 && echo yes || echo no; }
fresh_ledger() { rm -f "$LEDGER" "$PASSES" "$CHECKED"; : > "$CALLS"; }

# Helpers more than one segment uses.
quick() { : > "$CALLS"; tools/check.sh --quick > "$X/quick.out" 2>&1; echo $?; cp "$CALLS" "$X/quick.calls"; : > "$CALLS"; }
quick_tests() { grep '^nextest run' "$X/quick.calls" || true; }
branch_with() { git checkout -q main; git checkout -qb "$1"; fresh_ledger; }
sel() { : > "$CALLS"; rm -f "$CALLS.slow"; sel_full "$@" > "$X/sel.out"; echo $?; cp "$CALLS" "$X/sel.calls"; : > "$CALLS"; }
sel_has() { grep -c -- "$1" "$X/sel.calls" | tr -d ' '; }
run_of() { printf '[{"conclusion":"%s","databaseId":%s,"headBranch":"%s","headSha":"%s","status":"%s","url":"https://ci/%s"}]' "$1" "$2" "${5:-main}" "$3" "${4:-completed}" "$2"; }

# Segment A. Starts from: the prologue's repository (branch main, pushed to origin); makes branch `work` and runs a full run on it. The ledger carries from case to case, up to the dirty-tree cases.
seg_A() {
# Failure: a tool's stage removed or moved past a slower one by accident: every stage runs, compile errors surface before anything runs, the app comes last.
git checkout -qb work
commit_code alpha-change
out=$(full); rc=$?
check "a full run passes" "0" "$rc"
sed -E 's/^fmt --manifest-path crates\/recto-headings.*/headings-fmt/; s/^fmt --manifest-path crates\/recto-doclang.*/doclang-fmt/; s/^fmt .*/fmt/; s/^clippy --manifest-path crates\/recto-headings.*/headings-clippy/; s/^clippy --manifest-path crates\/recto-doclang.*/doclang-clippy/; s/^build --locked --manifest-path crates\/recto-headings.*/headings-build/; s/^build --locked --manifest-path crates\/recto-doclang.*/doclang-build/; s/^test --locked --manifest-path crates\/recto-headings.*/headings-tests/; s/^test --locked --manifest-path crates\/recto-doclang.*/doclang-tests/; s/^clippy --workspace --locked --target x86_64-pc-windows-gnu.*/windows/; s/^doc -p alpha --no-deps.*/doc-links/; s/^(clippy) .*/\1/; s/^build.*/workers/; s/^check --locked -p alpha --tests$/own-build/; s/^nextest run --locked (--no-fail-fast )?-p alpha.*/changed-tests/; s/^nextest run --locked (--no-fail-fast )?--workspace -E package\(=alpha\)$/changed-tests/; s/^nextest run --locked (--no-fail-fast )?--no-tests.*/other-tests/; s/^nextest run --locked (--no-fail-fast )?--workspace -E package\(recto-cli\) & \(binary\(=app\) \| binary\(=restore\)\) & .*/slow/; s/^nextest run --locked (--no-fail-fast )?--workspace -E package\(recto-cli\) & \(binary\(=app\).*/app-tests/; s/^nextest run --locked (--no-fail-fast )?--workspace -E package\(recto-cli\) & \(binary\(=registrations\).*/registrations/; s/^nextest run --locked (--no-fail-fast )?--workspace -E package\(recto-cli\) & \(binary\(=notices\).*/app-bundle/; s/^nextest run --locked (--no-fail-fast )?-p recto-cli --test app --test restore -j 4 -E .*/slow/; s/^nextest run --locked (--no-fail-fast )?-p recto-cli --test app.*/app-tests/; s/^nextest run --locked (--no-fail-fast )?-p recto-cli --test registrations.*/registrations/; s/^nextest run --locked (--no-fail-fast )?-p recto-cli --test notices.*/app-bundle/' "$CALLS" > "$X/order"
check "every stage runs, cheapest and likeliest first" "ratchet fmt headings-fmt doclang-fmt clippy headings-clippy doclang-clippy windows doc-links workers headings-build doclang-build headings-tests doclang-tests own-build changed-tests other-tests app-build app-bundle app-tests slow registrations" "$(tr '\n' ' ' < "$X/order" | sed 's/ $//')"
has "each stage says how long it took" "check: app-tests took" "$out"
# Failure: the tests depend on the shell they run in. The same script's first cases, with the variables CI sets (and a part, and a slow switch), must pass.
if [ -z "${CHECK_TEST_SLICE:-}" ]; then
  slice=$(CI=true CHECK_PART=core CHECK_ALL=1 CHECK_BASE=HEAD NEXTEST_PROFILE=ci GITHUB_ACTIONS=true RECTO_QA_SLOW=ci CHECK_TEST_SLICE=1 CHECK_TEST_SEGMENT=A bash "$SOURCE/tools/check-test.sh" 2>&1)
  check "the cases pass with CI's variables set (CI, CHECK_PART, NEXTEST_PROFILE, GITHUB_*)" "0" "$(printf '%s\n' "$slice" | grep -c '^FAIL')"
  has "and that slice did run" "ok    every stage runs" "$slice"
else
  echo "slice done"; exit 0
fi
: > "$CALLS"
# Failure: the slow stage runs fast, with the slow mode off, or another stage runs slow and every app test pays for it (2026-11-11).
check "only the slow stage runs with every waiting point late" "1" "$(wc -l < "$CALLS.slow" | tr -d ' ')"
has "with the ci profile, on its chosen tests" "ci nextest run --locked --no-fail-fast --workspace -E package(recto-cli) & (binary(=app) | binary(=restore)) & (test(=" "$(cat "$CALLS.slow")"
rm -f "$CALLS.slow"

# Failure: no record of a real run, so a process review can't count them.
check "a real run leaves one ledger line" "1" "$(runs_in_ledger)"
check "with its branch" "work" "$(last_ledger_field 2)"
check "with its commit" "$(git rev-parse HEAD)" "$(last_ledger_field 3)"
check "with its result" "pass" "$(last_ledger_field 4)"
check "the push guard's list has it" "$(git rev-parse HEAD)" "$(tail -1 "$CHECKED")"

# Failure: a whole suite run again on code that has already passed.
first_pass=$(git rev-parse HEAD)
out=$(full); rc=$?
check "the same code again exits 0" "0" "$rc"
check "and runs nothing" "0" "$(ran)"
check "and adds no ledger line" "1" "$(runs_in_ledger)"
has "and says which commit passed it" "$(printf '%s' "$first_pass" | cut -c1-12)" "$out"
has "and when" "$(date '+%Y-%m-%d')" "$out"

# Failure: a doc-only commit needs a whole run, or its pass isn't recognised by the push guard.
echo more >> docs/notes.md && echo rule >> SPEC.md && git add . && git commit -qm docs
out=$(full)
check "a doc-only commit runs nothing" "0" "$(ran)"
check "and the guard has that commit" "$(git rev-parse HEAD)" "$(tail -1 "$CHECKED")"
has "and it still names the commit that passed" "$(printf '%s' "$first_pass" | cut -c1-12)" "$out"

# Failure: a pass on one file's content used for another's. The real change is found whatever the commit message says.
commit_code second-change
full > /dev/null
check "changed code runs" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"
check "and is a second run" "2" "$(runs_in_ledger)"

# Failure: going back to code that passed still runs everything.
git revert --no-edit HEAD > /dev/null
full > /dev/null
check "a revert to code that passed runs nothing" "0" "$(ran)"
check "and the revert commit counts as checked" "$(git rev-parse HEAD)" "$(tail -1 "$CHECKED")"

# Failure: uncommitted work reported as checked, by the memory or by the push guard.
checked_before=$(wc -l < "$CHECKED")
passes_before=$(wc -l < "$PASSES")
echo edit >> crates/alpha/src/lib.rs
full --why "dirty test" > /dev/null
check "a dirty tree runs" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"
check "its result isn't remembered" "$passes_before" "$(wc -l < "$PASSES")"
check "and the guard doesn't get it" "$checked_before" "$(wc -l < "$CHECKED")"
check "the ledger says it was dirty" "$(git rev-parse HEAD)+dirty" "$(last_ledger_field 3)"
git checkout -q -- crates/alpha/src/lib.rs
echo new > crates/alpha/src/untracked.rs
full --why "untracked test" > /dev/null
check "an untracked file also makes it dirty" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"
check "and it isn't remembered" "$passes_before" "$(wc -l < "$PASSES")"
rm crates/alpha/src/untracked.rs
# Failure (coordinator, 2026-11-08): the owner's notes, untracked at the top of the checkout, stopped every pass from being remembered, though nothing reads them.
commit_code notes-base
echo "a note" > owners-notes.txt
echo "a note" > docs/draft.md
out=$(full --why "untracked notes"); rc=$?
check "untracked notes don't stop a pass being remembered" "0 yes" "$rc $(grep -q "$(git rev-parse HEAD)" "$PASSES" && echo yes || echo no)"
: > "$CALLS"
out=$(full); rc=$?
check "so the same code again runs nothing" "0 0" "$rc $(ran)"
echo "[build]" > Cargo.config-untracked.toml
full --why "untracked build file" > /dev/null
check "an untracked build file at the top still makes it dirty" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"
rm owners-notes.txt docs/draft.md Cargo.config-untracked.toml
# Same content staged with a mode change or an edit is another fingerprint.
chmod +x crates/alpha/src/lib.rs && git add . && git commit -qm mode
full --why "mode test" > /dev/null
check "a changed file mode is changed code" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"

}

# Segment B. Starts from: branch `work` (made here), a clean ledger; every block below begins with fresh_ledger. Commits and runs made while a run is under way.
seg_B() {
  git checkout -qb work
# Failure: a commit made while a run is under way reported as what that run tested.
fresh_ledger
commit_code during-base
STUB_DURING='echo during >> crates/alpha/src/lib.rs; git add .; git commit -qm during' full > /dev/null
: > "$CALLS"
check "code that changed during the run isn't remembered" "no-passes" "$([ -s "$PASSES" ] && echo has-passes || echo no-passes)"
check "and the guard doesn't get it" "no-stamp" "$([ -s "$CHECKED" ] && echo has-stamp || echo no-stamp)"
case "$(last_ledger_field 3)" in *+dirty) r=dirty ;; *) r=clean ;; esac
check "and the ledger says so" "dirty" "$r"

# Failure (process review, 2026-11-11): a tracked file edited during a run and put back before it ends, as a test tried mid-run is, leaves the tree as it
# started, so the run's pass was stamped on a commit whose code wasn't all of what ran.
fresh_ledger
commit_code put-back-base
out=$(STUB_DURING='cp crates/alpha/src/lib.rs "$CALLS.keep"; echo during >> crates/alpha/src/lib.rs; cp "$CALLS.keep" crates/alpha/src/lib.rs' full); rc=$?
: > "$CALLS"
check "a file changed and put back during the run: the run still passes" "0" "$rc"
check "but isn't remembered" "no-passes" "$([ -s "$PASSES" ] && echo has-passes || echo no-passes)"
check "nor given to the guard" "no-stamp" "$([ -s "$CHECKED" ] && echo has-stamp || echo no-stamp)"
case "$(last_ledger_field 3)" in *+dirty) r=dirty ;; *) r=clean ;; esac
check "and the ledger says it was dirty" "dirty" "$r"
has "and it says why" "changed while it ran" "$out"
has "naming the file" "crates/alpha/src/lib.rs" "$out"
# And a run nothing touched is still stamped, so the check never refuses everything.
commit_code untouched-base
full > /dev/null
: > "$CALLS"
check "a run nothing touched is stamped" "$(git rev-parse HEAD)" "$(tail -1 "$CHECKED" 2>/dev/null)"

# Failure: a commit of documents only, made while a run is under way, throws the pass away, so the push guard refuses code that passed (2026-11-08).
fresh_ledger
commit_code docs-during-base
tested=$(git rev-parse HEAD)
STUB_DURING='mkdir -p docs; echo note >> docs/notes.md; git add .; git commit -qm notes' full > /dev/null
: > "$CALLS"
check "the commit tested is remembered" "$tested" "$(tail -1 "$PASSES" 2>/dev/null | cut -f2)"
check "and stamped for the guard, not the documents' commit" "$tested" "$(tail -1 "$CHECKED" 2>/dev/null)"
check "and the guard takes the documents' commit on top" "yes" "$(hook_accepts)"
check "and the ledger names the tested commit" "$tested" "$(last_ledger_field 3)"

# Failure: CHECK_AGAIN ignored, so a suspect pass can't be run again.
fresh_ledger
commit_code again-base
full > /dev/null; : > "$CALLS"
CHECK_AGAIN=1 full > /dev/null
check "CHECK_AGAIN runs it for real" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"

# Failure: a pass taken for a pass after an upgrade: a new compiler for Swift or a new test runner can change a result on the same code.
fresh_ledger
commit_code tool-base
full > /dev/null; : > "$CALLS"
STUB_SWIFT=2 full > /dev/null
check "another Swift version runs it again" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"
STUB_NEXTEST=2 full --why "new nextest" > /dev/null
check "another nextest version runs it again" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"
# Failure: a run asked to read real files answered by a run that didn't.
RECTO_BENCH100=/somewhere full --why "corpus" > /dev/null
check "a setting that changes what the tests do runs it again" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"

}

# Segment C. Starts from: branch `work` (made here), a clean ledger; every block begins with fresh_ledger. A failing stage, the queue's refusal of it, and what a run records.
seg_C() {
  real_queue; git add . && git commit -qm real-queue
  git checkout -qb work
# Failure: everything after the first failure still runs, minutes spent on an answer already known.
fresh_ledger
commit_code clippy-fails
out=$(STUB_FAIL=clippy STUB_EXIT=101 full); rc=$?
check "the failure's exit code comes through" "101" "$rc"
check "it stops at the first failing stage, after the ratchet and the layout's three" "5" "$(ran)"
check "a clippy error is the compile gate's: no run is in the ledger" "0" "$(runs_in_ledger)"
has "and it says no test was queued" "no test was queued" "$out"
check "a failure isn't remembered as a pass" "no-passes" "$([ -s "$PASSES" ] && echo has-passes || echo no-passes)"
check "nor given to the guard" "no-stamp" "$([ -s "$CHECKED" ] && echo has-stamp || echo no-stamp)"

# Failure: the queue's refusal of a repeat counted as a run nobody got.
before=$(runs_in_ledger)
out=$(STUB_FAIL=clippy STUB_EXIT=101 full); rc=$?
check "the queue refuses the same failure, with its exit" "101" "$rc"
has "and shows why" "heavy: refused" "$out"
check "and nothing ran but the ratchet and the layout's three checks, which build nothing" "4" "$(ran)"
check "and it costs no budget" "$before" "$(runs_in_ledger)"

# Failure (review V1): code laid out by hand reaches clippy and the tests, minutes spent before the cheapest check says no.
fresh_ledger
commit_code fmt-fails
out=$(STUB_FAIL="fmt --all --check" STUB_EXIT=1 full); rc=$?
check "a layout off stops the run first, after the ratchet" "1 2" "$rc $(ran)"
check "and costs no run: it is found before the queue" "0" "$(runs_in_ledger)"
has "and says nothing was queued" "nothing was queued" "$out"
STUB_FAIL="fmt --all --check" STUB_EXIT=1 tools/check.sh --quick > /dev/null 2>&1
check "the quick check has it too" "1" "$?"
: > "$CALLS"

# Failure: the check that nothing of this tree's is left registered with Launch Services (owner, 2026-11-11: "We should only ever have one") is skipped by
# a full run, runs where the app's tests can't have left anything, or fails without saying so.
fresh_ledger
commit_code registrations-fail
out=$(STUB_FAIL="binary(=registrations)" STUB_EXIT=100 full); rc=$?
check "a stray registration fails the full run" "100" "$rc"
check "and the ledger names the stage" "fail:registrations" "$(last_ledger_field 4)"
: > "$CALLS"
commit_code registrations-pass
full > /dev/null
check "it runs, last, in a full run that passes" "registrations" "$(grep -c -- 'binary(=registrations)' "$CALLS" | sed 's/^1$/registrations/')"
check "and the run passes" "pass" "$(last_ledger_field 4)"
: > "$CALLS"
tools/check.sh --quick > /dev/null 2>&1
check "the quick check skips it, as it builds no app" "0" "$(grep -c -- 'registrations' "$CALLS")"
: > "$CALLS"

# Failure (icon worker, 2026-11-11): the bundle's own checks ran only with RECTO_SKIP_APP, so a full run never held
# the app it had just built to them. They run after the build, needing that app, and a failure there fails the run.
fresh_ledger
rm -f "$CALLS.bundle"
commit_code bundle-pass
full > /dev/null
: > "$CALLS"
bundle=$(cat "$CALLS.bundle" 2>/dev/null)
check "the bundle's checks run once in a full run" "1" "$(printf '%s' "$bundle" | grep -c . | tr -d ' ')"
has "needing the app just built, not skipping it" "skip= require=1 " "$bundle"
has "with the notices' copy" "test(=the_built_app_carries_the_notices)" "$bundle"
has "and the Keychain boundary" "test(=only_the_apps_own_program_in_the_bundle_reaches_the_keychain)" "$bundle"
commit_code bundle-fail
out=$(STUB_FAIL="binary(=notices)" STUB_EXIT=100 full); rc=$?
check "a bundle without its notices fails the full run" "100" "$rc"
check "and the ledger names the stage" "fail:app-bundle" "$(last_ledger_field 4)"
rm -f "$CALLS.bundle"
tools/check.sh --quick > /dev/null 2>&1
check "the quick check skips them, as it builds no app" "0" "$( [ -f "$CALLS.bundle" ] && wc -l < "$CALLS.bundle" | tr -d ' ' || echo 0)"
: > "$CALLS"

# Failure (2026-11-11): the Windows compile check passed on a warning, an unused variable in code only Windows builds see (916efaf), which no other
# stage compiles. It fails on warnings as clippy does, in the quick check and the full one.
: > "$CALLS"
tools/check.sh --quick > /dev/null 2>&1
check "the quick check's Windows compile check fails on warnings" "1" "$(grep -c -- '--target x86_64-pc-windows-gnu.* -- -D warnings$' "$CALLS")"
: > "$CALLS"
fresh_ledger
commit_code windows-warns
out=$(STUB_FAIL="x86_64-pc-windows-gnu" STUB_EXIT=101 full); rc=$?
check "and a warning there fails the full run" "101" "$rc"
check "at the compile gate, with no run counted" "0" "$(runs_in_ledger)"
: > "$CALLS"

# Failure: a job stopped from outside held against the branch.
fresh_ledger
commit_code stopped-base
STUB_FAIL="-p recto-render-service" STUB_EXIT=143 full > /dev/null
: > "$CALLS"
check "a run stopped from outside is in the ledger as stopped" "stopped" "$(last_ledger_field 4)"
counted=$(tools/check.sh --runs | sed -n 's/^work: \([0-9]*\) of.*/\1/p')
check "and doesn't count" "0" "$counted"

}

# Segment D. Starts from: branch `work` (made here), a clean ledger. The budget of two full runs on a branch, then --runs (which counts what this segment's own three runs left, so keep these together).
seg_D() {
  git checkout -qb work
# Failure: runs mount up with nobody deciding. A third needs a reason, and the refusal shows everything needed.
fresh_ledger
commit_code budget-1
full > /dev/null
commit_code budget-2
full > /dev/null
commit_code budget-3
: > "$CALLS"
out=$(full); rc=$?
check "a third run is refused" "3" "$rc"
check "and nothing runs" "0" "$(ran)"
check "and it isn't in the ledger" "2" "$(runs_in_ledger)"
has "it shows the count" "has had 2 full runs" "$out"
has "the earlier runs" "$(git rev-parse HEAD~2 | cut -c1-12)" "$out"
has "the cheaper options" "tools/check.sh --failed" "$out"
has "and exactly what to do" 'tools/check.sh --full --why "what this run decides"' "$out"

# Failure: a speed bump that a reason can't get past, or a reason lost.
out=$(CHECK_ALL=1 tools/check.sh --full --why $'  decides\tthe race\nis gone ' 2>&1); rc=$?
check "with a reason it runs" "0" "$rc"
check "and really does" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"
check "the reason is in the ledger, on one line" "decides the race is gone" "$(last_ledger_field 6)"
check "and the ledger line has seven fields, the last saying everything ran" "7 all" "$(tail -1 "$LEDGER" | awk -F'\t' '{print NF}') $(last_ledger_field 7)"
out=$(tools/check.sh --full --why "   " 2>&1); rc=$?
check "an empty reason isn't a reason" "2" "$rc"
out=$(tools/check.sh --quick --why "no" 2>&1); rc=$?
check "and --why is only for --full" "2" "$rc"
: > "$CALLS"

# Failure: the budget blocks code that has already passed, which costs nothing.
out=$(full); rc=$?
check "a known pass is free however many runs came first" "0" "$rc"
check "and runs nothing" "0" "$(ran)"

# Failure: a branch's old runs held against a new one of the same name, or against one that has taken in main's new code.
git checkout -q main
echo main-moved >> crates/beta/src/lib.rs && git add . && git commit -qm main-moved
git branch -qD work
git checkout -qb work
: > "$CALLS"
out=$(tools/check.sh --runs)
has "a branch cut again under an old name starts its budget again" "work: 0 of 2" "$out"
has "--runs prints the runs per branch" "3 passed" "$out"
fresh_ledger
commit_code taken-1
full > /dev/null
commit_code taken-2
full > /dev/null
git checkout -q main
echo main-moved-2 >> crates/beta/src/lib.rs && git add . && git commit -qm main-moved-2
git checkout -q work
git merge -q --no-edit main
out=$(tools/check.sh --runs)
has "a branch that has taken in main's new code starts its budget again" "work: 0 of 2" "$out"

}

# Segment F. Starts from: branch main as the prologue leaves it (pushed). main's budget per range not yet pushed, and merges.
seg_F() {
# How main works: a budget per range not yet pushed. Failure: every merge's needed check needing a reason, or a push blocked.
fresh_ledger
git checkout -q main
commit_code main-1
full > /dev/null
commit_code main-2
full > /dev/null
commit_code main-3
: > "$CALLS"
out=$(full); rc=$?
check "main's third run on an unpushed range is refused" "3" "$rc"
has "and says on what" "on commits not yet pushed" "$out"
has "and exactly what to do" "--why" "$out"
out=$(full --why "merge of the review's fixes"); rc=$?
check "a reason lets it through, so a needed push is never blocked" "0" "$rc"
check "and the push guard takes it" "yes" "$(hook_accepts)"
git push -q origin main
commit_code main-4
: > "$CALLS"
out=$(full); rc=$?
check "after a push, main's count starts again" "0" "$rc"
check "and it really ran" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"
# Failure (coordinator, 2026-11-08): runs of merges taken back off main still counted, so the next merge was refused as main's third run.
commit_code main-5
full > /dev/null
git reset -q --hard HEAD~2
commit_code main-6
: > "$CALLS"
out=$(full); rc=$?
check "runs of commits taken back off main don't count" "0 true" "$rc $([ "$(ran)" -gt 0 ] && echo true || echo false)"
commit_code main-7
full > /dev/null
commit_code main-8
out=$(full); rc=$?
check "and runs of what's still there do" "3" "$rc"
git push -q origin main

# Failure: a merge identical to its branch checked again, or not accepted for pushing.
fresh_ledger
git checkout -qb merged
commit_code merged-change
full > /dev/null
git checkout -q main
git merge -q --no-ff --no-edit merged
: > "$CALLS"
out=$(full); rc=$?
check "a merge identical to its branch runs nothing" "0" "$rc"
check "really nothing" "0" "$(ran)"
check "and the push guard takes the merge commit" "yes" "$(hook_accepts)"
# And a merge where main moved in between is new code, which does get a run.
git checkout -qb merged2
commit_code merged2-change
full > /dev/null
git checkout -q main
echo other > crates/beta/src/lib.rs && git add . && git commit -qm other
git merge -q --no-ff --no-edit merged2
: > "$CALLS"
full > /dev/null
check "a merge that makes new code gets a real run" "true" "$([ "$(ran)" -gt 0 ] && echo true || echo false)"

}

# Segment G. Starts from: branch main as the prologue leaves it. Static rules on the scripts, worktrees, a change to every crate, the empty ledger and a run on CI.
seg_G() {
# Failure: the guard's idea of a document and the memory's drifting apart, so a code change is called a document and a stale pass accepted.
check "this script and the push guard agree on what a document is" "1" "$(grep -c "grep -vE '^docs/|\\\\.md\$'" "$SOURCE/tools/hooks/pre-push")"
check "the memory uses that same rule" "1" "$(grep -c '\$2 !~ /^docs\\/|\\.md\$/' "$SOURCE/tools/check.sh")"

# Failure: code starts reading a document, so a doc-only change can change a result while the memory says nothing changed. One reader is so by design:
# tools/release/notes.sh makes the release's body from docs/releases/X.Y.Z.md, and runs only in the release (its gate and its signing job), never
# in a check whose pass is remembered; its own test feeds it made files.
readers=$(git -C "$SOURCE" grep -lE '"(\.\./)*docs/|"(\.\./)*(SPEC|AGENTS|CLAUDE)\.md"|include_(str|bytes)!\("[^"]*\.md"' -- crates app fuzz tools ':!tools/check-test.sh' ':!tools/release/notes.sh' 2>/dev/null | wc -l | tr -d ' ')
check "no code here reads a document" "0" "$readers"

# Failure: a pass recorded in one worktree isn't seen in another, so each runs its own.
fresh_ledger
git checkout -q main
commit_code worktree-base
full > /dev/null
git worktree add -q -b other-tree "$X/tree" main
: > "$CALLS"
out=$(cd "$X/tree" && tools/check.sh --full 2>&1); rc=$?
check "a pass counts in another worktree" "0" "$rc"
check "with nothing run" "0" "$(ran)"

# Failure (the rustfmt pass, 2026-11-08): a change to every crate left no crate for the rest, and `--workspace` with every member left out stopped the run.
fresh_ledger
git checkout -q main
git checkout -qb every-crate
echo every >> crates/alpha/src/lib.rs && echo every >> crates/beta/src/lib.rs && echo every >> crates/gamma/src/lib.rs && git add . && git commit -qm every-crate
out=$(full); rc=$?
cp "$CALLS" "$X/every-calls"
check "a change to every crate runs them all as changed, and passes" "0 yes no" "$rc $(grep -q 'nextest run --locked --no-fail-fast -p alpha -p beta -p gamma' "$X/every-calls" && echo yes || echo no) $(grep -q 'nextest run --locked --no-fail-fast --no-tests=pass' "$X/every-calls" && echo yes || echo no)"
[ "$rc" = 0 ] || printf '%s\n' "$out" | tail -5
: > "$CALLS"
git checkout -q main

# Failure (CI's compile, 2026-11-15): the changed crates' tests built as `-p` alone, so their libraries had those crates' own features, and the next stage,
# the whole workspace's, built every one of them again (46 s of CI a run). The first stage runs out of the workspace's build, the rest go by a filter, not
# `--exclude` (which changes the features too), and each changed crate's tests are still checked with its own features, the one thing the `-p` build caught.
fresh_ledger
git checkout -qb first-stage
echo f >> crates/alpha/src/lib.rs && git add . && git commit -qm alpha-first
out=$(full); rc=$?
check "the changed crate's tests run out of the workspace's build" "0 1" "$rc $(grep -c '^nextest run --locked --no-fail-fast --workspace -E package(=alpha)$' "$CALLS")"
check "and the rest by a filter, with nothing left out of the build" "1 0" "$(grep -c '^nextest run --locked --no-fail-fast --no-tests=pass --workspace -E not (package(=alpha))$' "$CALLS") $(grep -c -- '--exclude' "$CALLS")"
check "and its tests are checked with its own features first" "1" "$(grep -c '^check --locked -p alpha --tests$' "$CALLS")"
: > "$CALLS"
fresh_ledger
commit_code alpha-first-2
out=$(STUB_FAIL='check --locked -p alpha --tests' STUB_EXIT=101 full); rc=$?
check "a changed crate whose tests don't build on their own fails the run, before its tests run" "101 0" "$rc $(grep -c 'package(=alpha)' "$CALLS")"
check "in the stage of the changed crates' tests" "fail:changed-tests" "$(last_ledger_field 4)"
: > "$CALLS"
git checkout -q main

# The real output of an empty ledger.
fresh_ledger
check "--runs with nothing recorded says so" "No full runs recorded yet." "$(tools/check.sh --runs)"

# Failure (CI run 43080381613): the slow stage ran on CI, the slow machine already, and its profile on top of CI's own slowness took two tests past their
# bounds. With CI set, every other stage runs and the slow one doesn't.
git checkout -qb on-ci
commit_code ci-run
: > "$CALLS"
rm -f "$CALLS.slow"
CI=true full >/dev/null; rc=$?
check "on CI a full run passes" "0" "$rc"
check "with nothing run slow" "0" "$( [ -f "$CALLS.slow" ] && wc -l < "$CALLS.slow" | tr -d ' ' || echo 0)"
has "and the app tests still run" "binary(=app) | binary(=restore) | binary(=compare) | binary(=long_session)" "$(cat "$CALLS")"
: > "$CALLS"
rm -f "$CALLS.slow"


}

# Segment I. Starts from: branch main as the prologue leaves it. --quick: each case makes its own branch from main.
seg_I() {
# ---- R0.1: the quick check ------------------------------------------------------------------------------------------------------------------------------
# Failure: `--quick` looked only at uncommitted files, so after a commit it fell back to the whole workspace (or, with nothing changed, tested nothing).
# It takes what changed since the branch left main, committed or not, and untracked files too.
git checkout -q main
git checkout -qb quick-1
echo q >> crates/gamma/src/lib.rs && git add . && git commit -qm gamma-committed
check "a committed change is enough for the quick check" "0" "$(quick)"
has "it tests the crate changed in the commit" "package(=gamma)" "$(quick_tests)"
check "and not the whole workspace" "0" "$(quick_tests | grep -c -- '^nextest run --locked --no-fail-fast --no-tests=pass --workspace$')"
echo more >> crates/beta/src/lib.rs
quick > /dev/null
has "and what is uncommitted on top" "package(=beta)" "$(quick_tests)"
echo new > crates/alpha/src/new.rs
quick > /dev/null
has "and an untracked file" "package(=alpha)" "$(quick_tests)"
rm crates/alpha/src/new.rs; git checkout -q crates/beta/src/lib.rs
# Failure: a registration list broken by a change in another crate fails only minutes later, in a full run: the guards run whichever crate changed.
quick > /dev/null
has "the registration guards run whichever crate changed" "test(~guard_one)" "$(quick_tests)"
has "all of them" "test(~stale::)" "$(quick_tests)"
check "and not the other crates' tests" "0" "$(quick_tests | grep -c 'package(=alpha)')"
git checkout -q main
git checkout -qb quick-2
quick > /dev/null
has "with nothing changed it runs the guards alone" "-E test(~guard_one)" "$(quick_tests)"
# A change outside crates/ and app/ can affect anything, as before.
echo t > tools/note.txt && git add . && git commit -qm tools-change
quick > /dev/null
check "a change to the tools runs every test" "1" "$(quick_tests | grep -c -- '--workspace$')"
git checkout -q main

# Failure: a guard renamed or moved, so the filter names nothing and the guard quietly stops running. It stops the check before anything is queued, and says which.
git checkout -qb quick-3
sed -i '' 's/fn guard_one/fn guard_renamed/' crates/alpha/src/lib.rs
check "a guard that no longer exists stops the quick check" "2" "$(quick)"
has "naming it" "test guard_one" "$(cat "$X/quick.out")"
check "before any step ran" "0" "$(wc -l < "$X/quick.calls" | tr -d ' ')"
git checkout -q crates/alpha/src/lib.rs
sed -i '' 's/fn life_test/fn life_renamed/' crates/gamma/src/lib.rs
out=$(full); rc=$?
check "a test a tier names that no longer exists stops a full run" "2" "$rc"
has "naming it" "test life_test" "$out"
git checkout -q crates/gamma/src/lib.rs
sed -i '' 's/^mod stale;//' crates/alpha/src/lib.rs
quick > /dev/null
has "a guard module that no longer exists is found too" "module stale::" "$(cat "$X/quick.out")"
git checkout -q crates/alpha/src/lib.rs
# A test file that drives the app and is named in no tier would run in none.
mkdir -p crates/recto-cli/tests
echo 'fn x() { app_path(); }' > crates/recto-cli/tests/newbie.rs
has "a test file that starts the app and is in no tier is found" "tests/newbie.rs" "$(bash -c 'set -o pipefail; . tools/check-scope.sh; scope_names_missing .')"
rm -rf crates/recto-cli
git checkout -q main
# And this repository's real names exist, now, so the rule above isn't only proved on a stub.
check "every name in the real tools/check-scope.sh exists" "" "$(cd "$SOURCE" && bash -c 'set -o pipefail; . tools/check-scope.sh; scope_names_missing .')"

# Failure: a compile error found by a test job, minutes into a queue wait (46 of 156 failed jobs in 30 hours). Clippy and the Windows check are a job of their
# own, in front; when they fail no test is queued.
git checkout -qb gate-1
echo g >> crates/gamma/src/lib.rs && git add . && git commit -qm gate-change
out=$(STUB_FAIL=clippy STUB_EXIT=101 tools/check.sh --quick 2>&1); rc=$?
check "a clippy error fails the quick check" "101" "$rc"
check "and no test was started" "0" "$(grep -c '^nextest' "$CALLS")"
check "nor the workers built" "0" "$(grep -c '^build' "$CALLS")"
: > "$CALLS"

# Failure (R3.5b): a doc link to an item that had gone reached main in recto-session's docs, as nothing built them. The gate checks the links of the
# DOC_LINK_CRATES (alpha here) when one changed, and a broken one fails it like a lint, before any test; a change elsewhere doesn't pay for it.
git checkout -q main
git checkout -qb doc-links-1
echo d >> crates/alpha/src/lib.rs && git add . && git commit -qm alpha-docs
check "a change to a crate whose links are checked passes the quick check" "0" "$(quick)"
check "and its doc links were checked, once" "1" "$(grep -c '^doc -p alpha --no-deps --locked$' "$X/quick.calls")"
has "with the lints that fail a broken link and a private one" "-D rustdoc::broken_intra_doc_links -D rustdoc::private_intra_doc_links" "$(sed -n 's/.*RUSTDOCFLAGS=//p' tools/check.sh)"
has "and it says how long they took" "check: alpha's doc links took" "$(cat "$X/quick.out")"
out=$(STUB_FAIL='doc -p alpha' STUB_EXIT=101 tools/check.sh --quick 2>&1); rc=$?
check "a broken doc link fails the quick check" "101" "$rc"
check "and no test was started" "0" "$(grep -c '^nextest' "$CALLS")"
: > "$CALLS"
git checkout -q main
git checkout -qb doc-links-2
echo d >> crates/gamma/src/lib.rs && git add . && git commit -qm gamma-only
check "an unrelated change passes the quick check" "0" "$(quick)"
check "without building any crate's docs" "0" "$(grep -c '^doc ' "$X/quick.calls")"
check "and without running standalone helper clippy or tests" "0 0 0 0" "$(grep -c '^clippy --manifest-path crates/recto-headings' "$X/quick.calls") $(grep -c '^clippy --manifest-path crates/recto-doclang' "$X/quick.calls") $(grep -c '^test --locked --manifest-path crates/recto-headings' "$X/quick.calls") $(grep -c '^test --locked --manifest-path crates/recto-doclang' "$X/quick.calls")"
git checkout -q main
git checkout -qb helper-scope-1
mkdir -p crates/recto-doclang/src && echo d >> crates/recto-doclang/src/lib.rs && git add . && git commit -qm doclang-change
check "a change to recto-doclang runs doclang clippy and tests in quick, and skips headings" "0 0 1 0 1" "$(quick) $(grep -c '^clippy --manifest-path crates/recto-headings' "$X/quick.calls") $(grep -c '^clippy --manifest-path crates/recto-doclang' "$X/quick.calls") $(grep -c '^test --locked --manifest-path crates/recto-headings' "$X/quick.calls") $(grep -c '^test --locked --manifest-path crates/recto-doclang' "$X/quick.calls")"
git checkout -q main

}

# Segment J1. Starts from: branch main; branch_with starts every case on a fresh branch from main. The tools' tests in a full run, and the selection of a window crate and its memory.
seg_J1() {
# ---- R0.2: --full by what changed -----------------------------------------------------------------------------------------------------------------------
# Failure: a change to one crate ran every test and every app test, 514 s on average. The selection:
# Failure: structure that grew found only after the queue, or a tool's own test run by hand and forgotten. The ratchet runs first in every mode; the tools'
# tests run in a full run when something under tools/ changed, before the gate, and a failure there queues nothing.
git checkout -q main
git checkout -qb tools-1
fresh_ledger
echo g >> crates/gamma/src/lib.rs && git add . && git commit -qm gamma-for-ratchet
out=$(STUB_FAIL=ratchet STUB_EXIT=1 tools/check.sh --quick 2>&1); rc=$?
check "a grown structure stops the quick check before anything" "1 1" "$rc $(ran)"
out=$(STUB_FAIL=ratchet full); rc=$?
check "and the full one, with nothing queued" "1 1" "$rc $(ran)"
# Failure (R4.2): docs/FEATURES.md names a path or a test that a rename took away, and nobody finds out until a worker follows it.
out=$(STUB_FAIL=doc-paths tools/check.sh --quick 2>&1); rc=$?
check "a how-to page naming what isn't there stops the quick check after the ratchet, before anything is queued" "1 ratchet doc-paths" "$rc $(tr '\n' ' ' < "$CALLS" | sed 's/ $//')"
: > "$CALLS"
out=$(STUB_FAIL=doc-paths full); rc=$?
check "and the full one" "1 2" "$rc $(ran)"
chmod -x tools/doc-paths.sh
out=$(tools/check.sh --quick 2>&1); rc=$?
check "a check that can't run fails, not skips" "1 1" "$rc $(ran)"
has "saying so" "isn't executable" "$out"
chmod +x tools/doc-paths.sh
sel > /dev/null
check "a change outside tools/ runs neither of the tools' tests" "0" "$(sel_has 'ratchet-test\|check-test')"
echo t > tools/note.txt && git add . && git commit -qm tools-change-2
fresh_ledger
sel > /dev/null
check "a change under tools/ runs the ratchet's test and this one" "1 1" "$(sel_has '^ratchet-test') $(sel_has '^check-test')"
has "and says how long" "the tools' tests took" "$(cat "$X/sel.out")"
fresh_ledger
: > "$CALLS"
out=$(STUB_FAIL=check-test STUB_EXIT=1 sel_full); rc=$?
check "a failing tool test stops the full run before the gate" "1 true" "$rc $([ "$(grep -c 'clippy' "$CALLS")" = 0 ] && echo true || echo false)"
has "naming it" "tools/check-test.sh failed" "$out"
: > "$CALLS"
git checkout -q main

branch_with sel-window
echo w >> crates/beta/src/lib.rs && git add . && git commit -qm beta-only
check "a change to a window crate passes selectively" "0" "$(sel)"
has "the start says what was selected" "selective" "$(cat "$X/sel.out")"
has "and what was skipped" "skipped: lifecycle tier" "$(cat "$X/sel.out")"
check "the window tier runs" "1" "$(sel_has 'binary(=evidence)) & (test(~window_test).*-j 4$')"
check "the lifecycle tier doesn't" "0" "$(sel_has 'long_session')"
check "nor the stage that checks what is left registered" "0" "$(sel_has 'registrations')"
check "the slow stage runs only what is in the window tier" "1" "$(grep -c 'window_test' "$CALLS.slow" | tr -d ' ')"
check "its crate's tests run, and the guards" "1" "$(sel_has 'nextest run --locked --no-fail-fast --workspace -E package(=beta)$')"
check "the other crates' tests don't (alpha, gamma)" "0" "$(sel_has 'package(=gamma)')"
check "the app is built, for the window tier" "1" "$(sel_has '^app-build')"
check "the run's ledger line says it was selective" "selective" "$(last_ledger_field 7)"
check "the push guard is not given a selective pass" "no-stamp" "$([ -s "$CHECKED" ] && echo has-stamp || echo no-stamp)"
check "the memory has it, for this selection" "1" "$(grep -c 'sel:' "$PASSES")"

# Failure: a selective pass taken for a pass of everything, so main is pushed on tests that were never run.
: > "$CALLS"
out=$(sel_full); rc=$?
check "the same code and selection again runs nothing" "0 0" "$rc $(ran)"
has "and says it was not a pass of everything" "doesn't let \`main\` be pushed" "$out"
check "and still gives the guard nothing" "no-stamp" "$([ -s "$CHECKED" ] && echo has-stamp || echo no-stamp)"
out=$(CHECK_ALL=1 tools/check.sh --full --why "everything, after a selective pass" 2>&1); rc=$?
check "CHECK_ALL=1 runs everything on the same code" "0 true" "$rc $([ "$(ran)" -gt 0 ] && echo true || echo false)"
check "and that pass is stamped for the guard" "$(git rev-parse HEAD)" "$(tail -1 "$CHECKED")"
check "with the ledger saying everything ran" "all" "$(last_ledger_field 7)"
check "and everything's pass answers a selective run, free" "0 0" "$(sel >/dev/null; echo 0) $(wc -l < "$X/sel.calls" | tr -d ' ')"
# A pass of a smaller selection isn't a pass of a larger one: the same code with more changed.
branch_with sel-memory
echo m1 >> crates/gamma/src/lib.rs && git add . && git commit -qm m1
sel > /dev/null
echo m2 >> crates/beta/src/lib.rs && git add . && git commit -qm m2
check "another selection on the same branch runs for real" "true" "$(sel --why selection > /dev/null; [ "$(wc -l < "$X/sel.calls" | tr -d ' ')" -gt 0 ] && echo true || echo false)"
# Failure: main moved, so the same branch code is selected differently (its base changed), and the earlier pass was for another selection.
check "a different base selects differently, so the old pass doesn't answer" "true" "$(CHECK_BASE=HEAD~1 sel --why base > /dev/null; [ "$(wc -l < "$X/sel.calls" | tr -d ' ')" -gt 0 ] && echo true || echo false)"

}

# Segment J2. Starts from: branch main; branch_with starts every case on a fresh branch from main. The selection of other changes (lifecycle, dependents, app, tools, docs, CI, main), merges and dirty runs.
seg_J2() {
branch_with sel-lifecycle
echo l >> crates/gamma/src/lib.rs && git add . && git commit -qm gamma-only
check "a change to the lifecycle's crates passes" "0" "$(sel)"
check "it runs the lifecycle tier" "1" "$(sel_has 'binary(=long_session)) & (test(~life_test)) -j 4$')"
check "and the stage that checks what is left registered" "1" "$(sel_has 'binary(=registrations)')"
check "and not the window tier" "0" "$(sel_has 'window_test')"
branch_with sel-dependent
echo d >> crates/alpha/src/lib.rs && git add . && git commit -qm alpha-only
sel > /dev/null
check "a crate's dependents are tested with it" "1" "$(sel_has 'package(=beta)')"
check "and a change two crates down reaches the window tier" "2" "$(sel_has 'window_test')"
check "without the lifecycle tier" "0" "$(sel_has 'long_session')"
branch_with sel-app
echo a > app/x.swift && git add . && git commit -qm app-only
sel > /dev/null
check "a change to app/ runs both tiers" "1" "$(sel_has 'package(recto-cli) & (binary(=app) | binary(=restore) | binary(=compare) | binary(=long_session) | binary(=evidence)) -j 4$')"
check "but no crate's tests, the guards only" "0" "$(sel_has 'package(=')"
branch_with sel-tools
echo t > tools/note.txt && git add . && git commit -qm tools
sel > /dev/null
has "a change to the tools says why it runs everything" "everything runs" "$(cat "$X/sel.out")"
check "it runs every crate's tests" "1" "$(sel_has 'nextest run --locked --no-fail-fast --no-tests=pass --workspace')"
check "and both app tiers" "1" "$(sel_has 'package(recto-cli) & (binary(=app) | binary(=restore) | binary(=compare) | binary(=long_session) | binary(=evidence)) -j 4$')"
check "that pass is of everything, so the guard has it" "$(git rev-parse HEAD)" "$(tail -1 "$CHECKED")"
branch_with sel-docs
echo d >> docs/notes.md && git add . && git commit -qm docs-only
check "a change to documents only builds no app and starts none" "0 0 0" "$(sel) $(sel_has '^app-build') $(sel_has '-p recto-cli --test')"
check "it runs only the cheap guards" "1" "$(sel_has 'nextest run.*--workspace -E test(~guard_one)')"
branch_with sel-ci
echo w >> crates/beta/src/lib.rs && git add . && git commit -qm beta-ci
: > "$CALLS"; rm -f "$CALLS.slow"
CI=true sel_full > "$X/sel.out"; cp "$CALLS" "$X/sel.calls"
has "on CI the same change runs everything" "CI runs everything" "$(cat "$X/sel.out")"
check "every crate" "1" "$(sel_has 'nextest run --locked --no-fail-fast --no-tests=pass --workspace')"
check "and both tiers" "1" "$(sel_has 'package(recto-cli) & (binary(=app) | binary(=restore) | binary(=compare) | binary(=long_session) | binary(=evidence)) -j 4$')"
# main runs everything, whatever changed since it: it is what gets pushed.
git checkout -q main
echo mm >> crates/beta/src/lib.rs && git add . && git commit -qm beta-on-main
sel > /dev/null
has "main runs everything too" "main runs everything" "$(cat "$X/sel.out")"
check "and its pass is stamped" "$(git rev-parse HEAD)" "$(tail -1 "$CHECKED")"

# The push guard through a merge: a branch's selective pass doesn't let the same code go up as main.
branch_with sel-merge
echo sm >> crates/beta/src/lib.rs && git add . && git commit -qm sel-merge
sel > /dev/null
git checkout -q main
git merge -q --no-ff --no-edit sel-merge
check "a merge identical to a branch that passed selectively is not accepted by the push guard" "no" "$(hook_accepts)"
out=$(sel_full); rc=$?
check "main then runs everything, for real" "0 true" "$rc $([ "$(wc -l < "$CALLS" | tr -d ' ')" -gt 0 ] && echo true || echo false)"
: > "$CALLS"
check "and then the push guard takes it" "yes" "$(hook_accepts)"

# Failure: a selective run on a dirty tree escaping the budget, so a branch could be run again and again unseen. It is in the ledger as dirty, is not
# remembered, and counts like any real run (decided: a run is a run, dirty or not).
branch_with sel-dirty
echo d1 >> crates/gamma/src/lib.rs && git add . && git commit -qm d1
echo d2 >> crates/gamma/src/lib.rs
sel > /dev/null
sel > /dev/null
check "dirty selective runs are in the ledger as dirty" "2 +dirty" "$(runs_in_ledger) $(last_ledger_field 3 | grep -o '+dirty')"
check "they count against the budget of two" "2" "$(tools/check.sh --runs | sed -n 's/^sel-dirty: \([0-9]*\) of.*/\1/p')"
check "so a third needs a reason" "3" "$(sel)"
git checkout -q -- crates/gamma/src/lib.rs

}

# Segment K1. Starts from: branch main; branch_with times makes its branch. Durations kept under .git/recto-test-times and what --slow says of them.
seg_K1() {
# --- Test durations (tools/check-times.sh) and named parts of a full run ---------------------------------------------------------------------------------
TIMES=.git/recto-test-times
branch_with times
echo t1 >> crates/alpha/src/lib.rs && git add . && git commit -qm times-1
# Failure: durations lost between stages (nextest overwrites its JUnit), or not kept at all, so a process review has nothing to read.
check "no durations before any run" "0" "$(ls $TIMES 2>/dev/null | wc -l | tr -d ' ')"
STUB_JUNIT=1 full > /dev/null
check "a full run keeps durations in one file" "1" "$(ls $TIMES | grep -c 'tsv$')"
f=$(ls $TIMES/*.tsv | head -1)
check "the file says commit, scope, part and result" "run	$(git rev-parse HEAD)	all	all	pass" "$(awk -F'\t' '$1 == "run" { print $1 "\t" $2 "\t" $4 "\t" $5 "\t" $6 }' "$f")"
check "it has the wall time of the stages" "1" "$(grep -c '^stage	other-tests	' "$f")"
check "a core test is in tier 1" "tier	1" "$(grep '^tier	1	' "$f" | cut -f1,2)"
# Each stage that ran nextest wrote the same two tests: they count once each, however many stages' JUnit holds them, and the slow stage's copies apart.
check "a test in several stages' JUnit counts once" "1 1" "$(grep '^tier	1	' "$f" | cut -f3) $(grep '^tier	2	' "$f" | cut -f3)"
check "the slow stage's tests are kept apart from the tiers" "slow	2" "$(grep '^slow	' "$f" | cut -f1,2)"
check "the slowest tests are listed with their binary and seconds" "true" "$([ "$(grep -c '^test	2	[a-z-]*	alpha::proc	1.50	p1$' "$f")" -ge 1 ] && echo true || echo false)"
check "and the full run is on the ledger as before" "pass" "$(last_ledger_field 4)"
check "no scratch files are left in the repository's git dir" "0" "$(ls .git | grep -c 'part$')"
# Failure: the folder grows for ever (a file a run, each with a few dozen lines), or the newest are the ones deleted.
for n in $(seq 10 33); do printf 'run\told%s\t2020-01-01 00:00\tall\tall\tpass\n' "$n" > "$TIMES/202001010000$n-old$n.tsv"; done
commit_code times-2
STUB_JUNIT=1 full > /dev/null
check "only the newest 20 runs are kept" "20" "$(ls $TIMES | grep -c 'tsv$')"
check "the run just made is among them" "1" "$(grep -l "$(git rev-parse HEAD)" $TIMES/*.tsv | wc -l | tr -d ' ')"
check "and the oldest are the ones gone, the newer old ones kept" "0 1" "$(ls $TIMES | grep -c 'old10\.\|old15\.') $(ls $TIMES | grep -c 'old33\.')"
# Failure: a run stopped from outside, or one with no JUnit (a stub, a refusal), leaves a file that says nothing.
rm -rf $TIMES
commit_code times-3
full > /dev/null
check "a run that wrote no JUnit keeps nothing" "0" "$(ls $TIMES 2>/dev/null | wc -l | tr -d ' ')"

# Failure: --slow cannot say which tier is over its budget, or hides it.
rm -rf $TIMES; mkdir -p $TIMES
printf 'run\taaaaaaaaaaaaaaaa\t2026-11-12 10:00\tall\tall\tpass\nstage\tother-tests\t100\nstage\tapp-tests\t300\nstage\tslow\t120\ntier\t1\t50\t30.0\t20.0\ntier\t2\t10\t90.0\t50.0\ntier\t3\t40\t500.0\t200.0\ntier\t4\t8\t300.0\t200.0\nslow\t25\t400.0\ntest\t3\tapp-tests\trecto-cli::app\t42.10\tdrawing_is_slow\n' > $TIMES/20261112T100000-aaaaaaaaaaaa.tsv
printf 'run\tbbbbbbbbbbbbbbbb\t2026-11-12 11:00\tall\tall\tpass\nstage\tother-tests\t120\nstage\tapp-tests\t290\nstage\tslow\t120\ntier\t1\t50\t30.0\t20.0\ntier\t2\t10\t90.0\t50.0\ntier\t3\t40\t500.0\t130.0\ntier\t4\t0\t0.0\t0.0\nslow\t25\t400.0\ntest\t3\tapp-tests\trecto-cli::app\t42.10\tdrawing_is_slow\n' > $TIMES/20261112T110000-bbbbbbbbbbbb.tsv
out=$(tools/check.sh --slow 2>&1); rc=$?
check "--slow exits 0 even over budget" "0" "$rc"
has "it lists the slowest tests with seconds and binary" "42.1 s  3     recto-cli::app  drawing_is_slow" "$out"
has "a tier over its budget is named, with by how much" "wall 130 s: OVER by 40 s" "$out"
check "a tier within it is not" "0" "$(printf '%s\n' "$out" | grep -E '^  (1|2) ' | grep -c OVER)"
has "the tier that wasn't in the run says so" "(no tests in this run)" "$out"
has "the slow stage's total is there" "25 tests, 400 test-seconds, 120 s wall" "$out"
# Failure: two tiers that share one nextest run each get a wall that overlaps the other's, so neither number is true. The pair gets the run's wall, once, against both budgets.
printf 'run\tdddddddddddddddd\t2026-11-12 13:00\tall\tall\tpass\nstage\tapp-tests\t400\ntier\t3\t40\t500.0\t380.0\ntier\t4\t8\t300.0\t390.0\n' > $TIMES/20261112T130000-dddddddddddd.tsv
out=$(tools/check.sh --slow 2>&1)
has "tiers sharing a run are given the run's wall against both budgets added" "tiers 3+4 (window + lifecycle): 400 s wall against 330 s (90 + 240), OVER by 70 s" "$out"
has "each with its own test count and test-seconds, and a note on the overlap" "shares its run with tier 3" "$out"
has "and says CI gives the per-tier wall" "CI runs them as separate jobs" "$out"
rm -f $TIMES/20261112T130000-dddddddddddd.tsv
# The comparison needs the run of everything before the latest; it shows the change per stage.
printf 'run\tbbbbbbbbbbbbbbbb\t2026-11-12 11:00\tall\tall\tpass\nstage\tother-tests\t120\nstage\tapp-tests\t290\ntier\t1\t1\t1.0\t1.0\n' > $TIMES/20261112T110000-bbbbbbbbbbbb.tsv
out=$(tools/check.sh --slow 2>&1)
has "the latest run of everything is compared with the one before: slower" "other-tests 120 100 +20" "$(printf '%s' "$out" | tr -s ' ')"
has "and faster" "app-tests 290 300 -10" "$(printf '%s' "$out" | tr -s ' ')"
# A selective run or a part is newer but isn't a run of everything, so it isn't what the comparison goes by.
printf 'run\tcccccccccccccccc\t2026-11-12 12:00\tselective\tall\tpass\nstage\tother-tests\t5\n' > $TIMES/20261112T120000-cccccccccccc.tsv
has "a selective run is shown first but isn't compared" "Latest kept run: commit cccccccccccc" "$(tools/check.sh --slow 2>&1)"
has "and the comparison skips it" "(bbbbbbbbbbbb against aaaaaaaaaaaa)" "$(tools/check.sh --slow 2>&1)"
rm -rf $TIMES
has "with nothing kept it says where they will be" "No test durations kept yet" "$(tools/check.sh --slow 2>&1)"

# Failure: the tiers' lists drift from the tests, or a binary renamed drops its tests into tier 1 unseen.
mv crates/alpha/tests/proc.rs crates/alpha/tests/proc2.rs
: > "$CALLS"
out=$(full); rc=$?
check "a process binary that isn't there stops the check before anything runs" "2 0" "$rc $(ran)"
has "and names it" "process binary alpha::proc" "$out"
mv crates/alpha/tests/proc2.rs crates/alpha/tests/proc.rs
: > "$CALLS"
# The tier of an app test comes from nextest's own filterset: the lifecycle ones are named by it, the rest of the app binaries are the window's.
. tools/check-scope.sh; . tools/check-times.sh
printf 'recto-cli::restore update::an_update\n' > "$X/life"
got=$(printf 'app-tests\t2.000\t100.000\t102.000\trecto-cli::restore\tupdate::an_update\napp-tests\t3.000\t100.000\t103.000\trecto-cli::app\ta_window_test\nother-tests\t0.100\t50.000\t50.100\trecto-cli::socket\ts\nother-tests\t0.100\t50.000\t50.100\trecto-core\tc\nslow\t9.000\t200.000\t209.000\trecto-cli::app\ta_window_test\n' |
  APP_BINARIES='app restore' PROCESS_BINARIES='recto-cli::socket' times_summarise "$X/life" | grep -E '^(tier|slow)' | awk -F'\t' '{ printf "%s%s=%s ", $1, $2, $3 }')
check "tests are put in their tier, the slow stage's apart" "tier1=1 tier2=1 tier3=1 tier4=1 slow9.0=9.0 " "$(printf '%s' "$got" | sed 's/slow1=/slow9.0=/')"

# Failure: a test that is in two stages' JUnit counted twice (the app tests are in the workspace stage too, where they skip in no time), which doubled the
# window and lifecycle test counts and put their time in the wrong stage; or the slow stage's late copies added into a tier.
printf 'recto-cli::restore update::an_update\n' > "$X/life2"
got=$(printf 'other-tests\t0.010\t10.000\t10.010\trecto-cli::app\ta_window_test\nother-tests\t0.010\t10.000\t10.010\trecto-cli::restore\tupdate::an_update\nother-tests\t0.100\t10.000\t10.100\trecto-core\tc\napp-tests\t3.000\t100.000\t103.000\trecto-cli::app\ta_window_test\napp-tests\t2.000\t100.000\t102.000\trecto-cli::restore\tupdate::an_update\nslow\t9.000\t200.000\t209.000\trecto-cli::app\ta_window_test\nslow\t8.000\t200.000\t208.000\trecto-cli::restore\tupdate::an_update\n' |
  APP_BINARIES='app restore' PROCESS_BINARIES='' times_summarise "$X/life2")
tiers_of() { printf '%s\n' "$got" | awk -F'\t' '$1 == "tier" && $3 > 0 { printf "%s:%s:%s ", $2, $3, $4 }'; }
check "a test in two stages counts once, with the time of the stage where it ran" "1:1:0.1 3:1:3.0 4:1:2.0 " "$(tiers_of)"
check "the slow stage is kept apart and never added into a tier" "slow 2 17.0" "$(printf '%s\n' "$got" | awk -F'\t' '$1 == "slow" { print "slow " $2, $3 }')"
check "and the slowest list names each test once" "1" "$(printf '%s\n' "$got" | grep -c '^test	3	.*	a_window_test$')"

}

# Segment K2. Starts from: branch main; branch_with parts makes its branch. A named part of a full run, and the parts together.
seg_K2() {
# Failure: a part of a full run does the other part's work, or is remembered as a pass of everything, or CI's jobs overlap in what they run.
branch_with parts
echo p >> crates/alpha/src/lib.rs && git add . && git commit -qm parts-1
check "a named part that doesn't exist is refused" "2" "$(CHECK_PART=bogus CHECK_ALL=1 tools/check.sh --full > /dev/null 2>&1; echo $?)"
check "and a part with --quick" "2" "$(CHECK_PART=core tools/check.sh --quick > /dev/null 2>&1; echo $?)"
# Every call a part makes, one a line and sorted, in a file of its own: the stubs log each stage's command, the tools' tests and the ratchet included.
# CI's setting: no event to compare with, so the tools' tests run, and nothing is slow-staged.
ci_part() { : > "$CALLS"; env CI=true CHECK_PART="$1" CHECK_ALL=1 GITHUB_REF_NAME=main GITHUB_EVENT_NAME=workflow_dispatch tools/check.sh --full > "$X/part-$1.out" 2>&1; sort "$CALLS" > "$X/calls-$1"; }
: > "$CALLS"
CHECK_PART=light full > "$X/part.out"
check "light has no tools' tests when nothing under tools/ changed and it isn't CI" "0" "$(grep -c '^check-test$' "$CALLS")"
check "but it has the ratchet and the cargo check of the changed crate's tests, and nothing that builds the workspace's tests or the app" "1 1 0" "$(grep -c '^ratchet$' "$CALLS") $(grep -c '^check --locked -p alpha --tests$' "$CALLS") $(grep -c -- 'nextest run\|^app-build$\|^build ' "$CALLS")"
check "and the gate runs once, in light, with the layout (2026-11-26: it was 55 s of the heavy job)" "1 1 1" "$(grep -c '^clippy --workspace --all-targets' "$CALLS") $(grep -c '^fmt --all --check' "$CALLS") $(grep -c '^doc -p alpha --no-deps' "$CALLS")"
ci_part light
check "on CI with no base to compare with, the tools' own tests run, in light" "1 1" "$(grep -c '^check-test$' "$X/calls-light") $(grep -c '^ratchet-test$' "$X/calls-light")"
ci_part core
check "core has no gate (clippy, layout, doc links), no tools' tests and no ratchet: heavy has no clippy" "0 0 0 0 0" "$(grep -c '^clippy' "$X/calls-core") $(grep -c '^fmt ' "$X/calls-core") $(grep -c '^doc ' "$X/calls-core") $(grep -c '^check-test$' "$X/calls-core") $(grep -c '^ratchet$' "$X/calls-core")"
check "and light has the gate once, with the layout, on CI as well" "1 1" "$(grep -c '^clippy --workspace --all-targets' "$X/calls-light") $(grep -c '^fmt --all --check' "$X/calls-light")"
check "core has the workspace's tests, the headings' and the doclang's" "1 1 1" "$(grep -c -- '--no-tests=pass' "$X/calls-core") $(grep -c '^test --locked --manifest-path crates/recto-headings' "$X/calls-core") $(grep -c '^test --locked --manifest-path crates/recto-doclang' "$X/calls-core")"
check "but no app" "0" "$(grep -c 'app-build\|binary(=restore)\|--test restore' "$X/calls-core")"
ci_part window
check "window builds the app and runs the window tier only" "1 1 0" "$(grep -c '^app-build$' "$X/calls-window") $(grep -c -- '--test compare --test evidence -j 4 -E test(~window_test)' "$X/calls-window") $(grep -c 'long_session' "$X/calls-window")"
check "with the notices, and no gate, layout, ratchet, tools' tests or workspace tests" "1 0 0 0 0 0" "$(grep -c -- 'notices' "$X/calls-window") $(grep -c '^clippy' "$X/calls-window") $(grep -c '^fmt ' "$X/calls-window") $(grep -c '^ratchet$' "$X/calls-window") $(grep -c '^check-test$' "$X/calls-window") $(grep -c -- '--workspace' "$X/calls-window")"
check "and no registrations" "0" "$(grep -c -- 'registrations' "$X/calls-window")"
ci_part lifecycle
check "lifecycle runs the lifecycle tier and the registrations" "1 1 0" "$(grep -c 'long_session -j 4 -E test(~life_test)' "$X/calls-lifecycle") $(grep -c -- '--test registrations' "$X/calls-lifecycle") $(grep -c 'window_test' "$X/calls-lifecycle")"
check "and not the notices" "0" "$(grep -c -- 'notices' "$X/calls-lifecycle")"
check "no part is a ledger line, a pass, or a stamp for the push guard" "0 0 0" "$(runs_in_ledger) $([ -f "$PASSES" ] && wc -l < "$PASSES" | tr -d ' ' || echo 0) $([ -f "$CHECKED" ] && wc -l < "$CHECKED" | tr -d ' ' || echo 0)"
: > "$CALLS"
CHECK_PART=window full > /dev/null
check "a part runs again on the same code: it is never remembered" "true" "$([ "$(wc -l < "$CALLS" | tr -d ' ')" -gt 0 ] && echo true || echo false)"

# Failure (2026-11-15): CI's one job had everything on its critical path, and a split into two jobs can lose a stage (one nobody runs) or run one twice. CI's two
# jobs are light and heavy, and every call of a run of everything is in exactly one of them: together they are the same calls, once each, with no call in both.
# The app's tests are the two tiers' filters in the parts but the one unfiltered run in a run of everything, so those lines are left out (the case above and the
# next hold them).
ci_part all
ci_part heavy
# Failure (review, 2026-11-26): the run's time record listed the lifecycle tests with `-p recto-cli`, which resolves recto-cli's own features and rebuilt every workspace
# crate at the end of the heavy job, outside every stage. A heavy run, with its record kept (STUB_JUNIT) and the list answered, makes no `-p recto-cli` call at all.
: > "$CALLS"; env CI=true CHECK_PART=heavy CHECK_ALL=1 GITHUB_REF_NAME=main GITHUB_EVENT_NAME=workflow_dispatch STUB_JUNIT=1 STUB_LIST='recto-cli::restore update::x' tools/check.sh --full > "$X/part-heavy-record.out" 2>&1
check "a heavy run lists the lifecycle tests for its record, and makes no -p recto-cli call" "1 0" "$(grep -c '^nextest list ' "$CALLS") $(grep -c -- '-p recto-cli' "$CALLS")"
# Failure (coordinator decision, 2026-11-26): heavy no longer runs the gate, so a cache saved by it had no check-mode artifacts and `light` built them every run after
# the next Cargo.lock change. The saving run builds them with `--warm-gate` (the same `gate` function): clippy (workspace, headings), the Windows check, no test; and the workflow runs it under the save's own condition, so a normal run doesn't pay it.
: > "$CALLS"; CI=true tools/check.sh --warm-gate > "$X/warm.out" 2>&1; warm_rc=$?
check "the warm gate builds the gate's commands and nothing else" "0 1 1 1 1 0" "$warm_rc $(grep -c '^clippy --workspace --all-targets' "$CALLS") $(grep -c '^clippy --manifest-path crates/recto-headings' "$CALLS") $(grep -c '^clippy --manifest-path crates/recto-doclang' "$CALLS") $(grep -c '^clippy --workspace --locked --target' "$CALLS") $(grep -c 'nextest' "$CALLS")"
save_if=$(grep -A3 "name: Rust's cache, saved on main" "$SOURCE/.github/workflows/ci.yml" | sed -n 's/^ *if: //p')
warm_if=$(grep -A3 "name: The gate's builds, kept in the cache" "$SOURCE/.github/workflows/ci.yml" | sed -n 's/^ *if: //p')
CI_YML="$SOURCE/.github/workflows/ci.yml"
miss=no; [[ "$save_if" == *"cache-hit != 'true'"* ]] && miss=yes
check "the save step's condition is there, and is the cache-miss one" "yes" "$miss"
check "the workflow runs the warm gate on the runs that save the cache, and only those" "$save_if" "$warm_if"
check "its command is the check's own --warm-gate" "tools/check.sh --warm-gate" "$(grep -A4 "name: The gate's builds, kept in the cache" "$CI_YML" | sed -n 's/^ *run: //p')"
check "and it sits after the heavy part's tests and before the save" "yes" "$(awk '/Full check, its heavy part/ {a=NR} /The gate.s builds, kept in the cache/ {w=NR} /Rust.s cache, saved on main/ {v=NR} END {print (a && w && v && a < w && w < v) ? "yes" : "no"}' "$CI_YML")"
: > "$CALLS"; STUB_FAIL='clippy --workspace --all-targets' STUB_EXIT=101 CI=true tools/check.sh --warm-gate > "$X/warm-fail.out" 2>&1
check "a failing clippy of the workspace doesn't stop the warm gate's other two builds, and it still exits 0" "0 1 1" "$? $(grep -c '^clippy --manifest-path crates/recto-headings' "$CALLS") $(grep -c '^clippy --workspace --locked --target' "$CALLS")"
same_calls() { grep -vE -- '--test app --test restore|binary\(=app\) \| binary\(=restore\)' "$1" | sed -E 's/^nextest run --locked --no-fail-fast (-p recto-cli --test |--workspace -E package\(recto-cli\) \& \(binary\(=)(notices|registrations).*/\2 stage/' | sort; }
check "light and heavy together run what a run of everything does, each call once" "$(same_calls "$X/calls-all")" "$( { same_calls "$X/calls-light"; same_calls "$X/calls-heavy"; } | sort)"
check "no call is in both" "" "$(comm -12 <(sort -u "$X/calls-light") <(sort -u "$X/calls-heavy"))"
check "and light has the stages that were moved out, heavy none of them" "1 1 1 1 0 0 0 0" "$(grep -c '^ratchet$' "$X/calls-light") $(grep -c '^check-test$' "$X/calls-light") $(grep -c '^ratchet-test$' "$X/calls-light") $(grep -c '^check --locked -p alpha --tests$' "$X/calls-light") $(grep -c '^ratchet$' "$X/calls-heavy") $(grep -c '^check-test$' "$X/calls-heavy") $(grep -c '^ratchet-test$' "$X/calls-heavy") $(grep -c '^check --locked -p alpha --tests$' "$X/calls-heavy")"
# Core, window and lifecycle are heavy, split: every call of heavy is in exactly one of them, as a heavy run is those three at once.
for part in core window lifecycle; do ci_part "$part"; done
check "heavy is core, window and lifecycle together" "$(same_calls "$X/calls-heavy" | sort -u)" "$( { same_calls "$X/calls-core"; same_calls "$X/calls-window"; same_calls "$X/calls-lifecycle"; } | sort -u)"
check "the app tests are two filters in window and lifecycle, and the unfiltered whole in heavy, which is both tiers" "1 1 1" "$(grep -c -- '--test compare --test evidence -j 4 -E test(~window_test)' "$X/calls-window") $(grep -c -- 'long_session -j 4 -E test(~life_test)' "$X/calls-lifecycle") $(grep -c -- 'binary(=long_session) | binary(=evidence)) -j 4$' "$X/calls-heavy")"
# The CI workflow runs exactly those two parts, so a stage can't be in neither because a job is missing, or in two because one is repeated.
check "the workflow's jobs run the light part and the heavy part, once each" "heavy light" "$(grep -E '^ +CHECK_PART:' "$SOURCE/.github/workflows/ci.yml" | awk '{ print $2 }' | sort | tr '\n' ' ' | sed 's/ $//')"
# Failure (2026-11-18): a walls failure skipped the bundled worker setup, but !cancelled() still ran retirement against a missing worker and reported a false second failure.
# Evaluate the actual workflow condition for the dependency outcomes, then run its actual diagnostic script with the existing failing cargo stub: a meaningful retirement failure must still propagate.
check "retirement needs successful setup, survives a later suite failure, and keeps its own failures" "passed" "$(python3 - "$SOURCE/.github/workflows/ci.yml" "$X" <<'PY'
import ast, os, re, subprocess, sys
from pathlib import Path

sandbox = Path(sys.argv[1]).read_text().split('\n  sandbox:\n', 1)[1]
steps = re.split(r'(?m)^      - ', sandbox)[1:]
setup = next(step for step in steps if 'app/render-helper.sh --layout' in step)
suite = next(step for step in steps if re.search(r'(?m)^          RECTO_TEST_WORKER=.* cargo nextest run --locked --no-fail-fast -p recto-render-service$', step))
retirement = next(step for step in steps if 'test(retiring_holds_down_a_growing_worker)' in step)
setup_id = re.search(r'(?m)^        id: (\S+)$', setup)
setup_id = setup_id.group(1) if setup_id else ''
condition = re.search(r'(?m)^        if: (.+)$', retirement)
condition = condition.group(1).strip().removeprefix('${{').removesuffix('}}').strip() if condition else 'success()'

def runs(outcome, prior_ok, cancelled):
    # GitHub adds success() unless a status function explicitly overrides it.
    explicit_status = re.search(r'\b(success|failure|cancelled|always)\(\)', condition)
    states = {'success': prior_ok, 'failure': not prior_ok and not cancelled, 'cancelled': cancelled, 'always': True}
    expression = re.sub(r'steps\.([\w-]+)\.outcome', lambda m: repr(outcome if m[1] == setup_id else 'skipped'), condition)
    expression = re.sub(r'\b(success|failure|cancelled|always)\(\)', lambda m: repr(states[m[1]]), expression)
    expression = re.sub(r'!(?!=)', ' not ', expression).replace('&&', ' and ').replace('||', ' or ').strip()
    tree = ast.parse(expression, mode='eval')
    allowed = (ast.Expression, ast.BoolOp, ast.And, ast.Or, ast.UnaryOp, ast.Not, ast.Compare, ast.Eq, ast.NotEq, ast.Constant)
    assert all(isinstance(node, allowed) for node in ast.walk(tree)), 'unsupported workflow condition: ' + condition
    return bool((explicit_status or prior_ok) and eval(compile(tree, '<retirement condition>', 'eval'), {'__builtins__': {}}))

for name, outcome, prior_ok, cancelled, expected in [
    ('walls failed, setup skipped', 'skipped', False, False, False),
    ('layout or signature check failed', 'failure', False, False, False),
    ('prepared worker, suite passed', 'success', True, False, True),
    ('prepared worker, suite failed', 'success', False, False, True),
    ('cancelled after setup', 'success', False, True, False),
]:
    actual = runs(outcome, prior_ok, cancelled)
    assert actual == expected, f'{name}: retirement runs={actual}, expected={expected}; condition={condition}'

assert setup_id and steps.index(setup) < steps.index(suite) < steps.index(retirement), 'setup must be a separate earlier dependency'
assert 'app/render-helper.sh --check' in setup, 'preparation includes signature/layout validation'
assert not re.search(r'(?m)^        (if|continue-on-error):', setup), 'setup must retain normal success dependency and fail on errors'
assert not re.search(r'(?m)^        continue-on-error: (?!false)', retirement), 'retirement failures must fail CI'
body = re.search(r'(?m)^        run: \|\n((?:          .*\n?)+)', retirement).group(1)
body = '\n'.join(line[10:] for line in body.splitlines())
env = dict(os.environ, RUNNER_TEMP=sys.argv[2], STUB_FAIL='--test memory', STUB_EXIT='73')
result = subprocess.run(['bash', '-e', '-c', body], env=env, capture_output=True, text=True)
assert result.returncode == 73, f'retirement failed to propagate cargo failure: {result.returncode}, {result.stderr}'
print('passed')
PY
)"
# The same check seen failing: a stage that every part leaves out (here the light part is made to run nothing, as a part dropped from the case would) is not what a
# run of everything does, and the comparison above says so.
sed 's/^  light) runs_light=1 ;;$/  light) ;;/' tools/check.sh > "$X/check-dropped.sh"
check "the mutation is in the copy" "2" "$(diff tools/check.sh "$X/check-dropped.sh" | grep -c '^[<>]')"
cp tools/check.sh "$X/check-kept.sh"; cp "$X/check-dropped.sh" tools/check.sh
ci_part light
cp "$X/check-kept.sh" tools/check.sh
check "a part that has lost its stages is seen: the light part then runs no ratchet, tools' tests or crate check" "0 0 0" "$(grep -c '^ratchet$' "$X/calls-light") $(grep -c '^check-test$' "$X/calls-light") $(grep -c '^check --locked -p alpha --tests$' "$X/calls-light")"
check "and the whole no longer equals a run of everything" "no" "$([ "$(same_calls "$X/calls-all")" = "$( { same_calls "$X/calls-light"; same_calls "$X/calls-heavy"; } | sort)" ] && echo yes || echo no)"

}

# Segment L. Starts from: branch main as the prologue leaves it, with origin/main as pushed. CI's base for the tools' tests (branches, main's push event).
seg_L() {
# Failure: CI ran the tools' own tests on every run, 173 s of core whatever changed (run 43195226598), or skips them when what they test changed since CI's
# base, or when that base can't be worked out. The base: on main the commit the push came after, on a branch where it left origin/main. What they test is
# tools/ (the hooks too), .config/ and .github/, here and on CI alike.
git checkout -q main
git push -q origin main
ci_core() { : > "$CALLS"; env CI=true CHECK_PART=light "$@" tools/check.sh --full > "$X/ci.out" 2>&1; echo "$(grep -c '^check-test$' "$CALLS") $(grep -c '^ratchet-test$' "$CALLS")"; }
branch_ci() { ci_core GITHUB_REF_NAME="$(git rev-parse --abbrev-ref HEAD)" GITHUB_EVENT_NAME=push; }
git checkout -qb ci-crate
echo cc >> crates/alpha/src/lib.rs && git add . && git commit -qm ci-crate
check "on CI, a branch that changed no tool since origin/main skips the tools' tests" "0 0" "$(branch_ci)"
has "and says why" "the tools' tests are skipped: nothing under tools/, .config/ or .github/ changed since $(git merge-base origin/main HEAD | cut -c1-12)" "$(cat "$X/ci.out")"
ci_core CHECK_PART=heavy GITHUB_REF_NAME="$(git rev-parse --abbrev-ref HEAD)" GITHUB_EVENT_NAME=push > /dev/null
check "but heavy still runs the rest: the workspace's tests, and no gate, which is light's" "0 1" "$(grep -c '^clippy --workspace --all-targets' "$CALLS") $(grep -c -- '--no-tests=pass --workspace' "$CALLS")"
# Failure (2026-11-13): the ratchet's baseline counted as a tool, so every push that only locked a lower number in ran the tools' own tests on CI (183 to
# 267 s, eight pushes in one evening), and a branch that lowered one ran everything here. It is numbers the ratchet has already checked, first.
git checkout -q main; git checkout -qb ci-baseline
mkdir -p tools/ratchet && echo "file crates/alpha/src/lib.rs 1" >> tools/ratchet/baseline.txt && git add . && git commit -qm "ci baseline"
echo cc >> crates/alpha/src/lib.rs && git add . && git commit -qm "ci crate after the baseline"
check "on CI, a branch that changed only the ratchet's baseline among the tools skips the tools' tests" "0 0" "$(branch_ci)"
check "and here its check is still by what changed, not everything" "no" "$(sel_full 2>&1 | grep -q 'everything runs' && echo yes || echo no)"
# Which of the tools' tests a changed file needs: the hook is only in check-test.sh's repository, so only that one runs for it; what no rule maps runs both.
for changed in tools/hooks/pre-push .config/nextest.toml .github/workflows/ci.yml; do
  case "$changed" in tools/hooks/*) wanted="1 0" ;; *) wanted="1 1" ;; esac
  git checkout -q main; git checkout -qb "ci-$(basename "$changed")"
  mkdir -p "$(dirname "$changed")" && echo "# $changed" >> "$changed" && git add . && git commit -qm "ci $changed"
  echo cc >> crates/alpha/src/lib.rs && git add . && git commit -qm "ci crate after $changed"
  check "on CI, a branch that changed $changed runs what it needs, whatever came after" "$wanted" "$(branch_ci)"
  has "naming it" "the tools' tests run: $changed changed since" "$(cat "$X/ci.out")"
done
check "and here, off CI, a branch that changed .github/ runs them too, by the same rule" "1 1" "$(: > "$CALLS"; sel_full > /dev/null; echo "$(grep -c '^check-test$' "$CALLS") $(grep -c '^ratchet-test$' "$CALLS")")"
# Failure (2026-11-13): a change to one tool ran the tests of all three (254 to 309 s on CI, of which check-test.sh was nearly all). A file maps to the test of its
# own tool, and one that maps to none runs all three. The table is checked directly, and through the check on two files whose test is in this repository.
tests_for() { (. tools/check-scope.sh; tool_tests_for "$1"; echo "$tool_tests"); }
check "a change to the ratchet needs the ratchet's test alone" "ratchet ratchet" "$(tests_for tools/ratchet.sh) $(tests_for tools/ratchet/ratchet.py)"
check "and to its test, the same" "ratchet" "$(tests_for tools/ratchet-test.sh)"
check "target-hygiene's is its own" "hygiene hygiene" "$(tests_for tools/target-hygiene.sh) $(tests_for tools/target-hygiene-test.sh)"
check "check.sh and what its test copies into its repository need check-test.sh" "check check check check check check check" "$(for f in tools/check.sh tools/check-scope.sh tools/check-times.sh tools/check-rerun.sh tools/check-like-ci.sh tools/push-main.sh tools/sysguard/heavy.sh; do tests_for $f; done | tr '\n' ' ' | sed 's/ $//')"
check "and so does its own test" "check" "$(tests_for tools/check-test.sh)"
check "a file no rule maps runs all three" "ratchet hygiene check" "$(tests_for tools/dev-build.sh)"
check "and so does .config/ and .github/" "ratchet hygiene check ratchet hygiene check" "$(tests_for .config/nextest.toml) $(tests_for .github/workflows/ci.yml)"
# Failure: a change to the release scripts or to release-zip.sh, which calls them, runs no test of theirs, and a broken notes or bump script is met at the tag.
check "the release scripts and release-zip.sh need the release test alone" "release release release release" "$(for f in tools/release/notes.sh tools/release/bump.sh tools/release/release-test.sh app/release-zip.sh; do tests_for $f; done | tr '\n' ' ' | sed 's/ $//')"
git checkout -q main; git checkout -qb ci-scope-tool
echo "# x" >> tools/ratchet.sh; git add . && git commit -qm "ci ratchet only"
echo cc >> crates/alpha/src/lib.rs && git add . && git commit -qm "ci crate"
check "on CI, a change to the ratchet alone runs its test and not check-test.sh" "0 1" "$(branch_ci)"
echo "# x" >> tools/check-scope.sh; git add . && git commit -qm "ci scope"
check "and with check-scope.sh changed too, both" "1 1" "$(branch_ci)"
has "each test says its seconds" "check: tools/ratchet-test.sh took" "$(cat "$X/ci.out")"
git checkout -q ci-crate
git update-ref -d refs/remotes/origin/main
check "a branch with no origin/main to compare with runs them" "1 1" "$(branch_ci)"
has "saying why" "CI's base couldn't be worked out" "$(cat "$X/ci.out")"
git fetch -q origin
# main: what came since the push before, which the event names.
git checkout -q main
before=$(git rev-parse HEAD)
echo cm >> crates/alpha/src/lib.rs && git add . && git commit -qm ci-main-crate
event() { printf '{"before":"%s"}\n' "$1" > "$X/event.json"; echo "$X/event.json"; }
on_main() { ci_core GITHUB_REF_NAME=main GITHUB_EVENT_NAME=push GITHUB_EVENT_PATH="$(event "$1")"; }
check "on main, a push with no tool changed since the one before skips them" "0 0" "$(on_main "$before")"
echo "# t" >> tools/note.txt && git add . && git commit -qm ci-main-tools
echo cm >> crates/alpha/src/lib.rs && git add . && git commit -qm ci-main-crate-2
check "a push with a tool changed in any of its commits runs them" "1 1" "$(on_main "$before")"
check "a push with only the last commit after the tools' change skips them" "0 0" "$(on_main "$(git rev-parse HEAD~1)")"
check "a first push (before is all zeros) runs them" "1 1" "$(on_main 0000000000000000000000000000000000000000)"
check "a before that isn't a commit here runs them" "1 1" "$(on_main 1234567890123456789012345678901234567890)"
check "a before that isn't in HEAD's history runs them" "1 1" "$(on_main "$(git rev-parse ci-crate)")"
check "an event that isn't a push runs them" "1 1" "$(ci_core GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF_NAME=main GITHUB_EVENT_PATH="$(event "$before")")"
check "an event file that isn't JSON runs them" "1 1" "$(echo 'not json' > "$X/bad.json"; ci_core GITHUB_REF_NAME=main GITHUB_EVENT_NAME=push GITHUB_EVENT_PATH="$X/bad.json")"
check "and CHECK_BASE still decides when it's given" "0 0" "$(ci_core CHECK_BASE=HEAD GITHUB_REF_NAME=main GITHUB_EVENT_NAME=workflow_dispatch)"

}

# Segment M. Starts from: branch main as the prologue leaves it. The slow stage's seed, and a failed test's reruns and evidence (R0.7b, R0.7c).
seg_M() {
# Failure (PLAN R0.7b): the slow stage's seed can't be given, so an order of arrivals it found can't be replayed; or a seed is drawn when none was asked.
commit_code slow-seed
rm -f "$CALLS.slow"
out=$(CHECK_SLOW_SEED=4242 full --why "seed"); rc=$?
has "a seed asked for goes to the slow stage as the profile's jitter" "ci,jitter=4242 nextest run" "$(cat "$CALLS.slow")"
has "and is said" "check: slow: RECTO_QA_SLOW=ci,jitter=4242" "$out"
check "a seed that isn't a number is refused" "2" "$(CHECK_SLOW_SEED=x full --why "bad seed" > /dev/null; echo $?)"
rm -f "$CALLS.slow"
# Failure (PLAN R0.7c): a failed test on CI says only that it failed, and its rate is learned by rerunning the job by hand; or a failed app tier hides the
# registrations stage after it, whose result is evidence about leaks; or the reruns turn a failure into a pass, or run here when nobody asked.
git checkout -q main
git checkout -qb rerun-cases
commit_code rerun-base
: > "$CALLS"; rm -f "$CALLS.reruns"
out=$(STUB_JUNIT_FAIL="binary(=app)" full --why "rerun: local"); rc=$?
check "a failed app tier still fails the run" "1" "$([ "$rc" -ne 0 ] && echo 1 || echo 0)"
check "and the ledger names the stage that failed, not the one after" "fail:app-tests" "$(last_ledger_field 4)"
check "the registrations stage runs after a failed app tier" "1" "$(grep -c -- 'binary(=registrations)' "$CALLS")"
check "the slow stage doesn't, as it's the same tests late" "0" "$(grep -c -- 'binary(=app) | binary(=restore)) & (test(=' "$CALLS")"
check "here, nothing is run again unless asked" "0" "$(grep -c 'binary_id(=' "$CALLS")"
has "the failure says where its evidence is" "evidence of 1 failed test run(s), one folder each, in $PWD/target/recto-evidence" "$out"
has "with the command that runs it again" "run it again here as it ran: tools/check.sh --like-ci 'binary_id(=recto-cli::app) & test(=flaky_one)' --jobs 4" "$out"
: > "$CALLS"; rm -f "$CALLS.reruns"
commit_code rerun-asked
out=$(CHECK_RERUN=4 STUB_RERUN_FAILS=1 STUB_JUNIT_FAIL="binary(=app)" full --why "rerun: asked"); rc=$?
check "asked, the failed test alone runs again that many times" "4" "$(grep -c 'binary_id(=recto-cli::app) & test(=flaky_one)' "$CALLS")"
check "and only it: the test that passed isn't named" "0" "$(grep 'binary_id(=' "$CALLS" | grep -c steady_one)"
check "with the stage's arguments but its own filter" "4" "$(grep 'binary_id(=' "$CALLS" | grep -c -- '--workspace -j 4 -E')"
has "the table gives the rate, counting the first run" "recto-cli::app flaky_one" "$out"
has "as N of M" "failed 2 of 5" "$(printf '%s' "$out" | tr -s ' ')"
check "and the run still fails" "1" "$([ "$rc" -ne 0 ] && echo 1 || echo 0)"
check "each round keeps its own evidence, and the first run's is there too" "yes yes yes" "$([ -f target/recto-evidence/app-tests/recto-cli--app--flaky_one/rerun.txt ] && echo yes) $([ -f target/recto-evidence/app-tests-rerun-1/recto-cli--app--flaky_one/rerun.txt ] && echo yes) $([ -f target/recto-evidence/app-tests-reruns.txt ] && echo yes)"
: > "$CALLS"; rm -f "$CALLS.reruns"
commit_code rerun-budget
out=$(CHECK_RERUN_SECONDS=0 CHECK_RERUN=4 STUB_JUNIT_FAIL="binary(=app)" full --why "rerun: budget"); rc=$?
check "the reruns stop at their time bound" "0" "$(grep -c 'binary_id(=' "$CALLS")"
has "and say so" "reruns stopped after 0 of 4 rounds" "$out"
has "the table then counts the first run only" "failed 1 of 1" "$(printf '%s' "$out" | tr -s ' ')"
check "and what the last run left is gone: no round's evidence from the run before" "no" "$([ -d target/recto-evidence/app-tests-rerun-1 ] && echo yes || echo no)"
: > "$CALLS"; rm -f "$CALLS.reruns"
commit_code rerun-ci
STUB_RERUN_FAILS=9 STUB_JUNIT_FAIL="--test app" CI=true CHECK_PART=lifecycle tools/check.sh --full > "$X/ci.out" 2>&1; rc=$?
check "on CI a failed test runs again 4 times without being asked" "4" "$(grep -c 'binary_id(=' "$CALLS")"
has "failing every time, it says so" "failed 5 of 5" "$(tr -s ' ' < "$X/ci.out")"
check "and in the lifecycle part the registrations stage still runs" "1" "$(grep -c -- '--test registrations' "$CALLS")"
check "and the part fails" "1" "$([ "$rc" -ne 0 ] && echo 1 || echo 0)"
mkdir -p "$X/given"; echo keep > "$X/given/mine"
: > "$CALLS"
commit_code rerun-given
RECTO_EVIDENCE="$X/given" STUB_JUNIT_FAIL="--test app" CI=true CHECK_RERUN=0 CHECK_PART=window tools/check.sh --full > "$X/ci.out" 2>&1
check "a root given in RECTO_EVIDENCE (CI's) is never emptied, and gets the evidence" "keep yes" "$(cat "$X/given/mine") $([ -f "$X/given/app-tests/recto-cli--app--flaky_one/rerun.txt" ] && echo yes)"
check "the reruns' junit helpers find the failed test" "recto-cli::app	flaky_one" "$(printf '<testcase name="a" classname="x"/>\n<testcase name="flaky_one" classname="recto-cli::app" time="1">\n<failure type="t">b</failure>\n</testcase>\n<testcase name="c" classname="x">\n</testcase>\n' > "$X/j.xml"; . tools/check-rerun.sh; junit_failed "$X/j.xml")"
check "and take a stage's filter off its arguments, keeping the rest" "--locked -p recto-cli -j 4" "$(. tools/check-rerun.sh; args_without_filter --locked -p recto-cli -j 4 -E 'test(x)' --no-tests=pass | tr '\0' ' ' | sed 's/ $//')"
# Failure (2026-11-26): the next run empties the evidence, so running a failed test again destroys the evidence of the failure it is meant to explain.
EV=target/recto-evidence
rm -rf "$EV" "$EV.previous"; mkdir -p "$EV/stage"; echo first > "$EV/stage/one"
commit_code evidence-kept-1
full --why "evidence 1" > /dev/null
check "a run with old evidence keeps it under .previous" "first" "$(cat "$EV.previous/stage/one" 2>/dev/null)"
check "and starts empty itself" "no" "$([ -e "$EV/stage/one" ] && echo yes || echo no)"
mkdir -p "$EV/stage"; echo second > "$EV/stage/two"
commit_code evidence-kept-2
full --why "evidence 2" > /dev/null
check "a second run replaces .previous: one generation only" "second no" "$(cat "$EV.previous/stage/two" 2>/dev/null) $([ -e "$EV.previous/stage/one" ] && echo yes || echo no)"
rm -rf "$EV.previous"; rm -rf "$EV"; mkdir -p "$EV"
commit_code evidence-kept-3
full --why "evidence 3" > /dev/null
check "an empty folder makes no .previous" "no" "$([ -e "$EV.previous" ] && echo yes || echo no)"

}

# Segment N1. Starts from: branch main, pushed (this segment pushes and reads origin/main itself). main's CI read through gh, and the stamp.
seg_N1() {
# Failure (PLAN R0.7e): main's CI is red and nothing says so, so the next merge is checked, stamped and pushed over it (four times by 2026-11-12); or a
# red marked known never ends; or gh missing, signed out or offline hangs the check or stops the stamp; or a branch's check asks GitHub at all.
git checkout -q main
git push -q origin main
pushed=$(git rev-parse origin/main)
red=$(run_of failure 7 "$pushed")
commit_code after-red
out=$(STUB_GH_RUNS=$red full --why "red main"); rc=$?
check "on main, a pass while the last pushed commit's CI is red isn't stamped" "4 no" "$rc $(grep -qx "$(git rev-parse HEAD)" "$CHECKED" && echo yes || echo no)"
has "and says why, with the run" "not stamped for the push guard: main's CI is red on $(printf '%s' "$pushed" | cut -c1-12) (https://ci/7)" "$out"
check "the pass is still remembered" "pass" "$(last_ledger_field 4)"
check "so the push guard refuses it" "no" "$(hook_accepts)"
: > "$CALLS"
out=$(STUB_GH_RUNS=$red full); rc=$?
check "the same code again runs nothing and still doesn't stamp" "4 0 no" "$rc $(ran) $(grep -qx "$(git rev-parse HEAD)" "$CHECKED" && echo yes || echo no)"
check "a known red can't be marked past a week" "2" "$(tools/push-main.sh --known "$pushed" --until "$(date -j -v+8d '+%Y-%m-%d')" --why "x" > /dev/null 2>&1; echo $?)"
check "nor for a day gone" "2" "$(tools/push-main.sh --known "$pushed" --until "$(date -j -v-1d '+%Y-%m-%d')" --why "x" > /dev/null 2>&1; echo $?)"
check "nor without saying what is known" "2" "$(tools/push-main.sh --known "$pushed" --until "$(date -j -v+2d '+%Y-%m-%d')" > /dev/null 2>&1; echo $?)"
tools/push-main.sh --known "$(printf '%s' "$pushed" | cut -c1-12)" --until "$(date -j -v+2d '+%Y-%m-%d')" --why "the contents pane, tracked in PLAN" > /dev/null
out=$(STUB_GH_RUNS=$red full); rc=$?
check "marked known with a date, it stamps" "0 yes" "$rc $(grep -qx "$(git rev-parse HEAD)" "$CHECKED" && echo yes || echo no)"
has "and says it's red and known" "marked known until $(date -j -v+2d '+%Y-%m-%d'): the contents pane, tracked in PLAN" "$out"
printf '%s\t%s\t%s\t%s\n' "$pushed" "$(date -j -v-1d '+%Y-%m-%d')" "old" "x" > .git/recto-ci-known
commit_code after-known
out=$(STUB_GH_RUNS=$red full --why "due mark"); rc=$?
check "a mark past its date doesn't count" "4" "$rc"
rm -f .git/recto-ci-known
commit_code after-green
out=$(STUB_GH_RUNS="$(run_of success 8 "$pushed")" full --why "green main"); rc=$?
check "green, it stamps" "0 yes" "$rc $(grep -qx "$(git rev-parse HEAD)" "$CHECKED" && echo yes || echo no)"
has "and says so" "main's CI is green on" "$out"
commit_code after-running
out=$(STUB_GH_RUNS="$(run_of "" 9 "$pushed" in_progress)" full --why "running main"); rc=$?
check "still running, it stamps, and says so" "0 yes" "$rc $(printf '%s' "$out" | grep -q "still running on" && echo yes)"
commit_code after-other
out=$(STUB_GH_RUNS="$(run_of failure 10 1234567890123456789012345678901234567890)" full --why "unrelated red"); rc=$?
check "a red run of a commit that isn't in main's history doesn't count" "0" "$rc"
commit_code after-cancelled
out=$(STUB_GH_RUNS="[{\"conclusion\":\"cancelled\",\"databaseId\":11,\"headBranch\":\"main\",\"headSha\":\"$pushed\",\"status\":\"completed\",\"url\":\"u\"},$(run_of failure 12 "$pushed" | tr -d '[]')]" full --why "cancelled then red"); rc=$?
check "a cancelled run is passed over for the one before it" "4" "$rc"
commit_code no-gh
out=$(PUSH_MAIN_GH=/nonexistent/gh full --why "no gh"); rc=$?
check "with no gh it stamps" "0 yes" "$rc $(grep -qx "$(git rev-parse HEAD)" "$CHECKED" && echo yes || echo no)"
has "with a plain warning" "check: warning: gh isn't installed, so main's CI can't be read." "$out"
commit_code gh-hangs
began=$(date +%s)
out=$(STUB_GH_HANG=1 PUSH_MAIN_GH_TIMEOUT=1 full --why "gh hangs"); rc=$?
check "a gh that never answers costs its bound, not a hang" "0 yes" "$rc $([ $(($(date +%s) - began)) -lt 20 ] && echo yes)"
has "and says so" "gh didn't answer within 1 s" "$out"
commit_code gh-fails
out=$(STUB_GH_FAIL=1 full --why "gh fails"); rc=$?
check "a gh that fails (signed out) warns and stamps" "0" "$rc"
has "saying so" "signed out, offline, or no access" "$out"
git checkout -qb not-main
commit_code branch-change
rm -f "$CALLS.gh"
STUB_GH_RUNS=$red sel_full > /dev/null
check "a branch's check never asks GitHub" "no" "$([ -s "$CALLS.gh" ] && echo yes || echo no)"
}

# Segment N2. Starts from: branch main, pushed (this segment pushes and reads origin/main itself). The CI watcher (tools/push-main.sh --watch), its time budget and runs that never ran.
seg_N2() {
  git push -q origin main
  pushed=$(git rev-parse origin/main)
# The watcher: the pushed commit's run to its end, the result, and on a failure the jobs, the tests, their rates and the artifacts.
out=$(STUB_GH_RUNS="$(run_of failure 13 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "a red watch ends with 1" "1" "$rc"
has "naming the run" "CI is RED on main $(printf '%s' "$pushed" | cut -c1-12) (failure): https://ci/13" "$out"
has "the failed job" "  check (lifecycle)" "$out"
has "the failed test, without the log's colours" "check (lifecycle): FAIL recto-cli::registrations no_copy" "$out"
has "its rate" "failed 3 of 5" "$out"
has "and where its evidence is" "check-logs-lifecycle-1 (4 KiB): gh run download 13 -n check-logs-lifecycle-1" "$out"
check "and keeps the result" "failure" "$(tail -1 .git/recto-ci-main | cut -f4)"
out=$(STUB_GH_RUNS="$(run_of success 14 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "a green watch ends with 0 and says so" "0 yes" "$rc $(printf '%s' "$out" | grep -q "CI is green on main" && echo yes)"
# Failure (owner, 2026-11-12: "Add a rule so the ci doesnt regress in the future"): CI's check went from about 14 minutes to 18 to 33 in a day and
# nothing said so. A green run's time is kept and said against the budget; the median of the last five decides, so one slow runner isn't an alarm.
rm -f .git/recto-ci-times
out=$(STUB_GH_CHECK_SECS=600 STUB_GH_RUNS="$(run_of success 141 "$pushed")" PUSH_MAIN_POLL=0 PUSH_MAIN_CI_BUDGET=900 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
has "a green run's check time is said against the budget" "CI's longest job, check, took 10 min 0 s; the median of the last 1 green runs is 10 min 0 s, and the budget is 15 min 0 s." "$out"
check "under it, nothing more is said, and the time is kept" "no 600" "$(printf '%s' "$out" | grep -q "TIME BUDGET" && echo yes || echo no) $(tail -1 .git/recto-ci-times | cut -f4)"
out=$(STUB_GH_CHECK_SECS=2000 STUB_GH_RUNS="$(run_of success 142 "$pushed")" PUSH_MAIN_POLL=0 PUSH_MAIN_CI_BUDGET=900 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "one slow run among fast ones isn't over the budget, and never fails the watch" "0 no" "$rc $(printf '%s' "$out" | grep -q "TIME BUDGET" && echo yes || echo no)"
out=$(STUB_GH_CHECK_SECS=1000 STUB_GH_RUNS="$(run_of success 143 "$pushed")" PUSH_MAIN_POLL=0 PUSH_MAIN_CI_BUDGET=900 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
has "a median over the budget is a stern warning, with by how much" "WARNING: CI IS OVER ITS TIME BUDGET" "$out"
has "saying it is the reader's to act on" "not someone else's job" "$out"
has "the numbers" "a median of 16 min 40 s over its last 3 green runs. The budget is 15 min 0 s: over by 1 min 40 s." "$out"
has "what the coordinator does next" "bringing CI back under its budget is the next task" "$out"
asked=$(grep -c fromdate "$CALLS.gh" 2>/dev/null || true)
out=$(PUSH_MAIN_CI_BUDGET=900 tools/check.sh --quick 2>&1)
has "and every check ends with it while it lasts, on a branch too" "WARNING: CI IS OVER ITS TIME BUDGET" "$(printf '%s' "$out" | tail -12)"
check "asking GitHub nothing for it" "$asked" "$(grep -c fromdate "$CALLS.gh" 2>/dev/null || true)"
check "within the budget a check says nothing of it" "no" "$(tools/check.sh --quick 2>&1 | grep -q "TIME BUDGET" && echo yes || echo no)"
check "and the watch is still green" "0" "$rc"
out=$(STUB_GH_RUNS="$(run_of success 14 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1)
check "a time gh can't give is neither said nor kept" "no 3" "$(printf '%s' "$out" | grep -q "CI's longest job" && echo yes || echo no) $(wc -l < .git/recto-ci-times | tr -d ' ')"
# Failure (2026-11-15): CI became two jobs, check and light, in parallel. The budget read only `check`, so a light job that took longer, or failed, or never ran,
# said nothing. The wall a person waits is the longest of them; the run is green only when both are; a run of the one-job layout still reads right.
lj() { printf "$1" | tools/push-main.sh --longest-job "$2" 2>&1; echo "rc=$?"; }
check "the longest job is the wall: check" "900	check
rc=0" "$(lj 'check\tsuccess\t900\nlight\tsuccess\t300\n' 1)"
check "the longest job is the wall: light, when it is longer" "400	light
rc=0" "$(lj 'check\tsuccess\t300\nlight\tsuccess\t400\n' 1)"
check "a tie is the check job's" "300	check
rc=0" "$(lj 'light\tsuccess\t300\ncheck\tsuccess\t300\n' 1)"
check "the sandbox's jobs are not in it, however long" "300	check
rc=0" "$(lj 'sandbox (macos-15)\tsuccess\t9000\ncheck\tsuccess\t300\nlight\tsuccess\t100\n' 1)"
check "a failed light job is not green, whatever the check took" "rc=1" "$(lj 'check\tsuccess\t300\nlight\tfailure\t100\n' 1)"
check "nor one that was cancelled (no runner)" "rc=1" "$(lj 'check\tsuccess\t300\nlight\tcancelled\t0\n' 1)"
check "a missing light job is not green when the run is meant to have it" "rc=1" "$(lj 'check\tsuccess\t300\n' 1)"
check "a failed or missing check job is not green" "rc=1 rc=1" "$(lj 'check\tfailure\t300\nlight\tsuccess\t100\n' 1 | tr '\n' ' ' | sed 's/ $//') $(lj 'light\tsuccess\t100\n' 1 | tr '\n' ' ' | sed 's/ $//')"
check "a run of the one-job layout still reads right" "300	check
rc=0" "$(lj 'check\tsuccess\t300\nsandbox (macos-15)\tsuccess\t900\n' 0)"
check "and a light job that is there is held even when the run isn't meant to have it" "rc=1" "$(lj 'check\tsuccess\t300\nlight\tfailure\t100\n' 0)"
# Through the watch, with the workflow as the commit has it: the light job being longer is what is kept, with its name; a failed one keeps nothing.
rm -f .git/recto-ci-times
out=$(STUB_GH_CHECK_SECS=600 STUB_GH_LIGHT=success:700 STUB_GH_RUNS="$(run_of success 241 "$pushed")" PUSH_MAIN_WORKFLOW_FILE="$SOURCE/.github/workflows/ci.yml" PUSH_MAIN_POLL=0 PUSH_MAIN_CI_BUDGET=900 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
has "the watch says which job was the wall" "CI's longest job, light, took 11 min 40 s" "$out"
check "and keeps its seconds and its name" "700 light" "$(tail -1 .git/recto-ci-times | cut -f4,5 | tr '\t' ' ')"
out=$(STUB_GH_CHECK_SECS=600 STUB_GH_LIGHT=failure:700 STUB_GH_RUNS="$(run_of success 242 "$pushed")" PUSH_MAIN_WORKFLOW_FILE="$SOURCE/.github/workflows/ci.yml" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
has "a run whose light job isn't green keeps no time, and says so" "no time kept for 242" "$out"
check "and the file has only the first" "1" "$(wc -l < .git/recto-ci-times | tr -d ' ')"
out=$(STUB_GH_LIGHT=none STUB_GH_CHECK_SECS=600 STUB_GH_RUNS="$(run_of success 243 "$pushed")" PUSH_MAIN_WORKFLOW_FILE="$SOURCE/.github/workflows/ci.yml" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1)
has "a run with no light job, where its commit's workflow has one, keeps no time" "no time kept for 243" "$out"
printf 'jobs:\n  check:\n    runs-on: x\n' > "$X/ci-one-job.yml"
out=$(PUSH_MAIN_WORKFLOW_FILE="$X/ci-one-job.yml" STUB_GH_LIGHT=none STUB_GH_CHECK_SECS=600 STUB_GH_RUNS="$(run_of success 244 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1)
has "and with a workflow of the one job, the check's time is the wall" "CI's longest job, check, took 10 min 0 s" "$out"
check "lines kept before the split (four fields) and after (five) are read together by the median" "a median of 10 min 0 s" "$(printf 'd\ts\t1\t500\nd\ts\t2\t600\td\nd\ts\t3\t700\tlight\n' | sed 's/\td$//' > .git/recto-ci-times; PUSH_MAIN_CI_BUDGET=100 tools/push-main.sh --budget 2>&1 | grep -o 'a median of 10 min 0 s')"
# A light job that never got a runner is the run never having run, not red: nothing of the code was shown.
out=$(STUB_GH_JOBS='check\tsuccess\t15\t0\t1\nlight\tcancelled\t0\t0\t2\n' STUB_GH_RUNS="$(run_of failure 245 "$pushed")" STUB_GH_RUNS_AFTER="$(run_of success 245 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1)
has "a light job that never got a runner is reported as never run, not red" "CI NEVER RAN on main" "$out"
has "naming the job" "light (cancelled, 0 steps" "$out"
out=$(STUB_GH_JOBS='check\tsuccess\t15\t0\t1\nlight\tfailure\t9\t1\t2\n' STUB_GH_RUNS="$(run_of failure 246 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "while one whose light job ran a step that failed is red" "1" "$rc"
rm -f .git/recto-ci-times .git/recto-ci-main "$CALLS.gh-rerun"
rm -f .git/recto-ci-times
out=$(STUB_GH_RUNS="$(run_of "" 15 "$pushed" in_progress)" PUSH_MAIN_POLL=0 PUSH_MAIN_LIMIT=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "a watch that runs out of time ends with 3 and says how to look again" "3 yes" "$rc $(printf '%s' "$out" | grep -q "tools/push-main.sh --watch" && echo yes)"
out=$(PUSH_MAIN_GH=/nonexistent/gh tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "a watch with no gh says so at once" "2 yes" "$rc $(printf '%s' "$out" | grep -q "gh isn't installed" && echo yes)"
# Failure (coordinator, 2026-11-12, run 43248252599): a run whose macOS jobs never got a runner, cancelled after 15 minutes, ends as `failure` with no test
# run, and was read as red; or as green. It never ran: neither, said plainly, run again once, and the push guard isn't held by it.
never_jobs='check (window)\tcancelled\t0\t0\t3\ncheck (core)\tcancelled\t0\t0\t4\ncheck (lifecycle)\tcancelled\t0\t0\t5\nsandbox (macos-15)\tsuccess\t17\t0\t6\n'
rm -f "$CALLS.gh-rerun"
out=$(STUB_GH_JOBS=$never_jobs STUB_GH_RUNS="$(run_of failure 16 "$pushed")" STUB_GH_RUNS_AFTER="$(run_of success 16 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
has "a run that never ran is said to have never run" "CI NEVER RAN on main $(printf '%s' "$pushed" | cut -c1-12) (failure, but no test ran): https://ci/16" "$out"
has "with each job and GitHub's annotation" "check (window) (cancelled, 0 steps: The job was not acquired by Runner of type hosted even after multiple attempts)" "$out"
check "it's run again once, and the watch follows it to its end" "0 yes yes" "$rc $([ -f "$CALLS.gh-rerun" ] && echo yes) $(printf '%s' "$out" | grep -q "CI is green on main" && echo yes)"
check "and it's never kept as a failure" "no" "$(grep -q $'\t16\tfailure\t' .git/recto-ci-main && echo yes || echo no)"
rm -f "$CALLS.gh-rerun"
out=$(STUB_GH_JOBS=$never_jobs STUB_GH_RUNS="$(run_of failure 17 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "never running twice ends the watch with 2 and says how to go on" "2 yes" "$rc $(printf '%s' "$out" | grep -q "gh run rerun 17 --failed" && echo yes)"
rm -f "$CALLS.gh-rerun"
out=$(PUSH_MAIN_RERUN=0 STUB_GH_JOBS=$never_jobs STUB_GH_RUNS="$(run_of failure 18 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "with PUSH_MAIN_RERUN=0 it only offers the rerun" "2 no" "$rc $([ -f "$CALLS.gh-rerun" ] && echo yes || echo no)"
out=$(STUB_GH_JOBS='check (lifecycle)\tfailure\t15\t1\t2\n' STUB_GH_RUNS="$(run_of failure 19 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "a run where a part ran and failed is red, not rerun" "1 no" "$rc $([ -f "$CALLS.gh-rerun" ] && echo yes || echo no)"
out=$(STUB_GH_JOBS='check (lifecycle)\tfailure\t9\t1\t2\n' STUB_GH_RUNS="$(run_of timed_out 20 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1); rc=$?
check "and so is one whose part was cut off mid-step (a hang to the job's limit)" "1" "$rc"
# Failure (coordinator, 2026-11-12): a run cancelled by a newer push was reported as "CI is RED (cancelled)" and kept as a result, though nothing
# failed; the verdict was the newer run's, which nobody was then watching. It's superseded, and the watch goes on to the newer run and ends as it ends.
git checkout -q main
older=$(git rev-parse HEAD)
commit_code superseding
newer=$(git rev-parse HEAD)
both="[$(run_of success 22 "$newer" | sed -E 's/^\[//; s/\]$//'),$(run_of cancelled 21 "$older" | sed -E 's/^\[//; s/\]$//')]"
out=$(STUB_GH_RUNS=$both PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$older" 2>&1); rc=$?
has "a run cancelled by a newer push is superseded, with both commits" "CI on main $(printf '%s' "$older" | cut -c1-12) was superseded: a newer push ($(printf '%s' "$newer" | cut -c1-12)) cancelled its run" "$out"
check "it's never called red, and the watch ends as the newer run does" "0 no yes" "$rc $(printf '%s' "$out" | grep -q "RED" && echo yes || echo no) $(printf '%s' "$out" | grep -q "CI is green on main $(printf '%s' "$newer" | cut -c1-12)" && echo yes)"
check "and is kept as superseded, not as a failure" "superseded" "$(grep "$older" .git/recto-ci-main | tail -1 | cut -f4)"
out=$(STUB_GH_RUNS="[$(run_of failure 22 "$newer" | sed -E 's/^\[//; s/\]$//'),$(run_of cancelled 21 "$older" | sed -E 's/^\[//; s/\]$//')]" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$older" 2>&1); rc=$?
check "a newer run that fails is the red one, by its own commit" "1 yes" "$rc $(printf '%s' "$out" | grep -q "CI is RED on main $(printf '%s' "$newer" | cut -c1-12)" && echo yes)"
out=$(STUB_GH_RUNS="$(run_of cancelled 21 "$older")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$older" 2>&1); rc=$?
check "a cancelled run with no newer one is still reported as it ended, never as superseded" "no" "$(printf '%s' "$out" | grep -q superseded && echo yes || echo no)"
commit_code after-never
out=$(STUB_GH_JOBS=$never_jobs STUB_GH_RUNS="$(run_of failure 21 "$pushed")" full --why "never ran"); rc=$?
check "on main, a run that never ran doesn't hold the stamp" "0 yes" "$rc $(grep -qx "$(git rev-parse HEAD)" "$CHECKED" && echo yes || echo no)"
has "and the check says it's neither red nor green" "main's CI never ran on $(printf '%s' "$pushed" | cut -c1-12) (https://ci/21): no part got a runner or ran a step, so it's neither red nor green" "$out"
commit_code after-real-red
out=$(STUB_GH_RUNS="$(run_of failure 22 "$pushed")" full --why "real red"); rc=$?
check "while a run whose part failed still does" "4" "$rc"

}

# Segment N3. Starts from: branch main, pushed (this segment pushes and reads origin/main itself). What the CI watcher sees and says about a push (2026-11-13):
# a queued run, a range of code with documents on top, no run at all, a run that never got a runner, two watchers of one run.
seg_N3() {
git checkout -q main
git push -q origin main
export PUSH_MAIN_WORKFLOW_FILE="$SOURCE/.github/workflows/ci.yml"
mkdir -p docs "$X/seq" "$X/fake"
push_code_and_docs() { commit_code "$1"; echo "$1" >> docs/notes.md; git add docs; git commit -qm "docs $1"; git push -q origin main; pushed=$(git rev-parse origin/main); short=$(printf '%s' "$pushed" | cut -c1-12); }
W() { PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" 2>&1; }

# Failure (2026-11-13, a push of 91 files): the last commit was a plan update, so the watcher said "it changed only documents, which CI skips" and gave up at
# 3 min, while the run waited for a runner. GitHub decides over the whole pushed range, and a queued run is a run.
push_code_and_docs one
out=$(STUB_GH_RUNS="[]" PUSH_MAIN_NORUN=0 W); rc=$?
check "code with a documents commit on top is not documents only: no run at all is said as that, with the range's files" "2 yes yes" "$rc $(printf '%s' "$out" | grep -q 'no CI run at all for '"$short"' after 0 min, and the pushed range (2 files)' && echo yes) $(printf '%s' "$out" | grep -qi 'only documents, which CI\|is documents' && echo no || echo yes)"
rm -rf "$X/seq"; mkdir "$X/seq"; rm -f "$CALLS.seq" .git/recto-ci-times
run_of "" 31 "$pushed" queued > "$X/seq/1"; run_of "" 31 "$pushed" in_progress > "$X/seq/2"; run_of success 31 "$pushed" > "$X/seq/3"
out=$(STUB_GH_SEQ="$X/seq" STUB_GH_CHECK_SECS=600 W); rc=$?
check "a queued run is waited for through running to its result, and kept" "0 yes 3 600" "$rc $(printf '%s' "$out" | grep -q "CI is green on main $short" && echo yes) $(cat "$CALLS.seq") $(tail -1 .git/recto-ci-times | cut -f4)"
check "and the list it asks isn't filtered by branch or commit, which would leave a queued run out" "0" "$(grep 'run list' "$CALLS.gh" | grep -c -- '--branch\|--commit' || true)"

# Failure: documents only was guessed from the last commit. A range of documents alone is skipped, and says so with its count.
echo more >> docs/notes.md; git add docs; git commit -qm docs-only; git push -q origin main; pushed=$(git rev-parse origin/main)
out=$(STUB_GH_RUNS="[]" W); rc=$?
check "a range of documents only is skipped at once and says so" "0 yes" "$rc $(printf '%s' "$out" | grep -q 'everything pushed with it (1 files, .*) is documents, which CI.s workflow skips' && echo yes)"
check "even with a run, it is the run that is watched" "0 yes" "$(STUB_GH_RUNS="$(run_of success 32 "$pushed")" W > "$X/o"; echo $?) $(grep -q 'CI is green' "$X/o" && echo yes)"

# The ignore list is the workflow's, not a copy: what the script skips follows the workflow file.
want=$(grep 'paths-ignore' "$SOURCE/.github/workflows/ci.yml" | head -1 | grep -o "'[^']*'" | tr -d "'")
check "the script's ignore list is the workflow's paths-ignore" "$want" "$(tools/push-main.sh --ignored)"
mkdir -p tools; echo x >> tools/some-tool.sh; git add tools; git commit -qm tools-only; git push -q origin main; pushed=$(git rev-parse origin/main)
out=$(STUB_GH_RUNS="[]" PUSH_MAIN_NORUN=0 W); rc=$?
check "a range of tools is code to this workflow" "2" "$rc"
sed "s/paths-ignore: \[/paths-ignore: ['tools\/**', /" "$SOURCE/.github/workflows/ci.yml" > "$X/ci-other.yml"
out=$(PUSH_MAIN_WORKFLOW_FILE="$X/ci-other.yml" STUB_GH_RUNS="[]" PUSH_MAIN_NORUN=0 W); rc=$?
check "and ignored when the workflow says so" "0" "$rc"
out=$(PUSH_MAIN_WORKFLOW_FILE="$X/none.yml" STUB_GH_RUNS="[]" PUSH_MAIN_NORUN=0 W); rc=$?
check "a workflow the script can't read is never taken for documents only" "2" "$rc"

# Failure: a run that waits for a runner for the whole limit was reported as "hadn't finished", or kept as a result. It never got a runner: neither colour.
echo three >> crates/alpha/src/lib.rs; git add .; git commit -qm three; git push -q origin main; pushed=$(git rev-parse origin/main); short=$(printf '%s' "$pushed" | cut -c1-12)
before=$(wc -l < .git/recto-ci-main | tr -d ' ')/$(wc -l < .git/recto-ci-times | tr -d ' ')
out=$(STUB_GH_RUNS="$(run_of "" 33 "$pushed" queued)" PUSH_MAIN_LIMIT=0 W); rc=$?
check "a run still queued at the limit never got a runner (exit 3), says so, and keeps no result or time" "3 yes $before" "$rc $(printf '%s' "$out" | grep -q "CI for $short never got a runner: still queued" && echo yes) $(wc -l < .git/recto-ci-main | tr -d ' ')/$(wc -l < .git/recto-ci-times | tr -d ' ')"
out=$(STUB_GH_RUNS="$(run_of "" 33 "$pushed" in_progress)" PUSH_MAIN_LIMIT=0 W); rc=$?
check "one that was running is only unfinished" "3 no" "$rc $(printf '%s' "$out" | grep -q 'never got a runner' && echo yes || echo no)"

# Failure (2026-11-13): two watchers saw run 43431982955 go green and kept it twice, and the median was taken over the twice. A run is kept once; a
# repeat already in the file is read once.
rm -f .git/recto-ci-times
for n in 1 2 3 4 5 6; do PUSH_MAIN_WATCHER_FILE="$X/watcher-$n" STUB_GH_CHECK_SECS=600 STUB_GH_RUNS="$(run_of success 34 "$pushed")" PUSH_MAIN_POLL=0 tools/push-main.sh --watch "$pushed" > "$X/w$n.out" 2>&1 & done
wait
check "a green run six watchers saw at once is kept once" "1" "$(wc -l < .git/recto-ci-times | tr -d ' ')"
check "and every one of them said it was green" "6" "$(cat "$X"/w?.out | grep -c 'CI is green')"
check "and no lock is left" "no" "$([ -e .git/recto-ci-times.lock ] && echo yes || echo no)"
printf 'd\ts\t1\t100\nd\ts\t1\t100\nd\ts\t2\t2000\nd\ts\t3\t200\n' > .git/recto-ci-times
out=$(PUSH_MAIN_CI_BUDGET=150 tools/push-main.sh --budget 2>&1)
has "a repeated run in the file counts once in the median (200 s of 100, 2000, 200, not 100 of 100, 100, 200, 2000)" "a median of 3 min 20 s over its last 3 green runs" "$out"

# Failure: a push made while the last push's watcher was alive left two watchers reporting the same run. The newer says so; the older stops once the newer has
# taken its commit (or a later one) over, and a run is reported by one.
# A live push-main as the registry sees one: a process whose command has push-main in it (exec, so killing it leaves no child holding the output open).
printf '#!/usr/bin/env bash\nexec -a push-main-fake sleep 30\n' > "$X/fake/push-main-fake.sh"
bash "$X/fake/push-main-fake.sh" & fake=$!
WF="$X/watcher-live"
printf '%s %s\n' "$fake" "$pushed" > "$WF"
out=$(PUSH_MAIN_WATCHER_FILE="$WF" STUB_GH_RUNS="$(run_of success 35 "$pushed")" W)
has "a watch that starts beside a live one says so, in one line" "another watcher is running here (process $fake, on $short)" "$out"
check "and its own entry is gone when it ends" "gone" "$([ -f "$WF" ] && echo left || echo gone)"
rm -f "$WF"
sleep 0 & dead=$!; wait "$dead"; printf '%s %s\n' "$dead" "$pushed" > "$WF"
out=$(PUSH_MAIN_WATCHER_FILE="$WF" STUB_GH_RUNS="$(run_of success 36 "$pushed")" W)
check "beside a dead one it says nothing" "no" "$(printf '%s' "$out" | grep -q 'another watcher' && echo yes || echo no)"
rm -f "$WF"
# The older watcher: a queued run, a short limit (so a watcher that doesn't stop ends by it), and a newer watcher that takes over once the older is registered.
PUSH_MAIN_WATCHER_FILE="$WF" PUSH_MAIN_LIMIT=4 PUSH_MAIN_POLL=0.1 STUB_GH_RUNS="$(run_of "" 37 "$pushed" queued)" tools/push-main.sh --watch "$pushed" > "$X/older.out" 2>&1 & older=$!
for _ in $(seq 1 100); do [ -f "$WF" ] && break; sleep 0.05; done
git commit -q --allow-empty -m newer-push; newer_sha=$(git rev-parse HEAD)
printf '%s %s\n' "$fake" "$newer_sha" > "$WF"
wait "$older"; rc=$?
check "the older watcher stops at once, with 0, when a newer one has taken its commit over" "0 yes" "$rc $(grep -q "stopping the watch of $short: a newer watcher (process $fake" "$X/older.out" && echo yes)"
check "and reports no run" "no" "$(grep -q 'never got a runner\|hadn.t finished' "$X/older.out" && echo yes || echo no)"
kill "$fake" 2>/dev/null; wait "$fake" 2>/dev/null
rm -f "$WF"
}

# Segment O. Starts from: branch main as the prologue leaves it. --like-ci.
seg_O() {
# Failure (PLAN R0.7d): a CI-like run isn't CI's profile, concurrency or limits, holds the build to the limits too, runs the slow stage CI doesn't, counts
# as a pass for the push guard, or doesn't say what it can't give; or a test filter's rerun can't be repeated to give its rate here.
git checkout -q main
git checkout -qb like-ci-cases
commit_code like-ci-part
rm -f "$CALLS.policy" "$CALLS.slow" "$CALLS.solo" "$CALLS.heavy"; : > "$CALLS"
runs_before=$(runs_in_ledger); checked_before=$(wc -l < "$CHECKED" | tr -d ' ')
out=$(tools/check.sh --like-ci lifecycle 2>&1); rc=$?
check "a part like CI passes as the part does" "0" "$rc"
has "it says what it can't give" "a clean user" "$out"
has "and a clean Launch Services database" "clean Launch Services" "$out"
check "it runs the part's tests, held by the limits, with CI's profile" "1" "$(grep -c -- '^taskpolicy -c background cargo nextest run .*long_session -j 4 -E test(~life_test) profile=ci$' "$CALLS.policy")"
check "and builds them first without the limits (the app tests', the registrations')" "2 0" "$(grep -c -- '^nextest run --no-run' "$CALLS") $(grep -c -- '--no-run' "$CALLS.policy")"
# Failure (2026-11-26, PROCESS): a --like-ci run shared the build queue with other agents' jobs, so it measured the load and not CI's slower machine (the start's wait ran out under it).
check "its tests take the build queue to themselves (HEAVY_SOLO=1)" "1 0" "$(sort -u "$CALLS.solo" | grep -c '^solo=1$') $(grep -vc '^solo=1$' "$CALLS.solo")"
check "and only the job that runs them: every other queued command is queued as any other" "1 0" "$(grep -c '^solo=1 bash -c tests=' "$CALLS.heavy") $(grep -v 'bash -c tests=' "$CALLS.heavy" | grep -c '^solo=1')"
check "with no slow stage, as on CI" "no" "$([ -s "$CALLS.slow" ] && echo yes || echo no)"
check "and it's never a run, a pass or a stamp" "$runs_before $checked_before" "$(runs_in_ledger) $(wc -l < "$CHECKED" | tr -d ' ')"
check "an unknown option is refused" "2" "$(tools/check.sh --like-ci lifecycle --fast > /dev/null 2>&1; echo $?)"
commit_code like-ci-filter
rm -f "$CALLS.policy" "$CALLS.reruns" "$CALLS.heavy"; : > "$CALLS"
# This repository's app binaries are none; for this case, the real one's first.
echo "APP_BINARIES='app'" >> tools/check-scope.sh
out=$(STUB_LIST='recto-cli::app flaky_one' STUB_JUNIT_FAIL='binary_id(=recto-cli::app)' STUB_RERUN_FAILS=1 tools/check.sh --like-ci 'binary_id(=recto-cli::app) & test(=flaky_one)' --times 3 2>&1); rc=$?
check "a filter like CI, N times: the failure fails it" "1" "$([ "$rc" -ne 0 ] && echo 1 || echo 0)"
# Failure (review, 2026-11-26): all rounds in one solo job, so a `--times 20` of lifecycle-sized rounds held every slot for hours and starved every other agent.
check "each round is its own solo job (3 rounds, 3 jobs), and the listing and the app's build are queued as any other" "3 0" "$(grep -c '^solo=1 bash -c like_ci_round' "$CALLS.heavy") $(grep -v 'like_ci_round' "$CALLS.heavy" | grep -c '^solo=1')"
check "it builds the app for an app binary's test" "1" "$(grep -c '^app-build$' "$CALLS")"
check "and runs it that many times under the limits, 4 at once for the app's tests" "3" "$(grep -c -- '-j 4 -E binary_id(=recto-cli::app) & test(=flaky_one) profile=ci$' "$CALLS.policy")"
has "with its rate" "failed 1 of 3" "$(printf '%s' "$out" | tr -s ' ')"
has "and its evidence, with the line that runs it again" "evidence of 1 failed test run(s)" "$out"
# Failure (2026-11-18): an interrupted nextest round is treated as an ordinary failed test round, so Ctrl-C starts the remaining repetitions.
# Exercise the loop directly: no cargo, process limits, build or real app is needed to see whether another round starts.
for interrupted in 130 143; do
  : > "$X/interrupted-$interrupted.calls"
  out=$(
    . "$SOURCE/tools/check-like-ci.sh"
    nt() { echo run >> "$X/interrupted-$interrupted.calls"; return "$interrupted"; }
    like_ci_queue() { like_ci_round; }
    LIKE_TIMES=3 LIKE_APP=0 LIKE_JOBS=1 LIKE_TARGET='test(=interrupted)' CHECK_EVIDENCE_ROOT="$X/interrupted-$interrupted-evidence" like_ci_rounds
  ); rc=$?
  check "signal exit $interrupted stops repetitions immediately and preserves its code" "$interrupted 1" "$rc $(wc -l < "$X/interrupted-$interrupted.calls" | tr -d ' ')"
  has "signal exit $interrupted is described as interruption" "interrupted" "$out"
done
git checkout -q -- tools/check-scope.sh
commit_code like-ci-none
out=$(STUB_LIST='' tools/check.sh --like-ci 'test(=nothing_here)' 2>&1); rc=$?
check "a filter that matches nothing says so" "2 yes" "$rc $(printf '%s' "$out" | grep -q 'no test matches' && echo yes)"
rm -f "$CALLS.policy"; : > "$CALLS"
LIKE_CI_LIMITS='' STUB_LIST='alpha t1' tools/check.sh --like-ci 'test(=t1)' > /dev/null 2>&1
check "with the limits off (LIKE_CI_LIMITS=''), no taskpolicy, and 3 at once for a test that isn't the app's" "no 1" "$([ -s "$CALLS.policy" ] && echo yes || echo no) $(grep -c -- '--workspace -j 3 -E test(=t1)' "$CALLS")"
# Failure (2026-11-14): a worker read a slow-seam run like CI as the slow stage, though the clamp stretches each seam's sleep several times (a 40 ms sleep
# took 349 ms), and looked for a fault in a time-out that was the stretch. With RECTO_QA_SLOW set and the limits on, it says so before it runs; not without.
slow_said='each seam'"'"'s sleep is stretched several times its profile'
out=$(RECTO_QA_SLOW='worker=40' STUB_LIST='alpha t1' tools/check.sh --like-ci 'test(=t1)' 2>&1)
has "with the slow seams on, it says the clamp stretches them" "$slow_said" "$out"
check "and not with the limits off, or with no seam slow" "no no" "$(RECTO_QA_SLOW='worker=40' LIKE_CI_LIMITS='' STUB_LIST='alpha t1' tools/check.sh --like-ci 'test(=t1)' 2>&1 | grep -q "$slow_said" && echo yes || echo no) $(env -u RECTO_QA_SLOW STUB_LIST='alpha t1' tools/check.sh --like-ci 'test(=t1)' 2>&1 | grep -q "$slow_said" && echo yes || echo no)"

}

# Segments P1 to P5 (split so they run side by side, about 5 s each). Start from: branch main as the prologue leaves it. The app tier lock: one check at a time launches the app, machine-wide (2026-11-13: three full
# runs at once, load 139 on 10 cores, lifecycle tests failing from starvation). Each case makes its own branch from main and clears the lock before and after.
p_setup() {
LOCK="$(git rev-parse --git-common-dir)/recto-app-tier.lock"
export CHECK_APP_TIER_POLL=0.2 CHECK_APP_TIER_WAIT=5 # a rule broken fails in seconds, not after the 45-minute default
mkdir -p "$X/fake"
# A holder that looks like a live check: a process whose command has check.sh in it, with the lock owned by it.
printf '#!/usr/bin/env bash\nsleep "${1:-60}"\n' > "$X/fake/check.sh"
hold_live() { # seconds
  bash "$X/fake/check.sh" "$1" & HOLDER=$!
  rm -rf "$LOCK"; mkdir "$LOCK"; echo "$HOLDER $HOLDER $(date +%s) app-tests /other/tree" > "$LOCK/owner"
}
drop_holder() { kill "$HOLDER" 2>/dev/null; wait "$HOLDER" 2>/dev/null; rm -rf "$LOCK"; }
tfull() { CHECK_AGAIN=1 CHECK_ALL=1 tools/check.sh --full --why "app tier case" "$@" 2>&1; }
branch_with tier-cases
commit_code tier
}
seg_P1() {
p_setup

# Failure (2026-11-13): three checks' app tests ran at once and starved each other. Two checks in two worktrees of one repository: the second's app stage starts
# only after the first's ends, and says why it waits.
git worktree add -q -b tier-a "$X/wt-a" tier-cases; git worktree add -q -b tier-b "$X/wt-b" tier-cases
MARKS="$X/marks"; : > "$MARKS"
( cd "$X/wt-a" && STUB_APP_HOOK="echo A-start >> $MARKS; for _ in \$(seq 1 200); do grep -q 'waiting for the app tier' $X/b.out 2>/dev/null && break; sleep 0.05; done; echo A-end >> $MARKS" CHECK_AGAIN=1 CHECK_ALL=1 tools/check.sh --full --why a > "$X/a.out" 2>&1; echo $? > "$X/a.rc" ) &
for _ in $(seq 1 200); do grep -q A-start "$MARKS" && break; sleep 0.05; done
( cd "$X/wt-b" && STUB_APP_HOOK="echo B-start >> $MARKS; sleep 0.2; echo B-end >> $MARKS" CHECK_AGAIN=1 CHECK_ALL=1 tools/check.sh --full --why b > "$X/b.out" 2>&1; echo $? > "$X/b.rc" ) &
wait
check "two checks at once: the second's app stage starts after the first's ends" "A-start A-end B-start B-end" "$(tr '\n' ' ' < "$MARKS" | sed 's/ $//')"
check "both pass" "0 0" "$(cat "$X/a.rc") $(cat "$X/b.rc")"
has "the waiter says who holds it, and for how long" "wt-a (app-tests, " "$(cat "$X/b.out")"
has "and says when it has it" "check: got the app tier after waiting" "$(cat "$X/b.out")"
check "and the lock is gone at the end" "no" "$([ -e "$LOCK" ] && echo yes || echo no)"
git worktree remove --force "$X/wt-a"; git worktree remove --force "$X/wt-b"

# Failure: the lock held for the whole check, so a quick check, a build or an in-process part waits for an app test it has none of.
hold_live 60
out=$(CHECK_APP_TIER_WAIT=1 tfull); rc=$?
out2=$(CHECK_APP_TIER_WAIT=1 CHECK_PART=core tfull); rc2=$?
CHECK_APP_TIER_WAIT=1 tools/check.sh --quick > "$X/q.out" 2>&1; rc3=$?
check "the app tier held by another: a full run with app tests waits and is stopped (exit 5)" "5" "$rc"
check "a core part (builds and in-process tests only) is not held" "0 no" "$rc2 $(printf '%s' "$out2" | grep -q 'waiting for the app tier' && echo yes || echo no)"
check "and a quick check is not held" "0 no" "$rc3 $(grep -q 'app tier' "$X/q.out" && echo yes || echo no)"
drop_holder

}
seg_P2() {
p_setup
# Failure: a lock left by a check that died blocks every later check for ever. A dead owner, and a pid that is some other process now, are taken over, said.
rm -rf "$LOCK"; mkdir "$LOCK"; sleep 0 & dead=$!; wait "$dead"
echo "$dead $dead $(date +%s) app-tests /gone/tree" > "$LOCK/owner"
out=$(tfull); rc=$?
check "a lock whose owner is dead is taken over" "0" "$rc"
has "and the line says so and who had it" "the app tier lock is stale (its owner (process $dead) is gone; held by /gone/tree (app-tests," "$out"
check "and the taker's lock is removed at the end" "no" "$([ -e "$LOCK" ] && echo yes || echo no)"
sleep 30 & reused=$!
rm -rf "$LOCK"; mkdir "$LOCK"; echo "$reused $reused $(date +%s) app-tests /reused/tree" > "$LOCK/owner"
out=$(tfull); rc=$?
kill "$reused" 2>/dev/null; wait "$reused" 2>/dev/null
check "a lock whose pid is alive but isn't a check (pid reuse) is taken over" "0" "$rc"
has "and says it is no check any more" "process $reused is no check any more" "$out"
rm -rf "$LOCK"

# Failure: a lock whose taker died between mkdir and writing its owner blocks for ever; or one being made right now is taken from under its taker.
rm -rf "$LOCK"; mkdir "$LOCK"
out=$(CHECK_APP_TIER_WAIT=1 tfull); rc=$?
check "a lock with no owner yet is waited for, not taken (the limit is 10 s)" "5" "$rc"
out=$(CHECK_APP_TIER_NOOWNER=0 tfull); rc=$?
has "and one with no owner for the limit is taken over, said" "stale (it has no owner;" "$out"
rm -rf "$LOCK"

}
seg_P3() {
p_setup
# Failure: a holder that fails or is stopped keeps the lock, and everyone else waits the bound out.
out=$(STUB_FAIL='binary(=app)' tfull); rc=$?
check "a check whose app tests fail leaves no lock" "yes no" "$([ "$rc" != 0 ] && echo yes) $([ -e "$LOCK" ] && echo yes || echo no)"
STUB_APP_HOOK="touch $X/int.in; sleep 1; touch $X/int.done" CHECK_AGAIN=1 CHECK_ALL=1 tools/check.sh --full --why stopped > "$X/int.out" 2>&1 &
holder=$!
for _ in $(seq 1 200); do [ -e "$X/int.in" ] && break; sleep 0.05; done
had=$([ -d "$LOCK" ] && echo yes || echo no)
kill -TERM "$holder" 2>/dev/null; wait "$holder" 2>/dev/null
check "a check stopped from outside while it holds the lock: it had it, and leaves none" "yes no" "$had $([ -e "$LOCK" ] && echo yes || echo no)"
for _ in $(seq 1 200); do [ -e "$X/int.done" ] && break; sleep 0.05; done # the stopped check's children finish before the next case
rm -rf "$LOCK"

}
seg_P4() {
p_setup
# Failure: a waiter waits for ever behind a holder that never ends. The bound stops it with its own exit code, says nothing was tested, names the holder,
# records no run, and leaves the holder's lock alone.
fresh_ledger
hold_live 60
before=$(cat "$LOCK/owner")
out=$(CHECK_APP_TIER_WAIT=1 tfull); rc=$?
check "the wait bound stops with exit 5" "5" "$rc"
has "naming the holder and that nothing was tested" "held by /other/tree (app-tests," "$out"
has "and says so plainly" "Nothing was tested." "$out"
check "it is not a run in the ledger, and not a failure" "0" "$(runs_in_ledger)"
check "and the holder's lock is untouched" "$before" "$(cat "$LOCK/owner" 2>/dev/null)"
drop_holder

# Failure: the time waited counted as the stage's own, so the budgets and --slow read a busy machine's queue as slow tests.
fresh_ledger
rm -rf "$LOCK"
# Alive well past the waiter's start however loaded the machine (a holder of 5 s could end before a slow waiter reached the lock, which then read as stale and was taken with no wait at all), and stopped by drop_holder.
bash "$X/fake/check.sh" 60 & HOLDER=$!
mkdir "$LOCK"; echo "$HOLDER $HOLDER $(date +%s) app-tests /other/tree" > "$LOCK/owner"
# The holder lets go 3.2 s after the waiter has said it waits.
tfull > "$X/w.out" & waiter=$!
( for _ in $(seq 1 400); do grep -q 'waiting for the app tier' "$X/w.out" 2>/dev/null && break; sleep 0.05; done; sleep 3.2; rm -rf "$LOCK" ) &
wait "$waiter"; rc=$?
wait
out=$(cat "$X/w.out")
took=$(printf '%s\n' "$out" | sed -nE 's/^check: app-tests took ([0-9]+) s \(waited ([0-9]+) s for the app tier\)$/\1 \2/p')
# Its own seconds are under the wait's (the wait is 3.2 s; a stage that counted it would be over it), not under a second: a loaded machine takes more than a second to do the rest (full check of build/find-key, 2026-11-15, load about 10: failed with nothing wrong).
check "the stage's seconds are its own and the wait is said apart" "yes" "$([ -n "$took" ] && [ "${took#* }" -ge 3 ] && [ "${took% *}" -lt "${took#* }" ] && echo yes)"
# What the run did besides waiting is a second or so, so a ledger that left the wait out is under the wait; one that kept it is over it.
check "and the ledger's seconds leave the wait out too" "yes" "$([ "$(last_ledger_field 5)" -lt "${took#* }" ] && echo yes)"
drop_holder

}
seg_P5() {
p_setup
# The coordinator's solo measurements, and CI: no lock with CHECK_APP_TIER=free; on CI a lock is taken over and never waited on.
hold_live 60
before=$(cat "$LOCK/owner")
out=$(CHECK_APP_TIER=free CHECK_APP_TIER_WAIT=1 tfull); rc=$?
check "CHECK_APP_TIER=free: no wait, no lock taken or touched" "0 $before" "$rc $(cat "$LOCK/owner" 2>/dev/null)"
out=$(CI=1 CHECK_APP_TIER_WAIT=1 tfull); rc=$?
check "on CI a lock is never waited on" "0 no" "$rc $(printf '%s' "$out" | grep -q 'waiting for the app tier' && echo yes || echo no)"
drop_holder
}

seg_Q() {
# Failure (8.4): a development package that doesn't claim `rectopdf:` links goes out as the owner's, so a click on a link does nothing; or the switch a test's
# package uses to skip that check works in a release. A fake bundle with a version and no URL types: refused without the variable (before anything is signed);
# with it, said plainly, and not refused for that; and release-zip.sh refuses the variable before it builds anything.
version=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p;}' "$SOURCE/Cargo.toml" | head -1)
app="$X/q/RectoPDF.app"
mkdir -p "$app/Contents/MacOS" && printf '#!/bin/sh\n' > "$app/Contents/MacOS/RectoPDF" && chmod +x "$app/Contents/MacOS/RectoPDF"
printf '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>%s</string></dict></plist>' "$version" > "$app/Contents/Info.plist"
out=$("$SOURCE/tools/dev-build.sh" --package "$app" --out "$X/q/out" --version "$version.1" 2>&1); rc=$?
check "a dev package that doesn't claim rectopdf: links is refused" "1" "$rc"
has "and says so" "the build doesn't claim rectopdf: links" "$out"
out=$(RECTO_DEV_BUILD_UNCLAIMED=1 "$SOURCE/tools/dev-build.sh" --package "$app" --out "$X/q/out" --version "$version.1" 2>&1)
has "with the test's variable it says plainly the package is for a test" "this package doesn't claim rectopdf: links, and is for a test" "$out"
case "$out" in *"the build doesn't claim"*) echo "FAIL  with the variable it was still refused for the claim"; fails=$((fails + 1)) ;; *) echo "ok    and isn't refused for the claim" ;; esac
# Only `--package` honours it: any other mode (the owner's build, --first-install, --place) refuses it. --place is the one that is safe to run here.
out=$(RECTO_DEV_BUILD_UNCLAIMED=1 "$SOURCE/tools/dev-build.sh" --place "$X/q/none.zip" 2>&1); rc=$?
check "any mode but --package refuses the test's variable" "1" "$rc"
has "naming it" "RECTO_DEV_BUILD_UNCLAIMED is for --package" "$out"
out=$(RECTO_DEV_BUILD_UNCLAIMED=1 "$SOURCE/app/release-zip.sh" --signed --already-built 2>&1); rc=$?
# --signed --already-built with no identity fails within a second on its own if the refusal were broken or late: nothing is built or signed.
check "release-zip.sh refuses the variable, first, before any other step" "1" "$rc"
has "naming it" "RECTO_DEV_BUILD_UNCLAIMED is for a test's dev package" "$out"
}

seg_"$CHECK_TEST_SEGMENT"

if [ "$fails" -gt 0 ]; then echo "$fails failed."; exit 1; fi
echo "All passed."
