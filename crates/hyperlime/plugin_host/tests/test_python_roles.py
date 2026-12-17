"""One host per Python: which packages a host loads follows their
``.python-version`` (``legacy``: 3.8 or older and packages without one;
``modern``: 3.9 and newer; ``all``: everything, the editor has one Python)."""

import os
import sys
import zipfile

from tests.support import HostTestCase, sublime, sublime_plugin

PLUGIN = """
import sublime_plugin

class {name}Command(sublime_plugin.ApplicationCommand):
    def run(self):
        pass
"""


class RoleTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.addCleanup(sublime_plugin.configure_host, 0, "all")
        self.write("Plain/plugin.py", PLUGIN.format(name="Plain"))
        self.write("Old/plugin.py", PLUGIN.format(name="Old"))
        self.write("Old/.python-version", "3.8\n")
        self.write("Third/plugin.py", PLUGIN.format(name="Third"))
        self.write("Third/.python-version", "3.3")
        self.write("New/plugin.py", PLUGIN.format(name="New"))
        self.write("New/.python-version", "3.13\n")
        zpath = os.path.join(self.installed, "Zipped.sublime-package")
        with zipfile.ZipFile(zpath, "w") as z:
            z.writestr("plugin.py", PLUGIN.format(name="Zipped"))
            z.writestr(".python-version", "3.14")

    def init(self, index, role):
        return self.host.handle_request("host.init", {
            "packages_path": self.packages, "installed_packages_path": self.installed,
            "cache_path": "", "user_dir": os.path.join(self.packages, "User"),
            "executable_path": "/usr/bin/hyperlime", "platform": "linux", "arch": "x64",
            "version": 4200, "channel": "stable",
            "host_index": index, "python_role": role})

    def commands(self):
        return sublime_plugin.command_names()["application"]

    def test_legacy_runs_old_and_unversioned_packages(self):
        self.init(0, "legacy")
        res = self.load()
        self.assertEqual(sorted(self.commands()), ["old", "plain", "third"])
        self.assertEqual(res["wants_newer"], [])

    def test_modern_runs_packages_that_ask_for_a_newer_python(self):
        self.init(1, "modern")
        self.load()
        self.assertEqual(sorted(self.commands()), ["new", "zipped"])

    def test_all_runs_everything_and_says_who_wanted_more(self):
        self.init(0, "all")
        res = self.load()
        self.assertEqual(sorted(self.commands()), ["new", "old", "plain", "third", "zipped"])
        self.assertEqual(res["wants_newer"], ["New", "Zipped"])

    def test_unreadable_versions_count_as_old(self):
        self.write("Odd/plugin.py", PLUGIN.format(name="Odd"))
        self.write("Odd/.python-version", "banana")
        self.init(0, "legacy")
        self.load()
        self.assertIn("odd", self.commands())

    def test_ids_carry_the_host_index(self):
        shift = sublime.HOST_ID_SHIFT
        self.init(1, "modern")
        token = sublime._new_token(lambda: None, [], True)
        self.assertEqual(token >> shift, 1)
        self.assertEqual(next(sublime_plugin._input_seq) >> shift, 1)
        self.init(0, "legacy")
        token = sublime._new_token(lambda: None, [], True)
        self.assertEqual(token, 1)
        self.assertEqual(next(sublime_plugin._input_seq), 1)

    def test_libraries_come_from_the_folders_of_the_pythons_it_runs(self):
        lib = os.path.join(os.path.dirname(self.packages), "Lib")
        for role, want, not_want in (
                ("legacy", "python38", "python315"),
                ("modern", "python315", "python38")):
            self.init(0, role)
            self.load()
            self.assertIn(os.path.join(lib, want), sys.path)
            self.assertNotIn(os.path.join(lib, not_want), sys.path)
            sys.path[:] = self._path_before

    def test_a_package_for_the_other_host_is_not_reloaded_or_retried(self):
        self.init(0, "legacy")
        self.load()
        self.assertNotIn("new", self.commands())
        before = getattr(self.editor, "packages_rescans", 0)
        res = self.host.handle_request("plugins.reconcile", {})
        self.assertEqual(res["loaded"], [])
        self.assertEqual(getattr(self.editor, "packages_rescans", 0), before)
        path = os.path.join(self.packages, "New", "plugin.py")
        res = self.host.handle_request("plugins.reload", {"path": path})
        self.assertEqual((res["loaded"], res["errors"]), ([], []))
        self.assertNotIn("new", self.commands())

