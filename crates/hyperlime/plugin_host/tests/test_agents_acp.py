"""The ACP client backend: framing, process handling, session events, files.

Most tests run the real subprocess ``fake_acp_agent.py`` with a scenario.
"""

import json
import os
import shutil
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

from tests.support import agents

acp = agents("backends.acp")
base = agents("backends.base")
backends = agents("backends")
settings = agents("settings")

HERE = os.path.dirname(os.path.abspath(__file__))
FAKE = os.path.join(HERE, "fake_acp_agent.py")

TextDelta, Thinking, Done, Error = base.TextDelta, base.Thinking, base.Done, base.Error
ToolCall, ToolCallUpdate, Plan = base.ToolCall, base.ToolCallUpdate, base.Plan
PermissionRequest = base.PermissionRequest


def wait_until(predicate, timeout=5.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if predicate():
            return True
        time.sleep(0.01)
    return predicate()


def fake_command(scenario):
    return [sys.executable, FAKE, scenario]


class Recorder(object):
    """Collects the events of one turn; ``finished`` is set by Done or Error."""

    def __init__(self):
        self.events = []
        self.finished = threading.Event()

    def on_event(self, event):
        self.events.append(event)
        if isinstance(event, (Done, Error)):
            self.finished.set()

    def texts(self):
        return "".join(e.text for e in self.events if isinstance(e, TextDelta))

    def first(self, kind):
        return next((e for e in self.events if isinstance(e, kind)), None)


class TempDirTestCase(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-acp-"))
        self.closers = []

    def tearDown(self):
        for closer in reversed(self.closers):
            closer()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def path(self, *parts):
        return os.path.join(self.tmp, *parts)


# ---------------------------------------------------------------------------
# Pure helpers
# ---------------------------------------------------------------------------

class HelperTests(unittest.TestCase):
    def test_tool_call_content_text_and_diffs(self):
        # Shapes as the Claude Code adapter sends them.
        update = {"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
                  "content": [
                      {"type": "content", "content": {"type": "text",
                                                      "text": "```console\ntotal 8\n```"}},
                      {"type": "diff", "path": "/p/a.py", "oldText": "a\n", "newText": "b\n"},
                      {"type": "diff", "path": "/p/new.py", "oldText": None, "newText": "x"},
                      {"type": "terminal", "terminalId": "term-1"},
                      {"type": "content", "content": {"type": "image", "data": "..."}}]}
        [event] = acp.events_for_update(update)
        self.assertEqual(event.fields["content"], [
            {"type": "text", "text": "```console\ntotal 8\n```"},
            {"type": "diff", "path": "/p/a.py", "old": "a\n", "new": "b\n"},
            {"type": "diff", "path": "/p/new.py", "old": None, "new": "x"}])
        started = acp.events_for_update({"sessionUpdate": "tool_call", "toolCallId": "t2",
                                         "title": "Edit", "kind": "edit", "content": []})
        self.assertEqual(started[0].content, [])
        no_content = acp.events_for_update({"sessionUpdate": "tool_call_update",
                                            "toolCallId": "t2", "title": "Edit a.py"})
        self.assertNotIn("content", no_content[0].fields)

    def test_extended_path_adds_tool_dirs_once_and_keeps_order(self):
        with mock.patch.dict(os.environ, {"HOME": "/Users/tester"}):
            path = acp.extended_path("/usr/bin:/bin:/opt/homebrew/bin")
        parts = path.split(os.pathsep)
        self.assertEqual(parts[:3], ["/usr/bin", "/bin", "/opt/homebrew/bin"])
        self.assertEqual(parts.count("/opt/homebrew/bin"), 1)
        self.assertIn("/usr/local/bin", parts)
        self.assertIn("/Users/tester/.local/bin", parts)
        self.assertIn("/Users/tester/.npm-global/bin", parts)
        self.assertIn("/Users/tester/.volta/bin", parts)
        self.assertIn("/Users/tester/.bun/bin", parts)

    def test_child_env_extends_path_and_adds_the_agent_env(self):
        env = acp.child_env({"HL_TEST_VALUE": 7})
        self.assertIn("/opt/homebrew/bin", env["PATH"].split(os.pathsep))
        self.assertEqual(env["HL_TEST_VALUE"], "7")

    def test_resolve_command_finds_executables_on_the_given_path(self):
        tmp = tempfile.mkdtemp(prefix="hl-bin-")
        try:
            exe = os.path.join(tmp, "hl-fake-agent")
            with open(exe, "w") as fh:
                fh.write("#!/bin/sh\n")
            os.chmod(exe, 0o755)
            self.assertEqual(acp.resolve_command("hl-fake-agent", tmp), exe)
            self.assertIsNone(acp.resolve_command("hl-no-such-agent", tmp))
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_events_for_text_and_thoughts(self):
        self.assertEqual(acp.events_for_update({"sessionUpdate": "agent_message_chunk",
                                                "content": {"type": "text", "text": "hi"}}),
                         [TextDelta("hi")])
        self.assertEqual(acp.events_for_update({"sessionUpdate": "agent_thought_chunk",
                                                "content": {"type": "text", "text": "hm"}}),
                         [Thinking("hm")])
        # Images and empty text carry nothing to show.
        self.assertEqual(acp.events_for_update({"sessionUpdate": "agent_message_chunk",
                                                "content": {"type": "image"}}), [])
        self.assertEqual(acp.events_for_update({"sessionUpdate": "agent_message_chunk",
                                                "content": {"type": "text", "text": ""}}), [])

    def test_events_for_a_tool_call_fill_defaults(self):
        (event,) = acp.events_for_update({
            "sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Read a.py",
            "kind": "read", "status": "in_progress",
            "locations": [{"path": "/p/a.py", "line": 4}, {"line": 2}, {"path": "/p/b.py"}],
            "rawInput": {"path": "/p/a.py"}})
        self.assertIsInstance(event, ToolCall)
        self.assertEqual((event.id, event.title, event.kind, event.status),
                         ("c1", "Read a.py", "read", "in_progress"))
        self.assertEqual(event.locations, [{"path": "/p/a.py", "line": 4},
                                           {"path": "/p/b.py", "line": None}])
        self.assertEqual(event.raw_input, {"path": "/p/a.py"})
        (bare,) = acp.events_for_update({"sessionUpdate": "tool_call", "toolCallId": "c2",
                                         "kind": "sorcery", "status": "maybe"})
        self.assertEqual((bare.title, bare.kind, bare.status), ("Tool call", "other", "pending"))

    def test_events_for_a_tool_call_update_carry_only_changed_fields(self):
        (event,) = acp.events_for_update({"sessionUpdate": "tool_call_update",
                                          "toolCallId": "c1", "status": "completed"})
        self.assertIsInstance(event, ToolCallUpdate)
        self.assertEqual(event.id, "c1")
        self.assertEqual(event.fields, {"status": "completed"})
        (empty,) = acp.events_for_update({"sessionUpdate": "tool_call_update",
                                          "toolCallId": "c1", "status": "bogus"})
        self.assertEqual(empty.fields, {})

    def test_events_for_a_plan(self):
        (event,) = acp.events_for_update({"sessionUpdate": "plan", "entries": [
            {"content": "Look", "priority": "high", "status": "completed"},
            {"content": "Edit"}]})
        self.assertIsInstance(event, Plan)
        self.assertEqual(event.entries, [
            {"content": "Look", "priority": "high", "status": "completed"},
            {"content": "Edit", "priority": "medium", "status": "pending"}])

    def test_unknown_updates_are_ignored(self):
        for kind in ("user_message_chunk", "available_commands_update", "current_mode_update"):
            self.assertEqual(acp.events_for_update({"sessionUpdate": kind}), [])
        self.assertEqual(acp.events_for_update("not a dict"), [])

    def test_slice_lines(self):
        text = "one\ntwo\nthree\nfour\n"
        self.assertEqual(acp.slice_lines(text), text)
        self.assertEqual(acp.slice_lines(text, 2), "two\nthree\nfour\n")
        self.assertEqual(acp.slice_lines(text, 2, 2), "two\nthree\n")
        self.assertEqual(acp.slice_lines(text, None, 1), "one\n")
        self.assertEqual(acp.slice_lines(text, 0, -1), text)

    def test_once_runs_the_first_call_only(self):
        calls = []
        once_fn = base.once(calls.append)
        self.assertTrue(once_fn(1))
        self.assertFalse(once_fn(2))
        self.assertEqual(calls, [1])

    def test_once_is_safe_across_threads(self):
        calls = []
        once_fn = base.once(lambda: calls.append(1))
        threads = [threading.Thread(target=once_fn) for _ in range(20)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(calls, [1])

    def test_permission_request_options_and_respond(self):
        answers = []
        request = PermissionRequest("perm-1", "Run", [{"id": "yes", "name": "Allow"}],
                                    respond=answers.append)
        self.assertEqual(request.options, [{"id": "yes", "name": "Allow"}])
        self.assertTrue(request.respond("yes"))
        self.assertFalse(request.respond(None))
        self.assertEqual(answers, ["yes"])


class BackendRegistryTests(unittest.TestCase):
    AGENTS = {
        "claude_code": {"title": "Claude Code", "command": ["npx", "-y", "x"]},
        "mine": {"command": ["my-agent"]},
    }

    def test_create_backend_builds_an_acp_backend_for_an_agent_key(self):
        backend = backends.create_backend("claude_code", {}, agents=self.AGENTS)
        self.assertIsInstance(backend, acp.AcpBackend)
        self.assertEqual(backend.title, "Claude Code")
        self.assertEqual(backend.name, "acp")
        self.assertEqual(backends.create_backend("mine", {}, agents=self.AGENTS).title, "mine")

    def test_create_backend_reads_the_setting_when_no_agents_are_given(self):
        backend = backends.create_backend("mine", {"acp_agents": self.AGENTS})
        self.assertEqual(backend.agent["command"], ["my-agent"])

    def test_unknown_backend_names_the_known_ones(self):
        with self.assertRaises(ValueError) as caught:
            backends.create_backend("nope", {}, agents=self.AGENTS)
        message = str(caught.exception)
        self.assertIn("'nope'", message)
        for name in ("anthropic_api", "codex", "mine"):
            self.assertIn(name, message)

    def test_backend_choices_list_the_api_first(self):
        choices = backends.backend_choices(self.AGENTS)
        self.assertEqual(choices, [("anthropic_api", "Claude"), ("claude_code", "Claude Code"),
                                   ("mine", "mine")])

    def test_acp_agents_setting_merges_over_the_defaults(self):
        user = {"acp_agents": {"codex": {"login_hint": "Mine."},
                               "mine": {"title": "Mine", "command": ["m"]}}}
        with mock.patch.object(settings, "load", return_value=user):
            agents_now = settings.acp_agents()
        self.assertEqual(agents_now["codex"]["title"], "Codex")
        self.assertEqual(agents_now["codex"]["login_hint"], "Mine.")
        self.assertEqual(agents_now["mine"]["command"], ["m"])
        self.assertEqual(sorted(agents_now), ["claude_code", "codex", "gemini", "mine", "vibe"])

    def test_default_agents_are_the_four_documented_ones(self):
        with mock.patch.object(settings, "load", return_value={}):
            agents_now = settings.acp_agents()
        # The npm agents are pinned to exact versions, not run with npx.
        claude = agents_now["claude_code"]
        self.assertNotIn("command", claude)
        self.assertEqual(claude["npm"]["package"], "@agentclientprotocol/claude-agent-acp")
        self.assertEqual(claude["npm"]["bin"], "claude-agent-acp")
        for key in ("claude_code", "codex", "gemini"):
            self.assertRegex(agents_now[key]["npm"]["version"], r"^\d+\.\d+\.\d+$", key)
        self.assertEqual(agents_now["gemini"]["args"], ["--acp"])
        self.assertEqual(agents_now["vibe"]["command"], ["vibe-acp"])
        for key, agent in agents_now.items():
            self.assertTrue(agent.get("login_hint"), key)


# ---------------------------------------------------------------------------
# The connection, with the fake agent process
# ---------------------------------------------------------------------------

class ConnectionTests(TempDirTestCase):
    def connect(self, scenario, **kwargs):
        conn = acp.AcpConnection(fake_command(scenario), cwd=self.tmp, **kwargs)
        conn.start()
        self.closers.append(conn.close)
        return conn

    def test_requests_get_results_and_ids_count_up(self):
        conn = self.connect("basic")
        init = conn.request("initialize", {"protocolVersion": 1}, timeout=10)
        self.assertEqual(init["protocolVersion"], 1)
        new = conn.request("session/new", {"cwd": self.tmp, "mcpServers": []}, timeout=10)
        self.assertEqual(new["sessionId"], "sess-1")
        self.assertEqual(conn._next_id, 2)

    def test_an_error_reply_raises_with_its_code(self):
        conn = self.connect("basic")
        with self.assertRaises(acp.AcpError) as caught:
            conn.request("no/such/method", {}, timeout=10)
        self.assertEqual(caught.exception.code, -32601)
        self.assertIn("no/such/method", caught.exception.message)

    def test_an_unknown_request_from_the_agent_gets_method_not_found(self):
        updates = []
        conn = self.connect("unknown", on_notification=lambda m, p: updates.append(p))
        result = conn.request("session/prompt", {"sessionId": "sess-1", "prompt": []},
                              timeout=10)
        self.assertEqual(result["stopReason"], "end_turn")
        texts = [p["update"]["content"]["text"] for p in updates
                 if p.get("update", {}).get("sessionUpdate") == "agent_message_chunk"]
        self.assertEqual(texts, ["code -32601"])

    def test_incoming_requests_reach_the_handler_and_are_answered_later(self):
        seen = []

        def handler(method, params, reply):
            seen.append((method, params))
            threading.Timer(0.05, reply, kwargs={"result": {"outcome": {"outcome": "cancelled"}}}).start()
        conn = self.connect("permission", on_request=handler)
        # The permission scenario asks for permission inside its prompt.
        conn.request("session/prompt", {"sessionId": "sess-1", "prompt": []}, timeout=10)
        self.assertEqual(seen[0][0], "session/request_permission")
        self.assertEqual(seen[0][1]["toolCall"]["toolCallId"], "t2")

    def test_the_process_exit_fails_pending_requests_with_the_stderr_tail(self):
        conn = self.connect("crash")
        with self.assertRaises(acp.AgentExited) as caught:
            conn.request("initialize", {"protocolVersion": 1}, timeout=10)
        self.assertIn("exited", caught.exception.message)
        self.assertIn("fatal: the agent cannot start", caught.exception.message)
        self.assertTrue(conn.exited)
        with self.assertRaises(acp.AgentExited):
            conn.request("initialize", {}, timeout=10)

    def test_a_request_that_gets_no_reply_times_out(self):
        conn = self.connect("hang")
        with self.assertRaises(acp.AcpTimeout):
            conn.request("session/prompt", {"sessionId": "sess-1", "prompt": []}, timeout=0.2)

    def test_close_terminates_the_process(self):
        conn = self.connect("basic")
        conn.request("initialize", {"protocolVersion": 1}, timeout=10)
        proc = conn._proc
        conn.close()
        self.assertTrue(wait_until(lambda: proc.poll() is not None, timeout=5))
        with self.assertRaises(acp.AcpError):
            conn.request("initialize", {}, timeout=10)

    def test_a_missing_program_is_a_clear_launch_error(self):
        conn = acp.AcpConnection(["hl-no-such-agent-xyz"])
        with self.assertRaises(acp.AcpLaunchError) as caught:
            conn.start()
        self.assertEqual(caught.exception.kind, "not_found")
        self.assertIn("Could not find `hl-no-such-agent-xyz`", caught.exception.message)

    def test_a_missing_npx_says_to_install_node(self):
        with mock.patch.object(acp, "resolve_command", return_value=None):
            conn = acp.AcpConnection(["npx", "-y", "some-agent"])
            with self.assertRaises(acp.AcpLaunchError) as caught:
                conn.start()
        self.assertIn("Node.js", caught.exception.message)

    def test_a_command_must_be_a_list_of_strings(self):
        for bad in ("npx -y agent", [], ["npx", 3], None):
            with self.assertRaises(acp.AcpLaunchError) as caught:
                acp.AcpConnection(bad)
            self.assertEqual(caught.exception.kind, "config")


# ---------------------------------------------------------------------------
# Sessions: the turn, the events, cancel, files, the process lifetime
# ---------------------------------------------------------------------------

class SessionTests(TempDirTestCase):
    def session(self, scenario, context=None, **agent):
        config = {"title": "Fake", "command": fake_command(scenario), "login_hint": "HINT"}
        config.update(agent)
        backend = acp.AcpBackend("fake", config)
        ctx = {"cwd": self.tmp}
        ctx.update(context or {})
        session = backend.start_session(ctx)
        self.closers.append(session.close)
        return session

    def run_turn(self, session, text, timeout=10):
        rec = Recorder()
        session.prompt(text, rec.on_event)
        self.assertTrue(rec.finished.wait(timeout), "turn did not finish: %r" % rec.events)
        return rec

    def test_a_basic_turn_streams_text_and_ends(self):
        session = self.session("basic")
        rec = self.run_turn(session, "hi")
        self.assertEqual(rec.events[:2], [TextDelta("Hello"), TextDelta(" world")])
        self.assertEqual(rec.events[-1].stop_reason, "end_turn")
        self.assertEqual(len(rec.events), 3)

    def test_a_second_turn_reuses_the_process(self):
        session = self.session("basic")
        self.run_turn(session, "one")
        conn = session._conn
        rec = self.run_turn(session, "two")
        self.assertEqual(rec.texts(), "Hello world")
        self.assertIs(session._conn, conn)

    def test_tool_calls_plans_and_thoughts_become_events(self):
        session = self.session("tools")
        rec = self.run_turn(session, "tools /x/notes.txt")
        kinds = [type(e).__name__ for e in rec.events]
        self.assertEqual(kinds, ["Thinking", "ToolCall", "ToolCallUpdate", "Plan",
                                 "TextDelta", "Done"])
        call = rec.events[1]
        self.assertEqual((call.id, call.title, call.kind, call.status),
                         ("t1", "Read notes", "read", "pending"))
        self.assertEqual(call.locations, [{"path": "/x/notes.txt", "line": 3}])
        self.assertEqual(rec.events[2].fields, {"status": "completed",
                                                "title": "Read notes (done)"})
        self.assertEqual(rec.events[3].entries[1]["status"], "in_progress")
        self.assertEqual(rec.events[-1].stop_reason, "end_turn")

    def test_a_permission_answer_reaches_the_agent(self):
        session = self.session("permission")
        rec = Recorder()
        session.prompt("go", rec.on_event)
        self.assertTrue(wait_until(lambda: rec.first(PermissionRequest) is not None))
        request = rec.first(PermissionRequest)
        self.assertEqual(request.title, "Run the tests")
        self.assertEqual([o["id"] for o in request.options], ["yes", "no"])
        self.assertEqual(request.options[0]["name"], "Allow once")
        self.assertTrue(request.respond("yes"))
        self.assertFalse(request.respond("no"))
        self.assertTrue(rec.finished.wait(10))
        self.assertIn("Permission: yes", rec.texts())
        self.assertEqual(rec.events[-1].stop_reason, "end_turn")

    def test_cancel_answers_the_permission_and_ends_the_turn_cancelled(self):
        session = self.session("permission")
        rec = Recorder()
        session.prompt("go", rec.on_event)
        self.assertTrue(wait_until(lambda: rec.first(PermissionRequest) is not None))
        request = rec.first(PermissionRequest)
        session.cancel()
        self.assertTrue(rec.finished.wait(10))
        self.assertEqual(rec.events[-1], Done("cancelled", {}))
        self.assertIn("Permission: cancelled", rec.texts())
        self.assertFalse(request.respond("yes"))  # already answered

    def test_cancel_stops_a_hanging_turn(self):
        session = self.session("hang")
        rec = Recorder()
        session.prompt("go", rec.on_event)
        self.assertTrue(wait_until(lambda: rec.texts() == "waiting"))
        session.cancel()
        self.assertTrue(rec.finished.wait(10))
        self.assertEqual(rec.events[-1].stop_reason, "cancelled")
        self.assertIsNone(rec.first(Error))

    def test_cancel_during_startup_ends_the_turn_cancelled(self):
        session = self.session("hang")
        rec = Recorder()
        session.prompt("go", rec.on_event)
        session.cancel()
        self.assertTrue(rec.finished.wait(10))
        self.assertEqual(rec.events[-1].stop_reason, "cancelled")
        self.assertIsNone(rec.first(Error))

    def test_a_crash_at_startup_is_an_error_with_the_stderr_tail(self):
        rec = self.run_turn(self.session("crash"), "hi")
        error = rec.events[-1]
        self.assertIsInstance(error, Error)
        self.assertEqual(error.kind, "agent_exited")
        self.assertIn("fatal: the agent cannot start", error.message)

    def test_a_crash_during_a_prompt_is_an_error_with_the_stderr_tail(self):
        rec = self.run_turn(self.session("crash_prompt"), "hi")
        error = rec.events[-1]
        self.assertEqual(error.kind, "agent_exited")
        self.assertIn("fatal: lost the model", error.message)

    def test_login_required_names_the_hint(self):
        rec = self.run_turn(self.session("auth"), "hi")
        error = rec.events[-1]
        self.assertEqual(error.kind, "auth")
        self.assertIn("Fake is not signed in", error.message)
        self.assertIn("HINT", error.message)

    def test_a_missing_agent_program_is_not_found(self):
        session = self.session("basic", command=["hl-no-such-agent-xyz"])
        rec = self.run_turn(session, "hi")
        self.assertEqual(rec.events[-1].kind, "not_found")
        self.assertIn("Could not find `hl-no-such-agent-xyz`", rec.events[-1].message)

    def test_a_bad_command_setting_is_a_config_error(self):
        rec = self.run_turn(self.session("basic", command="npx -y agent"), "hi")
        self.assertEqual(rec.events[-1].kind, "config")

    def test_the_session_cwd_is_sent_to_the_agent(self):
        rec = self.run_turn(self.session("cwd"), "where")
        self.assertEqual(rec.texts(), self.tmp)

    def test_the_editor_mcp_servers_are_offered_with_the_agents_capabilities(self):
        seen = []

        def servers(caps):
            seen.append(caps)
            return [{"type": "http", "name": "hyperlime", "url": "http://127.0.0.1:1/mcp",
                     "headers": []}]
        rec = self.run_turn(self.session("mcp", {"mcp_servers": servers}), "which")
        self.assertEqual(seen, [{"mcpCapabilities": {"http": True}}])
        self.assertEqual(json.loads(rec.texts())[0]["name"], "hyperlime")

    def test_a_failing_mcp_server_list_still_starts_the_chat(self):
        def servers(caps):
            raise RuntimeError("no port")
        rec = self.run_turn(self.session("mcp", {"mcp_servers": servers}), "which")
        self.assertEqual(json.loads(rec.texts()), [])
        self.assertEqual(json.loads(self.run_turn(self.session("mcp"), "x").texts()), [])

    def test_file_read_comes_from_disk(self):
        with open(self.path("notes.txt"), "w") as fh:
            fh.write("hello\nworld\n")
        rec = self.run_turn(self.session("fs"), "read " + self.path("notes.txt"))
        self.assertEqual(rec.texts(), "read: hello\nworld\n")

    def test_file_read_applies_line_and_limit(self):
        with open(self.path("notes.txt"), "w") as fh:
            fh.write("one\ntwo\nthree\n")
        rec = self.run_turn(self.session("fs"), "slice %s 2 1" % self.path("notes.txt"))
        self.assertEqual(rec.texts(), "slice: two\n")

    def test_relative_paths_are_refused(self):
        rec = self.run_turn(self.session("fs"), "read notes.txt")
        self.assertIn("error The path must be absolute", rec.texts())

    def test_file_write_creates_parent_directories(self):
        target = self.path("a", "b", "c.txt")
        rec = self.run_turn(self.session("fs"), "write %s\nNEW TEXT" % target)
        self.assertEqual(rec.texts(), "wrote")
        with open(target) as fh:
            self.assertEqual(fh.read(), "NEW TEXT")

    def test_the_editor_files_object_is_used_when_given(self):
        class Files(object):
            def __init__(self):
                self.written = []

            def read_text(self, path):
                return "buffer text"

            def write_text(self, path, content):
                self.written.append((path, content))
        files = Files()
        session = self.session("fs", context={"files": files})
        rec = self.run_turn(session, "read " + self.path("x.txt"))
        self.assertEqual(rec.texts(), "read: buffer text")
        self.run_turn(session, "write %s\nbody" % self.path("x.txt"))
        self.assertEqual(files.written, [(self.path("x.txt"), "body")])
        self.assertFalse(os.path.exists(self.path("x.txt")))

    def test_an_unknown_request_is_answered_with_its_error(self):
        rec = self.run_turn(self.session("unknown"), "hi")
        self.assertEqual(rec.texts(), "code -32601")

    def test_close_ends_the_agent_process(self):
        session = self.session("basic")
        self.run_turn(session, "hi")
        proc = session._conn._proc
        session.close()
        self.assertTrue(wait_until(lambda: proc.poll() is not None, timeout=5))
        self.assertIsNone(session._conn)


if __name__ == "__main__":
    unittest.main()
