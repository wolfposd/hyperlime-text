#!/usr/bin/env python3
"""Hyperlime MCP bridge: stdio to the editor's MCP server (stdlib only).

Usage: ``python3 mcp_bridge.py URL``, with the bearer token in the
``HYPERLIME_MCP_TOKEN`` environment variable. Reads newline-delimited JSON-RPC
messages from stdin, POSTs each to URL, and writes each response to stdout as
one line. Notifications (answered with 202) write nothing. Requests are
forwarded concurrently, so a slow tool call does not hold up the others. Exits
when stdin reaches EOF, after the outstanding requests have answered.

Used for ACP agents that do not accept HTTP MCP servers (see
``editor_mcp.acp_mcp_servers``). Runs as a separate process, so it imports
nothing from the plugin host.
"""

import json
import os
import sys
import threading
import urllib.error
import urllib.request

TOKEN_ENV = "HYPERLIME_MCP_TOKEN"
TIMEOUT = 120  # seconds; a tool call may wait for the editor's main thread


def _error(msg_id, code, message):
    return {"jsonrpc": "2.0", "id": msg_id, "error": {"code": code, "message": message}}


class Bridge(object):
    def __init__(self, url, token, out, err):
        self.url = url
        self.token = token
        self.out = out
        self.err = err
        self._out_lock = threading.Lock()
        # No proxy: the editor is on 127.0.0.1 and must not go through one.
        self._opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def write(self, obj):
        line = json.dumps(obj, separators=(",", ":"), ensure_ascii=False) + "\n"
        with self._out_lock:
            self.out.write(line.encode("utf-8"))
            self.out.flush()

    def forward(self, raw):
        try:
            message = json.loads(raw.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            self.write(_error(None, -32700, "parse error"))
            return
        msg_id = message.get("id") if isinstance(message, dict) else None
        request = urllib.request.Request(
            self.url, data=json.dumps(message).encode("utf-8"), method="POST",
            headers={"Content-Type": "application/json",
                     "Accept": "application/json",
                     "Authorization": "Bearer " + self.token})
        try:
            with self._opener.open(request, timeout=TIMEOUT) as resp:
                body = resp.read()
        except urllib.error.HTTPError as exc:
            body = b""
            detail = "HTTP %d from the Hyperlime editor" % exc.code
        except (urllib.error.URLError, OSError) as exc:
            body = b""
            detail = "cannot reach the Hyperlime editor: %s" % exc
        else:
            detail = None
        if detail is not None:
            self.err.write("hyperlime-mcp: %s\n" % detail)
            self.err.flush()
            if msg_id is not None:
                self.write(_error(msg_id, -32603, detail))
            return
        if not body.strip():
            return  # 202: a notification
        try:
            reply = json.loads(body.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            if msg_id is not None:
                self.write(_error(msg_id, -32603, "invalid response from the editor"))
            return
        self.write(reply)

    def run(self, stdin):
        threads = []
        for raw in stdin:
            raw = raw.strip()
            if not raw:
                continue
            worker = threading.Thread(target=self.forward, args=(raw,))
            worker.start()
            threads.append(worker)
        for worker in threads:
            worker.join()


def main(argv):
    if len(argv) != 2:
        sys.stderr.write("usage: mcp_bridge.py URL  (token in %s)\n" % TOKEN_ENV)
        return 2
    token = os.environ.get(TOKEN_ENV, "")
    if not token:
        sys.stderr.write("hyperlime-mcp: %s is not set\n" % TOKEN_ENV)
        return 2
    bridge = Bridge(argv[1], token, sys.stdout.buffer, sys.stderr)
    try:
        bridge.run(sys.stdin.buffer)
    except BrokenPipeError:
        return 0
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
