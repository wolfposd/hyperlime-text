"""Hyperlime plugin host entry point: ``python3 -u host.py``.

Speaks newline-delimited JSON with the editor on stdin/stdout (see
``docs/plugin-protocol.md``). Threads:

* main      - serves editor requests/notifications, runs plugin callbacks;
              while it waits for an API response it keeps serving the queue
* async     - runs ``*_async`` event handlers and ``set_timeout_async``
* reader    - parses stdin, resolves response futures, queues the rest
* timers    - fires ``set_timeout`` callbacks onto the queues
"""

import io
import os
import signal
import sys

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

import _hl_compat  # noqa: E402
import _hl_ipc  # noqa: E402  (must follow the sys.path tweak)


class Host(object):
    """Routes editor -> host messages to the sublime / sublime_plugin code."""

    def __init__(self):
        self.exit_requested = False
        self._requests = {
            "host.init": self._init,
            "plugins.load_all": self._load_all,
            "plugins.reload": self._reload,
            "plugins.reconcile": self._reconcile,
            "command.run": self._command_run,
            "command.query": self._command_query,
            "input.call": self._input_call,
            "event.query_context": self._query_context,
            "event.query_completions": self._query_completions,
            "event.on_text_command": self._on_text_command,
            "event.on_window_command": self._on_window_command,
            "event.on_pre_save": self._on_pre_save,
            "host.shutdown": self._shutdown,
        }

    # -- dispatch -------------------------------------------------------------

    def handle_request(self, method, params):
        fn = self._requests.get(method)
        if fn is None:
            raise ValueError("unknown method %r" % (method,))
        return fn(params or {})

    def handle_notification(self, method, params):
        import sublime
        import sublime_plugin
        params = params or {}
        if method == "event":
            sublime_plugin.dispatch_event(params)
        elif method == "callback":
            token = params.get("token")
            if not sublime._run_callback(token, params.get("args")):
                _hl_ipc.log("callback for unknown token %r" % (token,))
        else:
            _hl_ipc.log("unknown notification %r" % (method,))

    # -- request handlers --------------------------------------------------------

    def _init(self, p):
        import sublime
        import sublime_plugin
        p = dict(p)
        # Which of the editor's plugin hosts this is, and which packages it
        # runs (see sublime_plugin.configure_host).
        index = p.pop("host_index", 0)
        role = p.pop("python_role", "all")
        sublime._init(**p)
        sublime_plugin.configure_host(index, role)
        return {}

    def _load_all(self, p):
        import sublime_plugin
        return sublime_plugin.load_all()

    def _reconcile(self, p):
        import sublime_plugin
        return sublime_plugin.reconcile_packages()

    def _reload(self, p):
        import sublime_plugin
        return sublime_plugin.reload_path(p.get("path", ""))

    def _command_run(self, p):
        import sublime_plugin
        return sublime_plugin.run_command(
            p.get("kind"), p.get("name"), p.get("args"), p.get("window_id") or 0,
            p.get("view_id") or 0, p.get("edit_token"))

    def _command_query(self, p):
        import sublime_plugin
        return sublime_plugin.query_command(
            p.get("kind"), p.get("name"), p.get("args"), p.get("window_id") or 0,
            p.get("view_id") or 0, p.get("what"))

    def _input_call(self, p):
        import sublime_plugin
        return sublime_plugin.input_call(p)

    def _query_context(self, p):
        import sublime_plugin
        return sublime_plugin.query_context(
            p.get("view_id"), p.get("key"), p.get("operator"), p.get("operand"),
            bool(p.get("match_all")))

    def _query_completions(self, p):
        import sublime_plugin
        return sublime_plugin.query_completions(
            p.get("view_id"), p.get("prefix") or "", p.get("locations") or [],
            p.get("query_id") or 0)

    def _on_text_command(self, p):
        import sublime_plugin
        return sublime_plugin.on_text_command(p.get("view_id"), p.get("name"), p.get("args"))

    def _on_window_command(self, p):
        import sublime_plugin
        return sublime_plugin.on_window_command(p.get("window_id"), p.get("name"), p.get("args"))

    def _on_pre_save(self, p):
        import sublime_plugin
        return sublime_plugin.pre_save(p.get("view_id"), p.get("edit_token"))

    def _shutdown(self, p):
        import sublime_plugin
        sublime_plugin.unload_all()
        self.exit_requested = True
        return {}


def _exit_now(*_args):
    """Leave without interpreter finalization: with daemon threads still
    running it can abort (and macOS then shows a crash report)."""
    try:
        sys.stderr.flush()
    except Exception:
        pass
    os._exit(0)


def main():
    # Ctrl+C in the terminal that started the editor reaches the whole
    # process group, this host included; the editor decides when it ends.
    # A handler (not SIG_IGN) so child processes keep the default.
    signal.signal(signal.SIGINT, _exit_now)
    # Keep the real stdout for protocol messages only: move it to a fresh fd,
    # then point fd 1 (and sys.stdout) at stderr so print() in plugins and
    # even C-level writes land in the console log.
    proto_fd = os.dup(1)
    os.dup2(2, 1)
    sys.stdout = sys.stderr
    wfile = os.fdopen(proto_fd, "w", encoding="utf-8", newline="\n")
    rfile = io.TextIOWrapper(sys.stdin.buffer, encoding="utf-8", newline="\n")

    _hl_compat.patch_ssl()
    import sublime  # noqa: F401  (import order: after the redirect)
    import sublime_plugin  # noqa: F401

    host = Host()
    dispatcher = _hl_ipc.dispatcher
    channel = _hl_ipc.Channel(rfile, wfile, dispatcher, host)
    _hl_ipc.set_backend(channel)
    dispatcher.start_async_thread()
    channel.start_reader()
    dispatcher.run_main_loop()
    for stream in (wfile, sys.stderr):
        try:
            stream.flush()
        except Exception:
            pass
    os._exit(0)  # do not wait for non-daemon plugin threads


if __name__ == "__main__":
    try:
        main()
    except BaseException:
        import traceback
        traceback.print_exc()
        _exit_now()
