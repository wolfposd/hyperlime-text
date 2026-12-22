"""Hyperlime Agents: which Node.js runs an npx agent (the user's own when it
is new enough, else the one "Install Node.js" downloaded)."""

import os
import shutil
import stat
import sys
import tempfile
import unittest
from unittest import mock

import hyperlime
import sublime

from tests.support import AGENTS_DIR, HostTestCase, agents
from tests.test_agents_acp import FAKE

acp = agents("backends.acp")
base = agents("backends.base")
chat = agents("chat")

POSIX = os.name == "posix"


def script(folder, name, body):
    """An executable shell script ``folder/name``."""
    os.makedirs(folder, exist_ok=True)
    path = os.path.join(folder, name)
    with open(path, "w") as fh:
        fh.write("#!/bin/sh\n" + body + "\n")
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


@unittest.skipUnless(POSIX, "shell scripts stand in for node")
class ChooseNodeTests(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-node-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        acp._node_versions.clear()
        self.addCleanup(acp._node_versions.clear)
        self.bundled = os.path.join(self.tmp, "Local", "Node", "26.15.1", "bin")
        script(self.bundled, "node", "echo v26.15.1")
        self.info = {"bin": self.bundled, "npm_cache": os.path.join(self.tmp, "npm-cache"),
                     "version": "26.15.1", "installable": True}

    def user_node(self, version):
        folder = os.path.join(self.tmp, "user-" + version)
        script(folder, "node", "echo %s" % version)
        return folder

    def test_the_users_node_wins_when_it_is_new_enough(self):
        choice = acp.choose_node(self.user_node("v22.3.0"), self.info)
        self.assertIsNone(choice.bin)
        self.assertEqual(choice.env, {})

    def test_an_old_or_missing_node_falls_back_to_the_downloaded_one(self):
        for path in (self.user_node("v20.11.1"), os.path.join(self.tmp, "empty")):
            choice = acp.choose_node(path, self.info)
            self.assertEqual(choice.bin, self.bundled)
            self.assertEqual(choice.env, {"npm_config_cache": self.info["npm_cache"]})

    def test_without_either_the_error_offers_the_download(self):
        info = dict(self.info, bin=None)
        with self.assertRaises(acp.AcpLaunchError) as caught:
            acp.choose_node(self.user_node("v18.0.0"), info)
        self.assertEqual(caught.exception.kind, "no_node")
        self.assertIn("Node.js 18 is too old", caught.exception.message)
        self.assertIn("Install Node.js", caught.exception.message)
        with self.assertRaises(acp.AcpLaunchError) as caught:
            acp.choose_node(os.path.join(self.tmp, "empty"),
                            dict(info, installable=False))
        self.assertIn("Node.js was not found", caught.exception.message)
        self.assertNotIn("\u201cInstall Node.js\u201d", caught.exception.message)
        with self.assertRaises(acp.AcpLaunchError):
            acp.choose_node(os.path.join(self.tmp, "empty"), None)  # outside the editor

    def test_a_node_that_does_not_run_counts_as_none(self):
        broken = os.path.join(self.tmp, "broken")
        script(broken, "node", "exit 3")
        self.assertIsNone(acp.node_major(os.path.join(broken, "node")))
        self.assertEqual(acp.choose_node(broken, self.info).bin, self.bundled)

    def test_versions_are_remembered_per_path(self):
        node = os.path.join(self.user_node("v24.0.0"), "node")
        self.assertEqual(acp.node_major(node), 24)
        with mock.patch.object(acp.subprocess, "run") as run:
            self.assertEqual(acp.node_major(node), 24)
        run.assert_not_called()


@unittest.skipUnless(POSIX, "a shell script stands in for npx")
class LaunchTests(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-npx-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        # The downloaded Node's npx: runs the fake agent, and reports the
        # PATH and npm cache it was given on stderr.
        self.bin = os.path.join(self.tmp, "bin")
        script(self.bin, "npx", 'echo "PATH=$PATH CACHE=$npm_config_cache" >&2\n'
                                'exec "%s" "%s" basic' % (sys.executable, FAKE))

    def start(self, command, env=None):
        info = {"bin": self.bin, "npm_cache": "/c/npm"}
        conn = acp.AcpConnection(command, cwd=self.tmp, env=env, node=lambda: info)
        self.addCleanup(conn.close)
        choice = acp.NodeChoice(self.bin, {"npm_config_cache": "/c/npm"})
        with mock.patch.object(acp, "choose_node", return_value=choice) as chooser:
            conn.start()
        return conn, chooser

    def test_npx_runs_from_the_downloaded_node_with_its_cache(self):
        conn, chooser = self.start(["npx", "-y", "some-adapter"])
        self.assertEqual(chooser.call_args[0][1], {"bin": self.bin, "npm_cache": "/c/npm"})
        result = conn.request("initialize", {"protocolVersion": 1}, timeout=10)
        self.assertEqual(result["protocolVersion"], 1)
        line = next(l for l in conn.stderr_tail().splitlines() if l.startswith("PATH="))
        self.assertTrue(line.startswith("PATH=%s%s" % (self.bin, os.pathsep)), line)
        self.assertTrue(line.endswith("CACHE=/c/npm"), line)

    def test_the_agents_own_env_keeps_its_path_after_the_node(self):
        conn, _ = self.start(["npx", "x"], env={"PATH": "/agent/bin", "npm_config_cache": "/mine"})
        conn.request("initialize", {"protocolVersion": 1}, timeout=10)
        line = next(l for l in conn.stderr_tail().splitlines() if l.startswith("PATH="))
        self.assertEqual(line, "PATH=%s%s/agent/bin CACHE=/mine" % (self.bin, os.pathsep))

    def test_other_commands_do_not_look_for_node(self):
        conn = acp.AcpConnection([sys.executable, FAKE, "basic"], cwd=self.tmp,
                                 node=lambda: self.fail("asked for node"))
        self.addCleanup(conn.close)
        with mock.patch.object(acp, "choose_node") as chooser:
            conn.start()
        chooser.assert_not_called()

    def test_a_missing_node_is_the_chats_error(self):
        backend = acp.AcpBackend("claude_code", {"title": "Claude Code",
                                                 "command": ["npx", "-y", "adapter"]})
        session = backend.start_session({"cwd": self.tmp, "node": lambda: None})
        self.addCleanup(session.close)
        error = acp.AcpLaunchError("no_node", "This agent needs Node.js 22 or newer: x. "
                                              "Run \u201cInstall Node.js\u201d to download it.")
        with mock.patch.object(acp, "choose_node", side_effect=error):
            with self.assertRaises(acp.AcpLaunchError):
                session._ensure_started()
        self.assertEqual(session._error_for(error).kind, "no_node")


class ErrorCardTests(unittest.TestCase):
    def test_the_no_node_error_has_an_install_button(self):
        entry = chat.Entry("notice", "This agent needs Node.js 22 or newer: Node.js was not "
                           "found. Run \u201cInstall Node.js\u201d to download it.",
                           notes=["no_node"], kind="error")
        html = chat._render_entry(entry)
        self.assertIn('<a class="btn" href="subl:install_node">Install Node.js</a>', html)
        other = chat.Entry("notice", "Could not find `vibe-acp`.", notes=["not_found"],
                           kind="error")
        self.assertNotIn("install_node", chat._render_entry(other))


class NodePathApiTests(HostTestCase):
    def test_node_path_asks_the_editor(self):
        self.load()
        info = hyperlime.node_path()
        self.assertEqual(info["version"], "26.15.1")
        self.assertIsNone(info["bin"])
        self.assertTrue(info["installable"])


if __name__ == "__main__":
    unittest.main()
