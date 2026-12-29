#!/usr/bin/env python3
"""A disposable ACP peer, run under each CLI name. No upstream calls."""
import json
import os
import sys

name = os.path.basename(sys.argv[0])
if "--help" in sys.argv:
    print("Agent Client Protocol --agent --include-default-customizations")
    sys.exit()
expected = ["agent", "stdio"] if name == "grok" else ["acp"]
if not all(arg in sys.argv[1:] for arg in expected):
    sys.exit(2)


def emit(**data):
    print(json.dumps({"jsonrpc": "2.0", **data}), flush=True)


for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    if method == "initialize":
        assert not msg["params"]["clientCapabilities"]["terminal"]
        emit(id=msg["id"], result={"protocolVersion": 1})
    elif method == "session/new":
        assert msg["params"]["mcpServers"] == []
        emit(id=msg["id"], result={"sessionId": "test"})
    elif method == "session/prompt":
        text = msg["params"]["prompt"][0]["text"]
        assert "private-bot-draft" not in text
        if text.endswith("hold"):
            part = "streaming"
        elif text.endswith("again"):
            part = "remembered" if "first" in text and "streaming" not in text else "wrong-context"
        else:
            part = "reply-" + name
        emit(method="session/update", params={"sessionId": "test", "update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": part}
        }})
        if part != "streaming":
            emit(id=msg["id"], result={"stopReason": "end_turn"})
    elif method == "session/cancel":
        break
