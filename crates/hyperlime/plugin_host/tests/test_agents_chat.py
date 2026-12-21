"""Hyperlime Agents: the chat controller, driven through the fake editor.

The backend is a scripted fake: each test says what the worker thread emits.
Submit and close go through the callback tokens the editor would fire.
"""

import json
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
settings = agents("settings")

TextDelta, Done, Error = base.TextDelta, base.Done, base.Error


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
        self.assertIn("thinking&hellip;", page)
        self.assertIn('<a href="subl:agents_stop {&quot;panel&quot;:&quot;agents.chat.3&quot;}">',
                      page)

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
        return self.panel(controller)["html"]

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
        self.assertIn("<p><b>You</b></p>", html)
        self.assertIn("Hi &lt;you&gt;", html)
        self.assertIn("<b>Claude</b>", html)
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


if __name__ == "__main__":
    unittest.main()
