#!/bin/sh
# Runs Rino with the OPENCODE_API_KEY from ../.env. Arguments go to Rino.
set -eu
cd "$(dirname "$0")/.."
if [ -f ../.env ]; then
    set -a
    . ../.env
    set +a
fi
exec target/release/rino "$@"
