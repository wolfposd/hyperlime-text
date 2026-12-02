"""Loads one package through the real host against the fake editor.

Runs in its own interpreter (``python -m compat.child SPEC.json OUT.json``,
cwd = ``plugin_host``) so packages cannot influence each other through
``sys.modules`` or threads. The spec is written by :mod:`compat.runner`::

    {"name": "LSP", "data_dir": "...", "smoke_commands": [...], "wait": 0.3}

The result is a JSON document (see :func:`run`): load errors, registered
commands and listeners, every host -> editor API method that was called (and
those that raised), and the outcome of each smoke action.
"""

import json
import os
import re
import sys
import threading
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
PLUGIN_HOST = os.path.dirname(HERE)
if PLUGIN_HOST not in sys.path:
    sys.path.insert(0, PLUGIN_HOST)

import _hl_ipc  # noqa: E402
import host as host_mod  # noqa: E402
import sublime  # noqa: E402
import sublime_plugin  # noqa: E402

from tests.fake_editor import FakeEditor  # noqa: E402

UNSUPPORTED = re.compile(r"unsupported method ([\w.]+)")
NOT_IMPLEMENTED = re.compile(r"not implemented: ([\w.]+)")
LOG_ERROR = re.compile(r"^(Error|Could not)\b")


class RecordingEditor(FakeEditor):
    """The fake editor, plus a record of every call the host makes."""

    def __init__(self):
        super().__init__()
        self.counts = {}
        self.notified = {}
        self.errors = {}        # method -> first error text
        self.unserved = set()   # methods the fake has no handler for

    def call(self, method, params):
        self.counts[method] = self.counts.get(method, 0) + 1
        try:
            return super().call(method, params)
        except Exception as exc:
            text = "%s: %s" % (type(exc).__name__, exc)
            if text.startswith("RuntimeError: unsupported method"):
                self.unserved.add(method)
            self.errors.setdefault(method, text)
            raise

    def notify(self, method, params):
        self.notified[method] = self.notified.get(method, 0) + 1
        super().notify(method, params)


class DataDirEditor(RecordingEditor):
    """Also serves what the real editor reads from disk: ``.sublime-settings``
    files (every ``Packages/*/NAME``, then ``User/NAME``) and resources."""

    def __init__(self, packages, installed):
        super().__init__()
        self.packages = packages
        self.installed = installed
        self._zips = None

    def _zip_files(self):
        if self._zips is None:
            import zipfile
            self._zips = {}
            if os.path.isdir(self.installed):
                for fn in sorted(os.listdir(self.installed)):
                    if fn.endswith(".sublime-package"):
                        try:
                            z = zipfile.ZipFile(os.path.join(self.installed, fn))
                        except Exception:
                            continue
                        pkg = fn[:-len(".sublime-package")]
                        for n in z.namelist():
                            if not n.endswith("/"):
                                self._zips["Packages/%s/%s" % (pkg, n)] = (z, n)
        return self._zips

    def _disk_resources(self):
        out = {}
        for pkg in sorted(os.listdir(self.packages)) if os.path.isdir(self.packages) else []:
            root = os.path.join(self.packages, pkg)
            for dirpath, _, files in os.walk(root):
                for f in files:
                    full = os.path.join(dirpath, f)
                    out["Packages/%s/%s" % (pkg, os.path.relpath(full, root).replace(os.sep, "/"))] = full
        return out

    def api_app_find_resources(self, pattern):
        import fnmatch
        names = set(self._disk_resources()) | set(self._zip_files()) | set(self.resources)
        return sorted(p for p in names if fnmatch.fnmatch(p.rsplit("/", 1)[-1], pattern))

    def _read_resource(self, name):
        if name in self.resources:
            return self.resources[name]
        disk = self._disk_resources().get(name)
        if disk:
            with open(disk, encoding="utf-8", errors="replace") as fh:
                return fh.read()
        z = self._zip_files().get(name)
        if z:
            return z[0].read(z[1]).decode("utf-8", "replace")
        return None

    def api_app_load_resource(self, name):
        text = self._read_resource(name)
        if text is None:
            raise RuntimeError("no such resource %s" % name)
        return text

    def _settings(self, target):
        if "file" in target and target["file"] not in self.file_settings:
            merged = {}
            base = target["file"]
            for name in self.api_app_find_resources(base):
                if name.endswith("/" + base) and "/User/" not in name:
                    merged.update(self._decode(self._read_resource(name)))
            user = self._read_resource("Packages/User/" + base)
            if user:
                merged.update(self._decode(user))
            self.file_settings[target["file"]] = merged
        return super()._settings(target)

    @staticmethod
    def _decode(text):
        try:
            value = sublime.decode_value(text or "")
        except Exception:
            return {}
        return value if isinstance(value, dict) else {}


class Run(object):
    def __init__(self, spec):
        self.spec = spec
        self.logs = []
        self.thread_errors = []
        self.smoke = []

    # -- plumbing -----------------------------------------------------------

    def setup(self):
        data = self.spec["data_dir"]
        self.packages = os.path.join(data, "Packages")
        self.installed = os.path.join(data, "Installed Packages")
        os.makedirs(self.packages, exist_ok=True)
        os.makedirs(self.installed, exist_ok=True)
        # Minimal Default package (Package Control finds the default packages
        # through ``Default.sort``; the app ships a real one).
        default = os.path.join(self.packages, "Default")
        os.makedirs(default, exist_ok=True)
        with open(os.path.join(default, "sort.py"), "w") as fh:
            fh.write("# minimal Default package fixture\n")
        _hl_ipc.log = lambda m: self.logs.append(str(m))
        if hasattr(threading, "excepthook"):
            threading.excepthook = self._thread_hook
        self.editor = DataDirEditor(self.packages, self.installed)
        _hl_ipc.set_backend(self.editor)
        self.dispatcher = _hl_ipc.Dispatcher()
        _hl_ipc.set_dispatcher(self.dispatcher)
        self.dispatcher.start_main_thread()
        self.dispatcher.start_async_thread()
        self.host = host_mod.Host()
        self.editor.host = self.host
        sublime._init(
            packages_path=self.packages, installed_packages_path=self.installed,
            cache_path=os.path.join(data, "Cache"),
            user_dir=os.path.join(self.packages, "User"),
            executable_path=os.path.join(data, "hyperlime"),
            platform="linux", arch="x64", version=self.spec.get("sublime_version", 4200),
            channel="stable")

    def _thread_hook(self, args):
        text = "".join(traceback.format_exception(args.exc_type, args.exc_value,
                                                  args.exc_traceback)).rstrip()
        self.thread_errors.append(text)

    def settle(self):
        time.sleep(self.spec.get("wait", 0.3))

    def action(self, name, fn):
        """Run one smoke action; it fails on a raised exception or on
        error / traceback lines logged while it ran."""
        start = len(self.logs)
        entry = {"action": name, "ok": True, "error": None, "detail": None}
        try:
            fn()
            self.settle()
        except BaseException as exc:  # noqa: B902
            entry["ok"] = False
            entry["error"] = "".join(traceback.format_exception_only(type(exc), exc)).strip()
        logged = self._error_block(self.logs[start:])
        if logged and entry["ok"]:
            entry["ok"] = False
            entry["error"] = logged
            entry["detail"] = "\n".join(self.logs[start:])[:4000]
        self.smoke.append(entry)

    @staticmethod
    def _error_block(lines):
        """First error context plus the traceback's last lines, if any."""
        for i, line in enumerate(lines):
            if LOG_ERROR.match(line) or "Traceback (most recent call last)" in line:
                block = []
                for l in lines[i:i + 3]:
                    block.extend(l.strip().splitlines()[-4:])
                return "\n".join(block)[-1200:]
        return None

    @staticmethod
    def _needs_args(kind, name, what):
        """True if ``what`` has a required parameter we cannot supply: palette
        entries and mouse events provide those, the harness has none."""
        import inspect
        cls = sublime_plugin._commands[kind][name][0]
        try:
            params = inspect.signature(getattr(cls, what)).parameters
        except (TypeError, ValueError):
            return False
        for i, (pname, p) in enumerate(params.items()):
            if i == 0 or p.kind in (p.VAR_POSITIONAL, p.VAR_KEYWORD):
                continue
            if p.default is p.empty:
                return True
        return False

    # -- the run ------------------------------------------------------------

    def run(self):
        out = {"name": self.spec["name"], "python": sys.version.split()[0]}
        t0 = time.time()
        try:
            self.setup()
            result = self.host.handle_request("plugins.load_all", {})
        except BaseException as exc:  # noqa: B902
            out["fatal"] = "".join(traceback.format_exception_only(type(exc), exc)).strip()
            out["fatal_traceback"] = traceback.format_exc()[-3000:]
            return out
        self.settle()
        out["loaded"] = result.get("loaded", [])
        out["load_errors"] = list(result.get("errors", []))
        out["load_log"] = [l for l in self.logs if "Traceback" in l or LOG_ERROR.match(l)][:20]
        names = {}
        for kind in ("text", "window", "application"):
            names[kind] = sorted(sublime_plugin._commands[kind])
        out["commands"] = names
        out["n_commands"] = sum(len(v) for v in names.values())
        out["n_event_listeners"] = len(sublime_plugin._event_listeners)
        out["n_view_listeners"] = len(sublime_plugin._view_listener_classes)
        out["hooks"] = result.get("hooks", [])
        out["missing_api_names"] = self._missing_api_names()
        out["python_version_file"] = self._python_version_file()

        if not out["load_errors"]:
            self.smoke_actions(names)
        out["smoke"] = self.smoke
        self.settle()
        out["thread_errors"] = self.thread_errors[:5]
        out["api_calls"] = dict(sorted(self.editor.counts.items()))
        out["api_errors"] = dict(sorted(self.editor.errors.items()))
        out["unserved_in_fake"] = sorted(self.editor.unserved | self._logged_unserved())
        out["notifications"] = dict(sorted(self.editor.notified.items()))
        out["seconds"] = round(time.time() - t0, 2)
        return out

    def _missing_api_names(self):
        """``sublime.X`` / ``sublime_plugin.X`` names the package's sources use
        that our modules do not define (found by parsing, not by running)."""
        import ast
        sources = []
        root = os.path.join(self.packages, self.spec["name"])
        for dirpath, _, files in os.walk(root):
            for f in files:
                if f.endswith(".py"):
                    sources.append(os.path.join(dirpath, f))
        zpath = os.path.join(self.installed, self.spec["name"] + ".sublime-package")
        texts = []
        for path in sources:
            with open(path, encoding="utf-8", errors="replace") as fh:
                texts.append(fh.read())
        if os.path.isfile(zpath):
            import zipfile
            with zipfile.ZipFile(zpath) as z:
                texts.extend(z.read(n).decode("utf-8", "replace")
                             for n in z.namelist() if n.endswith(".py"))
        mods = {"sublime": sublime, "sublime_plugin": sublime_plugin}
        missing = {}
        for text in texts:
            try:
                tree = ast.parse(text)
            except (SyntaxError, ValueError):
                continue
            for node in ast.walk(tree):
                if (isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name)
                        and node.value.id in mods):
                    mod, attr = node.value.id, node.attr
                elif (isinstance(node, ast.ImportFrom) and node.level == 0
                        and node.module in mods):
                    for alias in node.names:
                        if alias.name != "*" and not hasattr(mods[node.module], alias.name):
                            missing["%s.%s" % (node.module, alias.name)] = True
                    continue
                else:
                    continue
                if not hasattr(mods[mod], attr):
                    missing["%s.%s" % (mod, attr)] = True
        return sorted(missing)

    def _python_version_file(self):
        root = os.path.join(self.packages, self.spec["name"], ".python-version")
        if os.path.isfile(root):
            return open(root).read().strip()
        return None

    def _logged_unserved(self):
        out = set()
        for line in self.logs:
            out.update(UNSUPPORTED.findall(line))
            out.update(NOT_IMPLEMENTED.findall(line))
        return out

    def smoke_actions(self, names):
        ed = self.editor
        work = os.path.join(self.spec["data_dir"], "work")
        os.makedirs(work, exist_ok=True)
        path = os.path.join(work, "example.py")
        with open(path, "w") as fh:
            fh.write("import os\n\ndef main():\n    print(os.getcwd())\n")
        vid = ed.add_view("import os\n\ndef main():\n    print(os.getcwd())\n")
        ed.views[vid]["path"] = path
        ed.views[vid]["syntax"] = dict(ed.FAKE_SYNTAXES[1])
        wid = ed.views[vid]["window"]
        ed.windows[wid]["views"].append(vid)
        ed.windows[wid]["active"] = vid
        ed.views[vid]["sel"] = [[3, 3]]

        def event(name, **kw):
            params = {"name": name}
            params.update(kw)
            self.host.handle_notification("event", params)

        def query_commands():
            for kind in ("text", "window", "application"):
                for cmd in names[kind]:
                    for what in ("is_enabled", "is_visible", "description"):
                        if self._needs_args(kind, cmd, what):
                            continue  # palette entries supply required arguments
                        self.host.handle_request("command.query", {
                            "kind": kind, "name": cmd, "args": {},
                            "window_id": wid, "view_id": vid if kind == "text" else 0,
                            "what": what})

        def events():
            event("on_new_window", window_id=wid)
            for name in ("on_new", "on_load", "on_activated", "on_selection_modified",
                         "on_modified", "on_post_save", "on_deactivated"):
                event(name, view_id=vid)
            event("on_hover", view_id=vid, point=5, hover_zone=1)
            event("on_post_text_command", view_id=vid, command="move", args={})
            event("on_post_window_command", window_id=wid, command="new_file", args={})
            event("on_pre_close", view_id=vid)

        def completions():
            self.host.handle_request("event.query_completions", {
                "view_id": vid, "prefix": "ma", "locations": [3], "query_id": 1})

        def hooks():
            self.host.handle_request("event.on_text_command", {
                "view_id": vid, "name": "insert", "args": {"characters": "x"}})
            self.host.handle_request("event.on_window_command", {
                "window_id": wid, "name": "new_file", "args": None})
            self.host.handle_request("event.on_pre_save", {"view_id": vid})
            self.host.handle_request("event.query_context", {
                "view_id": vid, "key": "hl_compat_probe", "operator": "equal",
                "operand": True, "match_all": False})

        def close():
            event("on_close", view_id=vid)
            event("on_pre_close_window", window_id=wid)

        self.action("query_commands", query_commands)
        self.action("events", events)
        self.action("query_completions", completions)
        self.action("command_hooks", hooks)
        for cmd in self.spec.get("smoke_commands", []):
            self.action("run %s" % cmd["name"], lambda cmd=cmd: self.run_cmd(cmd, wid, vid, names))
        self.action("close_events", close)
        self.action("unload", lambda: self.host.handle_request("host.shutdown", {}))

    def run_cmd(self, cmd, wid, vid, names):
        kind = cmd.get("kind", "application")
        if cmd["name"] not in names.get(kind, []):
            raise RuntimeError("command %r (%s) is not registered" % (cmd["name"], kind))
        args = cmd.get("args") or {}
        if kind == "text":
            r = self.editor.run_text_command(vid, cmd["name"], args)
        else:
            r = self.host.handle_request("command.run", {
                "kind": kind, "name": cmd["name"], "args": args,
                "window_id": wid, "view_id": 0})
        if not (r or {}).get("ran"):
            raise RuntimeError("command %r did not run" % cmd["name"])


def run(spec):
    return Run(spec).run()


def main(argv):
    spec = json.load(open(argv[1]))
    result = run(spec)
    with open(argv[2], "w") as fh:
        json.dump(result, fh, indent=1)
    sys.stdout.flush()
    sys.stderr.flush()
    os._exit(0)  # plugins may leave non-daemon threads behind


if __name__ == "__main__":
    main(sys.argv)
