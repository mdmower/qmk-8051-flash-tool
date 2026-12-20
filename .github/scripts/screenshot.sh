#!/usr/bin/env bash
# Launches the app on the current X display and saves a screenshot of the whole screen. Fails if the
# window doesn't open or the app exits early.
#
# Usage: screenshot.sh EXECUTABLE OUTPUT.png
set -euo pipefail

exe=$1
out=$2

"$exe" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT

for _ in $(seq 120); do
    if ! kill -0 "$pid" 2>/dev/null; then
        echo "The app exited before its window opened." >&2
        exit 1
    fi
    if [[ $(xwininfo -name "QMK-8051 Flash Tool" 2>/dev/null) == *IsViewable* ]]; then
        sleep 3
        import -window root "$out"
        kill -0 "$pid"
        exit 0
    fi
    sleep 0.5
done

echo "The window did not open within 60 seconds." >&2
exit 1
