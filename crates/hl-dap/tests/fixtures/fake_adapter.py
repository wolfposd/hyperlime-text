#!/usr/bin/env python3
"""A fake debug adapter for Hyperlime's tests.

It speaks just enough of the Debug Adapter Protocol to drive a client
through a whole session: initialize, launch, setBreakpoints,
setExceptionBreakpoints, configurationDone, threads, stackTrace, scopes,
variables, continue, next, stepIn, stepOut, pause, terminate, disconnect.

The "program" it debugs is a text file run line by line:

    x = 5          assigns a local (shown in the Locals scope)
    print hello    writes "hello" to stdout (an output event)
    anything else  does nothing

A breakpoint stops before its line runs. Breakpoints on lines past the end
are not verified. `stopOnEntry` stops before line 1. Like debugpy, the
launch request is answered only after configurationDone.

Usage: fake_adapter.py            (stdio)
       fake_adapter.py --port N   (serves one client on 127.0.0.1:N)
"""

import json
import socket
import sys


class Adapter:
    def __init__(self, rfile, wfile):
        self.rfile = rfile
        self.wfile = wfile
        self.seq = 0
        self.lines = []
        self.path = ""
        self.breakpoints = {}  # path -> {line: condition}
        self.current = 0  # 1-based line about to run; 0 before start
        self.locals = {}
        self.launch_seq = None
        self.stop_on_entry = False
        self.done = False

    # ---- wire -----------------------------------------------------------

    def read(self):
        length = None
        while True:
            line = self.rfile.readline()
            if not line:
                return None
            line = line.decode("utf-8").strip()
            if not line:
                if length is not None:
                    break
                continue
            name, _, value = line.partition(":")
            if name.strip().lower() == "content-length":
                length = int(value.strip())
        body = self.rfile.read(length)
        return json.loads(body.decode("utf-8"))

    def write(self, msg):
        self.seq += 1
        msg["seq"] = self.seq
        body = json.dumps(msg).encode("utf-8")
        self.wfile.write(b"Content-Length: %d\r\n\r\n" % len(body))
        self.wfile.write(body)
        self.wfile.flush()

    def respond(self, req, body=None, success=True, message=None):
        msg = {
            "type": "response",
            "request_seq": req["seq"],
            "success": success,
            "command": req["command"],
        }
        if body is not None:
            msg["body"] = body
        if message is not None:
            msg["message"] = message
        self.write(msg)

    def event(self, name, body=None):
        msg = {"type": "event", "event": name}
        if body is not None:
            msg["body"] = body
        self.write(msg)

    # ---- the program ------------------------------------------------------

    def bp_lines(self):
        return self.breakpoints.get(self.path, {})

    def execute(self, n):
        text = self.lines[n - 1].strip()
        if text.startswith("print "):
            self.event("output", {"category": "stdout", "output": text[6:] + "\n"})
        elif "=" in text:
            name, _, value = text.partition("=")
            self.locals[name.strip()] = value.strip()

    def stop(self, reason):
        self.event("stopped", {"reason": reason, "threadId": 1, "allThreadsStopped": True})

    def finish(self):
        self.event("exited", {"exitCode": 0})
        self.event("terminated")

    def run(self, step):
        """Runs from the current line: one line for a step, else to the next
        breakpoint or the end."""
        n = max(self.current, 1)
        first = True
        while n <= len(self.lines):
            if not first and n in self.bp_lines():
                self.current = n
                self.stop("breakpoint")
                return
            if not first and step:
                self.current = n
                self.stop("step")
                return
            if first and self.current == 0 and n in self.bp_lines():
                self.current = n
                self.stop("breakpoint")
                return
            self.execute(n)
            first = False
            n += 1
        self.current = 0
        self.finish()

    # ---- requests ---------------------------------------------------------

    def handle(self, req):
        cmd = req["command"]
        args = req.get("arguments") or {}
        if cmd == "initialize":
            self.respond(
                req,
                {
                    "supportsConfigurationDoneRequest": True,
                    "supportsConditionalBreakpoints": True,
                    "supportsTerminateRequest": True,
                    "exceptionBreakpointFilters": [
                        {"filter": "raised", "label": "Raised Exceptions"}
                    ],
                },
            )
            self.event("initialized")
            print("fake adapter initialized", file=sys.stderr, flush=True)
        elif cmd == "launch":
            self.path = args.get("program", "")
            try:
                with open(self.path, encoding="utf-8") as f:
                    self.lines = f.read().splitlines()
            except OSError as e:
                self.respond(req, success=False, message="cannot read program: %s" % e)
                return
            self.stop_on_entry = bool(args.get("stopOnEntry"))
            self.event("output", {"category": "console", "output": "launching %s\n" % self.path})
            if args.get("args"):
                self.event("output", {"category": "console", "output": "args: %s\n" % " ".join(args["args"])})
            self.launch_seq = req
        elif cmd == "setBreakpoints":
            path = args["source"]["path"]
            bps = args.get("breakpoints", [])
            self.breakpoints[path] = {b["line"]: b.get("condition") for b in bps}
            count = len(self.lines) if path == self.path else 10 ** 6
            out = []
            for i, b in enumerate(bps):
                ok = b["line"] <= count
                bp = {"id": i + 1, "verified": ok, "line": b["line"]}
                if not ok:
                    bp["message"] = "line %d is past the end" % b["line"]
                out.append(bp)
            self.respond(req, {"breakpoints": out})
        elif cmd == "setExceptionBreakpoints":
            self.respond(req, {})
        elif cmd == "configurationDone":
            self.respond(req)
            if self.launch_seq is not None:
                self.respond(self.launch_seq)
                self.launch_seq = None
            self.event("thread", {"reason": "started", "threadId": 1})
            if self.stop_on_entry:
                self.current = 1
                self.stop("entry")
            else:
                self.run(step=False)
        elif cmd == "threads":
            self.respond(req, {"threads": [{"id": 1, "name": "MainThread"}]})
        elif cmd == "stackTrace":
            source = {"name": self.path.replace("\\", "/").split("/")[-1], "path": self.path}
            frames = [
                {"id": 1, "name": "main", "source": source, "line": self.current, "column": 1},
                {"id": 2, "name": "<module>", "source": source, "line": 1, "column": 1},
            ]
            self.respond(req, {"stackFrames": frames, "totalFrames": 2})
        elif cmd == "scopes":
            self.respond(
                req,
                {
                    "scopes": [
                        {"name": "Locals", "variablesReference": 1, "expensive": False},
                        {"name": "Globals", "variablesReference": 3, "expensive": True},
                    ]
                },
            )
        elif cmd == "variables":
            ref = args["variablesReference"]
            if ref == 1:
                vs = [
                    {"name": k, "value": v, "type": "int", "variablesReference": 0}
                    for k, v in sorted(self.locals.items())
                ]
                vs.append({"name": "obj", "value": "Obj(a=1, b='two')", "type": "Obj", "variablesReference": 2})
            elif ref == 2:
                vs = [
                    {"name": "a", "value": "1", "type": "int", "variablesReference": 0},
                    {"name": "b", "value": "'two'", "type": "str", "variablesReference": 0},
                ]
            else:
                vs = [{"name": "__name__", "value": "'__main__'", "variablesReference": 0}]
            self.respond(req, {"variables": vs})
        elif cmd in ("continue", "next", "stepIn", "stepOut"):
            if cmd == "continue":
                self.respond(req, {"allThreadsContinued": True})
            else:
                self.respond(req)
            self.run(step=cmd in ("next", "stepIn"))
        elif cmd == "pause":
            self.respond(req)
            self.stop("pause")
        elif cmd == "terminate":
            self.respond(req)
            self.finish()
        elif cmd == "disconnect":
            self.respond(req)
            self.done = True
        else:
            self.respond(req, success=False, message="unsupported: %s" % cmd)

    def serve(self):
        while not self.done:
            msg = self.read()
            if msg is None:
                break
            if msg.get("type") == "request":
                self.handle(msg)


def main():
    if len(sys.argv) >= 3 and sys.argv[1] == "--port":
        server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        if sys.platform != "win32":
            # On Windows SO_REUSEADDR lets a second socket bind a port that is
            # already in use, which hides port clashes instead of failing.
            server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(("127.0.0.1", int(sys.argv[2])))
        server.listen(1)
        conn, _ = server.accept()
        f = conn.makefile("rwb")
        Adapter(f, f).serve()
        conn.close()
        server.close()
    else:
        Adapter(sys.stdin.buffer, sys.stdout.buffer).serve()


if __name__ == "__main__":
    main()
