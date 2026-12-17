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
import shutil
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

    def api_view_assign_syntax(self, view_id, syntax):
        """Any syntax file the packages ship is accepted (named by its file)."""
        try:
            return super().api_view_assign_syntax(view_id, syntax)
        except RuntimeError:
            if not syntax.endswith((".sublime-syntax", ".tmLanguage")) or \
                    self._read_resource(syntax) is None:
                raise
            name = os.path.basename(syntax).rsplit(".", 1)[0]
            self._v(view_id)["syntax"] = {"path": syntax, "name": name,
                                          "scope": "source." + name.lower(),
                                          "hidden": False}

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

    # A view's settings fall back to the user's preferences, as in the app.
    def _prefs(self):
        return self._settings({"file": "Preferences.sublime-settings"})

    def api_settings_get(self, target, key):
        own = self._settings(target)
        if "view" in target and key not in own:
            return self._prefs().get(key)
        return own.get(key)

    def api_settings_has(self, target, key):
        return key in self._settings(target) or (
            "view" in target and key in self._prefs())

    def api_settings_to_dict(self, target):
        out = dict(self._prefs()) if "view" in target else {}
        out.update(self._settings(target))
        return out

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
        # The app's real default preferences (packages read e.g.
        # ``folder_exclude_patterns`` from them).
        prefs = os.path.join(PLUGIN_HOST, "..", "assets", "Default", "Preferences.sublime-settings")
        if os.path.isfile(prefs):
            shutil.copy(prefs, os.path.join(default, "Preferences.sublime-settings"))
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
            for fname, value in (self.spec.get("user_settings") or {}).items():
                self.editor.resources["Packages/User/" + fname] = json.dumps(self.sub(value))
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
        for sc in self.spec.get("scenarios", []):
            self.action("scenario %s" % sc["name"], lambda sc=sc: self.run_scenario(sc, wid))
        self.action("close_events", close)
        self.action("unload", lambda: self.host.handle_request("host.shutdown", {}))

    # -- scenarios ----------------------------------------------------------
    #
    # A scenario drives one package the way a user would and checks what
    # ended up in the (fake) editor: the text, the regions and statuses the
    # package drew, the settings it saved, the views it opened. Declarative:
    #
    #   {"name": ..., "requires": ["posix", "git"]?, "files": {"rel/path": "text"},
    #    "git": "rel/dir"?, "edit_files": {"rel/path": "new text"},
    #    "folders": ["rel/dir"], "view": {"file": "rel/path"? | "text": ...,
    #    "scope": "source.python", "caret": [a, b] | "end" | "start"},
    #    "events": ["on_load", ...], "steps": [{"kind", "name", "args"}],
    #    "input": {"kind", "name", "args"}?, "timeout": 5,
    #    "expect": {"text", "text_contains", "regions", "regions_nonempty",
    #               "any_view_text_contains", "settings", "input_items_min"}}
    #
    # ``{work}``, ``{python}`` and ``{fixtures}`` in strings are replaced.

    def sub(self, obj, work=None):
        if isinstance(obj, str):
            work = work or os.path.join(self.spec["data_dir"], "work")
            return (obj.replace("{work}", work).replace("{python}", sys.executable)
                    .replace("{fixtures}", os.path.join(HERE, "fixtures")))
        if isinstance(obj, list):
            return [self.sub(x, work) for x in obj]
        if isinstance(obj, dict):
            return dict((k, self.sub(v, work)) for k, v in obj.items())
        return obj

    def run_scenario(self, sc, wid):
        import subprocess
        needs = sc.get("requires", [])
        if (("posix" in needs and os.name != "posix")
                or ("git" in needs and not shutil.which("git"))):
            return
        ed = self.editor
        work = os.path.join(self.spec["data_dir"], "work", "scenario-%d" % len(self.smoke))
        os.makedirs(work, exist_ok=True)
        sc = self.sub(sc, work)

        def path(rel):
            return os.path.join(work, rel)

        def write(files):
            for rel, text in files.items():
                os.makedirs(os.path.dirname(path(rel)), exist_ok=True)
                with open(path(rel), "w", encoding="utf-8", newline="") as fh:
                    fh.write(text)

        write(sc.get("files", {}))
        if sc.get("git"):
            repo = path(sc["git"])
            for args in (["init", "-q"], ["add", "-A"],
                         ["-c", "user.email=a@b.c", "-c", "user.name=t", "commit", "-qm", "x"]):
                subprocess.check_call(["git"] + args, cwd=repo, stdout=subprocess.DEVNULL)
        write(sc.get("edit_files", {}))
        spec_view = sc.get("view", {})
        vpath = path(spec_view["file"]) if spec_view.get("file") else None
        text = spec_view.get("text")
        if text is None:
            text = open(vpath, encoding="utf-8").read() if vpath else ""
        vid = ed.add_view(text)
        ed.views[vid]["path"] = vpath
        ed.views[vid]["syntax"] = dict(ed.views[vid]["syntax"],
                                       scope=spec_view.get("scope", "text.plain"))
        caret = spec_view.get("caret", "end")
        caret = [len(text)] * 2 if caret == "end" else [0, 0] if caret == "start" else caret
        ed.views[vid]["sel"] = [list(caret)]
        wid = ed.views[vid]["window"]
        ed.windows[wid]["folders"] = [path(f) for f in sc.get("folders", [])]
        self.captured = {}

        def event(name, **kw):
            params = {"name": name}
            params.update(kw)
            self.host.handle_notification("event", params)

        for name in sc.get("events", []):
            event(name, **({"window_id": wid} if "window" in name else {"view_id": vid}))
        for step in sc.get("steps", []):
            kind = step.get("kind", "application")
            if kind == "text":
                r = ed.run_text_command(vid, step["name"], step.get("args") or {})
            else:
                r = self.host.handle_request("command.run", {
                    "kind": kind, "name": step["name"], "args": step.get("args") or {},
                    "window_id": wid, "view_id": 0})
            if not (r or {}).get("ran"):
                raise RuntimeError("command %r did not run%s" % (
                    step["name"], " (not enabled)" if (r or {}).get("disabled") else ""))
        if sc.get("input"):
            q = sc["input"]
            desc = self.host.handle_request("command.query", {
                "kind": q.get("kind", "application"), "name": q["name"],
                "args": q.get("args") or {}, "window_id": wid, "view_id": 0, "what": "input"})
            self.captured["input_items"] = self.host.handle_request(
                "input.call", {"id": desc["id"], "method": "list_items"})["items"]
        deadline = time.time() + sc.get("timeout", 5)
        while True:
            problem = self.check_expect(sc.get("expect", {}), vid, path)
            if problem is None:
                return
            if time.time() > deadline:
                raise AssertionError(problem)
            time.sleep(0.1)

    def check_expect(self, expect, vid, path):
        ed = self.editor
        v = ed.views[vid]
        if "text" in expect and v["text"] != expect["text"]:
            return "text is %r, expected %r" % (v["text"], expect["text"])
        for frag in expect.get("text_contains", []):
            if frag not in v["text"]:
                return "text %r lacks %r" % (v["text"], frag)
        regions = dict((str(k), d["regions"]) for k, d in v["regions"].items())
        for key, want in expect.get("regions", {}).items():
            got = [list(r) for r in regions.get(key, [])]
            if got != want:
                return "regions %r are %r, expected %r" % (key, got, want)
        for part in expect.get("regions_nonempty", []):
            if not any(part in k and any(a != b for a, b in rs) for k, rs in regions.items()):
                return "no non-empty region under a key containing %r (keys: %s)" % (
                    part, ", ".join(sorted(k for k, rs in regions.items() if rs))[:300])
        frag = expect.get("any_view_text_contains")
        if frag and not any(frag in d["text"] for d in ed.views.values()):
            return "no view's text contains %r" % frag
        for fname, want in expect.get("settings", {}).items():
            got = ed._settings({"file": fname})
            for k, val in want.items():
                if got.get(k) != val:
                    return "setting %s %s is %r, expected %r" % (fname, k, got.get(k), val)
        need = expect.get("input_items_min")
        if need is not None and len(self.captured.get("input_items", [])) < need:
            return "input offers %d items, expected at least %d" % (
                len(self.captured.get("input_items", [])), need)
        for rel in expect.get("files_exist", []):
            if not os.path.exists(path(rel)):
                return "file %s does not exist" % rel
        return None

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
        # A command that says it is not enabled here (no git repository, no
        # server, ...) is not an error: the editor does not run it either.
        if not (r or {}).get("ran") and not (r or {}).get("disabled"):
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
