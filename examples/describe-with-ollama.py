#!/usr/bin/env python3
"""A command for `tps describe` that asks a vision model running in Ollama on
this machine. Nothing leaves it.

    ollama pull qwen2.5vl
    tps describe --command "python3 examples/describe-with-ollama.py qwen2.5vl" \
        --model qwen2.5vl
"""
import base64
import json
import sys
import urllib.request

MOST_IMAGES = 8

request = json.load(sys.stdin)
images = request["images"]
if len(images) > MOST_IMAGES:
    step = len(images) / MOST_IMAGES
    images = [images[int(i * step)] for i in range(MOST_IMAGES)]


def picture(image):
    with open(image["path"], "rb") as f:
        return base64.b64encode(f.read()).decode()


body = {
    "model": sys.argv[1],
    "prompt": request["prompt"],
    "images": [picture(i) for i in images],
    "stream": False,
}
# No proxy from the environment: the pictures go to this machine only.
local = urllib.request.build_opener(urllib.request.ProxyHandler({}))
answer = local.open(
    urllib.request.Request(
        "http://127.0.0.1:11434/api/generate",
        json.dumps(body).encode(),
        {"Content-Type": "application/json"},
    )
)
print(json.load(answer)["response"])
