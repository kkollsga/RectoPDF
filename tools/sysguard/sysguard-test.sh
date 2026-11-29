#!/usr/bin/env bash
# Tests for sysguard.sh's level rule. Run: tools/sysguard/sysguard-test.sh
set -u
here="$(cd "$(dirname "$0")" && pwd)"
fail=0
check() { # free swap load expected why
  got=$(WARN_FREE=25 CRIT_FREE=12 "$here/sysguard.sh" --level "$1" "$2" "$3")
  if [ "$got" = "$4" ]; then echo "ok   $5"; else echo "FAIL $5: free $1 swap $2 load $3 gave $got, wanted $4"; fail=1; fi
}
check 68 15732 4 warn "a lot of swap with memory to spare is a warning, never critical (2026-11-29: builds were stopped at 68% free)"
check 20 9000 1 critical "a lot of swap with little free memory is critical"
check 10 0 1 critical "little free memory is critical"
check 30 5000 1 warn "some swap is a warning"
check 60 0 1 ok "free memory and no swap is ok"
check 60 0 99 warn "a load over three times the cores is a warning"
exit $fail
