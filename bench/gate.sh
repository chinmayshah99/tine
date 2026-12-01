#!/usr/bin/env bash
# Phase 1 gate: N forks of a repo, each < 10 s, extra disk < 1% of the base.
# Compares against `git worktree add`. Usage: bench/gate.sh <repo> [N=10]
set -euo pipefail
REPO=$(cd "${1:?usage: gate.sh <repo> [N]}" && pwd)
N=${2:-10}
TINE=${TINE:-$(cd "$(dirname "$0")/.." && pwd)/target/release/tine}
export TINE_HOME=${TINE_HOME:-$(mktemp -d /tmp/tine-gate.XXXX)}
[ -x "$TINE" ] || (cd "$(dirname "$0")/.." && cargo build --release -q)

free_kb() { df -k "$TINE_HOME" | awk 'NR==2{print $4}'; }
ms() { python3 -c 'import time;print(int(time.time()*1000))'; }

echo "repo:  $REPO ($(du -sh "$REPO" | cut -f1))"
echo "home:  $TINE_HOME"
command -v tmutil >/dev/null && tmutil thinlocalsnapshots / 999999999999 1 >/dev/null 2>&1 || true

t=$(ms); "$TINE" -r "$REPO" base refresh --no-warm >/dev/null; echo "base:  $(( $(ms) - t )) ms"
BASE_KB=$(du -sk "$REPO" | cut -f1)

before=$(free_kb); worst=0
for i in $(seq 1 "$N"); do
  t=$(ms); "$TINE" -r "$REPO" new "gate-$i" --no-hooks >/dev/null 2>&1; d=$(( $(ms) - t ))
  [ $d -gt $worst ] && worst=$d
  printf "  fork %2d: %5d ms\n" "$i" "$d"
done
after=$(free_kb); tine_kb=$(( before - after ))

before=$(free_kb); WT=$(mktemp -d /tmp/tine-wt.XXXX); t=$(ms)
for i in $(seq 1 "$N"); do git -C "$REPO" worktree add -q --detach "$WT/wt-$i" >/dev/null 2>&1; done
wt_ms=$(( $(ms) - t )); after=$(free_kb); wt_kb=$(( before - after ))
for i in $(seq 1 "$N"); do git -C "$REPO" worktree remove --force "$WT/wt-$i"; done

echo
printf "%-16s %10s %14s\n" "" "worst ms" "extra disk"
printf "%-16s %10d %11d MB\n" "tine ($N forks)" "$worst" $(( tine_kb / 1024 ))
printf "%-16s %10s %11d MB\n" "git worktree" "$(( wt_ms / N )) avg" $(( wt_kb / 1024 ))
"$TINE" -r "$REPO" rm $(seq -f "gate-%g" 1 "$N") --wait >/dev/null
limit=$(( BASE_KB / 100 ))
pass=1; [ "$worst" -lt 10000 ] || pass=0; [ "$tine_kb" -le "$limit" ] || pass=0
[ $pass = 1 ] && echo "GATE: PASS" || { echo "GATE: FAIL (worst ${worst} ms, extra ${tine_kb} KB > ${limit} KB)"; exit 1; }
