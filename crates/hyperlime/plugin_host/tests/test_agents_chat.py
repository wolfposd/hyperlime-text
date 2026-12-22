"""Hyperlime Agents: the chat controller, driven through the fake editor.

The backend is a scripted fake: each test says what the worker thread emits.
Submit and close go through the callback tokens the editor would fire.
"""

import json
import os
import shutil
import tempfile
import threading
import time
import unittest
from unittest import mock

import sublime
import sublime_plugin

from tests.support import AGENTS_DIR, HostTestCase, agents

base = agents("backends.base")
chat = agents("chat")
commands = agents("agents")
markdown = agents("markdown")
settings = agents("settings")

TextDelta, Done, Error = base.TextDelta, base.Done, base.Error
ToolCall, ToolCallUpdate, Plan = base.ToolCall, base.ToolCallUpdate, base.Plan
PermissionRequest, Thinking = base.PermissionRequest, base.Thinking


class FakeSession(base.AgentSession):
    def run_turn(self, text, turn):
        self.backend.prompts.append(text)
        self.backend.script(text, turn, self)


class FakeBackend(base.AgentBackend):
    name = "fake"

    def __init__(self):
        base.AgentBackend.__init__(self, {})
        self.prompts = []
        self.sessions = []
        self.script = lambda text, turn, session: turn.finish(Done("end_turn", {}))

    def start_session(self, context=None):
        session = FakeSession(self, context)
        self.sessions.append(session)
        return session


class StubRegion(object):
    def __init__(self, text):
        self.text = text

    def empty(self):
        return not self.text


class StubView(object):
    """Just enough of a sublime.View for expand_context and the controller."""

    def __init__(self, text="", selections=(), file_name="/proj/src/a.py", view_id=7):
        self.text = text
        self._sel = [StubRegion(s) for s in selections]
        self._file = file_name
        self._id = view_id

    def id(self):
        return self._id

    def file_name(self):
        return self._file

    def name(self):
        return ""

    def sel(self):
        return self._sel

    def substr(self, region):
        if isinstance(region, StubRegion):
            return region.text
        return self.text

    def size(self):
        return len(self.text)


def wait_until(predicate, timeout=5.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if predicate():
            return True
        time.sleep(0.01)
    return predicate()


class ExpandContextTests(unittest.TestCase):
    def test_selection_is_inserted_in_an_element(self):
        view = StubView("x", selections=["print(1)", "print(2)"])
        text, notes = chat.expand_context("explain @selection please", view)
        self.assertIn('<selection source="a.py">\nprint(1)\nprint(2)\n</selection>', text)
        self.assertEqual(notes, ["selection from a.py (17 B)"])

    def test_file_is_the_whole_buffer(self):
        view = StubView("line one\nline two")
        text, notes = chat.expand_context("review @file", view)
        self.assertIn('<file source="a.py">\nline one\nline two\n</file>', text)
        self.assertEqual(notes, ["file from a.py (17 B)"])

    def test_empty_selection_and_no_view(self):
        text, notes = chat.expand_context("@selection", StubView("abc"))
        self.assertEqual((text, notes), ("(no selection)", ["no selection in a.py"]))
        text, notes = chat.expand_context("@file", None)
        self.assertEqual((text, notes), ("(no editor view)", ["no editor view: @file left out"]))

    def test_mentions_inside_words_are_left_alone(self):
        text, notes = chat.expand_context("mail a@file.com or x@selection", StubView("abc"))
        self.assertEqual(text, "mail a@file.com or x@selection")
        self.assertEqual(notes, [])

    def test_large_content_is_capped_and_marked(self):
        big = "a" * (300 * 1024)
        text, notes = chat.expand_context("@file", StubView(big))
        self.assertIn("[truncated]", text)
        self.assertLess(len(text), 201 * 1024)
        self.assertTrue(notes[0].endswith("truncated to 200 KB"))

    def test_cap_does_not_split_a_character(self):
        big = "\u00e9" * (150 * 1024)  # 2 bytes each: 300 KB in total
        text, _ = chat.expand_context("@file", StubView(big))
        text.encode("utf-8")  # would raise on a split sequence
        self.assertIn("[truncated]", text)


class RenderTests(unittest.TestCase):
    def test_user_text_is_escaped(self):
        entry = chat.Entry("user", "<script>x</script>\nsecond")
        entry.done = True
        html = entry.html()
        self.assertNotIn("<script", html)
        self.assertIn("&lt;script&gt;x&lt;/script&gt;<br>second", html)

    def test_finished_entries_cache_their_html(self):
        entry = chat.Entry("assistant", "**hi**")
        entry.done = True
        with mock.patch.object(chat, "_render_entry", wraps=chat._render_entry) as render:
            first = entry.html()
            second = entry.html()
        self.assertEqual(first, second)
        self.assertEqual(render.call_count, 1)

    def test_streaming_entries_are_not_cached(self):
        entry = chat.Entry("assistant", "a")
        with mock.patch.object(chat, "_render_entry", wraps=chat._render_entry) as render:
            entry.html()
            entry.text += "b"
            self.assertIn("ab", entry.html())
        self.assertEqual(render.call_count, 2)

    def test_waiting_line_and_stop_link(self):
        entry = chat.Entry("assistant")
        page = chat.build_page([entry], chat.stop_href("agents.chat.3"))
        self.assertIn("thinking\u2026", page)
        self.assertTrue(page.startswith(chat.STYLE))
        self.assertIn('<a class="btn" href="subl:agents_stop '
                      '{&quot;panel&quot;:&quot;agents.chat.3&quot;}">Stop</a>', page)

    def test_a_running_turn_shows_how_long_it_has_worked(self):
        self.assertEqual([chat.duration(s) for s in (0, 8.9, 60, 70, 3599, 3600, 7384)],
                         ["0s", "8s", "1m 0s", "1m 10s", "59m 59s", "1h 0m", "2h 3m"])
        entry = chat.Entry("assistant")
        page = chat.build_page([entry], chat.stop_href("p"), elapsed=70.4)
        self.assertIn("Working for 1m 10s\u2026", page)
        self.assertNotIn("Working for", chat.build_page([entry]))
        ask = chat.Entry("permission", data={"panel": "p", "request": "1", "title": "Run",
                                             "options": [], "chosen": None})
        page = chat.build_page([ask, entry], chat.stop_href("p"), elapsed=5)
        self.assertIn("Waiting for your answer (5s)", page)
        self.assertNotIn("Working for", page)

    def test_stop_href_parses_like_the_editor(self):
        href = chat.stop_href("agents.chat.3")
        rest = href[len("subl:"):].strip()
        name, _, args = rest.partition(" ")
        self.assertEqual(name, "agents_stop")
        self.assertEqual(json.loads(args), {"panel": "agents.chat.3"})

    def test_done_notices(self):
        self.assertEqual(chat.done_notice(Done("refusal")).kind, "refusal")
        self.assertIn("max_tokens", chat.done_notice(Done("max_tokens")).text)
        self.assertEqual(chat.done_notice(Done("cancelled")).text, "Stopped.")
        self.assertIsNone(chat.done_notice(Done("end_turn")))


class ChatControllerTests(HostTestCase):
    def setUp(self):
        super().setUp()
        sublime_plugin._BUILTIN_PACKAGES["Hyperlime Agents"] = AGENTS_DIR
        self.load()
        self.wid = sorted(self.editor.windows)[0]
        self.win = sublime.Window(self.wid)
        self.backend = FakeBackend()

    def tearDown(self):
        chat._chats.clear()
        chat._input_views.clear()
        super().tearDown()

    def open(self):
        controller = chat.open_chat(self.win, self.backend)
        self.assertEqual(controller.panel.kind, "chat")
        return controller

    def panel(self, controller):
        return self.editor.side_panels[(self.wid, controller.id)]

    def html(self, controller):
        """The transcript markup, without the page's stylesheet."""
        page = self.panel(controller)["html"]
        self.assertTrue(page.startswith(chat.STYLE))
        return page[len(chat.STYLE):]

    def submit(self, controller, text):
        self.editor.fire(self.panel(controller)["submit_token"], text)

    def test_opens_a_chat_panel_with_a_claude_title(self):
        first = self.open()
        second = self.open()
        self.assertTrue(first.id.startswith("agents.chat."))
        self.assertNotEqual(first.id, second.id)
        self.assertEqual(self.panel(first)["title"], "Claude")
        self.assertEqual(self.panel(second)["title"], "Claude 2")
        self.assertIsNotNone(self.panel(first)["input_view"])

    def test_submit_streams_and_finishes(self):
        def script(text, turn, session):
            turn.emit(TextDelta("Hel"))
            turn.emit(TextDelta("lo **there**"))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "Hi <you>")
        self.assertTrue(wait_until(lambda: "<b>there</b>" in self.html(c)))
        html = self.html(c)
        self.assertIn('<div class="role">You</div>', html)
        self.assertIn("Hi &lt;you&gt;", html)
        self.assertIn('<div class="role role-ai">Claude</div>', html)
        self.assertIn("Hello", html)
        self.assertNotIn("thinking", html)
        self.assertNotIn("Stop</a>", html)
        self.assertEqual(self.backend.prompts, ["Hi <you>"])

    def test_waiting_shows_thinking_and_stop_until_done(self):
        gate = threading.Event()

        def script(text, turn, session):
            gate.wait(5)
            turn.emit(TextDelta("answer"))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "q")
        self.assertTrue(wait_until(lambda: "thinking" in self.html(c)))
        self.assertIn('subl:agents_stop {&quot;panel&quot;:&quot;%s&quot;}' % c.id, self.html(c))
        gate.set()
        self.assertTrue(wait_until(lambda: "answer" in self.html(c)))
        self.assertNotIn("thinking", self.html(c))
        self.assertNotIn("Stop</a>", self.html(c))

    def test_the_working_line_counts_without_events_and_goes_when_done(self):
        gate = threading.Event()

        def script(text, turn, session):
            gate.wait(5)
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        with mock.patch.object(chat, "WORKING_INTERVAL_MS", 10):
            self.submit(c, "q")
            self.assertTrue(wait_until(lambda: "Working for 0s" in self.html(c)))
            c._started -= 70
            self.assertTrue(wait_until(lambda: "Working for 1m 10s" in self.html(c)))
            gate.set()
            self.assertTrue(wait_until(lambda: not c.busy))
            self.assertNotIn("Working for", self.html(c))
            with mock.patch.object(c, "render") as render:  # the ticks stop
                time.sleep(0.05)
            render.assert_not_called()

    def test_second_submit_while_busy_is_not_sent(self):
        gate = threading.Event()

        def script(text, turn, session):
            gate.wait(5)
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "first")
        self.assertTrue(wait_until(lambda: c.busy))
        self.submit(c, "second")
        time.sleep(0.05)
        gate.set()
        self.assertTrue(wait_until(lambda: not c.busy))
        self.assertEqual(self.backend.prompts, ["first"])

    def test_stop_cancels_the_turn_and_keeps_the_partial_answer(self):
        def script(text, turn, session):
            turn.emit(TextDelta("partial answer"))
            deadline = time.time() + 5
            while not turn.cancelled and time.time() < deadline:
                time.sleep(0.01)
            turn.finish(Done("cancelled", None))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "partial answer" in self.html(c)))
        commands.AgentsStopCommand(self.win).run(panel=c.id)
        self.assertTrue(wait_until(lambda: "Stopped." in self.html(c)))
        self.assertIn("partial answer", self.html(c))
        self.assertNotIn("Stop</a>", self.html(c))

    def test_refusal_notice(self):
        self.backend.script = lambda text, turn, session: turn.finish(Done("refusal", None))
        c = self.open()
        self.submit(c, "x")
        self.assertTrue(wait_until(lambda: "declined" in self.html(c)))

    def test_max_tokens_notice(self):
        self.backend.script = lambda text, turn, session: turn.finish(Done("max_tokens", None))
        c = self.open()
        self.submit(c, "x")
        self.assertTrue(wait_until(lambda: "max_tokens" in self.html(c)))

    def test_error_notice_keeps_partial_text_and_names_the_kind(self):
        def script(text, turn, session):
            turn.emit(TextDelta("half"))
            turn.finish(Error("Overloaded (HTTP 529)", "overloaded_error"))
        self.backend.script = script
        c = self.open()
        self.submit(c, "x")
        self.assertTrue(wait_until(lambda: "overloaded_error" in self.html(c)))
        self.assertIn("half", self.html(c))
        self.assertIn("Overloaded (HTTP 529)", self.html(c))

    def test_error_before_any_text_drops_the_empty_answer(self):
        self.backend.script = lambda text, turn, session: turn.finish(
            Error("No key", "no_api_key"))
        c = self.open()
        self.submit(c, "x")
        self.assertTrue(wait_until(lambda: "no_api_key" in self.html(c)))
        self.assertNotIn("<b>Claude</b>", self.html(c))
        self.assertEqual([e.role for e in c.entries], ["user", "notice"])

    def test_selection_is_sent_to_the_model_and_noted_in_the_transcript(self):
        self.backend.script = lambda text, turn, session: turn.finish(Done("end_turn", {}))
        c = self.open()
        view = StubView("print(1)\nprint(2)", selections=["print(1)"])
        with mock.patch.object(chat.ChatController, "_source_view", return_value=view):
            self.submit(c, "explain @selection")
        self.assertTrue(wait_until(lambda: not c.busy))
        sent = self.backend.prompts[0]
        self.assertIn('<selection source="a.py">\nprint(1)\n</selection>', sent)
        self.assertIn("selection from a.py", self.html(c))
        self.assertIn("explain @selection", self.html(c))

    def test_source_view_skips_the_chat_input(self):
        c = self.open()
        editor_view = StubView("x", view_id=11)
        window = mock.Mock()
        window.active_view.return_value = editor_view
        c.window = window
        self.assertIs(c._source_view(), editor_view)
        input_view = StubView("", view_id=c._input_id)
        window.active_view.return_value = input_view
        window.views.return_value = [editor_view]
        self.assertIs(c._source_view(), editor_view)

    def test_clear_resets_transcript_and_history(self):
        self.backend.script = lambda text, turn, session: (
            turn.emit(TextDelta("a")), turn.finish(Done("end_turn", {})))
        c = self.open()
        self.submit(c, "one")
        self.assertTrue(wait_until(lambda: not c.busy and "a" in self.html(c)))
        commands.AgentsClearChatCommand(self.win).run(panel=c.id)
        self.assertEqual(self.html(c), "")
        self.submit(c, "two")
        self.assertTrue(wait_until(lambda: not c.busy and len(self.backend.sessions) == 2))
        self.assertEqual(self.backend.prompts, ["one", "two"])

    def test_closing_the_tab_stops_the_turn_and_forgets_the_chat(self):
        seen = []

        def script(text, turn, session):
            deadline = time.time() + 5
            while not turn.cancelled and time.time() < deadline:
                time.sleep(0.01)
            seen.append(turn.cancelled)
            turn.finish(Done("cancelled", None))
        self.backend.script = script
        c = self.open()
        self.submit(c, "x")
        self.assertTrue(wait_until(lambda: c.busy))
        self.editor.user_close_side_panel(self.wid, c.id)
        self.assertTrue(wait_until(lambda: seen == [True]))
        self.assertIsNone(chat.find_chat(c.id))

    def test_streamed_text_is_rendered_at_most_every_interval(self):
        def script(text, turn, session):
            for i in range(40):
                turn.emit(TextDelta("w%d " % i))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        before = len(self.editor.called("side_panel.set_html"))
        self.submit(c, "x")
        self.assertTrue(wait_until(lambda: "w39" in self.html(c)))
        renders = len(self.editor.called("side_panel.set_html")) - before
        self.assertLess(renders, 20)

    def test_http_links_open_in_the_browser_and_others_do_not(self):
        c = self.open()
        with mock.patch.object(chat.webbrowser, "open") as opened:
            c._on_navigate("https://example.com/x")
            c._on_navigate("subl:agents_stop {}")
            c._on_navigate("javascript:alert(1)")
        opened.assert_called_once_with("https://example.com/x")

    def test_new_chat_command_shows_the_panel(self):
        commands.AgentsNewChatCommand(self.win).run()
        panels = [pid for (w, pid) in self.editor.side_panels if w == self.wid]
        self.assertEqual(len(panels), 1)
        self.assertIn((self.wid, panels[0], True), self.editor.side_panel_shown)

    def test_commands_are_registered(self):
        names = [c.name() for c in sublime_plugin.window_command_classes]
        for name in ("agents_new_chat", "agents_stop", "agents_clear_chat", "agents_set_api_key"):
            self.assertIn(name, names)

    def test_set_api_key_on_macos_stores_in_keychain(self):
        cmd = commands.AgentsSetApiKeyCommand(self.win)
        with mock.patch.object(commands.sys, "platform", "darwin"), \
                mock.patch.object(self.win, "show_input_panel") as show, \
                mock.patch.object(commands, "keychain_store") as store, \
                mock.patch.object(commands.sublime, "set_timeout_async",
                                  side_effect=lambda fn, delay=0: fn()):
            cmd.run()
            caption, initial, on_done = show.call_args[0][:3]
            self.assertIn("API key", caption)
            on_done("  sk-new  ")
        store.assert_called_once_with("sk-new")

    def test_set_api_key_failure_is_reported(self):
        cmd = commands.AgentsSetApiKeyCommand(self.win)
        with mock.patch.object(commands.sys, "platform", "darwin"), \
                mock.patch.object(self.win, "show_input_panel") as show, \
                mock.patch.object(commands, "keychain_store",
                                  side_effect=RuntimeError("security failed: denied")), \
                mock.patch.object(commands.sublime, "set_timeout_async",
                                  side_effect=lambda fn, delay=0: fn()), \
                mock.patch.object(commands.sublime, "error_message") as error:
            cmd.run()
            show.call_args[0][2]("sk-new")
            self.assertTrue(wait_until(lambda: error.called))
        self.assertIn("denied", error.call_args[0][0])

    def test_set_api_key_elsewhere_explains_the_environment_variable(self):
        cmd = commands.AgentsSetApiKeyCommand(self.win)
        with mock.patch.object(commands.sys, "platform", "linux"), \
                mock.patch.object(commands.sublime, "message_dialog") as dialog, \
                mock.patch.object(self.win, "show_input_panel") as show:
            cmd.run()
        show.assert_not_called()
        self.assertIn("ANTHROPIC_API_KEY", dialog.call_args[0][0])

    def test_settings_defaults_are_documented_keys(self):
        self.assertEqual(settings.DEFAULTS["backend"], "anthropic_api")
        self.assertEqual(settings.DEFAULTS["model"], "claude-opus-5-5")
        self.assertEqual(settings.DEFAULTS["effort"], "medium")
        self.assertIs(settings.DEFAULTS["thinking"], True)
        with open(AGENTS_DIR + "/Hyperlime Agents.sublime-settings") as fh:
            text = fh.read()
        for key in settings.DEFAULTS:
            self.assertIn('"%s"' % key, text)


class ToolRenderingTests(unittest.TestCase):
    def tool(self, **data):
        base_data = {"id": "t1", "panel": "agents.chat.1", "title": "Tool", "kind": "execute",
                     "status": "completed", "locations": [], "open": True}
        base_data.update(data)
        return chat.Entry("tool", data=base_data).html()

    def test_unfence_strips_one_fence_around_everything(self):
        self.assertEqual(chat.unfence("```console\na\nb\n```"), "a\nb")
        self.assertEqual(chat.unfence("```\nx\n```\n"), "x")
        self.assertEqual(chat.unfence("text ```a```"), "text ```a```")
        self.assertEqual(chat.unfence("```\na\n```\nmore\n```\nb\n```"),
                         "a\n```\nmore\n```\nb")

    def test_diff_lines(self):
        old = "".join("l%d\n" % i for i in range(1, 11))
        new = old.replace("l5\n", "L5\n")
        rows = chat.diff_lines(old, new)
        self.assertEqual(rows, [("hunk", "3"), ("ctx", "l3"), ("ctx", "l4"), ("del", "l5"),
                                ("add", "L5"), ("ctx", "l6"), ("ctx", "l7")])
        self.assertEqual(chat.diff_lines(None, "a\nb"), [("add", "a"), ("add", "b")])
        self.assertEqual(chat.diff_lines("same", "same"), [])

    def test_command_output_is_shown_unfenced_and_escaped(self):
        html = self.tool(content=[{"type": "text", "text": "```console\n<b>ok</b>\n\nend\n```"}])
        self.assertIn('<div class="out"><div class="o-line">&lt;b&gt;ok&lt;/b&gt;</div>'
                      '<div class="o-line">&nbsp;</div><div class="o-line">end</div></div>', html)
        self.assertNotIn("```", html)
        self.assertNotIn("Show all", html)

    def test_long_output_shows_its_tail_and_a_show_all_link(self):
        text = "\n".join("line %d" % i for i in range(1, 31))
        html = self.tool(content=[{"type": "text", "text": text}])
        self.assertNotIn(">line 18<", html)
        self.assertIn(">line 19<", html)
        self.assertIn(">line 30<", html)
        self.assertIn("Show all (18 more lines)", html)
        self.assertIn(markdown.esc(chat._command_href(chat.TOGGLE_COMMAND, {
            "panel": "agents.chat.1", "tool": "t1", "output": True})), html)
        full = self.tool(content=[{"type": "text", "text": text}], expanded=True)
        self.assertIn(">line 1<", full)
        self.assertIn("Show less", full)

    def test_a_step_is_one_line_until_it_is_opened(self):
        content = [{"type": "text", "text": "secret"}]
        given = {"command": "make -j\necho <done>"}
        closed = self.tool(open=False, title="`make -j`", content=content, input=given)
        self.assertIn('\u25b8</span> <span class="tool-icon">$</span> make -j</a></div>', closed)
        self.assertNotIn("secret", closed)
        self.assertIn(markdown.esc(chat._command_href(chat.TOGGLE_COMMAND, {
            "panel": "agents.chat.1", "tool": "t1"})), closed)
        opened = self.tool(title="make -j", content=content, input=given)
        self.assertIn("\u25be", opened)
        self.assertIn('<div class="o-line">$ make -j</div>'
                      '<div class="o-line">  echo &lt;done&gt;</div>', opened)
        self.assertLess(opened.index("$ make -j"), opened.index("secret"))
        self.assertIn("No output", self.tool())
        self.assertNotIn("No output", self.tool(status="in_progress"))

    def test_other_tools_show_their_arguments_and_the_start_of_the_result(self):
        text = "\n".join("line %d" % i for i in range(1, 31))
        html = self.tool(kind="fetch", input={"url": "https://x.y", "prompt": "", "n": 3},
                         content=[{"type": "text", "text": text}])
        self.assertIn(">url: https://x.y<", html)
        self.assertIn(">n: 3<", html)
        self.assertNotIn("prompt", html)
        self.assertIn(">line 1<", html)
        self.assertNotIn(">line 30<", html)
        failed = self.tool(kind="read", status="failed",
                           content=[{"type": "text", "text": "```\nFile does not exist.\n```"}])
        self.assertIn('<div class="o-err">File does not exist.</div>', failed)
        self.assertIn('<span class="st-failed">failed</span>',
                      self.tool(open=False, status="failed"))

    def test_a_closed_edit_counts_its_lines(self):
        html = self.tool(open=False, kind="edit", content=[
            {"type": "diff", "path": "/p/g.py", "old": "a\nb\n", "new": "a\nc\nd\n"}])
        self.assertIn('<span class="st-done">+2</span> <span class="st-failed">-1</span>', html)
        self.assertNotIn("d-add", html)

    def test_an_edit_shows_a_coloured_diff(self):
        html = self.tool(kind="edit", content=[{"type": "diff", "path": "/p/g.py",
                                                "old": 'x = "hi"\n', "new": 'x = "hello"\n'}])
        self.assertIn('<div class="d-hunk">\u22ef line 1</div>', html)
        self.assertIn('<div class="d-del">- x = &quot;hi&quot;</div>', html)
        self.assertIn('<div class="d-add">+ x = &quot;hello&quot;</div>', html)
        new_file = self.tool(kind="edit", content=[{"type": "diff", "path": "/p/n.py",
                                                    "old": None, "new": "a\nb"}])
        self.assertIn('<div class="d-add">+ a</div><div class="d-add">+ b</div>', new_file)

    def test_a_long_diff_is_cut_with_a_link(self):
        new = "\n".join("row %d" % i for i in range(100))
        html = self.tool(kind="edit", content=[{"type": "diff", "path": "/p/n.py",
                                                "old": None, "new": new}])
        self.assertIn("+ row 39<", html)
        self.assertNotIn("+ row 40<", html)
        self.assertIn("Show all (60 more lines)", html)

    """Pure rendering of the non-text entries (no editor)."""

    def test_display_path_is_relative_inside_the_folder_only(self):
        self.assertEqual(chat.display_path("/proj/src/a.py", "/proj"), "src/a.py")
        self.assertEqual(chat.display_path("/proj2/a.py", "/proj"), "/proj2/a.py")
        self.assertEqual(chat.display_path("/x/a.py", None), "/x/a.py")

    def test_location_links_carry_the_line(self):
        links = chat.location_links([{"path": "/proj/a.py", "line": 7}, {"path": "/proj/b.py",
                                                                         "line": None}],
                                    "/proj")
        self.assertEqual(links, [("a.py:7", chat.open_href("/proj/a.py", 7)),
                                 ("b.py", chat.open_href("/proj/b.py"))])
        self.assertEqual(chat.open_href("/proj/a.py", 7),
                         'subl:agents_open_location {"file":"/proj/a.py","line":7}')

    def test_tool_titles_are_escaped_and_status_words_shown(self):
        entry = chat.Entry("tool", data={"title": "Run <script>", "kind": "execute",
                                         "status": "in_progress", "locations": []})
        html = entry.html()
        self.assertIn('<span class="tool-icon">$</span> Run &lt;script&gt;', html)
        self.assertIn('<span class="st-running">running</span>', html)
        self.assertNotIn("<script", html)

    def test_finished_tool_entries_are_cached(self):
        entry = chat.Entry("tool", data={"title": "Read", "status": "completed"})
        entry.done = True
        first = entry.html()
        entry.data["status"] = "failed"
        self.assertEqual(entry.html(), first)
        entry.changed()
        self.assertIn("failed", entry.html())

    def test_plan_marks(self):
        entry = chat.Entry("plan", data={"entries": [
            {"content": "Look", "status": "completed"},
            {"content": "Edit", "status": "in_progress"},
            {"content": "Test", "status": "pending"}]})
        html = entry.html()
        self.assertIn('\u2611 <span class="plan-done">Look</span><br>\u25d0 Edit<br>\u2610 Test', html)

    def test_permission_links_and_the_chosen_option(self):
        entry = chat.Entry("permission", data={
            "panel": "agents.chat.1", "request": "perm-1", "title": "Run <make>",
            "options": [{"id": "yes", "name": "Allow once"}, {"id": "no", "name": "Reject"}],
            "chosen": None})
        html = entry.html()
        self.assertIn('<div class="card-title">Allow?</div>Run &lt;make&gt;', html)
        self.assertIn(markdown.esc(chat.permission_href("agents.chat.1", "perm-1", "yes")), html)
        entry.data["chosen"] = "Allow once"
        entry.changed()
        html = entry.html()
        self.assertNotIn("agents_permission", html)
        self.assertIn('<span class="st-done">Allow once</span>', html)
        entry.data.update(chosen="Reject", chosen_kind="reject_once")
        entry.changed()
        self.assertIn('<span class="st-failed">Reject</span>', entry.html())

    def test_max_turn_requests_notice(self):
        notice = chat.done_notice(Done("max_turn_requests"))
        self.assertEqual(notice.kind, "info")
        self.assertIn("too many steps", notice.text)


class ToolChatTests(HostTestCase):
    """The controller's transcript with tool calls, plans and permissions."""

    def setUp(self):
        super().setUp()
        sublime_plugin._BUILTIN_PACKAGES["Hyperlime Agents"] = AGENTS_DIR
        self.load()
        self.wid = sorted(self.editor.windows)[0]
        self.win = sublime.Window(self.wid)
        self.backend = FakeBackend()
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-chat-"))
        self.editor.windows[self.wid]["folders"] = [self.tmp]

    def tearDown(self):
        chat._chats.clear()
        chat._input_views.clear()
        shutil.rmtree(self.tmp, ignore_errors=True)
        super().tearDown()

    def open(self):
        return chat.open_chat(self.win, self.backend)

    def panel(self, controller):
        return self.editor.side_panels[(self.wid, controller.id)]

    def html(self, controller):
        """The transcript markup, without the page's stylesheet."""
        page = self.panel(controller)["html"]
        self.assertTrue(page.startswith(chat.STYLE))
        return page[len(chat.STYLE):]

    def submit(self, controller, text):
        self.editor.fire(self.panel(controller)["submit_token"], text)

    def open_steps(self, controller):
        """Clicks "Worked for ..." (or "... earlier steps")."""
        turn = controller.entries[-1].turn or controller.entries[1].turn
        commands.AgentsToggleTurnCommand(self.win).run(panel=controller.id, turn=turn.id)

    def test_tool_calls_interleave_with_text_in_order(self):
        def script(text, turn, session):
            turn.emit(TextDelta("First."))
            turn.emit(ToolCall("t1", "Read src/main.rs", kind="read", status="pending",
                               locations=[{"path": self.tmp + "/src/main.rs", "line": 3}]))
            turn.emit(ToolCallUpdate("t1", {"status": "completed"}))
            turn.emit(TextDelta("Second."))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: not c.busy and "Second." in self.html(c)))
        self.assertEqual([e.role for e in c.entries], ["user", "assistant", "tool", "assistant"])
        folded = self.html(c)
        self.assertIn('Worked for 1s <span class="chevron">\u25b8', folded)
        self.assertNotIn("First.", folded)
        self.assertNotIn("Read src/main.rs", folded)
        self.open_steps(c)
        self.assertIs(self.panel(c)["follow"], False)  # the page does not jump
        commands.AgentsToggleToolCommand(self.win).run(panel=c.id, tool="t1")
        html = self.html(c)
        self.assertIn('Worked for 1s <span class="chevron">\u25be', html)
        self.assertLess(html.index("First."), html.index("Read src/main.rs"))
        self.assertLess(html.index("Read src/main.rs"), html.index("Second."))
        self.assertIn(markdown.esc(chat.open_href(self.tmp + "/src/main.rs", 3)), html)
        self.assertIn("src/main.rs:3", html)
        self.assertNotIn("thinking", html)
        self.assertEqual(html.count("role-ai"), 1)  # only the answer is labelled
        self.open_steps(c)
        self.assertEqual(self.html(c), folded)

    def test_thinking_is_a_step_that_opens(self):
        gate = threading.Event()

        def script(text, turn, session):
            turn.emit(Thinking("Let me "))
            turn.emit(Thinking("look."))
            gate.wait(5)
            turn.emit(TextDelta("Answer."))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "Thinking\u2026</a>" in self.html(c)))
        self.assertNotIn("thinking\u2026</div>", self.html(c))  # said once
        commands.AgentsToggleToolCommand(self.win).run(panel=c.id, tool="thinking-1")
        self.assertTrue(wait_until(lambda: "Let me look." in self.html(c)))
        gate.set()
        self.assertTrue(wait_until(lambda: not c.busy))
        self.assertNotIn("Let me look.", self.html(c))
        self.assertIn("Answer.", self.html(c))

    def test_a_working_agent_shows_its_last_steps_only(self):
        gate = threading.Event()

        def script(text, turn, session):
            for i in range(9):
                turn.emit(ToolCall("t%d" % i, "step-%d" % i, status="completed"))
            gate.wait(5)
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "step-8" in self.html(c)))
        self.assertIn("3 earlier steps ", self.html(c))
        self.assertNotIn("step-2", self.html(c))
        self.assertIn("step-3", self.html(c))
        self.open_steps(c)
        self.assertIn("step-0", self.html(c))
        gate.set()
        self.assertTrue(wait_until(lambda: not c.busy))

    def test_tool_output_arrives_by_update_and_show_all_toggles(self):
        text = "\n".join("out %d" % i for i in range(40))

        def script(text_in, turn, session):
            turn.emit(ToolCall("t1", "make", kind="execute", status="pending"))
            turn.emit(ToolCallUpdate("t1", {"status": "completed",
                                            "content": [{"type": "text", "text": text}]}))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "Worked for" in self.html(c)))
        self.open_steps(c)
        self.assertNotIn("out 39", self.html(c))
        commands.AgentsToggleToolCommand(self.win).run(panel=c.id, tool="t1")
        self.assertIn("out 39", self.html(c))
        self.assertNotIn(">out 0<", self.html(c))
        commands.AgentsToggleToolCommand(self.win).run(panel=c.id, tool="t1", output=True)
        self.assertIn(">out 0<", self.html(c))
        commands.AgentsToggleToolCommand(self.win).run(panel=c.id, tool="t1", output=True)
        self.assertNotIn(">out 0<", self.html(c))

    def test_a_running_tool_call_shows_running_until_it_completes(self):
        gate = threading.Event()

        def script(text, turn, session):
            turn.emit(ToolCall("t1", "Build", kind="execute", status="in_progress"))
            gate.wait(5)
            turn.emit(ToolCallUpdate("t1", {"status": "failed"}))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "running" in self.html(c)))
        gate.set()
        self.assertTrue(wait_until(lambda: not c.busy))
        self.open_steps(c)
        self.assertIn("failed", self.html(c))

    def test_a_plan_is_one_entry_updated_in_place(self):
        def script(text, turn, session):
            turn.emit(Plan([{"content": "Look", "status": "pending"}]))
            turn.emit(Plan([{"content": "Look", "status": "completed"},
                            {"content": "Edit", "status": "in_progress"}]))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "Worked for" in self.html(c)))
        self.assertEqual([e.role for e in c.entries].count("plan"), 1)
        self.open_steps(c)
        self.assertIn('\u2611 <span class="plan-done">Look</span>', self.html(c))

    def test_a_permission_request_offers_links_and_answers_the_agent(self):
        respond = mock.Mock()
        gate = threading.Event()

        def script(text, turn, session):
            turn.emit(PermissionRequest("perm-9", "Run tests", [
                {"id": "yes", "name": "Allow once", "kind": "allow_once"},
                {"id": "no", "name": "Reject", "kind": "reject_once"}], respond=respond))
            gate.wait(5)
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "Allow?" in self.html(c)))
        self.assertIn(markdown.esc(chat.permission_href(c.id, "perm-9", "yes")), self.html(c))
        self.assertNotIn("thinking", self.html(c))
        commands.AgentsPermissionCommand(self.win).run(panel=c.id, request="perm-9",
                                                       option="yes")
        respond.assert_called_once_with("yes")
        self.assertIn("Allow once", self.html(c))
        self.assertNotIn("agents_permission", self.html(c))
        gate.set()
        self.assertTrue(wait_until(lambda: not c.busy))

    def test_stop_answers_open_permission_requests_as_cancelled(self):
        respond = mock.Mock()

        def script(text, turn, session):
            turn.emit(PermissionRequest("perm-1", "Write", [{"id": "yes", "name": "Allow"}],
                                        respond=respond))
            deadline = time.time() + 5
            while not turn.cancelled and time.time() < deadline:
                time.sleep(0.01)
            turn.finish(Done("cancelled", None))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "Allow?" in self.html(c)))
        c.stop()
        respond.assert_called_once_with(None)
        self.assertTrue(wait_until(lambda: not c.busy))
        self.open_steps(c)
        self.assertIn("Cancelled", self.html(c))

    def test_text_after_a_permission_starts_a_new_answer(self):
        def script(text, turn, session):
            turn.emit(TextDelta("Before"))
            turn.emit(PermissionRequest("perm-2", "Edit", [{"id": "yes", "name": "Ok"}],
                                        respond=lambda option: None))
            turn.emit(TextDelta("After"))
            turn.finish(Done("end_turn", {}))
        self.backend.script = script
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: "After" in self.html(c)))
        self.assertEqual([e.role for e in c.entries], ["user", "assistant", "permission",
                                                      "assistant"])

    def test_the_session_gets_the_folder_and_the_editor_files(self):
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: self.backend.sessions))
        context = self.backend.sessions[0].context
        self.assertEqual(context["cwd"], self.tmp)
        self.assertIsInstance(context["files"], chat.EditorFiles)

    def test_the_answer_is_labelled_with_the_backend_title(self):
        self.backend.title = "Codex"
        self.backend.script = lambda text, turn, session: (
            turn.emit(TextDelta("reply-ok")), turn.finish(Done("end_turn", {})))
        first = self.open()
        second = self.open()
        self.assertEqual(self.panel(first)["title"], "Codex")
        self.assertEqual(self.panel(second)["title"], "Codex 2")
        self.submit(first, "go")
        self.assertTrue(wait_until(lambda: "reply-ok" in self.html(first)))
        self.assertIn('<div class="role role-ai">Codex</div>', self.html(first))

    def test_clear_and_closing_the_tab_close_the_session(self):
        c = self.open()
        self.submit(c, "go")
        self.assertTrue(wait_until(lambda: self.backend.sessions and not c.busy))
        session = self.backend.sessions[0]
        with mock.patch.object(session, "close") as close:
            c.clear()
        close.assert_called_once_with()
        self.submit(c, "again")
        self.assertTrue(wait_until(lambda: len(self.backend.sessions) == 2 and not c.busy))
        second = self.backend.sessions[1]
        with mock.patch.object(second, "close") as close:
            self.editor.user_close_side_panel(self.wid, c.id)
        close.assert_called_once_with()

    def test_editor_files_read_the_buffer_and_write_through_it(self):
        path = os.path.join(self.tmp, "a.py")
        with open(path, "w") as fh:
            fh.write("on disk")
        view = self.win.open_file(path)
        self.editor.views[view.view_id]["text"] = "unsaved edit"
        files = chat.EditorFiles(self.win)
        self.assertEqual(files.read_text(path), "unsaved edit")
        files.write_text(path, "agent text")
        self.assertEqual(self.editor.views[view.view_id]["text"], "agent text")
        with open(path) as fh:
            self.assertEqual(fh.read(), "agent text")

    def test_editor_files_use_the_disk_for_other_files(self):
        path = os.path.join(self.tmp, "b.txt")
        files = chat.EditorFiles(self.win)
        files.write_text(path, "new file")
        with open(path) as fh:
            self.assertEqual(fh.read(), "new file")
        self.assertEqual(files.read_text(path), "new file")

    def test_open_location_command_opens_the_file_at_the_line(self):
        with mock.patch.object(self.win, "open_file") as open_file:
            commands.AgentsOpenLocationCommand(self.win).run("/proj/a.py", 12)
            commands.AgentsOpenLocationCommand(self.win).run("/proj/b.py")
        open_file.assert_has_calls([mock.call("/proj/a.py:12", sublime.ENCODED_POSITION),
                                    mock.call("/proj/b.py")])

    def test_new_chat_with_lists_the_backends_and_opens_the_chosen_one(self):
        agents_now = {"codex": {"title": "Codex", "command": ["codex-acp"]}}
        with mock.patch.object(commands.settings, "acp_agents", return_value=agents_now), \
                mock.patch.object(self.win, "show_quick_panel") as panel:
            commands.AgentsNewChatWithCommand(self.win).run()
        items, on_select = panel.call_args[0][:2]
        self.assertEqual(items, ["Claude", "Codex"])
        on_select(1)
        opened = chat.chats_for(self.win)
        self.assertEqual(len(opened), 1)
        self.assertEqual(opened[0].backend.agent_key, "codex")
        self.assertEqual(opened[0].backend.title, "Codex")

    def test_new_chat_command_takes_a_backend_argument(self):
        commands.AgentsNewChatCommand(self.win).run(backend="codex")
        opened = chat.chats_for(self.win)
        self.assertEqual(opened[0].backend.agent_key, "codex")

    def test_adapters_are_never_installed_into_the_current_directory(self):
        with mock.patch.object(chat.sublime, "cache_path", return_value=""):
            self.assertIsNone(chat.adapters_dir())
        with mock.patch.object(chat.sublime, "cache_path", return_value=self.tmp):
            self.assertEqual(chat.adapters_dir(),
                             os.path.join(self.tmp, "Hyperlime Agents", "adapters"))

    def test_new_chat_commands_are_registered(self):
        names = [c.name() for c in sublime_plugin.window_command_classes]
        for name in ("agents_new_chat_with", "agents_permission", "agents_open_location"):
            self.assertIn(name, names)
        text_names = [c.name() for c in sublime_plugin.text_command_classes]
        self.assertIn("agents_replace_buffer", text_names)
        with open(AGENTS_DIR + "/Default.sublime-commands") as fh:
            captions = [c["caption"] for c in json.loads(fh.read())]
        self.assertIn("Agents: New Chat With\u2026", captions)
        self.assertIn("Agents: New Claude Code Chat", captions)


    # -- the agent's working directory -------------------------------------------

    def _agents(self):
        return mock.patch.object(commands.settings, "acp_agents", return_value={
            "codex": {"title": "Codex", "command": ["codex-acp"]}})

    def _dirs(self, n):
        out = []
        for i in range(n):
            path = os.path.join(self.tmp, "p%d" % i)
            os.makedirs(path)
            out.append(path)
        return out

    def test_one_folder_is_used_without_asking_and_shown_on_top(self):
        with self._agents(), mock.patch.object(self.win, "show_quick_panel") as panel:
            c = commands.open_new_chat(self.win, "codex")
        panel.assert_not_called()
        self.assertEqual(c._cwd, self.tmp)
        self.assertIn("Working in %s" % chat.home_path(self.tmp),
                      self.panel(c)["html"])

    def test_several_folders_give_a_picker(self):
        folders = self._dirs(2)
        self.editor.windows[self.wid]["folders"] = folders
        with self._agents(), mock.patch.object(self.win, "show_quick_panel") as panel:
            self.assertIsNone(commands.open_new_chat(self.win, "codex"))
        items, on_select = panel.call_args[0][:2]
        self.assertEqual([i[0] for i in items], ["p0", "p1"])
        self.assertEqual(chat.chats_for(self.win), [])
        on_select(-1)
        self.assertEqual(chat.chats_for(self.win), [])
        on_select(1)
        [c] = chat.chats_for(self.win)
        self.assertEqual(c._cwd, folders[1])

    def test_no_folder_asks_where_to_start(self):
        self.editor.windows[self.wid]["folders"] = []
        target = self._dirs(1)[0]
        with self._agents(), mock.patch.object(self.win, "show_quick_panel") as panel:
            commands.open_new_chat(self.win, "codex")
        items, on_select = panel.call_args[0][:2]
        captions = [i[0] for i in items]
        self.assertIn("Home folder", captions)
        self.assertIn("Choose a folder\u2026", captions)
        # the folder dialog
        with mock.patch.object(commands.sublime, "select_folder_dialog") as dialog:
            on_select(captions.index("Choose a folder\u2026"))
        dialog.call_args[0][0](None)  # cancelled: nothing opens
        self.assertEqual(chat.chats_for(self.win), [])
        dialog.call_args[0][0](target)
        [c] = chat.chats_for(self.win)
        self.assertEqual(c._cwd, target)

    def _where(self, caption):
        """Picks ``caption`` in the menu of a window without folders."""
        self.editor.windows[self.wid]["folders"] = []
        with self._agents(), mock.patch.object(self.win, "show_quick_panel") as panel:
            commands.open_new_chat(self.win, "codex")
        items, on_select = panel.call_args[0][:2]
        on_select([i[0] for i in items].index(caption))

    def _tree(self):
        root = os.path.join(self.tmp, "tree")
        for path in ("beta/inner", "Alpha", ".hidden"):
            os.makedirs(os.path.join(root, *path.split("/")))
        with open(os.path.join(root, "file.txt"), "w"):
            pass
        return root

    def test_folders_can_be_browsed_down_and_up_in_a_quick_panel(self):
        root = self._tree()
        done = []
        with mock.patch.object(self.win, "show_quick_panel") as panel:
            def shown():
                return panel.call_args[0][0]

            def pick(caption):
                panel.call_args[0][1](shown().index(caption))
            commands.browse_folders(self.win, root, done.append)
            start = "Start in %s" % chat.home_path(root)
            # folders only, hidden ones last
            self.assertEqual(shown(), [start, "..", "Alpha" + os.sep, "beta" + os.sep,
                                       ".hidden" + os.sep])
            pick("beta" + os.sep)
            inner = os.path.join(root, "beta")
            self.assertEqual(shown(), ["Start in %s" % chat.home_path(inner), "..",
                                       "inner" + os.sep])
            self.assertEqual(panel.call_args[1]["selected_index"], 0)
            pick("..")  # back up, on the folder it came from
            self.assertEqual(shown()[panel.call_args[1]["selected_index"]], "beta" + os.sep)
            panel.call_args[0][1](-1)
            self.assertEqual(done, [])
            pick(start)
        self.assertEqual(done, [root])

    def test_browsing_a_folder_that_cannot_be_read_still_offers_the_way_up(self):
        with mock.patch.object(self.win, "show_quick_panel") as panel, \
                mock.patch.object(commands.os, "scandir", side_effect=PermissionError(13, "denied")):
            commands.browse_folders(self.win, self.tmp, lambda folder: None)
        self.assertEqual(panel.call_args[0][0][1:], [".."])

    def test_the_browser_is_offered_when_no_folder_is_open(self):
        with mock.patch.object(commands, "browse_folders") as browse:
            self._where("Browse folders\u2026")
        browse.call_args[0][2](self.tmp)
        [c] = chat.chats_for(self.win)
        self.assertEqual(c._cwd, self.tmp)

    def test_home_is_offered_and_the_api_backend_never_asks(self):
        self.editor.windows[self.wid]["folders"] = []
        with mock.patch.object(self.win, "show_quick_panel") as panel:
            c = commands.open_new_chat(self.win, "anthropic_api")
        panel.assert_not_called()
        self.assertIsNotNone(c)
        self.assertNotIn("Working in", self.panel(c)["html"])
        with self._agents(), mock.patch.object(self.win, "show_quick_panel") as panel:
            commands.open_new_chat(self.win, "codex")
        items, on_select = panel.call_args[0][:2]
        on_select([i[0] for i in items].index("Home folder"))
        codex = [x for x in chat.chats_for(self.win) if x is not c][0]
        self.assertEqual(codex._cwd, os.path.expanduser("~"))

    def test_the_cwd_argument_skips_the_picker(self):
        folders = self._dirs(2)
        self.editor.windows[self.wid]["folders"] = folders
        with self._agents(), mock.patch.object(self.win, "show_quick_panel") as panel:
            commands.AgentsNewChatCommand(self.win).run(backend="codex", cwd=folders[0])
        panel.assert_not_called()
        self.assertEqual(chat.chats_for(self.win)[0]._cwd, folders[0])

    def test_the_chosen_folder_reaches_the_session(self):
        with mock.patch.object(self.backend, "start_session",
                               wraps=self.backend.start_session) as start:
            c = chat.open_chat(self.win, self.backend, cwd=self.tmp)
        # the session is made when the chat opens, so its options are known
        self.assertEqual(start.call_args[0][0]["cwd"], self.tmp)
        self.submit(c, "hi")
        self.assertEqual(start.call_count, 1)


if __name__ == "__main__":
    unittest.main()
