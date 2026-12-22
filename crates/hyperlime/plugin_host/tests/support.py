"""Shared test scaffolding: fake editor wiring, temp packages dir."""

import importlib
import os
import shutil
import sys
import tempfile
import textwrap
import threading
import types
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
PLUGIN_HOST = os.path.dirname(HERE)
if PLUGIN_HOST not in sys.path:
    sys.path.insert(0, PLUGIN_HOST)

import _hl_ipc  # noqa: E402
import host  # noqa: E402
import sublime  # noqa: E402
import sublime_plugin  # noqa: E402

from tests.fake_editor import FakeEditor  # noqa: E402


class HostTestCase(unittest.TestCase):
    """Fresh fake editor, dispatcher threads, host and temp Packages dir."""

    def setUp(self):
        sublime_plugin.unload_all(call_hook=False)
        self.editor = FakeEditor()
        _hl_ipc.set_backend(self.editor)
        self.dispatcher = _hl_ipc.Dispatcher()
        _hl_ipc.set_dispatcher(self.dispatcher)
        self.dispatcher.start_main_thread()
        self.dispatcher.start_async_thread()
        self.host = host.Host()
        self.editor.host = self.host
        self.packages = os.path.realpath(tempfile.mkdtemp(prefix="hl-packages-"))
        self.installed = os.path.realpath(tempfile.mkdtemp(prefix="hl-installed-"))
        sublime._init(packages_path=self.packages, installed_packages_path=self.installed,
                      cache_path="", user_dir=os.path.join(self.packages, "User"),
                      executable_path="/usr/bin/hyperlime",
                      platform="linux", arch="x64", version=4200, channel="stable")
        self._modules_before = set(sys.modules)
        self._path_before = list(sys.path)
        # The built-in Hyperlime Agents package is off unless a test turns it
        # on (test_agents does), so the package lists asserted here stay the
        # test's own.
        self._agents_root = sublime_plugin._BUILTIN_PACKAGES.pop("Hyperlime Agents", None)

    def tearDown(self):
        sublime_plugin.unload_all(call_hook=False)
        sublime_plugin._BUILTIN_PACKAGES.pop("Hyperlime Agents", None)
        if self._agents_root is not None:
            sublime_plugin._BUILTIN_PACKAGES["Hyperlime Agents"] = self._agents_root
        self.dispatcher.stop()
        _hl_ipc.set_backend(None)
        sys.path[:] = self._path_before
        for name in set(sys.modules) - self._modules_before:
            sys.modules.pop(name, None)
        shutil.rmtree(self.packages, ignore_errors=True)
        shutil.rmtree(self.installed, ignore_errors=True)

    # -- helpers -----------------------------------------------------------

    def write(self, rel, source):
        path = os.path.join(self.packages, *rel.split("/"))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as fh:
            fh.write(textwrap.dedent(source))
        return path

    def load(self):
        return self.host.handle_request("plugins.load_all", {})

    def on_main(self, fn, timeout=5):
        """Run ``fn`` on the dispatcher's main thread and return its result."""
        box = {}
        done = threading.Event()

        def run():
            try:
                box["r"] = fn()
            except BaseException as exc:  # noqa: B902
                box["e"] = exc
            done.set()
        self.dispatcher.post_main(run)
        self.assertTrue(done.wait(timeout), "main thread did not run the task")
        if "e" in box:
            raise box["e"]
        return box.get("r")

    def command_names(self):
        notes = [p for m, p in self.editor.notifications if m == "commands.changed"]
        return notes[-1] if notes else None


AGENTS_DIR = os.path.join(PLUGIN_HOST, "Hyperlime Agents")


def agents(modname):
    """Imports a module of the built-in ``Hyperlime Agents`` package the way the
    host does (a package module whose ``__path__`` is its directory)."""
    if "Hyperlime Agents" not in sys.modules:
        pkg = types.ModuleType("Hyperlime Agents")
        pkg.__path__ = [AGENTS_DIR]
        pkg.__package__ = "Hyperlime Agents"
        pkg._hl_package = True
        sys.modules["Hyperlime Agents"] = pkg
    return importlib.import_module("Hyperlime Agents." + modname)
