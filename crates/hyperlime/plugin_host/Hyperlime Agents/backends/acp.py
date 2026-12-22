"""The ACP client backend: a coding agent over the Agent Client Protocol.

ACP (agentclientprotocol.com) is JSON-RPC 2.0 with one JSON object per line
over the agent subprocess's stdin and stdout; its stderr is logs. This
backend starts the agent named in the ``acp_agents`` setting (Claude Code,
Codex, Gemini CLI, Mistral Vibe, ...) and uses the login that agent already
has, so the editor never handles those credentials. One subprocess serves
one chat; it starts on the first prompt, so opening a chat is instant.

Pieces, each usable on its own:

* :func:`extended_path`, :func:`resolve_command`: find the agent's
  executable when the editor was started outside a shell (macOS Dock).
* :class:`AcpConnection`: the process and JSON-RPC framing (requests and
  their replies, notifications, incoming requests, the stderr tail).
* :func:`events_for_update`: a ``session/update`` payload in backend events.
* :class:`AcpBackend` and :class:`AcpSession`.
* :class:`DiskFiles`: the file access the agent gets without an editor.
"""

import collections
import itertools
import json
import os
import shutil
import signal
import subprocess
import threading

from .base import (AgentBackend, AgentSession, Done, Error, Plan, PermissionRequest,
                   TextDelta, Thinking, ToolCall, ToolCallUpdate, once)

PROTOCOL_VERSION = 1
STARTUP_TIMEOUT = 120.0    # seconds; npx may download the agent on its first run
STOP_WAIT = 1.0            # seconds between terminate and kill
STDERR_LINES = 50          # kept for error messages
TAIL_LINES = 12            # shown in an error message
AUTH_ERROR = -32000        # the agent's "login required" reply to session/new
METHOD_NOT_FOUND = -32601
INVALID_PARAMS = -32602
INTERNAL_ERROR = -32603

EXTRA_PATH_DIRS = ("/opt/homebrew/bin", "/usr/local/bin", "~/.local/bin",
                   "~/.npm-global/bin", "~/.volta/bin", "~/.bun/bin")
INSTALL_HINTS = {
    "npx": "It comes with Node.js: install Node.js, then restart Hyperlime.",
    "npm": "It comes with Node.js: install Node.js, then restart Hyperlime.",
    "node": "Install Node.js, then restart Hyperlime.",
}
TOOL_KINDS = ("read", "edit", "delete", "move", "search", "execute", "think", "fetch", "other")
TOOL_STATUSES = ("pending", "in_progress", "completed", "failed")
CANCELLED_OUTCOME = {"outcome": {"outcome": "cancelled"}}

_permission_ids = itertools.count(1)


# ---------------------------------------------------------------------------
# Finding the agent's executable
# ---------------------------------------------------------------------------

def extended_path(current=None):
    """``current`` (default: the PATH of this process) followed by the usual
    tool directories that GUI apps often do not inherit, without repeats."""
    if current is None:
        current = os.environ.get("PATH", "")
    parts = [p for p in current.split(os.pathsep) if p]
    for extra in EXTRA_PATH_DIRS:
        parts.append(os.path.expanduser(extra))
    seen = []
    for part in parts:
        if part not in seen:
            seen.append(part)
    return os.pathsep.join(seen)


def resolve_command(name, path):
    """The full path of the executable ``name`` on ``path``, or None."""
    return shutil.which(name, path=path)


def child_env(extra=None):
    """This process's environment, with the extended PATH (npx needs node) and
    the agent's own ``env`` entries on top."""
    env = dict(os.environ)
    env["PATH"] = extended_path(env.get("PATH", ""))
    for key, value in (extra or {}).items():
        env[str(key)] = str(value)
    return env


def _not_found_message(name):
    hint = INSTALL_HINTS.get(name, "Install it, then restart Hyperlime. Hyperlime may not "
                                    "see the same PATH as your terminal; set the agent's "
                                    "\"command\" to a full path if needed.")
    return "Could not find `%s`. %s" % (name, hint)


# ---------------------------------------------------------------------------
# Errors
# ---------------------------------------------------------------------------

class AcpError(Exception):
    """An error reply from the agent, or a failure of the connection."""

    def __init__(self, code, message, data=None):
        Exception.__init__(self, message)
        self.code = code
        self.message = message
        self.data = data


class AcpLaunchError(AcpError):
    """The agent could not be started; ``kind`` is "not_found", "launch" or
    "config"."""

    def __init__(self, kind, message):
        AcpError.__init__(self, None, message)
        self.kind = kind


class AgentExited(AcpError):
    """The agent process ended; the message carries its last stderr lines."""


class AcpTimeout(AcpError):
    """The agent did not answer a request in time."""


# ---------------------------------------------------------------------------
# The connection
# ---------------------------------------------------------------------------

class _Slot(object):
    """A request waiting for its reply."""

    def __init__(self):
        self.event = threading.Event()
        self.result = None
        self.error = None

    def fulfil(self, result=None, error=None):
        self.result = result
        self.error = error
        self.event.set()


class AcpConnection(object):
    """One agent subprocess and its JSON-RPC stream.

    ``on_request(method, params, reply)`` handles requests from the agent; it
    runs on its own thread and may answer later by calling ``reply(result=...)``
    or ``reply(error=(code, message))`` (only the first call counts). Without a
    handler every such request gets "method not found". ``on_notification(method,
    params)`` runs on the reader thread, so it must not block.
    """

    def __init__(self, command, cwd=None, env=None, on_request=None, on_notification=None):
        if not isinstance(command, (list, tuple)) or not command \
                or not all(isinstance(arg, str) for arg in command):
            raise AcpLaunchError("config", "The agent's \"command\" must be a non-empty list "
                                           "of strings in the Hyperlime Agents settings.")
        self.command = list(command)
        self.cwd = cwd
        self.env = dict(env or {})
        self.exited = False
        self._on_request = on_request
        self._on_notification = on_notification
        self._proc = None
        self._write_lock = threading.Lock()
        self._lock = threading.Lock()
        self._pending = {}
        self._next_id = 0
        self._stderr = collections.deque(maxlen=STDERR_LINES)
        self._stderr_thread = None
        self._closed = False
        self._exit_message = None

    # -- lifecycle ------------------------------------------------------------

    def start(self):
        """Starts the process. Raises :class:`AcpLaunchError`."""
        name = self.command[0]
        path = resolve_command(name, extended_path())
        if path is None:
            raise AcpLaunchError("not_found", _not_found_message(name))
        try:
            self._proc = subprocess.Popen(
                [path] + self.command[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, cwd=self.cwd, env=child_env(self.env),
                start_new_session=(os.name == "posix"))
        except OSError as exc:
            raise AcpLaunchError("launch", "Could not start `%s`: %s" % (name, exc))
        self._stderr_thread = threading.Thread(target=self._read_stderr, name="hl-acp-stderr",
                                               daemon=True)
        self._stderr_thread.start()
        threading.Thread(target=self._read_stdout, name="hl-acp-stdout", daemon=True).start()

    def close(self):
        """Ends the agent: closes its stdin, then terminates it (killed if it
        does not stop within ``STOP_WAIT``). Returns at once."""
        with self._lock:
            if self._closed:
                return
            self._closed = True
        proc = self._proc
        if proc is None:
            return
        try:
            proc.stdin.close()
        except (OSError, ValueError):
            pass
        threading.Thread(target=_stop_process, args=(proc,), name="hl-acp-stop",
                         daemon=True).start()

    def stderr_tail(self, lines=TAIL_LINES):
        """The last ``lines`` lines the agent wrote to stderr."""
        return "\n".join(list(self._stderr)[-lines:])

    # -- requests and notifications ----------------------------------------------

    def request(self, method, params=None, timeout=None):
        """Sends a request and returns its result. Raises :class:`AcpError` for
        an error reply, :class:`AgentExited` if the process ends first and
        :class:`AcpTimeout` after ``timeout`` seconds (None waits)."""
        slot = _Slot()
        with self._lock:
            if self.exited or self._closed:
                raise self._gone()
            self._next_id += 1
            rid = self._next_id
            self._pending[rid] = slot
        try:
            self._send({"jsonrpc": "2.0", "id": rid, "method": method,
                        "params": params or {}})
        except AcpError:
            with self._lock:
                self._pending.pop(rid, None)
            raise
        if not slot.event.wait(timeout):
            with self._lock:
                self._pending.pop(rid, None)
            raise AcpTimeout(None, "The agent did not answer %s in time." % method)
        if slot.error is not None:
            raise slot.error
        return slot.result

    def notify(self, method, params=None):
        """Sends a notification (no reply expected)."""
        self._send({"jsonrpc": "2.0", "method": method, "params": params or {}})

    # -- internals ------------------------------------------------------------

    def _gone(self):
        if self._exit_message is not None:
            return AgentExited(None, self._exit_message)
        return AcpError(None, "The connection to the agent is closed.")

    def _send(self, body):
        data = (json.dumps(body) + "\n").encode("utf-8")
        with self._write_lock:
            try:
                self._proc.stdin.write(data)
                self._proc.stdin.flush()
            except (OSError, ValueError, AttributeError):
                raise self._gone()

    def _log(self, text):
        self._stderr.append("[acp] " + text)

    def _read_stdout(self):
        try:
            for raw in iter(self._proc.stdout.readline, b""):
                line = raw.strip()
                if not line:
                    continue
                try:
                    message = json.loads(line.decode("utf-8"))
                except ValueError:
                    self._log("not JSON on stdout: %s" % line[:200].decode("utf-8", "replace"))
                    continue
                if isinstance(message, dict):
                    self._dispatch(message)
        except (OSError, ValueError):
            pass
        finally:
            self._finish()

    def _read_stderr(self):
        try:
            for raw in iter(self._proc.stderr.readline, b""):
                text = raw.decode("utf-8", "replace").rstrip()
                if text:
                    self._stderr.append(text)
        except (OSError, ValueError):
            pass

    def _dispatch(self, message):
        method = message.get("method")
        if method is not None and "id" in message:
            self._incoming_request(message["id"], method, message.get("params") or {})
        elif method is not None:
            if self._on_notification is not None:
                try:
                    self._on_notification(method, message.get("params") or {})
                except Exception as exc:  # a bad update must not kill the reader
                    self._log("notification %s failed: %s" % (method, exc))
        elif "id" in message:
            with self._lock:
                slot = self._pending.pop(message["id"], None)
            if slot is None:
                return
            err = message.get("error")
            if isinstance(err, dict):
                slot.fulfil(error=AcpError(err.get("code"), str(err.get("message", "")),
                                           err.get("data")))
            else:
                slot.fulfil(result=message.get("result"))

    def _incoming_request(self, rid, method, params):
        def send_reply(result=None, error=None):
            if error is not None:
                body = {"jsonrpc": "2.0", "id": rid,
                        "error": {"code": error[0], "message": error[1]}}
            else:
                body = {"jsonrpc": "2.0", "id": rid, "result": result}
            try:
                self._send(body)
            except AcpError:
                pass  # the agent is gone; nobody is waiting for this
        reply = once(send_reply)
        if self._on_request is None:
            reply(error=(METHOD_NOT_FOUND, "Method not found: %s" % method))
            return
        threading.Thread(target=self._run_request, args=(method, params, reply),
                         name="hl-acp-request", daemon=True).start()

    def _run_request(self, method, params, reply):
        try:
            self._on_request(method, params, reply)
        except AcpError as exc:
            code = exc.code if isinstance(exc.code, int) else INTERNAL_ERROR
            reply(error=(code, exc.message))
        except Exception as exc:
            reply(error=(INTERNAL_ERROR, "Internal error: %s" % (exc,)))

    def _finish(self):
        """The stdout stream ended: the process is gone. Fails what waits."""
        code = None
        try:
            code = self._proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            pass
        if self._stderr_thread is not None:
            self._stderr_thread.join(1.0)  # so the tail in the message is complete
        _close_pipes(self._proc)
        tail = self.stderr_tail()
        message = "The agent process exited%s." % ("" if code is None else " with code %s" % code)
        if tail:
            message += "\nLast output from the agent:\n" + tail
        with self._lock:
            self.exited = True
            self._exit_message = message
            pending = list(self._pending.values())
            self._pending.clear()
        for slot in pending:
            slot.fulfil(error=AgentExited(None, message))


def _stop_process(proc):
    _send_signal(proc, "terminate")
    try:
        proc.wait(STOP_WAIT)
    except subprocess.TimeoutExpired:
        _send_signal(proc, "kill")
        try:
            proc.wait(STOP_WAIT)
        except subprocess.TimeoutExpired:
            return  # not reaped; the pipes stay open until it is
    _close_pipes(proc)


def _close_pipes(proc):
    """Closes the pipes of an agent that has ended (the reader threads are
    done with them by then)."""
    for stream in (proc.stdin, proc.stdout, proc.stderr):
        try:
            if stream is not None:
                stream.close()
        except OSError:
            pass


def _send_signal(proc, action):
    """Signals the agent's whole process group (npx starts a node child)."""
    try:
        if os.name == "posix":
            os.killpg(proc.pid, signal.SIGTERM if action == "terminate" else signal.SIGKILL)
        else:
            getattr(proc, action)()
    except OSError:
        pass  # already gone


# ---------------------------------------------------------------------------
# session/update in backend events
# ---------------------------------------------------------------------------

def events_for_update(update):
    """The backend events for one ``session/update`` payload (a dict with
    ``sessionUpdate``). Unknown kinds give no events."""
    if not isinstance(update, dict):
        return []
    kind = update.get("sessionUpdate")
    if kind in ("agent_message_chunk", "agent_thought_chunk"):
        text = _chunk_text(update.get("content"))
        if not text:
            return []
        return [TextDelta(text) if kind == "agent_message_chunk" else Thinking(text)]
    if kind == "tool_call":
        return [ToolCall(_text(update.get("toolCallId")), _text(update.get("title")) or "Tool call",
                         kind=_choice(update.get("kind"), TOOL_KINDS, "other"),
                         status=_choice(update.get("status"), TOOL_STATUSES, "pending"),
                         locations=locations_of(update.get("locations")),
                         raw_input=update.get("rawInput"),
                         content=content_of(update.get("content")))]
    if kind == "tool_call_update":
        fields = {}
        if isinstance(update.get("title"), str):
            fields["title"] = update["title"]
        if update.get("kind") in TOOL_KINDS:
            fields["kind"] = update["kind"]
        if update.get("status") in TOOL_STATUSES:
            fields["status"] = update["status"]
        if "locations" in update:
            fields["locations"] = locations_of(update.get("locations"))
        if "rawInput" in update:
            fields["raw_input"] = update["rawInput"]
        if isinstance(update.get("content"), list):
            fields["content"] = content_of(update["content"])
        return [ToolCallUpdate(_text(update.get("toolCallId")), fields)]
    if kind == "plan":
        return [Plan(plan_entries(update.get("entries")))]
    return []


def locations_of(raw):
    """ACP tool call locations as ``{"path", "line"}`` dicts (line is 1-based
    or None); entries without a string path are dropped."""
    out = []
    for item in raw if isinstance(raw, list) else []:
        if not isinstance(item, dict) or not isinstance(item.get("path"), str):
            continue
        line = item.get("line")
        if not isinstance(line, int) or isinstance(line, bool) or line < 1:
            line = None
        out.append({"path": item["path"], "line": line})
    return out


def content_of(raw):
    """ACP tool call content as ``{"type": "text", "text"}`` and ``{"type":
    "diff", "path", "old", "new"}`` items; other kinds (images, terminals)
    are dropped."""
    out = []
    for item in raw if isinstance(raw, list) else []:
        if not isinstance(item, dict):
            continue
        if item.get("type") == "content":
            text = _chunk_text(item.get("content"))
            if text:
                out.append({"type": "text", "text": text})
        elif item.get("type") == "diff" and isinstance(item.get("newText"), str):
            old = item.get("oldText")
            out.append({"type": "diff", "path": _text(item.get("path")),
                        "old": old if isinstance(old, str) else None,
                        "new": item["newText"]})
    return out


def plan_entries(raw):
    out = []
    for item in raw if isinstance(raw, list) else []:
        if isinstance(item, dict):
            out.append({"content": _text(item.get("content")),
                        "priority": _text(item.get("priority")) or "medium",
                        "status": _text(item.get("status")) or "pending"})
    return out


def _chunk_text(content):
    if isinstance(content, dict) and content.get("type") == "text":
        return _text(content.get("text"))
    return ""


def _text(value):
    return value if isinstance(value, str) else ""


def _choice(value, allowed, default):
    return value if value in allowed else default


def slice_lines(text, line=None, limit=None):
    """The part of ``text`` that ``fs/read_text_file`` asks for: ``line`` is
    1-based, ``limit`` a number of lines."""
    lines = text.splitlines(True)
    start = line - 1 if isinstance(line, int) and not isinstance(line, bool) and line > 0 else 0
    if isinstance(limit, int) and not isinstance(limit, bool) and limit > 0:
        return "".join(lines[start:start + limit])
    return "".join(lines[start:])


# ---------------------------------------------------------------------------
# Files
# ---------------------------------------------------------------------------

class DiskFiles(object):
    """The agent's file access without an editor: the files on disk. The
    editor supplies an object with the same two methods (see ``chat``)."""

    def read_text(self, path):
        with open(path, "r", encoding="utf-8", errors="replace", newline="") as fh:
            return fh.read()

    def write_text(self, path, content):
        parent = os.path.dirname(path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="") as fh:
            fh.write(content)


def _absolute(path):
    if not isinstance(path, str) or not os.path.isabs(path):
        raise AcpError(INVALID_PARAMS, "The path must be absolute: %r" % (path,))
    return path


# ---------------------------------------------------------------------------
# Backend and session
# ---------------------------------------------------------------------------

class AcpBackend(AgentBackend):
    """One ACP agent from the ``acp_agents`` setting. ``agent_config`` has
    ``title``, ``command`` (argv list), ``env`` (optional) and ``login_hint``."""

    name = "acp"

    def __init__(self, agent_key, agent_config=None, config=None):
        AgentBackend.__init__(self, config)
        self.agent_key = agent_key
        self.agent = dict(agent_config or {})
        self.title = self.agent.get("title") or agent_key

    def start_session(self, context=None):
        return AcpSession(self, context)


class AcpSession(AgentSession):
    """A chat with one agent subprocess. ``context`` may carry ``cwd`` (the
    project directory the agent works in) and ``files`` (an object with
    ``read_text(path)`` and ``write_text(path, text)``; default: the disk)."""

    def __init__(self, backend, context=None):
        AgentSession.__init__(self, backend, context)
        self._conn = None
        self._session_id = None
        self._closed = False
        self._turn = None
        self._permissions = {}  # request id -> PermissionRequest
        self._state_lock = threading.Lock()

    # -- AgentSession ---------------------------------------------------------

    def run_turn(self, text, turn):
        with self._state_lock:
            self._turn = turn
        try:
            final = self._run(text, turn)
        finally:
            # Before the turn is finished: a next prompt must not see this turn's
            # permissions or be cleared by this turn's cleanup.
            self._answer_permissions()
            with self._state_lock:
                if self._turn is turn:
                    self._turn = None
        turn.finish(final)

    def _run(self, text, turn):
        """The turn's final event: the prompt's stop reason, or an error."""
        try:
            conn, sid = self._ensure_started()
        except AcpError as exc:
            self._drop_connection()
            return Done("cancelled") if turn.cancelled else self._error_for(exc)
        if turn.cancelled:
            return Done("cancelled")
        try:
            result = conn.request("session/prompt", {
                "sessionId": sid,
                "prompt": [{"type": "text", "text": text}],
            })
        except AcpError as exc:
            if isinstance(exc, AgentExited) or conn.exited:
                self._drop_connection(conn)
            return Done("cancelled") if turn.cancelled else self._error_for(exc)
        stop = result.get("stopReason") if isinstance(result, dict) else None
        return Done("cancelled" if turn.cancelled else (stop or "end_turn"), {})

    def _on_cancel(self):
        self._answer_permissions()
        with self._state_lock:
            conn, sid = self._conn, self._session_id
        if conn is None:
            return
        if sid is None:
            conn.close()  # still starting: closing ends the wait for initialize
            return
        try:
            conn.notify("session/cancel", {"sessionId": sid})
        except AcpError:
            pass  # the agent is gone; the prompt will report it

    def close(self):
        with self._state_lock:
            self._closed = True
        self._answer_permissions()
        self._drop_connection()

    # -- starting the agent -------------------------------------------------

    def _ensure_started(self):
        with self._state_lock:
            conn, sid = self._conn, self._session_id
            if conn is not None and conn.exited:
                self._conn = conn = None
                self._session_id = sid = None
            if conn is not None and sid is not None:
                return conn, sid
        if conn is None:
            conn = AcpConnection(self.backend.agent.get("command"), cwd=self._cwd(),
                                 env=self.backend.agent.get("env"),
                                 on_request=self._on_request,
                                 on_notification=self._on_notification)
            conn.start()
            with self._state_lock:
                if self._closed:
                    conn.close()
                    raise AcpError(None, "The chat was closed.")
                self._conn = conn
        conn.request("initialize", {
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": {"fs": {"readTextFile": True, "writeTextFile": True},
                                   "terminal": False},
            "clientInfo": {"name": "hyperlime", "version": _client_version()},
        }, timeout=STARTUP_TIMEOUT)
        result = conn.request("session/new", {"cwd": self._cwd(), "mcpServers": []},
                              timeout=STARTUP_TIMEOUT)
        sid = result.get("sessionId") if isinstance(result, dict) else None
        if not isinstance(sid, str) or not sid:
            raise AcpError(None, "The agent did not start a session.")
        with self._state_lock:
            self._session_id = sid
        return conn, sid

    def _drop_connection(self, conn=None):
        """Forgets the connection ``conn`` (default: the current one) and ends
        it. A newer connection is left alone."""
        with self._state_lock:
            current = self._conn
            if conn is None or conn is current:
                target = current
                self._conn = None
                self._session_id = None
            else:
                target = conn
        if target is not None:
            target.close()

    def _cwd(self):
        cwd = self.context.get("cwd")
        if not cwd or not os.path.isdir(cwd):
            cwd = os.path.expanduser("~")
        return os.path.abspath(cwd)

    def _files(self):
        return self.context.get("files") or DiskFiles()

    def _error_for(self, exc):
        """The transcript error for a failed startup or prompt."""
        title = self.backend.title
        if isinstance(exc, AcpLaunchError):
            return Error(exc.message, exc.kind)
        if isinstance(exc, AgentExited):
            return Error(exc.message, "agent_exited")
        if isinstance(exc, AcpTimeout):
            return Error(exc.message, "timeout")
        if exc.code == AUTH_ERROR:
            hint = self.backend.agent.get("login_hint") or "Log in to the agent and try again."
            return Error("%s is not signed in. %s\n(%s)" % (title, hint, exc.message), "auth")
        return Error("%s: %s" % (title, exc.message), "protocol")

    # -- messages from the agent ---------------------------------------------

    def _current_turn(self):
        with self._state_lock:
            return self._turn

    def _on_notification(self, method, params):
        if method != "session/update":
            return
        turn = self._current_turn()
        if turn is None:
            return
        update = params.get("update") if isinstance(params, dict) else None
        for event in events_for_update(update):
            turn.emit(event)

    def _on_request(self, method, params, reply):
        if method == "session/request_permission":
            self._ask_permission(params, reply)
        elif method == "fs/read_text_file":
            path = _absolute(params.get("path"))
            text = self._read(path)
            reply(result={"content": slice_lines(text, params.get("line"), params.get("limit"))})
        elif method == "fs/write_text_file":
            path = _absolute(params.get("path"))
            content = params.get("content")
            if not isinstance(content, str):
                raise AcpError(INVALID_PARAMS, "content must be a string")
            self._files().write_text(path, content)
            reply(result=None)
        else:
            reply(error=(METHOD_NOT_FOUND, "Method not found: %s" % method))

    def _read(self, path):
        try:
            return self._files().read_text(path)
        except OSError as exc:
            raise AcpError(INTERNAL_ERROR, "Could not read %s: %s" % (path, exc))

    def _ask_permission(self, params, reply):
        tool = params.get("toolCall") if isinstance(params.get("toolCall"), dict) else {}
        options = [{"id": opt["optionId"], "name": _text(opt.get("name")),
                    "kind": _text(opt.get("kind"))}
                   for opt in (params.get("options") or [])
                   if isinstance(opt, dict) and isinstance(opt.get("optionId"), str)]
        request_id = "perm-%d" % next(_permission_ids)

        def answer(option_id):  # runs once, from PermissionRequest.respond
            with self._state_lock:
                self._permissions.pop(request_id, None)
            if option_id is None:
                reply(result=CANCELLED_OUTCOME)
            else:
                reply(result={"outcome": {"outcome": "selected", "optionId": option_id}})

        request = PermissionRequest(request_id, _text(tool.get("title")) or "Run a tool",
                                    options, answer)
        turn = self._current_turn()
        if turn is None:
            request.respond(None)
            return
        with self._state_lock:
            self._permissions[request_id] = request
        turn.emit(request)

    def _answer_permissions(self):
        """Answers every pending permission request as cancelled."""
        with self._state_lock:
            pending = list(self._permissions.values())
            self._permissions.clear()
        for request in pending:
            request.respond(None)


def _client_version():
    try:
        import sublime
        return str(sublime.version())
    except Exception:  # not running inside the editor (tests)
        return "0"
