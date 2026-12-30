#!/bin/sh
# Runs Rino with the OPENROUTER_KEY from ../.env. With --local first, it uses
# the Jev model on this Mac instead, starting its server unless one is already
# up. Ctrl-C stops everything. Other arguments go to Rino.
set -eu
cd "$(dirname "$0")/.."
if [ "${1:-}" != --local ]; then
    if [ -f ../.env ]; then
        set -a
        . ../.env
        set +a
    fi
    exec target/release/rino "$@"
fi
url=http://127.0.0.1:8765/
if ! curl -sf -m 2 -o /dev/null "$url"; then
    HF_HUB_OFFLINE="${HF_HUB_OFFLINE:-1}" ../jev/.venv/bin/jev-style serve --release 2b \
        --backend mlx --precision 8bit --host 127.0.0.1 --port 8765 >jev.log 2>&1 &
    jev=$!
    trap 'kill "$jev" 2>/dev/null' EXIT
    trap 'exit 130' INT TERM
    echo "starting Jev..."
    until curl -sf -m 2 -o /dev/null "$url"; do
        kill -0 "$jev" 2>/dev/null || { echo "Jev failed; see rino/jev.log" >&2; exit 1; }
        sleep 1
    done
fi
target/release/rino "$@"
