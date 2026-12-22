"""The ACP client backend: a coding agent over the Agent Client Protocol.

ACP (agentclientprotocol.com) is JSON-RPC 2.0 with one JSON object per line
over the agent subprocess's stdin and stdout; its stderr is logs. This
backend starts the agent named in the ``acp_agents`` setting (Claude Code,
Codex, Gemini CLI, Mistral Vibe, ...) and uses the login that agent already
has, so the editor never handles those credentials. One subprocess serves
one chat; it starts in the background when the chat opens (and again on a
prompt if that start failed), so the agent's options are known early.

The session starts in the background when the chat opens (``start``), so the
agent's options (model, effort, permission mode, ...) are known before the
first message. They come from ``configOptions`` of ``session/new`` (and its
``session/update`` changes); an agent without those gets the legacy ``modes``
and ``models`` as the options "mode" and "model".

Pieces, each usable on its own:

* :func:`extended_path`, :func:`resolve_command`: find the agent's
  executable when the editor was started outside a shell (macOS Dock).
* :class:`AcpConnection`: the process and JSON-RPC framing (requests and
  their replies, notifications, incoming requests, the stderr tail).
* :func:`events_for_update`: a ``session/update`` payload in backend events.
* :func:`config_options`, :func:`mode_option`, :func:`model_option`: the
  agent's options in the shape of ``base.make_option``.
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

from . import npm_adapters
from .base import (FAILED, IDLE, READY, STARTING, AgentBackend, AgentSession, Done, Error,
                   Plan, PermissionRequest, TextDelta, Thinking, ToolCall, ToolCallUpdate,
                   make_choice, make_option, once)

PROTOCOL_VERSION = 1
STARTUP_TIMEOUT = 120.0    # seconds; npx may download the agent on its first run
STOP_WAIT = 1.0            # seconds between terminate and kill
OPTION_TIMEOUT = 60.0      # seconds for a set-option request
STDERR_LINES = 50          # kept for error messages
TAIL_LINES = 12            # shown in an error message
AUTH_ERROR = -32000        # the agent's "login required" reply to session/new
METHOD_NOT_FOUND = -32601
INVALID_PARAMS = -32602
INTERNAL_ERROR = -32603

EXTRA_PATH_DIRS = ("/opt/homebrew/bin", "/usr/local/bin", "~/.local/bin",
                   "~/.npm-global/bin", "~/.volta/bin", "~/.bun/bin")
NODE_TOOLS = ("npx", "npm", "node")   # commands that need Node.js
MIN_NODE_MAJOR = 22                    # the ACP adapters need Node.js 22+
NODE_CHECK_TIMEOUT = 10.0              # seconds `node --version` may take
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


# ---------------------------------------------------------------------------
# Which Node.js runs an npx agent
# ---------------------------------------------------------------------------

_node_versions = {}   # node path -> major version (None: did not run)


def node_major(node):
    """The major version of the ``node`` program at ``node``, or None when it
    does not run. Remembered per path."""
    if node not in _node_versions:
        major = None
        try:
            out = subprocess.run([node, "--version"], stdin=subprocess.DEVNULL,
                                 stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                 timeout=NODE_CHECK_TIMEOUT, check=False).stdout
            text = out.decode("ascii", "replace").strip().lstrip("v")
            major = int(text.split(".")[0])
        except (OSError, ValueError, subprocess.SubprocessError):
            pass
        _node_versions[node] = major
    return _node_versions[node]


class NodeChoice(object):
    """How to run an agent whose command is ``npx``, ``npm`` or ``node``:
    ``bin`` is a folder to put first on its PATH (the Node.js that "Install
    Node.js" downloaded) or None for the user's own, and ``env`` the extra
    environment (npm's cache for the downloaded one)."""

    def __init__(self, bin=None, env=None):
        self.bin = bin
        self.env = dict(env or {})


def choose_node(path, installed):
    """Picks the Node.js for an npx agent. ``path`` is the PATH searched;
    ``installed`` what ``hyperlime.node_path()`` says (or None outside the
    editor). The user's ``node`` wins when it is version 22 or newer, then
    the downloaded one. Raises ``AcpLaunchError("no_node")`` when there is
    neither."""
    own = resolve_command("node", path)
    major = node_major(own) if own else None
    if major is not None and major >= MIN_NODE_MAJOR:
        return NodeChoice()
    info = installed if isinstance(installed, dict) else {}
    bin_dir = info.get("bin")
    if bin_dir and os.path.isdir(bin_dir):
        env = {"npm_config_cache": info["npm_cache"]} if info.get("npm_cache") else {}
        return NodeChoice(bin_dir, env)
    if own is None:
        found = "Node.js was not found"
    elif major is None:
        found = "`%s` does not run" % own
    else:
        found = "Node.js %d is too old (at %s)" % (major, own)
    if info.get("installable"):
        hint = ("Run \u201cInstall Node.js\u201d to download Node.js %s for Hyperlime, "
                "or install Node.js %d or newer yourself." % (info.get("version") or "",
                                                              MIN_NODE_MAJOR))
    else:
        hint = "Install Node.js %d or newer, then try again." % MIN_NODE_MAJOR
    raise AcpLaunchError("no_node", "This agent needs Node.js %d or newer: %s. %s"
                         % (MIN_NODE_MAJOR, found, hint))


def node_env(choice, env):
    """``(search path, env)`` for running a Node.js program with ``choice``:
    its ``bin`` folder first on both, its npm cache unless ``env`` names one."""
    search = extended_path()
    env = dict(env or {})
    if choice.bin:
        search = os.pathsep.join([choice.bin, search])
        env = dict(choice.env, **env)
        env["PATH"] = os.pathsep.join([choice.bin, env.get("PATH") or extended_path()])
    return search, env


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

    def __init__(self, command, cwd=None, env=None, on_request=None, on_notification=None,
                 node=None):
        if not isinstance(command, (list, tuple)) or not command \
                or not all(isinstance(arg, str) for arg in command):
            raise AcpLaunchError("config", "The agent's \"command\" must be a non-empty list "
                                           "of strings in the Hyperlime Agents settings.")
        self.command = list(command)
        self.cwd = cwd
        self.env = dict(env or {})
        self.exited = False
        self._node = node  # () -> hyperlime.node_path(), for npx agents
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
        search, env = extended_path(), dict(self.env or {})
        if os.path.basename(name) in NODE_TOOLS and not os.path.isabs(name):
            choice = choose_node(search, self._node() if self._node else None)
            search, env = node_env(choice, env)
        path = resolve_command(name, search)
        if path is None:
            raise AcpLaunchError("not_found", _not_found_message(name))
        try:
            self._proc = subprocess.Popen(
                [path] + self.command[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, cwd=self.cwd, env=child_env(env),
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


def available_commands(raw):
    """An ``available_commands_update``'s commands as ``{"name",
    "description", "hint"}`` dicts (name without the slash); entries without
    a name are dropped."""
    out = []
    for item in raw if isinstance(raw, list) else []:
        if not isinstance(item, dict):
            continue
        name = _text(item.get("name")).lstrip("/")
        if not name:
            continue
        given = item.get("input")
        hint = _text(given.get("hint")) if isinstance(given, dict) else ""
        out.append({"name": name, "description": _text(item.get("description")),
                    "hint": hint})
    return out


def plan_entries(raw):
    out = []
    for item in raw if isinstance(raw, list) else []:
        if isinstance(item, dict):
            out.append({"content": _text(item.get("content")),
                        "priority": _text(item.get("priority")) or "medium",
                        "status": _text(item.get("status")) or "pending"})
    return out


def config_options(raw):
    """The ``type: "select"`` entries of an agent's ``configOptions`` as options
    (other kinds are not settings this editor shows). Grouped choices are
    flattened."""
    out = []
    for item in raw if isinstance(raw, list) else []:
        if not isinstance(item, dict) or item.get("type") != "select":
            continue
        option_id = item.get("id")
        if not isinstance(option_id, str) or not option_id:
            continue
        out.append(make_option(option_id, _text(item.get("name")), _text(item.get("category")),
                               item.get("currentValue"), _choices(item.get("options"))))
    return out


def _choices(raw):
    out = []
    for item in raw if isinstance(raw, list) else []:
        if not isinstance(item, dict):
            continue
        if "value" not in item and isinstance(item.get("options"), list):
            out.extend(_choices(item["options"]))  # a group of choices
        elif isinstance(item.get("value"), str):
            out.append(make_choice(item["value"], _text(item.get("name")),
                                   _text(item.get("description"))))
    return out


def mode_option(modes):
    """The legacy ``modes`` (``currentModeId``, ``availableModes``) as the
    option "mode", or None."""
    if not isinstance(modes, dict):
        return None
    return make_option("mode", "Mode", "mode", _text(modes.get("currentModeId")),
                       _legacy_choices(modes.get("availableModes"), "id"))


def model_option(models):
    """The legacy ``models`` (``currentModelId``, ``availableModels``) as the
    option "model", or None."""
    if not isinstance(models, dict):
        return None
    return make_option("model", "Model", "model", _text(models.get("currentModelId")),
                       _legacy_choices(models.get("availableModels"), "modelId"))


def _legacy_choices(raw, key):
    out = []
    for item in raw if isinstance(raw, list) else []:
        if isinstance(item, dict) and isinstance(item.get(key), str):
            out.append(make_choice(item[key], _text(item.get("name")),
                                   _text(item.get("description"))))
    return out


def _with_value(config, option_id, value):
    """``configOptions`` with the current value of ``option_id`` replaced."""
    if config is None:
        return None
    return [dict(o, currentValue=value) if isinstance(o, dict) and o.get("id") == option_id
            else o for o in config]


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

    @property
    def key(self):
        return self.agent_key

    def explicit_options(self):
        options = self.agent.get("options")
        return dict(options) if isinstance(options, dict) else {}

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
        self._start_lock = threading.Lock()   # one start at a time
        self._option_lock = threading.Lock()  # one option change at a time
        # The agent's option data, as it last said (under _opt_lock):
        self._config = None   # configOptions, or None for an agent without them
        self._modes = None    # the legacy modes object
        self._models = None   # the legacy models object
        self._methods = {}    # option id -> "config", "mode" or "model"

    # -- AgentSession ---------------------------------------------------------

    def start(self):
        """Starts the agent in the background (initialize, session/new). The
        listeners hear ``ready`` or ``failed``; a failed start is retried by
        the next prompt."""
        with self._opt_lock:
            if self._state != IDLE:
                return
            self._state = STARTING
        threading.Thread(target=self._start_in_background, name="hl-acp-start",
                         daemon=True).start()

    def set_option(self, option_id, value, done=None):
        """Sends the change of option ``option_id`` to the agent (on a worker
        thread). ``done(error)`` follows; the options update from the agent's
        answer."""
        def work():
            error = None
            try:
                self._change_option(option_id, value)
            except AcpError as exc:
                error = Error("Could not change %s: %s" % (self._option_name(option_id),
                                                           exc.message), "protocol")
            if done is not None:
                done(error)
        threading.Thread(target=work, name="hl-acp-option", daemon=True).start()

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

    def _start_in_background(self):
        try:
            self._ensure_started()
        except AcpError as exc:
            self._drop_connection()
            error = self._error_for(exc)
        except Exception as exc:
            self._drop_connection()
            error = Error("Unexpected error: %s" % (exc,), "internal")
        else:
            return
        with self._state_lock:
            closed = self._closed
        if not closed:
            self._notify("failed", error)

    def _ensure_started(self):
        with self._start_lock:
            try:
                return self._start_locked()
            except AcpError:
                self._set_state(FAILED)
                raise

    def _start_locked(self):
        with self._state_lock:
            conn, sid = self._conn, self._session_id
            if conn is not None and conn.exited:
                self._conn = conn = None
                self._session_id = sid = None
            if conn is not None and sid is not None:
                return conn, sid
        if conn is None:
            command, env = self._launch()
            conn = AcpConnection(command, cwd=self._cwd(), env=env,
                                 node=self.context.get("node"),
                                 on_request=self._on_request,
                                 on_notification=self._on_notification)
            conn.start()
            with self._state_lock:
                if self._closed:
                    conn.close()
                    raise AcpError(None, "The chat was closed.")
                self._conn = conn
        init = conn.request("initialize", {
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": {"fs": {"readTextFile": True, "writeTextFile": True},
                                   "terminal": False},
            "clientInfo": {"name": "hyperlime", "version": _client_version()},
        }, timeout=STARTUP_TIMEOUT)
        result = conn.request("session/new", {"cwd": self._cwd(),
                                              "mcpServers": self._mcp_servers(init)},
                              timeout=STARTUP_TIMEOUT)
        sid = result.get("sessionId") if isinstance(result, dict) else None
        if not isinstance(sid, str) or not sid:
            raise AcpError(None, "The agent did not start a session.")
        with self._state_lock:
            self._session_id = sid
        self._adopt(result)
        self._set_state(READY)
        self._notify("ready")
        return conn, sid

    def _launch(self):
        """``(command, env)`` that start the agent: its ``command``, or for an
        ``npm`` adapter its pinned install (installed first when needed; the
        chat's status says so meanwhile). Raises ``AcpLaunchError``."""
        agent = self.backend.agent
        env = agent.get("env") if isinstance(agent.get("env"), dict) else {}
        try:
            spec = npm_adapters.spec_of(agent)
        except npm_adapters.AdapterError as exc:
            raise AcpLaunchError("config", exc.message)
        if spec is None:
            return agent.get("command"), env
        package, version, bin_name = spec
        args = agent.get("args") or []
        if not isinstance(args, list) or not all(isinstance(a, str) for a in args):
            raise AcpLaunchError("config", "The agent's \"args\" must be a list of strings.")
        node = self.context.get("node")
        choice = choose_node(extended_path(), node() if node else None)
        search, env = node_env(choice, env)
        npm = resolve_command("npm", search)
        if npm is None:
            raise AcpLaunchError("not_found", _not_found_message("npm"))
        root = self.context.get("adapters_dir")
        if not root:
            raise AcpLaunchError("config", "There is no folder to install %s into." % package)
        try:
            program = npm_adapters.ensure(root, package, version, bin_name, npm,
                                          child_env(env), self._set_status)
        except npm_adapters.AdapterError as exc:
            raise AcpLaunchError("install", exc.message)
        finally:
            self._set_status(None)
        return [program] + list(args), env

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

    def _adopt(self, result):
        """Takes the option data of a ``session/new`` result."""
        result = result if isinstance(result, dict) else {}
        config = result.get("configOptions")
        modes = result.get("modes")
        models = result.get("models")
        with self._opt_lock:
            self._config = config if isinstance(config, list) else None
            self._modes = dict(modes) if isinstance(modes, dict) else None
            self._models = dict(models) if isinstance(models, dict) else None
        self._rebuild_options()

    def _rebuild_options(self):
        """The options from the agent's data: its configOptions, then the legacy
        mode and model for those it does not list."""
        with self._opt_lock:
            options = config_options(self._config)
            methods = dict((o["id"], "config") for o in options)
            for option, method in ((mode_option(self._modes), "mode"),
                                   (model_option(self._models), "model")):
                if option is not None and option["id"] not in methods:
                    options.append(option)
                    methods[option["id"]] = method
            self._methods = methods
        self._set_options(options)

    def _change_option(self, option_id, value):
        with self._option_lock:
            conn, sid = self._live()
            with self._opt_lock:
                method = self._methods.get(option_id)
            if method is None:
                raise AcpError(INVALID_PARAMS, "There is no setting %s." % option_id)
            if method == "config":
                result = conn.request("session/set_config_option", {
                    "sessionId": sid, "configId": option_id, "value": value},
                    timeout=OPTION_TIMEOUT)
                config = result.get("configOptions") if isinstance(result, dict) else None
                with self._opt_lock:
                    self._config = config if isinstance(config, list) \
                        else _with_value(self._config, option_id, value)
            elif method == "mode":
                conn.request("session/set_mode", {"sessionId": sid, "modeId": value},
                             timeout=OPTION_TIMEOUT)
                with self._opt_lock:
                    self._modes = dict(self._modes or {}, currentModeId=value)
            else:
                conn.request("session/set_model", {"sessionId": sid, "modelId": value},
                             timeout=OPTION_TIMEOUT)
                with self._opt_lock:
                    self._models = dict(self._models or {}, currentModelId=value)
        self._rebuild_options()

    def _option_name(self, option_id):
        return next((o["name"] for o in self.options if o["id"] == option_id), option_id)

    def _live(self):
        with self._state_lock:
            conn, sid = self._conn, self._session_id
        if conn is None or sid is None or conn.exited:
            raise AcpError(None, "The agent is not running yet.")
        return conn, sid

    def _option_update(self, update):
        """``config_option_update`` and ``current_mode_update``, which the agent
        may send at any time."""
        kind = update.get("sessionUpdate")
        if kind == "config_option_update":
            config = update.get("configOptions")
            if not isinstance(config, list):
                return
            with self._opt_lock:
                self._config = config
            self._rebuild_options()
        elif kind == "current_mode_update":
            mode = update.get("currentModeId")
            if not isinstance(mode, str):
                return
            with self._opt_lock:
                if self._modes is not None:
                    self._modes = dict(self._modes, currentModeId=mode)
                self._config = _with_value(self._config, "mode", mode)
            self._rebuild_options()

    def _mcp_servers(self, init):
        """The ``mcpServers`` for ``session/new``: from the context's
        ``mcp_servers(agent_capabilities)`` callable (the editor's own MCP
        server), or none. A failure there must not stop the chat."""
        make = self.context.get("mcp_servers")
        if make is None:
            return []
        caps = init.get("agentCapabilities") if isinstance(init, dict) else None
        try:
            servers = make(caps if isinstance(caps, dict) else {})
        except Exception as exc:
            if self._conn is not None:
                self._conn._log("editor MCP server unavailable: %s" % (exc,))
            return []
        return list(servers or [])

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
        update = params.get("update") if isinstance(params, dict) else None
        if isinstance(update, dict):
            self._option_update(update)
            if update.get("sessionUpdate") == "available_commands_update":
                self._set_commands(available_commands(update.get("availableCommands")))
        turn = self._current_turn()
        if turn is None:
            return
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
