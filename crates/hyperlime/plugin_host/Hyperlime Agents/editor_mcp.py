"""Hyperlime Agents: an MCP server that exposes one editor window to coding
agents (Claude Code, Codex, Gemini CLI ...) over MCP Streamable HTTP.

Module API
----------

* ``EditorMcpServer(window)``: the server for one window.
  ``start()`` (idempotent) binds 127.0.0.1 on a free port and serves in a
  daemon thread; ``url`` (``http://127.0.0.1:PORT/mcp``, None before start);
  ``token`` (the bearer token, made at construction); ``stop()``;
  ``running``; ``handle(message) -> response | None`` runs one JSON-RPC
  message (or a batch list) without HTTP, for tests and in-process use.
* ``servers_for(window)``: the running server of a window, shared by id.
* ``stop_all()`` and ``plugin_unloaded()`` (the same): stop every server.
* ``acp_mcp_servers(window, agent_capabilities)``: the ``mcpServers`` list for
  an ACP ``session/new``. An agent that advertises
  ``mcpCapabilities.http`` gets the URL with an ``Authorization`` header;
  any other gets a stdio entry that runs ``mcp_bridge.py`` (see
  :func:`bridge_path`) with the token in ``HYPERLIME_MCP_TOKEN``.
* ``bridge_path()``: the path of ``mcp_bridge.py`` on disk.

HTTP: ``POST /mcp`` takes one JSON-RPC message or a batch array and answers
with JSON (``200``), or ``202`` with no body for notifications. ``GET /mcp``
is ``405`` (no server-initiated stream). Every request needs
``Authorization: Bearer <token>`` (``401`` otherwise); a Host or Origin that
is not 127.0.0.1 or localhost is ``403`` (DNS rebinding guard). Bodies over
4 MB are ``413``.

Methods: ``initialize``, ``ping``, ``tools/list``, ``tools/call``; other
requests get -32601, bad params -32602. ``notifications/*`` are ignored. A
tool failure is a result with ``isError: true``, not a JSON-RPC error.

Tools (all for this one window; paths must be absolute; lines and columns
are 1-based):

* ``editor_state`` (read-only): project folders, the active file, the
  selections of its view, and the open files.
* ``read_buffer {path, start_line?, end_line?}`` (read-only): an open
  buffer's text, unsaved edits included (plain text, capped at 1 MB).
* ``get_selection`` (read-only): the active view's file and selections.
* ``list_symbols {path?}`` (read-only): definitions of an open file (default:
  the active file): name, kind, line.
* ``open_file {path, line?, column?}``: open or reveal a file at a position.
* ``list_open_files`` (read-only): the open files.

Selections report the text of each (capped at 20 KB).

Editor calls run on the plugin host's main thread: a request thread hands the
call to ``sublime.set_timeout`` and waits (30 s) for it.

Embedded packages: the host writes its built-in packages, this one included,
to a real directory (``files::install`` in the Rust app, under the cache's
``plugin_host``) before it starts, so ``mcp_bridge.py`` is an ordinary file
and ``sys.executable`` is the host's Python. If the package is ever loaded
from an archive instead, :func:`bridge_path` copies the bridge's source (via
the loader) into the temp directory.
"""

import hmac
import http.server
import json
import os
import secrets
import sys
import tempfile
import threading
import urllib.parse

import sublime

EDITOR_TIMEOUT = 30.0            # seconds a request waits for the main thread
PROTOCOL_VERSIONS = ("2025-06-18", "2025-03-26", "2024-11-05")
LATEST_PROTOCOL = "2025-06-18"
SERVER_VERSION = "1.0"
INSTRUCTIONS = (
    "Tools for the Hyperlime editor the user is working in: the open files and "
    "their unsaved text, the selections in the active view, the project folders "
    "and a file's symbols, and opening files at a position. Paths are absolute; "
    "lines and columns are 1-based."
)
SELECTION_TEXT_LIMIT = 20 * 1024
READ_LIMIT = 1024 * 1024
MAX_BODY = 4 * 1024 * 1024
TOKEN_ENV = "HYPERLIME_MCP_TOKEN"
BRIDGE_NAME = "mcp_bridge.py"
ALLOWED_HOSTS = ("127.0.0.1", "localhost")


class ToolError(Exception):
    """A tool failure: reported as ``isError`` with this message."""


class ArgError(Exception):
    """Bad tool arguments: a JSON-RPC -32602 error."""


class RpcError(Exception):
    def __init__(self, code, message):
        Exception.__init__(self, message)
        self.code = code
        self.message = message


# ---------------------------------------------------------------------------
# Main-thread access to the editor
# ---------------------------------------------------------------------------

def _on_main(fn, timeout=EDITOR_TIMEOUT):
    """Runs ``fn`` on the editor's main thread; returns its result, re-raises
    what it raised, RuntimeError if the editor does not answer in time."""
    done = threading.Event()
    box = {}

    def task():
        try:
            box["result"] = fn()
        except Exception as exc:  # noqa: B902
            box["error"] = exc
        finally:
            done.set()
    sublime.set_timeout(task, 0)
    if not done.wait(timeout):
        raise RuntimeError("the editor did not answer in time")
    if "error" in box:
        raise box["error"]
    return box.get("result")


def _path_key(path):
    return os.path.normcase(os.path.realpath(path))


def _cap(text, limit):
    """``text`` cut to ``limit`` UTF-8 bytes; and whether it was cut."""
    data = text.encode("utf-8")
    if len(data) <= limit:
        return text, False
    return data[:limit].decode("utf-8", "ignore"), True


def _abs_path(args, key="path", required=True):
    value = args.get(key)
    if value is None and not required:
        return None
    if not isinstance(value, str) or not value:
        raise ArgError("%s must be a non-empty string" % key)
    if not os.path.isabs(value):
        raise ToolError("%s must be an absolute path: %s" % (key, value))
    return value


def _int_arg(args, key, minimum=1):
    value = args.get(key)
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, int) or value < minimum:
        raise ArgError("%s must be an integer >= %d" % (key, minimum))
    return value


def _selections(view):  # main thread
    out = []
    for region in view.sel():
        srow, scol = view.rowcol(region.begin())
        erow, ecol = view.rowcol(region.end())
        text, cut = _cap(view.substr(region) if not region.empty() else "",
                         SELECTION_TEXT_LIMIT)
        entry = {"start_line": srow + 1, "start_column": scol + 1,
                 "end_line": erow + 1, "end_column": ecol + 1, "text": text}
        if cut:
            entry["text_truncated"] = True
        out.append(entry)
    return out


def _file_entry(view, untitled_no):  # main thread
    """``{path, name, dirty}`` of a view; ``path`` is None for an untitled one
    (named ``untitled N``, N counted from ``untitled_no``)."""
    path = view.file_name()
    if path:
        name = os.path.basename(path)
    else:
        name = view.name() or "untitled %d" % untitled_no
    return {"path": path, "name": name, "dirty": bool(view.is_dirty())}


def _open_files(window):  # main thread
    out = []
    untitled = 0
    for view in window.views():
        if not view.file_name():
            untitled += 1
        out.append(_file_entry(view, untitled))
    return out


def _view_for_path(window, path):  # main thread
    key = _path_key(path)
    for view in window.views():
        name = view.file_name()
        if name and _path_key(name) == key:
            return view
    return None


def _symbol_name_kind(kind):
    """The readable name of a symbol kind tuple ``(id, letter, name)``."""
    if kind and len(kind) > 2 and kind[2]:
        return kind[2]
    return None


def _json(value):
    return json.dumps(value, indent=2, ensure_ascii=False)


# ---------------------------------------------------------------------------
# The tools
# ---------------------------------------------------------------------------

def _tool_editor_state(server, args):
    def work():  # main thread
        window = server.window
        view = window.active_view()
        active = None
        selections = []
        if view is not None:
            syntax = view.syntax()
            active = _file_entry(view, 1)
            active["syntax"] = syntax.name if syntax else None
            selections = _selections(view)
        return {"window": window.id(), "folders": list(window.folders()),
                "active_file": active, "selections": selections,
                "open_files": _open_files(window)}
    return _json(_on_main(work))


def _tool_list_open_files(server, args):
    return _json({"open_files": _on_main(lambda: _open_files(server.window))})


def _tool_get_selection(server, args):
    def work():  # main thread
        view = server.window.active_view()
        if view is None:
            return {"path": None, "selections": []}
        return {"path": view.file_name(), "selections": _selections(view)}
    return _json(_on_main(work))


def _tool_read_buffer(server, args):
    path = _abs_path(args)
    start = _int_arg(args, "start_line")
    end = _int_arg(args, "end_line")

    def work():  # main thread
        view = _view_for_path(server.window, path)
        if view is None:
            raise ToolError("%s is not open in the editor; read it from disk instead" % path)
        total = view.rowcol(view.size())[0] + 1
        first = start or 1
        last = min(end or total, total)
        if first > total:
            raise ToolError("start_line %d is past the end (%d lines)" % (first, total))
        if last < first:
            raise ToolError("end_line %d is before start_line %d" % (last, first))
        begin = view.text_point(first - 1, 0)
        stop = view.size() if last >= total else view.text_point(last, 0)
        text = view.substr(sublime.Region(begin, stop))
        if last < total and text.endswith("\n"):
            text = text[:-1]
        text, cut = _cap(text, READ_LIMIT)
        if cut:
            text += ("\n[truncated at 1 MB: the file has %d lines; request a smaller range]"
                     % total)
        return text
    return _on_main(work)


def _tool_list_symbols(server, args):
    path = _abs_path(args, required=False)

    def work():  # main thread
        if path is None:
            view = server.window.active_view()
            if view is None:
                raise ToolError("no file is active")
        else:
            view = _view_for_path(server.window, path)
            if view is None:
                raise ToolError("%s is not open in the editor" % path)
        definitions = [s for s in view.symbol_regions()
                       if s.type == sublime.SYMBOL_TYPE_DEFINITION]
        definitions.sort(key=lambda s: s.region.begin())
        found = [{"name": s.name, "kind": _symbol_name_kind(s.kind),
                  "line": view.rowcol(s.region.begin())[0] + 1}
                 for s in definitions]
        return {"path": view.file_name(), "symbols": found}
    return _json(_on_main(work))


def _tool_open_file(server, args):
    path = _abs_path(args)
    line = _int_arg(args, "line")
    column = _int_arg(args, "column")
    if not os.path.isfile(path):
        raise ToolError("no such file: %s" % path)
    if column is not None and line is None:
        line = 1
    if line is None:
        target, flags = path, 0
    else:
        target, flags = "%s:%d:%d" % (path, line, column or 1), sublime.ENCODED_POSITION

    def work():  # main thread
        window = server.window
        opened = window.open_file(target, flags)
        if opened is None:
            raise ToolError("the editor could not open %s" % path)
        if isinstance(opened, sublime.View):
            window.focus_view(opened)
        return opened
    _on_main(work)
    result = {"path": path}
    if line is not None:
        result["line"] = line
        result["column"] = column or 1
    return _json(result)


def _tool_schema(properties=None, required=()):
    schema = {"type": "object", "properties": properties or {}, "additionalProperties": False}
    if required:
        schema["required"] = list(required)
    return schema


_PATH = {"type": "string", "description": "Absolute path of the file."}
_LINE = {"type": "integer", "minimum": 1, "description": "1-based line."}

TOOLS = (
    {"name": "editor_state",
     "description": "The state of the Hyperlime window: project folders, the active "
                    "file (path, dirty flag, syntax), its selections (1-based lines and "
                    "columns, with the selected text), and the open files.",
     "inputSchema": _tool_schema(),
     "annotations": {"readOnlyHint": True},
     "run": _tool_editor_state},
    {"name": "read_buffer",
     "description": "The text of an open file, including unsaved edits, optionally only "
                    "lines start_line to end_line (1-based, inclusive). Fails if the file "
                    "is not open in the editor; read it from disk then.",
     "inputSchema": _tool_schema({"path": _PATH, "start_line": _LINE, "end_line": _LINE},
                                 required=("path",)),
     "annotations": {"readOnlyHint": True},
     "run": _tool_read_buffer},
    {"name": "get_selection",
     "description": "The selections of the active view (1-based lines and columns, with the "
                    "selected text) and the file they are in.",
     "inputSchema": _tool_schema(),
     "annotations": {"readOnlyHint": True},
     "run": _tool_get_selection},
    {"name": "list_symbols",
     "description": "The definitions in an open file (default: the active file): name, "
                    "kind and 1-based line, in file order.",
     "inputSchema": _tool_schema({"path": _PATH}),
     "annotations": {"readOnlyHint": True},
     "run": _tool_list_symbols},
    {"name": "open_file",
     "description": "Open a file in the editor, or reveal it, at an optional 1-based line "
                    "and column.",
     "inputSchema": _tool_schema({"path": _PATH, "line": _LINE,
                                  "column": {"type": "integer", "minimum": 1,
                                             "description": "1-based column."}},
                                 required=("path",)),
     "annotations": {"readOnlyHint": False},
     "run": _tool_open_file},
    {"name": "list_open_files",
     "description": "The files open in the editor window: path (null if untitled), name, "
                    "and whether each has unsaved changes.",
     "inputSchema": _tool_schema(),
     "annotations": {"readOnlyHint": True},
     "run": _tool_list_open_files},
)
_TOOLS_BY_NAME = {tool["name"]: tool for tool in TOOLS}


def _tool_list():
    return [{k: v for k, v in tool.items() if k != "run"} for tool in TOOLS]


def _text_result(text, is_error=False):
    return {"content": [{"type": "text", "text": text}], "isError": bool(is_error)}


# ---------------------------------------------------------------------------
# JSON-RPC
# ---------------------------------------------------------------------------

def _error_response(msg_id, code, message):
    return {"jsonrpc": "2.0", "id": msg_id, "error": {"code": code, "message": message}}


class EditorMcpServer(object):
    """The MCP server of one editor window (see the module docstring)."""

    def __init__(self, window):
        self.window = window
        self.token = secrets.token_urlsafe(24)
        self._lock = threading.Lock()
        self._httpd = None
        self._url = None

    # -- lifecycle ---------------------------------------------------------

    @property
    def running(self):
        return self._httpd is not None

    @property
    def url(self):
        return self._url

    def start(self):
        with self._lock:
            if self._httpd is not None:
                return
            httpd = _Httpd(("127.0.0.1", 0), _Handler)
            httpd.mcp = self
            port = httpd.server_address[1]
            thread = threading.Thread(target=httpd.serve_forever, name="hyperlime-mcp",
                                      kwargs={"poll_interval": 0.2})
            thread.daemon = True
            thread.start()
            self._httpd = httpd
            self._url = "http://127.0.0.1:%d/mcp" % port

    def stop(self):
        with self._lock:
            httpd, self._httpd = self._httpd, None
            self._url = None
        if httpd is not None:
            httpd.shutdown()
            httpd.server_close()

    # -- JSON-RPC ----------------------------------------------------------

    def handle(self, message):
        """Runs one JSON-RPC message (a dict) or a batch (a list). Returns the
        response (a dict, or a list for a batch), or None when there is none
        to send (a notification, or a batch of notifications)."""
        if isinstance(message, list):
            if not message:
                return _error_response(None, -32600, "empty batch")
            replies = [r for r in (self._handle_one(m) for m in message) if r is not None]
            return replies or None
        return self._handle_one(message)

    def _handle_one(self, message):
        if not isinstance(message, dict) or message.get("jsonrpc") != "2.0":
            return _error_response(None, -32600, "not a JSON-RPC 2.0 message")
        if "method" not in message:
            return None  # a response from the client: nothing is awaited
        method = message.get("method")
        if not isinstance(method, str):
            return _error_response(message.get("id"), -32600, "method must be a string")
        if "id" not in message:
            return None  # notifications (notifications/initialized ...) need no answer
        msg_id = message["id"]
        params = message.get("params")
        if params is None:
            params = {}
        if not isinstance(params, dict):
            return _error_response(msg_id, -32602, "params must be an object")
        try:
            result = self._dispatch(method, params)
        except RpcError as exc:
            return _error_response(msg_id, exc.code, exc.message)
        except Exception as exc:  # noqa: B902
            return _error_response(msg_id, -32603, "internal error: %s" % exc)
        return {"jsonrpc": "2.0", "id": msg_id, "result": result}

    def _dispatch(self, method, params):
        if method == "initialize":
            requested = params.get("protocolVersion")
            version = requested if requested in PROTOCOL_VERSIONS else LATEST_PROTOCOL
            return {"protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": False}},
                    "serverInfo": {"name": "hyperlime", "version": SERVER_VERSION},
                    "instructions": INSTRUCTIONS}
        if method == "ping":
            return {}
        if method == "tools/list":
            return {"tools": _tool_list()}
        if method == "tools/call":
            return self._call_tool(params)
        raise RpcError(-32601, "method not found: %s" % method)

    def _call_tool(self, params):
        name = params.get("name")
        if not isinstance(name, str):
            raise RpcError(-32602, "tools/call needs a tool name")
        tool = _TOOLS_BY_NAME.get(name)
        if tool is None:
            raise RpcError(-32602, "unknown tool: %s" % name)
        args = params.get("arguments")
        if args is None:
            args = {}
        if not isinstance(args, dict):
            raise RpcError(-32602, "arguments must be an object")
        try:
            text = tool["run"](self, args)
        except ArgError as exc:
            raise RpcError(-32602, str(exc))
        except ToolError as exc:
            return _text_result(str(exc), is_error=True)
        except Exception as exc:  # noqa: B902 - the editor failed or timed out
            return _text_result("%s failed: %s" % (name, exc), is_error=True)
        return _text_result(text)


# ---------------------------------------------------------------------------
# HTTP
# ---------------------------------------------------------------------------

class _Httpd(http.server.ThreadingHTTPServer):
    daemon_threads = True
    mcp = None


def _host_allowed(value):
    """Whether a Host or Origin header names a loopback host."""
    if not value:
        return False
    try:
        name = urllib.parse.urlsplit("//" + value.strip()).hostname
    except ValueError:
        return False
    return name in ALLOWED_HOSTS


class _Handler(http.server.BaseHTTPRequestHandler):
    server_version = "hyperlime-mcp"
    sys_version = ""

    def log_message(self, fmt, *args):  # keep the editor's stderr quiet
        pass

    def do_POST(self):
        if not self._guard():
            return
        if self.path.split("?", 1)[0] != "/mcp":
            return self._reply(404, b"", "text/plain")
        length = self.headers.get("Content-Length")
        if length is None:
            return self._reply(411, b"", "text/plain")
        try:
            size = int(length)
        except ValueError:
            return self._reply(400, b"", "text/plain")
        if size > MAX_BODY:
            return self._reply(413, b"", "text/plain")
        raw = self.rfile.read(size)
        try:
            message = json.loads(raw.decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            reply = _error_response(None, -32700, "parse error")
        else:
            reply = self.server.mcp.handle(message)
        if reply is None:
            return self._reply(202, b"", "application/json")
        body = json.dumps(reply, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
        self._reply(200, body, "application/json")

    def do_GET(self):
        if not self._guard():
            return
        self._reply(405, b"", "text/plain", extra=[("Allow", "POST")])

    def _guard(self):
        """Host, path and token checks; sends the refusal and returns False if
        the request may not go on."""
        if not _host_allowed(self.headers.get("Host")):
            self._reply(403, b"", "text/plain")
            return False
        origin = self.headers.get("Origin")
        if origin is not None and not _host_allowed(
                urllib.parse.urlsplit(origin).netloc if "://" in origin else origin):
            self._reply(403, b"", "text/plain")
            return False
        if self.path.split("?", 1)[0] != "/mcp":
            self._reply(404, b"", "text/plain")
            return False
        expected = "Bearer " + self.server.mcp.token
        given = self.headers.get("Authorization", "")
        if not hmac.compare_digest(given.encode("utf-8"), expected.encode("utf-8")):
            self._reply(401, b"", "text/plain", extra=[("WWW-Authenticate", "Bearer")])
            return False
        return True

    def _reply(self, status, body, content_type, extra=()):
        self.send_response(status)
        if body:
            self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        for name, value in extra:
            self.send_header(name, value)
        self.end_headers()
        if body:
            self.wfile.write(body)


# ---------------------------------------------------------------------------
# Shared servers and the ACP wiring
# ---------------------------------------------------------------------------

_servers = {}
_servers_lock = threading.Lock()


def servers_for(window):
    """The running server of ``window``, started on first use."""
    key = window.id()
    with _servers_lock:
        server = _servers.get(key)
        if server is None or not server.running:
            server = EditorMcpServer(window)
            _servers[key] = server
        server.start()
        return server


def stop_all():
    """Stops every server (the plugin is unloading)."""
    with _servers_lock:
        servers = list(_servers.values())
        _servers.clear()
    for server in servers:
        server.stop()


def plugin_unloaded():
    stop_all()


def bridge_path():
    """The path of ``mcp_bridge.py``. It is a file of this package's directory
    (the host writes the package to disk). If the module was loaded from an
    archive with no such file, its source is copied to the temp directory."""
    here = os.path.dirname(os.path.abspath(__file__))
    path = os.path.join(here, BRIDGE_NAME)
    if os.path.isfile(path):
        return path
    loader = globals().get("__loader__")
    source = loader.get_data(path)
    target = os.path.join(tempfile.gettempdir(), "hyperlime-" + BRIDGE_NAME)
    try:
        with open(target, "rb") as fh:
            current = fh.read()
    except OSError:
        current = None
    if current != source:
        tmp = target + ".%d" % os.getpid()
        with open(tmp, "wb") as fh:
            fh.write(source)
        os.replace(tmp, target)
    return target


def acp_mcp_servers(window, agent_capabilities):
    """The ``mcpServers`` list for an ACP ``session/new`` that gives the agent
    this window's tools."""
    server = servers_for(window)
    caps = agent_capabilities if isinstance(agent_capabilities, dict) else {}
    mcp = caps.get("mcpCapabilities") or {}
    if mcp.get("http"):
        return [{"type": "http", "name": "hyperlime", "url": server.url,
                 "headers": [{"name": "Authorization", "value": "Bearer " + server.token}]}]
    return [{"name": "hyperlime", "command": sys.executable,
             "args": [bridge_path(), server.url],
             "env": [{"name": TOKEN_ENV, "value": server.token}]}]
