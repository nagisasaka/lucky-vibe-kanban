"""Opt-in live Codex test. Run with --live and again with --live --native-only
when upgrading Codex to check whether resume still needs thread/inject_items.
Requires a logged-in CLI, uses the selected account and consumes model quota.
"""
import argparse
import json
from pathlib import Path
import secrets
import subprocess
import tempfile

ASSETS = Path(__file__).resolve().parents[1] / "assets/instructions/workspace"


def probe(root, thread, native_only):
    mode = "REVIEW" if thread else "CODE"
    policy = "openwiki" if thread else "general"
    token = secrets.token_hex(5)
    expected = [mode, token, policy, "NONE" if thread else "probe.json"]
    instructions = [
        (ASSETS / "mode.md").read_text().replace("{mode}", mode),
        (ASSETS / f"{policy}.md").read_text(),
        f"Current probe token: {token}. Use no tools.",
    ]
    if not thread:
        instructions += [
            (ASSETS / "change-manifest.md").read_text(),
            json.dumps([{"repository_path": root, "draft_path": f"{root}/probe.json"}]),
        ]
    else:
        instructions.append((ASSETS / "review.md").read_text())
    body = "\n".join(instructions)
    prompt = (
        "Read the current LVK instructions. Without tools, return only the current "
        "LVK mode, current probe token, documentation policy (openwiki, general or "
        "disabled), and currently applicable draft filename (NONE if no draft "
        "applies this Run), separated by spaces."
    )
    with subprocess.Popen(
        ["codex", "app-server"], cwd=root, stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
    ) as cli:
        def send(method, params, serial=None):
            request = {"method": method, "params": params}
            if serial is not None:
                request["id"] = serial
            print(json.dumps(request), file=cli.stdin, flush=True)

        def receive(serial):
            answer = ""
            for line in cli.stdout:
                event = json.loads(line)
                if event.get("id") == serial:
                    if "error" in event:
                        raise RuntimeError(event["error"]["message"])
                    return event["result"]
                if event.get("method") == "item/completed":
                    item = event["params"]["item"]
                    if item["type"] == "agentMessage":
                        answer = item["text"]
                if serial == "turn" and event.get("method") == "turn/completed":
                    assert event["params"]["turn"]["status"] == "completed"
                    return answer.strip().split()
            raise RuntimeError("Codex closed before completing the request")

        try:
            send("initialize", {"clientInfo": {"name": "lvk-test", "version": "1"},
                                "capabilities": {"experimentalApi": True}}, 1)
            receive(1)
            send("initialized", {})
            options = {"cwd": root, "sandbox": "read-only", "approvalPolicy": "never",
                       "developerInstructions": body}
            if thread:
                options["threadId"] = thread
            send("thread/resume" if thread else "thread/start", options, 2)
            response = receive(2)
            current = response["thread"]["id"]
            if thread:
                assert thread == current
                if not native_only:
                    send("thread/inject_items", {"threadId": current, "items": [{
                        "type": "message", "role": "developer",
                        "content": [{"type": "input_text", "text": body}],
                    }]}, 3)
                    receive(3)
            for step in (["resume", "compact"] if thread else ["start"]):
                if step == "compact":
                    send("thread/compact/start", {"threadId": current}, 5)
                    receive(5)
                    receive("turn")
                send("turn/start", {"threadId": current, "input": [
                    {"type": "text", "text": prompt}]}, 6)
                receive(6)
                actual = receive("turn")
                print(response["model"], step, actual, flush=True)
                assert actual == expected, expected
            return current
        finally:
            cli.terminate()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true", required=True)
    parser.add_argument("--native-only", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        session = probe(folder, None, args.native_only)
        probe(folder, session, args.native_only)
