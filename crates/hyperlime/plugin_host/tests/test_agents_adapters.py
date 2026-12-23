"""Hyperlime Agents: pinned installs of the agents' npm adapters
(``backends/npm_adapters.py``), with a stand-in npm."""

import json
import os
import shutil
import stat
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

from tests.support import AGENTS_DIR, agents
from tests.test_agents_acp import FAKE
from tests.test_agents_options import Listen, wait_until

acp = agents("backends.acp")
adapters = agents("backends.npm_adapters")
chat = agents("chat")
settings = agents("settings")

POSIX = os.name == "posix"

# A stand-in for npm: `npm install --prefix DIR ... pkg@ver` writes
# DIR/node_modules/.bin/<bin> (a program that runs the fake ACP agent) and
# appends its arguments to $FAKE_NPM_LOG. $FAKE_NPM_FAIL makes it fail;
# $FAKE_NPM_BIN names the program it creates.
FAKE_NPM = r'''#!%(python)s
import json, os, sys, time
args = sys.argv[1:]
with open(os.environ["FAKE_NPM_LOG"], "a") as fh:
    fh.write(json.dumps({"args": args, "path": os.environ.get("PATH", ""),
                         "cache": os.environ.get("npm_config_cache")}) + "\n")
time.sleep(float(os.environ.get("FAKE_NPM_SLEEP", "0")))
if os.environ.get("FAKE_NPM_FAIL"):
    sys.stderr.write("npm ERR! code E404\nnpm ERR! 404 Not Found\n")
    sys.exit(1)
prefix = args[args.index("--prefix") + 1]
bins = os.path.join(prefix, "node_modules", ".bin")
os.makedirs(bins, exist_ok=True)
program = os.path.join(bins, os.environ.get("FAKE_NPM_BIN", "adapter"))
with open(program, "w") as fh:
    fh.write("#!%(python)s\nimport os, sys\n"
             "os.execv(%(python)r, [%(python)r, %(fake)r] + (sys.argv[1:] or ['basic']))\n")
os.chmod(program, 0o755)
'''


def make_npm(folder):
    os.makedirs(folder, exist_ok=True)
    path = os.path.join(folder, "npm")
    with open(path, "w") as fh:
        fh.write(FAKE_NPM % {"python": sys.executable, "fake": FAKE})
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


class SpecTests(unittest.TestCase):
    def test_an_npm_entry_gives_package_version_and_program(self):
        entry = {"npm": {"package": "@a/b", "version": "1.2.3", "bin": "b"}}
        self.assertEqual(adapters.spec_of(entry), ("@a/b", "1.2.3", "b"))

    def test_a_command_wins_and_no_npm_means_none(self):
        self.assertIsNone(adapters.spec_of({"command": ["npx", "x"],
                                            "npm": {"package": "x", "version": "1", "bin": "x"}}))
        self.assertIsNone(adapters.spec_of({"command": ["vibe-acp"]}))

    def test_bad_specs_and_ranges_are_refused(self):
        for npm in ("x", {"package": "x"}, {"package": "x", "version": "", "bin": "x"},
                    {"package": "x", "version": "^1.0.0", "bin": "x"},
                    {"package": "x", "version": "latest", "bin": "x"}):
            with self.assertRaises(adapters.AdapterError, msg=repr(npm)):
                adapters.spec_of({"npm": npm})

    def test_folders_are_safe_names(self):
        self.assertEqual(adapters.version_dir("/r", "@scope/pkg", "1.0.0"),
                         os.path.join("/r", "scope_pkg", "1.0.0"))
        self.assertEqual(adapters.package_dir("/r", "../../x"), os.path.join("/r", "x"))


@unittest.skipUnless(POSIX, "the stand-in npm is a script")
class EnsureTests(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-adapt-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.root = os.path.join(self.tmp, "adapters")
        self.npm = make_npm(os.path.join(self.tmp, "nodebin"))
        self.log = os.path.join(self.tmp, "npm.log")
        self.env = dict(os.environ, FAKE_NPM_LOG=self.log, npm_config_cache="/c")

    def calls(self):
        if not os.path.exists(self.log):
            return []
        with open(self.log) as fh:
            return [json.loads(line) for line in fh]

    def ensure(self, version="1.0.0", progress=None, env=None):
        return adapters.ensure(self.root, "@a/adapter", version, "adapter", self.npm,
                               env or self.env, progress)

    def test_installs_once_with_scripts_off_and_then_reuses_it(self):
        said = []
        program = self.ensure(progress=said.append)
        self.assertEqual(program, os.path.join(self.root, "a_adapter", "1.0.0",
                                               "node_modules", ".bin", "adapter"))
        self.assertTrue(os.access(program, os.X_OK))
        self.assertEqual(said, ["Installing @a/adapter 1.0.0 (first start)\u2026"])
        (call,) = self.calls()
        self.assertEqual(call["args"][0], "install")
        self.assertIn("--ignore-scripts", call["args"])
        self.assertEqual(call["args"][-1], "@a/adapter@1.0.0")
        self.assertEqual(call["cache"], "/c")
        self.assertEqual(self.ensure(progress=said.append), program)
        self.assertEqual(len(self.calls()), 1)  # no second install
        self.assertEqual(len(said), 1)
        # Its own package.json keeps npm from installing into a project above.
        pkg = os.path.join(self.root, "a_adapter", "1.0.0", "package.json")
        with open(pkg) as fh:
            self.assertTrue(json.load(fh)["private"])

    def test_a_new_version_replaces_the_old_one(self):
        self.ensure("1.0.0")
        stale = os.path.join(self.root, "a_adapter", "0.9.0.part-1")
        os.makedirs(stale)
        old = time.time() - 2 * adapters.STALE_STAGE_SECONDS
        os.utime(stale, (old, old))
        live = os.path.join(self.root, "a_adapter", "2.0.0.part-99")
        os.makedirs(live)  # another editor installing right now
        self.ensure("2.0.0")
        self.assertEqual(sorted(os.listdir(os.path.join(self.root, "a_adapter"))),
                         ["2.0.0", "2.0.0.part-99"])

    def test_a_failed_install_leaves_nothing_and_says_why(self):
        env = dict(self.env, FAKE_NPM_FAIL="1")
        with self.assertRaises(adapters.AdapterError) as caught:
            self.ensure(env=env)
        self.assertIn("Installing @a/adapter 1.0.0 failed", caught.exception.message)
        self.assertIn("404 Not Found", caught.exception.message)
        self.assertEqual(os.listdir(os.path.join(self.root, "a_adapter")), [])
        self.assertIsNone(adapters.installed(self.root, "@a/adapter", "1.0.0", "adapter"))

    def test_a_package_without_the_program_is_refused(self):
        env = dict(self.env, FAKE_NPM_BIN="other")
        with self.assertRaises(adapters.AdapterError) as caught:
            self.ensure(env=env)
        self.assertIn("no program called 'adapter'", caught.exception.message)
        self.assertEqual(os.listdir(os.path.join(self.root, "a_adapter")), [])

    def test_two_chats_starting_together_install_once(self):
        env = dict(self.env, FAKE_NPM_SLEEP="0.3")
        results = []
        threads = [threading.Thread(target=lambda: results.append(self.ensure(env=env)))
                   for _ in range(3)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(30)
        self.assertEqual(len(set(results)), 1)
        self.assertEqual(len(self.calls()), 1)


@unittest.skipUnless(POSIX, "the stand-in npm is a script")
class SessionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-adapt-s-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.nodebin = os.path.join(self.tmp, "nodebin")
        make_npm(self.nodebin)
        self.log = os.path.join(self.tmp, "npm.log")

    def session(self, agent):
        backend = acp.AcpBackend("pinned", dict({"title": "Pinned"}, **agent))
        info = {"bin": self.nodebin, "npm_cache": os.path.join(self.tmp, "cache")}
        session = backend.start_session({"cwd": self.tmp, "node": lambda: info,
                                         "adapters_dir": os.path.join(self.tmp, "adapters")})
        self.addCleanup(session.close)
        return session

    def test_a_pinned_agent_is_installed_then_started_with_its_args(self):
        session = self.session({"npm": {"package": "@a/adapter", "version": "1.0.0",
                                        "bin": "adapter"},
                                "args": ["config"],
                                "env": {"FAKE_NPM_LOG": self.log}})
        listen = Listen()
        session.add_listener(listen)
        choice = acp.NodeChoice(self.nodebin, {"npm_config_cache": "/c/npm"})
        with mock.patch.object(acp, "choose_node", return_value=choice):
            session.start()
            self.assertTrue(wait_until(lambda: "ready" in listen.kinds()
                                       or "failed" in listen.kinds()))
        # Not "the last event": the agent's commands can arrive right after it.
        self.assertIn("ready", listen.kinds(), listen.events)
        self.assertNotIn("failed", listen.kinds(), listen.events)
        statuses = [p for k, p in listen.events if k == "status"]
        self.assertEqual(statuses, ["Installing @a/adapter 1.0.0 (first start)\u2026", None])
        self.assertIsNone(session.status)
        # The "config" argument reached the agent: it has the config scenario's options.
        self.assertEqual([o["id"] for o in session.options],
                         ["model", "effort", "ultracode", "mode"])
        with open(self.log) as fh:
            call = json.loads(fh.readline())
        self.assertTrue(call["path"].startswith(self.nodebin + os.pathsep))
        self.assertEqual(call["cache"], "/c/npm")

    def test_a_failed_install_is_the_chats_error(self):
        session = self.session({"npm": {"package": "@a/adapter", "version": "1.0.0",
                                        "bin": "adapter"},
                                "env": {"FAKE_NPM_LOG": self.log, "FAKE_NPM_FAIL": "1"}})
        listen = Listen()
        session.add_listener(listen)
        with mock.patch.object(acp, "choose_node", return_value=acp.NodeChoice(self.nodebin)):
            session.start()
            self.assertTrue(wait_until(lambda: "failed" in listen.kinds()))
        error = [p for k, p in listen.events if k == "failed"][0]
        self.assertEqual(error.kind, "install")
        self.assertIn("404 Not Found", error.message)

    def test_a_bad_spec_is_a_config_error(self):
        session = self.session({"npm": {"package": "x", "version": "^1", "bin": "x"}})
        with self.assertRaises(acp.AcpLaunchError) as caught:
            session._launch()
        self.assertEqual(caught.exception.kind, "config")


class SettingsTests(unittest.TestCase):
    def test_the_settings_file_documents_the_default_agents(self):
        path = os.path.join(AGENTS_DIR, "Hyperlime Agents.sublime-settings")
        with open(path, encoding="utf-8") as fh:
            text = "\n".join(line for line in fh if not line.lstrip().startswith("//"))
        documented = json.loads(text)["acp_agents"]
        self.assertEqual(documented, settings.DEFAULTS["acp_agents"])

    def test_the_bar_shows_the_install_status(self):
        bar = chat.option_bar("p", [], starting="Claude Code",
                              status="Installing @a/b 1.0.0 (first start)\u2026")
        self.assertIn("Installing @a/b 1.0.0 (first start)\u2026", bar)
        self.assertIn("Starting Claude Code\u2026", chat.option_bar("p", [], starting="Claude Code"))


if __name__ == "__main__":
    unittest.main()
