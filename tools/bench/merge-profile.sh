#!/bin/bash
# Merge-overhead profiler: 6 parallel tasks + 1, fake Claude, near-instant verify.
set -e
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
THRUST="${1:-$ROOT/target/release/thrust.exe}"
FAKE="$ROOT/target/fake-claude/debug/fake-claude.exe"  # built by cargo test -p thrust-board
D=$(mktemp -d); R=$D/repo; mkdir -p $R; cd $R
git init -q -b main; git config user.email b@l; git config user.name b; git config core.autocrlf false
echo x > README.md; git add -A; git commit -qm init
python - "$D/plan.json" <<'PY'
import json,sys
ks=["a","b","c","d","e","f"]
t=[{"key":k,"title":k,"acceptance":"ok","writeScope":[f"src/{k}/**"],"workflowId":"default","dependsOnKeys":[]} for k in ks]
t.append({"key":"z","title":"z","acceptance":"ok","writeScope":["src/z/**"],"workflowId":"default","dependsOnKeys":ks})
import os
v=os.environ.get("VERIFY_SLEEP")
verify=["python","-c",f"import time; time.sleep({v})"] if v else ["git","--version"]
json.dump({"request":"r","verify":verify,"tasks":t},open(sys.argv[1],"w"))
PY
printf 'init\ncommit src\ndone\nresult\n' > $D/script.txt
export THRUST_BOARD_DB=$D/board.sqlite THRUST_CLAUDE_BIN="$FAKE" FAKE_CLAUDE_SCRIPT=$D/script.txt
B=$("$THRUST" board create $D/plan.json --mode worktree --approval auto --title p --json | python -c "import json,sys;print(json.load(sys.stdin)['board']['id'])")
"$THRUST" board start --board $B >/dev/null
t0=$(date +%s.%N); "$THRUST" run --board $B --workers 6 >/dev/null 2>$D/run.err || { cat $D/run.err | tail -5; }; t1=$(date +%s.%N)
python - "$D/board.sqlite" "$t0" "$t1" <<'PY'
import sqlite3,sys,datetime,statistics
c=sqlite3.connect(sys.argv[1])
P=lambda s: datetime.datetime.fromisoformat(s.replace('Z','+00:00'))
m=[(P(u)-P(s)).total_seconds() for s,u in c.execute("select started_at,updated_at from merge_items where state='landed'")]
v=[r[0]/1000 for r in c.execute("select ms from gate_steps where step='verify'")]
done=c.execute("select count(*) from tasks where status='done'").fetchone()[0]
print(f"run {float(sys.argv[3])-float(sys.argv[2]):.1f}s, done {done}/7, merges {len(m)} median {statistics.median(m):.2f}s, verify median {statistics.median(v):.2f}s")
PY
echo "$D"
