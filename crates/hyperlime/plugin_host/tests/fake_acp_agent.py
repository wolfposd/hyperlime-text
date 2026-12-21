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
* ``crash``: exits during initialize, after writing to stderr.
* ``crash_prompt``: exits during the first prompt, after writing to stderr.
* ``auth``: ``session/new`` fails with the login-required error (-32000).
"""

import itertools
import json
import os
import sys
import threading

SCENARIO = sys.argv[1] if len(sys.argv) > 1 else "basic"
SESSION = "sess-1"
CWD = [None]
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


def handle(msg):
    method, rid = msg["method"], msg["id"]
    params = msg.get("params") or {}
    if method == "initialize":
        if SCENARIO == "crash":
            sys.stderr.write("fatal: the agent cannot start\n")
            sys.stderr.flush()
            os._exit(3)
        reply(rid, {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []})
    elif method == "session/new":
        CWD[0] = params.get("cwd")
        if SCENARIO == "auth":
            reply(rid, error={"code": -32000, "message": "Authentication required"})
        else:
            reply(rid, {"sessionId": SESSION})
    elif method == "session/prompt":
        run_prompt(rid, params)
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
    if SCENARIO == "basic":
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
