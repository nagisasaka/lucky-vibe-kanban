#!/usr/bin/env python3
"""Isolated non-inference host metadata fixture."""
import json
import os
import pathlib
import sys
import time

root = pathlib.Path(os.environ["LVK_HOST_QUERY_FIXTURE"])
engine = pathlib.Path(sys.argv[0]).name
mode = (root / "mode").read_text()
assert os.environ["PROFILE_SENTINEL"] == "secret-profile"
assert pathlib.Path.cwd() != root
print("secret-stderr", file=sys.stderr)


def record(method):
    with (root / "calls").open("a") as out:
        out.write(f"{engine} {method}\n")


if sys.argv[1:] == ["--version"]:
    record("version")
    print("codex-cli 0.0.4" if engine == "CODEX" else "0.0.6 (Claude Code)")
    sys.exit(0)

if engine == "CLAUDE_CODE":
    if sys.argv[-2:] == ["auth", "status"]:
        record("auth")
        if mode in ("unsupported", "failed"):
            print("secret-value")
            sys.exit(2 if mode == "unsupported" else 1)
        print(json.dumps({"loggedIn": mode == "success", "authMethod": "claude.ai", "email": "secret-user"}))
        sys.exit(0 if mode == "success" else 1)
    record("models")
    fixture = pathlib.Path(os.environ["MODEL_FIXTURE"]) / "fake-claude.py"
    os.execv(sys.executable, [sys.executable, str(fixture), *sys.argv[1:]])

assert "app-server" in sys.argv
for line in sys.stdin:
    req = json.loads(line)
    method = req["method"]
    if "id" not in req:
        continue
    if method == "initialize":
        result = {"userAgent": "codex/0.0.4", "codexHome": "/secret-home", "platformFamily": "unix", "platformOs": "linux"}
    elif method == "account/read":
        record("auth")
        assert req["params"].get("refreshToken", False) is False
        if mode == "failed":
            sys.exit(1)
        result = {"account": None if mode == "missing_login" else {"type":"apiKey"}, "requiresOpenaiAuth": True, "secret": "secret-account"}
    elif method == "config/read":
        result = {"config": {}, "origins": {}}
    elif method == "model/list":
        record("models")
        if mode == "oversized":
            (root / "model-started").touch()
            while not (root / "release-model").exists():
                time.sleep(0.01)
        catalog = pathlib.Path(os.environ["MODEL_FIXTURE"]) / "../../crates/executors/fixtures/codex-model-list-0.172.0.json"
        result = json.loads(catalog.read_text())
    elif method == "account/rateLimits/read":
        record("usage")
    else:
        raise AssertionError(method)
    if method == "account/rateLimits/read" and mode == "oversized":
        result = {"rateLimits": {"limitName": "x" * (1024 * 1024)}}
        response = {"id": req["id"], "result": result}
    elif method == "account/rateLimits/read" or (mode == "unsupported" and method in ("account/read", "model/list")):
        response = {"id": req["id"], "error": {"code": -32601, "message": "secret-provider-error"}}
    else:
        response = {"id": req["id"], "result": result}
    print(json.dumps(response), flush=True)
