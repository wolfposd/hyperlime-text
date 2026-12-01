"""Package Control smoke test (opt-in, needs the network).

Set ``HL_PC_SMOKE=1`` to run it; otherwise it is skipped. It downloads the
latest Package Control release ``.sublime-package`` from GitHub into a
temporary ``Installed Packages`` directory, loads it through the real host
code against the fake editor (:class:`tests.fake_editor.FakeEditor`), and
asserts that its plugins import without exceptions and that its commands are
registered (``install_package``, ``package_control_insert``, ...).

Every host -> editor API call the fake editor cannot serve is recorded
(``unsupported method ...`` in the log); the test fails if any appeared, so
new API gaps show up here immediately. Nothing is added to the repository
and the test never runs in CI by default.
"""

import json
import os
import re
import shutil
import tempfile
import unittest
import urllib.request

from tests.support import HostTestCase, _hl_ipc, sublime

RELEASES_API = "https://api.github.com/repos/sublimehq/package_control/releases/latest"
FALLBACK_URL = "https://packagecontrol.io/Package%20Control.sublime-package"


def _download_package_control(dest_dir):
    """Download the release ``.sublime-package`` into ``dest_dir``; returns
    the path, or raises (the caller skips the test)."""
    urls = []
    try:
        with urllib.request.urlopen(RELEASES_API, timeout=30) as r:
            release = json.loads(r.read().decode("utf-8"))
        for asset in release.get("assets", []):
            if asset.get("name", "").endswith(".sublime-package"):
                urls.append(asset["browser_download_url"])
    except Exception:
        pass
    urls.append(FALLBACK_URL)
    last = None
    for url in urls:
        try:
            dest = os.path.join(dest_dir, "Package Control.sublime-package")
            with urllib.request.urlopen(url, timeout=120) as r, open(dest, "wb") as fh:
                shutil.copyfileobj(r, fh)
            # Must be a zip with a top-level plugin.py.
            import zipfile
            with zipfile.ZipFile(dest) as z:
                if "plugin.py" not in z.namelist():
                    raise ValueError("not a plugin package")
            return dest
        except Exception as exc:  # try the next URL
            last = exc
    raise last or RuntimeError("no download URL")


class PackageControlSmokeTest(HostTestCase):
    def setUp(self):
        super().setUp()
        if os.environ.get("HL_PC_SMOKE") != "1":
            self.skipTest("set HL_PC_SMOKE=1 to run the Package Control smoke test")
        self.tmp = tempfile.mkdtemp(prefix="hl-pc-smoke-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.packages = os.path.join(self.tmp, "Packages")
        self.installed = os.path.join(self.tmp, "Installed Packages")
        os.makedirs(self.installed)
        # A minimal Default package: Package Control locates the default
        # packages through ``Default.sort`` when ``<exe dir>/Packages`` does
        # not exist (the app ships a real one; the test only needs the module
        # to be importable).
        os.makedirs(os.path.join(self.packages, "Default"))
        with open(os.path.join(self.packages, "Default", "sort.py"), "w") as fh:
            fh.write("# minimal Default package fixture for the smoke test\n")
        self.package_path = _download_package_control(self.installed)
        # Point the host at the temp directories, with an executable path
        # whose sibling Packages dir does not exist (like a bare binary).
        sublime._init(
            packages_path=self.packages, installed_packages_path=self.installed,
            cache_path=os.path.join(self.tmp, "Cache"),
            user_dir=os.path.join(self.packages, "User"),
            executable_path=os.path.join(self.tmp, "hyperlime"),
            platform="linux", arch="x64", version=4200, channel="stable")
        # Capture everything the host logs (import errors, unsupported API
        # calls raised as "unsupported method ..." by the fake editor).
        self.logs = []
        self._orig_log = _hl_ipc.log
        _hl_ipc.log = lambda m: self.logs.append(str(m))
        self.addCleanup(self._restore_log)

    def _restore_log(self):
        _hl_ipc.log = self._orig_log

    def _unsupported_api_calls(self):
        out = set()
        for line in self.logs:
            for m in re.finditer(r"unsupported method ([\w.]+)", line):
                out.add(m.group(1))
            for m in re.finditer(r"not implemented: ([\w.]+)", line):
                out.add(m.group(1))
        return sorted(out)

    def test_package_control_loads_and_registers_commands(self):
        result = self.load()
        self.assertEqual(result["errors"], [],
                         "load errors:\n" + "\n".join(result["errors"]))
        self.assertIn("Package Control.plugin", result["loaded"])

        names = self.command_names()
        self.assertIsNotNone(names, "no commands.changed notification")
        self.assertIn("install_package", names["application"])
        self.assertIn("package_control_insert", names["text"])
        self.assertIn("upgrade_all_packages", names["application"])
        self.assertGreaterEqual(len(names["application"]), 20)

        # plugin_loaded ran (bootstrap): no exceptions were logged.
        errors = [l for l in self.logs if l.startswith("Error")]
        self.assertEqual(errors, [], "logged errors:\n" + "\n".join(errors[:5]))

        # No host -> editor API call went unserved.
        missing = self._unsupported_api_calls()
        self.assertEqual(missing, [], "unsupported API calls: %s" % missing)

        # A plugin command actually runs against the fake editor's view.
        vid = self.editor.add_view("hello\n")
        ran = self.editor.run_text_command(vid, "package_control_message",
                                           {"message": "smoke"})
        self.assertEqual(ran, {"ran": True})
        errors = [l for l in self.logs if "Error running" in l]
        self.assertEqual(errors, [], "\n".join(errors[:5]))
        missing = self._unsupported_api_calls()
        self.assertEqual(missing, [], "unsupported API calls: %s" % missing)


if __name__ == "__main__":
    unittest.main()
