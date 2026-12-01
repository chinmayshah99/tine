#!/usr/bin/env bash
# Estimates for real projects: tine base/fork time and disk vs git worktree, plus a
# skill-guard static scan of every skill each project ships.
# Usage: bench/estimate.sh N repo [repo...]
# Env:   TINE, TINE_HOME, SKILL_GUARD (path to a skill-guard checkout; scan skipped if unset), OUT (report path)
set -uo pipefail
HERE=$(cd "$(dirname "$0")/.." && pwd)
[ $# -ge 2 ] || { echo "usage: $0 N repo [repo...]" >&2; exit 2; }
N=$1; shift
REPOS=("$@")
TINE=${TINE:-$HERE/target/release/tine}
SKILL_GUARD=${SKILL_GUARD:-}
OUT=${OUT:-$HERE/bench/estimate-$(date +%Y%m%d-%H%M).md}
export TINE_HOME=${TINE_HOME:-$(mktemp -d /tmp/tine-est.XXXX)}
[ -x "$TINE" ] || (cd "$HERE" && cargo build --release -q)

ms() { python3 -c 'import time;print(int(time.time()*1000))'; }
free_kb() { df -k "$TINE_HOME" | awk 'NR==2{print $4}'; }
mb() { echo $(( $1 / 1024 )); }
median() { sort -n | awk '{a[NR]=$1} END{print (NR%2)?a[(NR+1)/2]:int((a[NR/2]+a[NR/2+1])/2)}'; }

{
echo "# tine estimates — $(date '+%Y-%m-%d %H:%M')"
echo
echo "Forks per repo: $N · tine $("$TINE" --version 2>/dev/null | awk '{print $NF}') · $(sw_vers -productVersion 2>/dev/null | sed 's/^/macOS /')"
echo
echo "## Forks"
echo
echo "| repo | size | base refresh | fork p50 | fork worst | tine extra disk | worktree avg | worktree extra disk |"
echo "|---|---|---|---|---|---|---|---|"
} > "$OUT"

for r in "${REPOS[@]}"; do
  REPO=$(cd "$r" && pwd); name=$(basename "$REPO")
  echo "== $name" >&2
  size_kb=$(du -sk "$REPO" | cut -f1)
  t=$(ms); "$TINE" -r "$REPO" repo add "$REPO" >/dev/null 2>&1
  if ! "$TINE" -r "$REPO" base refresh --no-warm >/dev/null 2>"$TINE_HOME/$name-base.err"; then
    echo "| $name | $(mb $size_kb) MB | failed: $(tail -1 "$TINE_HOME/$name-base.err") | | | | | |" >> "$OUT"; continue
  fi
  base_ms=$(( $(ms) - t ))

  before=$(free_kb); times=()
  for i in $(seq 1 "$N"); do
    t=$(ms); "$TINE" -r "$REPO" new "est-$i" --no-hooks >/dev/null 2>&1; times+=($(( $(ms) - t )))
    echo "  fork $i: ${times[$((i-1))]} ms" >&2
  done
  tine_kb=$(( before - $(free_kb) ))
  p50=$(printf '%s\n' "${times[@]}" | median); worst=$(printf '%s\n' "${times[@]}" | sort -n | tail -1)
  "$TINE" -r "$REPO" rm $(seq -f "est-%g" 1 "$N") --wait >/dev/null 2>&1

  WT=$(mktemp -d /tmp/tine-wt.XXXX); before=$(free_kb); t=$(ms)
  for i in $(seq 1 "$N"); do git -C "$REPO" worktree add -q --detach "$WT/wt-$i" >/dev/null 2>&1; done
  wt_ms=$(( ($(ms) - t) / N )); wt_kb=$(( before - $(free_kb) ))
  for i in $(seq 1 "$N"); do git -C "$REPO" worktree remove --force "$WT/wt-$i" 2>/dev/null; done
  rmdir "$WT" 2>/dev/null

  echo "| $name | $(mb $size_kb) MB | $(( base_ms / 1000 )).$(( base_ms % 1000 / 100 )) s | $p50 ms | $worst ms | $(mb $tine_kb) MB | $wt_ms ms | $(mb $wt_kb) MB |" >> "$OUT"
done

# Note: free-disk deltas are noisy (other processes, APFS purgeable space); worktrees
# don't include node_modules/target, so they aren't "ready to build" like a tine fork.

{
echo
echo "## skill-guard (static checks)"
echo
echo "| project | skill | verdict | findings | scan ms |"
echo "|---|---|---|---|---|"
} >> "$OUT"
SCAN=(); [ -n "$SKILL_GUARD" ] && SCAN=("$HERE" "${REPOS[@]}")
for r in ${SCAN[@]+"${SCAN[@]}"}; do
  REPO=$(cd "$r" && pwd); name=$(basename "$REPO")
  for d in "$REPO"/skills/*/ "$REPO"/.claude/skills/*/; do
    [ -f "$d/SKILL.md" ] || continue
    t=$(ms); res=$(python3 -I "$SKILL_GUARD/guard/cli.py" scan "$d" 2>&1); d_ms=$(( $(ms) - t ))
    verdict=$(echo "$res" | head -1 | sed 's/.*->  //')
    n=$(echo "$res" | grep -cE '^\s+\[(block|review)\]')
    echo "| $name | $(basename "$d") | $verdict | $n | $d_ms |" >> "$OUT"
  done
done

echo >&2; cat "$OUT"; echo >&2; echo "report: $OUT" >&2
