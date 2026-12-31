"""Runs the Jev-style model for judge.rs: one JSON request per line on stdin, one
reply per line on stdout. Ends with Rino, because stdin closes then."""

import json
import os
import sys

# The model's package may print, which must not mix with the replies.
replies = os.fdopen(os.dup(1), "w")
os.dup2(2, 1)
os.environ["HF_HUB_OFFLINE"] = "1"

import mlx.core as mx  # noqa: E402

# Without a limit, freed memory of up to 2 GB is kept.
mx.set_cache_limit(32 << 20)

from jev_style.adapter import build_adapter  # noqa: E402

adapter = build_adapter("mlx", release="0.8b-v3", model_dir=sys.argv[1], precision="8bit")
for line in sys.stdin:
    request = json.loads(line)
    try:
        reply = {"answers": adapter.systemone(request["body"])["answers"]}
    except Exception as e:  # noqa: BLE001 - one bad request must not end the rest
        reply = {"error": str(e)}
    print(json.dumps({"id": request["id"], **reply}), file=replies, flush=True)
