"""A minimal ACP agent for the tests: ``python3 fake_acp_agent.py SCENARIO``.

It speaks ACP on stdin and stdout (one JSON object per line) and writes its
logs to stderr. The prompt text picks the behaviour inside a scenario where
that matters:

* ``basic``: two text chunks, then the turn ends.
* ``tools``: a thought, a tool call with a location, its update, a plan, text.
  The prompt is ``tools PATH``; PATH is the tool call's location.
* ``permission``: asks permission; the answer is echoed as text.
* ``fs``: ``read PATH``, ``slice PATH LINE LIMIT`` or ``write PATH`` followed
  by a newline and the content; uses the client's file access.
* ``unknown``: sends a request the client does not know; echoes its error code.
* ``hang``: says "waiting" and then waits for ``session/cancel``.
* ``cwd``: answers with the directory given in ``session/new``.
* ``mcp``: says it supports MCP over HTTP; answers with the ``mcpServers``
  given in ``session/new`` (as JSON).
* ``crash``: exits during initialize, after writing to stderr.
* ``crash_prompt``: exits during the first prompt, after writing to stderr.
* ``auth``: ``session/new`` fails with the login-required error (-32000).
* ``config``: ``session/new`` answers ``configOptions`` and ``modes``.
  ``session/set_config_option`` and ``session/set_mode`` change them (the
  effort choices depend on the model); setting ``ultracode`` sends a
  ``config_option_update``. The prompt ``notify`` sends a
  ``current_mode_update`` (to "plan") during the turn. After ``session/new``
  it names its slash commands (``available_commands_update``).
* ``legacy``: ``session/new`` answers only ``modes`` and ``models``;
  ``session/set_mode`` and ``session/set_model`` change them.
* ``flaky``: the first ``session/new`` fails (-32603) and later ones work; the
  first one leaves a marker file at the path in $HL_FAKE_MARKER.
"""

import itertools
import json
import os
import sys
import threading

SCENARIO = sys.argv[1] if len(sys.argv) > 1 else "basic"
SESSION = "sess-1"
CWD = [None]
MCP = [None]
MODES = [
    {"id": "default", "name": "Manual", "description": "Always ask before making changes"},
    {"id": "acceptEdits", "name": "Accept edits", "description": "Edits without asking"},
    {"id": "plan", "name": "Plan", "description": "Plan only, no edits"},
    {"id": "auto", "name": "Auto", "description": "The agent decides"},
    {"id": "bypassPermissions", "name": "Bypass permissions", "description": "Never ask"},
]
MODELS = [
    {"value": "default", "name": "Default (recommended)", "description": "Opus 5.5"},
    {"value": "opus", "name": "Opus 5.5", "description": "Most capable"},
    {"value": "sonnet", "name": "Sonnet 5.5", "description": "Balanced"},
    {"value": "haiku", "name": "Haiku 5.5", "description": "Fastest"},
]
EFFORTS_OPUS = ["default", "low", "medium", "high", "xhigh", "max"]
EFFORTS_OTHER = ["default", "low", "medium", "high"]
STATE = {"model": "sonnet", "effort": "default", "ultracode": "off", "mode": "auto"}
LEGACY = {"model": "sonnet", "mode": "auto"}
_out_lock = threading.Lock()
_waiting = {}                       # request id -> (Event, box)
_waiting_lock = threading.Lock()
_cancelled = threading.Event()
_ids = itertools.count(1000)


def send(body):
    with _out_lock:
        sys.stdout.write(json.dumps(body) + "\n")
        sys.stdout.flush()


def reply(rid, result=None, error=None):
    if error is not None:
        send({"jsonrpc": "2.0", "id": rid, "error": error})
    else:
        send({"jsonrpc": "2.0", "id": rid, "result": result})


def update(body):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": SESSION, "update": body}})


def say(text, kind="agent_message_chunk"):
    update({"sessionUpdate": kind, "content": {"type": "text", "text": text}})


def call(method, params):
    """A request to the client; returns its whole reply message."""
    rid = next(_ids)
    event, box = threading.Event(), {}
    with _waiting_lock:
        _waiting[rid] = (event, box)
    send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    if not event.wait(10):
        raise RuntimeError("no reply to " + method)
    return box["message"]


def effort_values(model):
    return EFFORTS_OPUS if model in ("opus", "default") else EFFORTS_OTHER


def config_options():
    model = STATE["model"]
    return [
        {"id": "model", "name": "Model", "description": "AI model to use", "category": "model",
         "type": "select", "currentValue": model, "options": MODELS},
        {"id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
         "currentValue": STATE["effort"],
         "options": [{"value": v, "name": v.capitalize()} for v in effort_values(model)]},
        {"id": "ultracode", "name": "Ultracode", "category": "model_config", "type": "select",
         "currentValue": STATE["ultracode"],
         "options": [{"value": "on", "name": "On"}, {"value": "off", "name": "Off"}]},
        {"id": "mode", "name": "Mode", "category": "mode", "type": "select",
         "currentValue": STATE["mode"],
         "options": [{"value": m["id"], "name": m["name"], "description": m["description"]}
                     for m in MODES]},
        {"id": "notes", "name": "Notes", "type": "text", "currentValue": "not a select"},
    ]


def legacy_modes(current):
    return {"currentModeId": current, "availableModes": MODES}


def legacy_models(current):
    return {"currentModelId": current,
            "availableModels": [{"modelId": m["value"], "name": m["name"],
                                 "description": m["description"]} for m in MODELS]}


def new_session_result():
    result = {"sessionId": SESSION}
    if SCENARIO == "config":
        result["configOptions"] = config_options()
        result["modes"] = legacy_modes(STATE["mode"])
    elif SCENARIO == "legacy":
        result["modes"] = legacy_modes(LEGACY["mode"])
        result["models"] = legacy_models(LEGACY["model"])
    return result


def set_config_option(rid, params):
    config_id, value = params.get("configId"), params.get("value")
    if SCENARIO != "config" or config_id not in STATE:
        reply(rid, error={"code": -32602, "message": "Unknown config option: %s" % config_id})
        return
    valid = {"model": [m["value"] for m in MODELS],
             "effort": effort_values(STATE["model"]),
             "ultracode": ["on", "off"],
             "mode": [m["id"] for m in MODES]}[config_id]
    if value not in valid:
        reply(rid, error={"code": -32602, "message": "Invalid value: %s" % value})
        return
    STATE[config_id] = value
    if config_id == "model" and STATE["effort"] not in effort_values(value):
        STATE["effort"] = "default"
    if config_id == "ultracode":
        update({"sessionUpdate": "config_option_update", "configOptions": config_options()})
    reply(rid, {"configOptions": config_options()})


def handle(msg):
    method, rid = msg["method"], msg["id"]
    params = msg.get("params") or {}
    if method == "initialize":
        if SCENARIO == "crash":
            sys.stderr.write("fatal: the agent cannot start\n")
            sys.stderr.flush()
            os._exit(3)
        caps = {"mcpCapabilities": {"http": True}} if SCENARIO == "mcp" else {}
        reply(rid, {"protocolVersion": 1, "agentCapabilities": caps, "authMethods": []})
    elif method == "session/new":
        CWD[0] = params.get("cwd")
        MCP[0] = params.get("mcpServers")
        marker = os.environ.get("HL_FAKE_MARKER")
        if SCENARIO == "auth":
            reply(rid, error={"code": -32000, "message": "Authentication required"})
        elif SCENARIO == "flaky" and marker and not os.path.exists(marker):
            open(marker, "w").close()
            reply(rid, error={"code": -32603, "message": "Warming up"})
        else:
            reply(rid, new_session_result())
            if SCENARIO == "config":
                update({"sessionUpdate": "available_commands_update", "availableCommands": [
                    {"name": "compact", "description": "Summarize the conversation",
                     "input": {"hint": "<optional instructions>"}},
                    {"name": "init", "description": "Write a CLAUDE.md", "input": None},
                ]})
    elif method == "session/prompt":
        run_prompt(rid, params)
    elif method == "session/set_config_option":
        set_config_option(rid, params)
    elif method == "session/set_mode" and SCENARIO in ("config", "legacy"):
        mode = params.get("modeId")
        if mode not in [m["id"] for m in MODES]:
            reply(rid, error={"code": -32602, "message": "Invalid mode: %s" % mode})
            return
        if SCENARIO == "config":
            STATE["mode"] = mode
        else:
            LEGACY["mode"] = mode
        reply(rid, {})
    elif method == "session/set_model" and SCENARIO == "legacy":
        model = params.get("modelId")
        if model not in [m["value"] for m in MODELS]:
            reply(rid, error={"code": -32602, "message": "Invalid model: %s" % model})
            return
        LEGACY["model"] = model
        reply(rid, {})
    else:
        reply(rid, error={"code": -32601, "message": "Method not found: " + method})


def run_prompt(rid, params):
    text = "".join(block.get("text", "") for block in params.get("prompt", [])
                   if block.get("type") == "text")
    _cancelled.clear()
    if SCENARIO == "crash_prompt":
        sys.stderr.write("fatal: lost the model\n")
        sys.stderr.flush()
        os._exit(4)
    if SCENARIO == "config" and text == "notify":
        STATE["mode"] = "plan"
        update({"sessionUpdate": "current_mode_update", "currentModeId": "plan"})
        say("notified")
        reply(rid, {"stopReason": "end_turn"})
    elif SCENARIO in ("basic", "flaky"):
        say("Hello")
        say(" world")
        reply(rid, {"stopReason": "end_turn"})
    elif SCENARIO == "tools":
        path = text.split(" ", 1)[1] if " " in text else "/nowhere.txt"
        say("Looking.", "agent_thought_chunk")
        update({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read notes",
                "kind": "read", "status": "pending",
                "locations": [{"path": path, "line": 3}], "rawInput": {"path": path}})
        update({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
                "status": "completed", "title": "Read notes (done)"})
        update({"sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": "ignored"}})
        update({"sessionUpdate": "plan", "entries": [
            {"content": "Look", "priority": "high", "status": "completed"},
            {"content": "Edit", "priority": "medium", "status": "in_progress"}]})
        say("Done.")
        reply(rid, {"stopReason": "end_turn"})
    elif SCENARIO == "permission":
        answer = call("session/request_permission", {
            "sessionId": SESSION,
            "toolCall": {"toolCallId": "t2", "title": "Run the tests", "kind": "execute"},
            "options": [{"optionId": "yes", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "no", "name": "Reject", "kind": "reject_once"}]})
        outcome = (answer.get("result") or {}).get("outcome") or {}
        if outcome.get("outcome") == "selected":
            say("Permission: " + outcome.get("optionId", ""))
        else:
            say("Permission: cancelled")
        reply(rid, {"stopReason": "cancelled" if _cancelled.is_set() else "end_turn"})
    elif SCENARIO == "fs":
        words = text.split(" ", 1)
        if words[0] == "read":
            answer = call("fs/read_text_file", {"sessionId": SESSION, "path": words[1]})
            say("read: " + message_text(answer, "content"))
        elif words[0] == "slice":
            path, line, limit = text.split(" ")[1:4]
            answer = call("fs/read_text_file", {"sessionId": SESSION, "path": path,
                                                "line": int(line), "limit": int(limit)})
            say("slice: " + message_text(answer, "content"))
        elif words[0] == "write":
            head, _, body = words[1].partition("\n")
            answer = call("fs/write_text_file", {"sessionId": SESSION, "path": head,
                                                 "content": body})
            say("wrote" if "result" in answer else "write failed")
        reply(rid, {"stopReason": "end_turn"})
    elif SCENARIO == "unknown":
        answer = call("x/unknown", {})
        say("code %s" % (answer.get("error") or {}).get("code"))
        reply(rid, {"stopReason": "end_turn"})
    elif SCENARIO == "hang":
        say("waiting")
        _cancelled.wait(10)
        reply(rid, {"stopReason": "cancelled"})
    elif SCENARIO == "mcp":
        say(json.dumps(MCP[0]))
        reply(rid, {"stopReason": "end_turn"})
    elif SCENARIO == "cwd":
        say(CWD[0] or "")
        reply(rid, {"stopReason": "end_turn"})
    else:
        reply(rid, {"stopReason": "end_turn"})


def message_text(answer, key):
    if "error" in answer:
        return "error " + answer["error"]["message"]
    return answer["result"][key]


def main():
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        msg = json.loads(raw)
        if "method" in msg and "id" in msg:
            threading.Thread(target=handle, args=(msg,), daemon=True).start()
        elif "method" in msg:
            if msg["method"] == "session/cancel":
                _cancelled.set()
        else:
            with _waiting_lock:
                entry = _waiting.pop(msg.get("id"), None)
            if entry is not None:
                entry[1]["message"] = msg
                entry[0].set()


if __name__ == "__main__":
    main()
