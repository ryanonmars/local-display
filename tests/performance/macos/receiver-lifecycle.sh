#!/bin/bash
set -euo pipefail

if [[ $# != 1 || -e "$1" ]]; then
    echo "Usage: $0 NEW_OUTPUT_DIRECTORY" >&2
    exit 2
fi

mkdir -p "$1"
output="$(cd "$1" && pwd)"
root="$(cd "$(dirname "$0")/../../.." && pwd)"
app="$root/target/dev/Local Display Dev.app"
log="$output/session.log"
: > "$log"

/usr/bin/open -n -a "$app" --stderr "$log" --args --verify-receiver-lifecycle 25

wait_for() {
    local pattern="$1"
    local deadline="$((SECONDS + ${2:-90}))"
    while ! /usr/bin/grep -q "$pattern" "$log"; do
        if (( SECONDS >= deadline )) || /usr/bin/grep -q 'lifecycle check failed' "$log"; then
            tail -30 "$log" >&2
            exit 1
        fi
        sleep .1
    done
}

snapshot() {
    local stage="$1"
    /bin/ps -p "$pid" -o rss=,vsz=,%cpu= > "$output/$stage-process.txt"
    /usr/bin/vmmap -wide "$pid" > "$output/$stage-vmmap.txt"
}

wait_for 'lifecycle baseline ready' 15
pid="$(sed -n 's/.*lifecycle baseline ready pid=\([0-9][0-9]*\).*/\1/p' "$log")"
if [[ ! "$pid" =~ ^[0-9]+$ ]]; then
    echo "The test app did not report a process ID." >&2
    exit 1
fi

snapshot baseline
/usr/bin/heap "$pid" > "$output/baseline-heap.txt"
wait_for 'lifecycle streaming cycle=1$' 35
snapshot streaming
wait_for 'lifecycle disconnected cycle=13$' 120
snapshot midway
wait_for 'lifecycle cycles complete cycles=25$' 120
snapshot after
/usr/bin/heap "$pid" > "$output/after-heap.txt"

# Confirm the lifecycle log contains a native capture/lease pair for every cycle.
if [[ "$(/usr/bin/grep -c 'capturing desktop display' "$log")" != 25 ||
      "$(/usr/bin/grep -c 'capture and display lease released' "$log")" != 25 ]]; then
    echo "The test did not observe 25 native captures and 25 released leases." >&2
    exit 1
fi

for class in GPUIView CAMetalLayer; do
    count() { awk -v name="$class" '$4 == name && $5 == "ObjC" { print $1 }' "$1"; }
    before="$(count "$output/baseline-heap.txt")"
    after="$(count "$output/after-heap.txt")"
    echo "$class baseline=$before after=$after"
    if [[ -z "$before" || "$before" != "$after" ]]; then
        echo "The native $class count did not return to its baseline." >&2
        exit 1
    fi
done

echo "Verified 25 real receiver close cycles in PID $pid. Measurements saved in $output"
