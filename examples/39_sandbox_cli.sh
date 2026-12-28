#!/bin/bash
# Configure TPLR_EXPERIMENTAL_SANDBOX=1 before tplr login. Keep
# sandbox_scenario.py beside this file. This example creates one billable job.
set -euo pipefail

export TPLR_EXPERIMENTAL_SANDBOX=1
: "${TPLR_SANDBOX_DOMAIN:?set the trusted sandbox domain of your deployment}"
helper="$(dirname "$0")/sandbox_scenario.py"
test -r "$helper"
work=$(mktemp -d "${TMPDIR:-/tmp}/tplr-job.XXXXXXXX")
job="agent-$(python3 -c 'import uuid; print(uuid.uuid4().hex)')"
printf '%s\n' "$job" > "$work/job"
touch "$work/created.json"
echo "Recovery record: $work (job $job)" >&2

cleanup() {
    trap '' INT TERM
    if python3 "$helper" "$work"; then
        rm -f "$work/job" "$work/created.json" "$work/input.bin" "$work/output.bin"
        rmdir "$work"
    else
        echo "Cleanup unconfirmed. Keep $work and check job $job." >&2
        exit 1
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

tplr --json sandbox create --wait --ttl 600 --cpu 1 --memory 2Gi --network none \
    --job-id "$job" --idempotency-key "$job" > "$work/created.json"
ID=$(python3 -c 'import json, sys
s = json.load(sys.stdin)
if s["job_id"] != sys.argv[1] or not s["id"] or not s["created_at"]:
    sys.exit("unexpected sandbox identity")
print(s["id"])' "$job" < "$work/created.json")
# The create wait verified the original identity before returning.
test "$(tplr sandbox exec "$ID" -- id -u)" = 1000
rc=0
tplr sandbox exec "$ID" --shell 'exit 3' || rc=$?
test "$rc" = 3
printf 'a\nb\nc\n' | tplr sandbox exec "$ID" --stdin -- wc -l
python3 -c 'import os,sys; sys.stdout.buffer.write(os.urandom(1024*1024))' > "$work/input.bin"
tplr sandbox cp "$work/input.bin" "$ID:/workspace/input.bin"
tplr sandbox cp "$ID:/workspace/input.bin" "$work/output.bin"
cmp "$work/input.bin" "$work/output.bin"
tplr sandbox status "$ID"
