"""Spawn host.py for real and speak the JSON-lines protocol over pipes."""

import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import textwrap
import threading
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
HOST_PY = os.path.join(os.path.dirname(HERE), "host.py")

PLUGIN = '''
import sublime, sublime_plugin

class GreetCommand(sublime_plugin.TextCommand):
    def run(self, edit, who="world"):
        print("this goes to stderr, not the protocol")
        n = self.view.insert(edit, 0, "hi " + who)
        self.view.set_status("greet", str(n))
'''


class EndToEndTest(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-e2e-"))
        pkg = os.path.join(self.tmp, "Packages", "Greeter")
        os.makedirs(pkg)
        with open(os.path.join(pkg, "greet.py"), "w") as fh:
            fh.write(textwrap.dedent(PLUGIN))
        self.proc = subprocess.Popen(
            [sys.executable, "-u", HOST_PY], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, universal_newlines=True, encoding="utf-8")
        self.inbox = queue.Queue()
        self.stderr_lines = []
        threading.Thread(target=self._pump_out, daemon=True).start()
        threading.Thread(target=self._pump_err, daemon=True).start()
        self.next_id = 1
        self.seen = []  # every host -> editor message

    def tearDown(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()
        for f in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            try:
                f.close()
            except Exception:
                pass
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _pump_out(self):
        for line in self.proc.stdout:
            self.inbox.put(json.loads(line))
        self.inbox.put(None)

    def _pump_err(self):
        for line in self.proc.stderr:
            self.stderr_lines.append(line)

    def send(self, obj):
        self.proc.stdin.write(json.dumps(obj) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params, handlers=None):
        """Send a request; answer host requests with ``handlers`` (method ->
        fn(params)) until our response arrives."""
        rid = self.next_id
        self.next_id += 1
        self.send({"id": rid, "method": method, "params": params})
        handlers = handlers or {}
        while True:
            msg = self.inbox.get(timeout=10)
            self.assertIsNotNone(msg, "host exited early: %s" % "".join(self.stderr_lines))
            self.seen.append(msg)
            if "method" in msg and "id" in msg:
                fn = handlers.get(msg["method"])
                if fn is None:
                    self.send({"id": msg["id"], "error": "unhandled " + msg["method"]})
                else:
                    self.send({"id": msg["id"], "result": fn(msg["params"])})
            elif "method" not in msg and msg.get("id") == rid:
                self.assertNotIn("error", msg, msg)
                return msg["result"]

    def test_full_session(self):
        generic = {"app.windows": lambda p: []}
        self.assertEqual(self.request("host.init", {
            "packages_path": os.path.join(self.tmp, "Packages"),
            "installed_packages_path": os.path.join(self.tmp, "Installed"),
            "cache_path": os.path.join(self.tmp, "Cache"), "user_dir": self.tmp,
            "platform": "linux", "arch": "x64", "version": 4200, "channel": "stable"}), {})
        res = self.request("plugins.load_all", {}, generic)
        # Library folders (Package Control installs into Lib/python38).
        self.assertTrue(os.path.isdir(os.path.join(self.tmp, "Lib", "python38")))
        # The built-in "Hyperlime Agents" package loads too; the test's own
        # plugins are what is checked here.
        res["loaded"] = [m for m in res["loaded"] if not m.startswith("Hyperlime Agents.")]
        self.assertEqual(res, {"loaded": ["Greeter.greet"], "errors": [], "hooks": [], "wants_newer": []})
        pushed = [m for m in self.seen if m.get("method") == "commands.changed"]
        params = dict(pushed[-1]["params"])
        params["window"] = [c for c in params["window"] if not c.startswith("agents_")]
        params["text"] = [c for c in params["text"] if not c.startswith("agents_")]
        self.assertEqual(params, {"text": ["greet"], "window": ["exec"],
                                  "application": [], "hooks": []})

        inserted = []
        statuses = []

        def on_insert(p):
            inserted.append(p)
            return len(p["text"])

        def on_status(p):
            statuses.append(p)
            return None

        res = self.request("command.run", {
            "kind": "text", "name": "greet", "args": {"who": "e2e"}, "window_id": 1,
            "view_id": 7, "edit_token": 99}, {"view.insert": on_insert,
                                              "view.set_status": on_status})
        self.assertEqual(res, {"ran": True})
        self.assertEqual(inserted, [{"view_id": 7, "edit_token": 99, "point": 0,
                                     "text": "hi e2e"}])
        self.assertEqual(statuses, [{"view_id": 7, "key": "greet", "value": "6"}])

        self.assertEqual(self.request("host.shutdown", {}), {})
        self.assertEqual(self.proc.wait(timeout=10), 0)
        self.assertTrue(any("this goes to stderr" in l for l in self.stderr_lines))

    def test_side_panel_round_trip(self):
        """A plugin that imports hyperlime creates a tree panel; a select
        callback sent back by the editor reaches its function."""
        self.assertEqual(self.request("host.init", {
            "packages_path": os.path.join(self.tmp, "Packages"),
            "installed_packages_path": os.path.join(self.tmp, "Installed"),
            "cache_path": os.path.join(self.tmp, "Cache"), "user_dir": self.tmp,
            "platform": "linux", "arch": "x64", "version": 4200, "channel": "stable"}), {})
        generic = {"app.windows": lambda p: []}
        self.request("plugins.load_all", {}, generic)

        path = os.path.join(self.tmp, "Packages", "Panels", "panels.py")
        os.makedirs(os.path.dirname(path))
        with open(path, "w") as fh:
            fh.write(textwrap.dedent(PANEL_PLUGIN))
        created = []
        set_trees = []
        status = []
        handlers = {
            "app.windows": lambda p: [],
            "window.create_side_panel": lambda p: created.append(p) or p["panel_id"],
            "side_panel.set_tree": lambda p: set_trees.append(p) or None,
            "app.status_message": lambda p: status.append(p["message"]) or None,
        }
        res = self.request("plugins.reload", {"path": path}, handlers)
        self.assertEqual(res["errors"], [])
        self.assertEqual(created[0]["kind"], "tree")
        self.assertEqual(created[0]["title"], "Demo")
        self.assertEqual(set_trees[0]["items"], [
            {"id": "one", "label": "One", "kind": "function", "region": [0, 3]}])

        # The editor answers the user selecting the row: a callback notification.
        self.send({"method": "callback", "params": {
            "token": created[0]["select_token"], "args": ["one", "open"]}})
        # The callback runs on the host's main thread and reports back with a
        # request of its own; answer requests until that one arrives.
        while not status:
            msg = self.inbox.get(timeout=10)
            self.assertIsNotNone(msg, "host exited early: %s" % "".join(self.stderr_lines))
            self.seen.append(msg)
            if "method" in msg and "id" in msg:
                fn = handlers.get(msg["method"])
                if fn is None:
                    self.send({"id": msg["id"], "error": "unhandled " + msg["method"]})
                else:
                    self.send({"id": msg["id"], "result": fn(msg["params"])})
        self.assertEqual(status, ["picked one open"])
        self.assertEqual(self.request("host.shutdown", {}), {})
        self.assertEqual(self.proc.wait(timeout=10), 0)


PANEL_PLUGIN = '''
import sublime
import hyperlime


def picked(item_id, how):
    sublime.status_message("picked %s %s" % (item_id, how))


panel = hyperlime.SidePanel.create(sublime.Window(1), "demo.tree", "Demo", hyperlime.TREE,
                                   on_select=picked)
panel.set_tree([hyperlime.TreeItem("one", "One", kind="function", region=sublime.Region(0, 3))])
'''


if __name__ == "__main__":
    unittest.main()
