#!/usr/bin/env python3
"""ACP peer for the Worker tests. The gateway and tool approval are real."""
import http.client
import json
from pathlib import Path
import sys
from urllib.parse import urlsplit

agent = Path(sys.argv[0]).name
if agent == "grok" and sys.argv[1:] == ["models"]:
    status = Path(sys.argv[0]).with_suffix(".status")
    print(status.read_text() if status.is_file() else "You are logged in with grok.com.")
    sys.exit(0)
if "--version" in sys.argv:
    print({"opencode": "opencode v2.6.7", "grok": "grok 1.0.122"}.get(agent, "1.6.5"))
    sys.exit(0)
if "--help" in sys.argv:
    print({"opencode": "opencode acp", "grok": "Usage: grok agent stdio",
           "agy": "Usage of agy: Agent Client Protocol --agent --disable-telemetry --include-default-customizations"}[agent])
    sys.exit(0)


def send(**msg):
    print(json.dumps(dict(jsonrpc="2.0", **msg)), flush=True)


def gateway(server, method, **params):
    url = urlsplit(server["url"])
    assert url.hostname == "127.0.0.1" and url.scheme == "http"
    headers = {h["name"]: h["value"] for h in server.get("headers", [])}
    headers.update({"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                    "MCP-Protocol-Version": "2025-06-18"})
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=30)
    body = json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params))
    conn.request("POST", url.path, body, headers)
    response = conn.getresponse()
    assert response.status == 200, response.status
    return json.load(response)["result"]


def totals():
    for server in servers:
        for tool in gateway(server, "tools/list")["tools"]:
            if tool["name"].endswith("totals"):
                result = gateway(server, "tools/call", name=tool["name"], arguments={"desk": {}})
                return result["content"]
    raise AssertionError("missing totals")


def main_state(text):
    _, state = text.rsplit("# State of the Host now (data)\n", 1)
    return json.loads(state.splitlines()[0])


def lead(text):
    model, = main_state(text)["models"]
    result, = totals()
    amount = json.loads(result["text"])["pages"][0]["net/value~"]["rows"][0]["amount"]
    server = next(s for s in servers if s["name"] == "byokagentresult")
    work = {"localId": "verify", "title": "Check totals", "provider": model["id"],
            "request": f"[[verify]] {amount} for {agent}", "reason": "Independent check"}
    answer = gateway(server, "tools/call", name="submit_result", arguments={"open_thread": [work]})
    assert not answer.get("isError")
    return "delegated to " + model["id"]


def respond(text):
    if text.endswith("[[lead]]"):
        return lead(text)
    if "# News of your threads (data)" in text:
        threads = main_state(text)["threads"]
        report = next(row["last"] for row in threads if (row.get("last") or "").endswith(" for " + agent))
        return "received " + report
    header = "# Request of the main thread\n"
    if header in text:
        request = json.loads(text.rsplit(header, 1)[1].splitlines()[0])
        if request.startswith("[[verify]] "):
            return "checked " + request.removeprefix("[[verify]] ")
    if "[[totals]]" in text:
        return "fixture-totals " + json.dumps(totals())
    return "ok"


for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    params = request.get("params", {})
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {
            "_meta": {"antigravity": {"systemPrompt": {"append": True}}},
            "loadSession": True, "sessionCapabilities": {"list": {}}, "mcpCapabilities": {"http": True}
        }}
    elif method == "session/list":
        result = {"sessions": [{"sessionId": "test-session", "cwd": str(Path.cwd())}]}
    elif method in ("session/new", "session/load"):
        servers = params["mcpServers"]
        if agent == "grok":
            for server in servers:
                send(method="_x.ai/mcp/server_status", params={"sessionId": "test-session", "name": server["name"], "status": "ready"})
            send(method="_x.ai/mcp_initialized", params={"sessionId": "test-session"})
        result = {"sessionId": "test-session", "modes": {"currentModeId": "build"}}
    elif method == "session/prompt":
        if agent == "grok":
            send(method="_x.ai/queue/changed", params={"sessionId": "test-session", "entries": [],
                                                      "runningPromptId": params["_meta"]["promptId"]})
        text = " ".join(block.get("text", "") for block in params["prompt"])
        if "[[hold]]" in text:
            pending = request["id"]
            continue
        answer = respond(text.strip())
        update = {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": agent + " " + answer}}
        send(method="session/update", params={"sessionId": "test-session", "update": update})
        result = {"stopReason": "end_turn"}
    elif method == "session/cancel":
        send(id=pending, result={"stopReason": "cancelled"})
        continue
    else:
        result = {}
    if "id" in request:
        send(id=request["id"], result=result)
