"""Offline tests of the package compatibility harness (``compat``), plus the
opt-in network suite (``HL_COMPAT=1``, see ``compat/__init__.py``)."""

import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile

from tests.support import PLUGIN_HOST

from compat import fetch, report, runner, served_api  # noqa: E402


def make_zip(path, files):
    with zipfile.ZipFile(path, "w") as z:
        for name, data in files.items():
            z.writestr(name, data)


class ManifestTest(unittest.TestCase):
    def setUp(self):
        self.manifest = runner.load_manifest()

    def test_packages_are_pinned(self):
        names = [p["name"] for p in self.manifest["packages"]]
        self.assertEqual(len(names), len(set(names)))
        for want in ("Package Control", "LSP", "GitGutter", "SublimeLinter", "Emmet",
                     "A File Icon", "Terminus"):
            self.assertIn(want, names)
        for p in self.manifest["packages"]:
            self.assertRegex(p["commit"], r"^[0-9a-f]{40}$", p["name"])
            self.assertTrue(p["version"], p["name"])
            self.assertTrue(p["license"], p["name"])
            self.assertRegex(p["python"], r"^3\.\d+$")

    def test_scenarios_are_well_formed(self):
        known = {"text", "text_contains", "regions", "regions_nonempty",
                 "any_view_text_contains", "settings", "input_items_min", "files_exist"}
        count = 0
        for p in self.manifest["packages"]:
            for sc in p.get("scenarios", []):
                count += 1
                self.assertTrue(sc["name"], p["name"])
                self.assertTrue(sc["expect"], "%s: %s needs expectations" % (p["name"], sc["name"]))
                self.assertLessEqual(set(sc["expect"]), known, sc["name"])
        self.assertGreaterEqual(count, 6)

    def test_libraries_are_pinned_and_known(self):
        libs = dict((l["name"], l) for l in self.manifest["libraries"])
        for l in libs.values():
            if l["kind"] == "wheel":
                self.assertRegex(l["sha256"], r"^[0-9a-f]{64}$", l["name"])
                self.assertTrue(l["wheel_url"].startswith("https://"), l["name"])
            else:
                self.assertRegex(l["commit"], r"^[0-9a-f]{40}$", l["name"])
        for p in self.manifest["packages"]:
            for name in p.get("libraries", []) + p.get("bundled_libraries", []):
                self.assertIn(name, libs, "%s needs %s" % (p["name"], name))


class ServedApiTest(unittest.TestCase):
    def test_extracts_real_methods(self):
        served = served_api.served_methods()
        if served is None:
            self.skipTest("api.rs is not available outside a checkout")
        for m in ("app.windows", "settings.get", "window.views", "view.sel", "view.substr"):
            self.assertIn(m, served)
        self.assertNotIn("view.no_such_method", served)

    def test_real_gaps(self):
        self.assertEqual(served_api.real_gaps(["view.sel", "view.nope"], ["view.sel"]),
                         ["view.nope"])
        self.assertIsNone(served_api.real_gaps(["view.sel"], None))


class FetchTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="hl-compat-test-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_extract_strips_top_dir_and_refuses_escape(self):
        z = os.path.join(self.tmp, "a.zip")
        make_zip(z, {"pkg-abc/plugin.py": "x = 1\n", "pkg-abc/sub/data.txt": "d"})
        dest = os.path.join(self.tmp, "out")
        fetch._extract_stripped(z, dest)
        self.assertTrue(os.path.isfile(os.path.join(dest, "plugin.py")))
        self.assertTrue(os.path.isfile(os.path.join(dest, "sub", "data.txt")))
        bad = os.path.join(self.tmp, "bad.zip")
        make_zip(bad, {"pkg-abc/../../evil.py": "x"})
        with self.assertRaises(fetch.FetchError):
            fetch._extract_stripped(bad, os.path.join(self.tmp, "out2"))

    def test_install_library_archive_and_wheel(self):
        lib = os.path.join(self.tmp, "Lib", "python38")
        arc = os.path.join(self.tmp, "arc.zip")
        make_zip(arc, {"repo-1/mylib/__init__.py": "A = 1\n", "repo-1/docs/x.md": "d"})
        fetch.install_library({"name": "mylib", "kind": "archive", "module": "mylib"}, arc, lib)
        self.assertTrue(os.path.isfile(os.path.join(lib, "mylib", "__init__.py")))
        self.assertFalse(os.path.exists(os.path.join(lib, "docs")))
        whl = os.path.join(self.tmp, "w.zip")
        make_zip(whl, {"wlib/__init__.py": "B = 2\n", "wlib-1.0.dist-info/METADATA": "m"})
        fetch.install_library({"name": "wlib", "kind": "wheel"}, whl, lib)
        self.assertTrue(os.path.isfile(os.path.join(lib, "wlib", "__init__.py")))
        self.assertFalse(os.path.exists(os.path.join(lib, "wlib-1.0.dist-info")))

    def test_sha256_mismatch_removes_file(self):
        z = os.path.join(self.tmp, "w.zip")
        make_zip(z, {"a.py": ""})
        with self.assertRaises(fetch.FetchError):
            fetch._verify({"name": "x", "sha256": "0" * 64}, z)
        self.assertFalse(os.path.exists(z))


class ChildTest(unittest.TestCase):
    """Runs ``compat.child`` on small synthetic packages (no network)."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="hl-compat-child-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def run_package(self, name, files, **spec):
        data = os.path.join(self.tmp, name)
        for rel, text in files.items():
            path = os.path.join(data, "Packages", name, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as fh:
                fh.write(text)
        spec.update(name=name, data_dir=data, wait=0.05)
        spec_path = os.path.join(self.tmp, name + ".json")
        out_path = os.path.join(self.tmp, name + ".out.json")
        with open(spec_path, "w") as fh:
            json.dump(spec, fh)
        proc = subprocess.run([sys.executable, "-m", "compat.child", spec_path, out_path],
                              cwd=PLUGIN_HOST, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              timeout=60)
        self.assertTrue(os.path.isfile(out_path), proc.stdout.decode()[-800:])
        with open(out_path) as fh:
            return json.load(fh)

    GOOD = """
import sublime, sublime_plugin

class HlProbeCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.insert(edit, 0, "x")

class HlProbeListener(sublime_plugin.EventListener):
    def on_modified(self, view):
        view.size()
"""

    def test_good_package_passes(self):
        res = self.run_package("Good", {"plugin.py": self.GOOD},
                               smoke_commands=[{"kind": "text", "name": "hl_probe"}])
        res = runner.evaluate(res, served_api.served_methods())
        self.assertEqual(res["load_errors"], [])
        self.assertEqual(res["problems"], [])
        self.assertTrue(res["passed"])
        # The built-in Hyperlime Agents package has its own text command.
        text = [c for c in res["commands"]["text"] if not c.startswith("agents_")]
        self.assertEqual(text, ["hl_probe"])
        self.assertEqual(res["n_event_listeners"], 1)
        self.assertIn("view.size", res["api_calls"])
        self.assertEqual(res["real_api_gaps"] or [], [])

    def test_import_error_fails(self):
        res = self.run_package("Broken", {"plugin.py": "import no_such_module_xyz\n"})
        res = runner.evaluate(res, served_api.served_methods())
        self.assertFalse(res["passed"])
        self.assertIn("no_such_module_xyz", res["load_errors"][0])

    def test_listener_exception_fails_smoke(self):
        src = self.GOOD.replace("view.size()", "raise ValueError('boom')")
        res = self.run_package("Boom", {"plugin.py": src})
        res = runner.evaluate(res, served_api.served_methods())
        self.assertFalse(res["passed"])
        self.assertTrue(any("events" in p for p in res["problems"]), res["problems"])

    def test_unserved_api_is_reported_as_gap(self):
        src = self.GOOD.replace("view.size()", "view.settings().get('x'); "
                                "sublime._hl_ipc.call('view.hl_made_up_method', view_id=view.id())")
        res = self.run_package("Gap", {"plugin.py": src})
        res = runner.evaluate(res, served_api.served_methods())
        if res["real_api_gaps"] is None:
            self.skipTest("api.rs is not available outside a checkout")
        self.assertIn("view.hl_made_up_method", res["real_api_gaps"])
        self.assertIn("view.hl_made_up_method", res["unserved_in_fake"])

    SCENARIO_PKG = """
import sublime, sublime_plugin

class HlShoutCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        self.view.replace(edit, sublime.Region(0, self.view.size()),
                          self.view.substr(sublime.Region(0, self.view.size())).upper())
        self.view.add_regions("hl_shout", [sublime.Region(0, 2)], "region.redish")

class HlNeverCommand(sublime_plugin.TextCommand):
    def is_enabled(self):
        return False
    def run(self, edit):
        raise AssertionError("must not run")
"""

    def scenario(self, name, expect, steps=None, **extra):
        sc = {"name": name, "view": {"text": "abc"},
              "steps": steps or [{"kind": "text", "name": "hl_shout"}],
              "timeout": 0.3, "expect": expect}
        sc.update(extra)
        res = self.run_package("Scen", {"plugin.py": self.SCENARIO_PKG}, scenarios=[sc])
        res = runner.evaluate(res, served_api.served_methods())
        return [e for e in res["smoke"] if e["action"].startswith("scenario")][0]

    def test_a_scenario_checks_text_and_regions(self):
        entry = self.scenario("shout", {"text": "ABC", "regions": {"hl_shout": [[0, 2]]},
                                        "regions_nonempty": ["shout"]})
        self.assertTrue(entry["ok"], entry)

    def test_a_scenario_fails_on_a_wrong_expectation(self):
        entry = self.scenario("shout", {"text": "abc"})
        self.assertFalse(entry["ok"])
        self.assertIn("'ABC'", entry["error"])
        entry = self.scenario("shout", {"regions": {"hl_shout": [[0, 3]]}})
        self.assertFalse(entry["ok"])

    def test_a_scenario_fails_when_a_command_is_not_enabled(self):
        entry = self.scenario("never", {}, steps=[{"kind": "text", "name": "hl_never"}])
        self.assertFalse(entry["ok"])
        self.assertIn("not enabled", entry["error"])

    def test_missing_sublime_names_are_listed(self):
        src = "import sublime\nsublime.hl_no_such_name()\n"
        res = self.run_package("Names", {"plugin.py": src})
        self.assertIn("sublime.hl_no_such_name", res["missing_api_names"])

    def test_library_directory_is_on_the_path(self):
        # the data dir of the package "Libs" is <tmp>/Libs
        data = os.path.join(self.tmp, "Libs")
        os.makedirs(os.path.join(data, "Lib", "python38", "hl_fake_lib"))
        with open(os.path.join(data, "Lib", "python38", "hl_fake_lib", "__init__.py"), "w") as fh:
            fh.write("VALUE = 7\n")
        res = self.run_package("Libs", {"plugin.py": "import hl_fake_lib\nassert hl_fake_lib.VALUE == 7\n"})
        self.assertEqual(res["load_errors"], [], res)


class ReportTest(unittest.TestCase):
    def test_markdown_table_and_pass_rate(self):
        served = ["view.sel"]
        ok = runner.evaluate({"name": "A", "version": "1", "loaded": ["A.plugin"],
                              "load_errors": [], "smoke": [{"action": "x", "ok": True,
                                                            "error": None}],
                              "api_calls": {"view.sel": 1}, "unserved_in_fake": [],
                              "n_commands": 2, "n_event_listeners": 1, "n_view_listeners": 0},
                             served)
        bad = runner.evaluate({"name": "B", "version": "2", "loaded": [],
                               "load_errors": ["B.plugin: ImportError: x"], "smoke": [],
                               "api_calls": {"view.zzz": 3}, "unserved_in_fake": ["view.zzz"]},
                              served)
        self.assertTrue(ok["passed"])
        self.assertFalse(bad["passed"])
        self.assertEqual(bad["real_api_gaps"], ["view.zzz"])
        rep = {"generated": "now", "host_python": "3.8.0", "total": 2, "passed": 1,
               "pass_rate": 50.0, "packages": [ok, bad]}
        md = report.markdown(rep)
        self.assertIn("Pass rate: 1 / 2 (50.0%)", md)
        self.assertRegex(md, r"\| A \| 1 \| yes \| 2 \| 1\+0 \| 1/1 \| 0 \| none \|")
        self.assertIn("`view.zzz`", md)
        self.assertIn("**FAIL**", md)
        json.dumps(rep)  # machine readable


class SuiteNetworkTest(unittest.TestCase):
    """Runs the real suite for the package that needs no libraries."""

    def test_package_control(self):
        if os.environ.get("HL_COMPAT") != "1":
            self.skipTest("set HL_COMPAT=1 to run the network compatibility suite")
        rep = runner.run_suite(runner.load_manifest(), tempfile.gettempdir(),
                               only=["package control"], log=lambda m: None)
        self.assertEqual(rep["total"], 1)
        self.assertEqual(rep["packages"][0]["problems"], [], rep["packages"][0])


if __name__ == "__main__":
    unittest.main()
