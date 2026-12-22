"""Hyperlime Agents: `/` and `@` completion in the chat input, and `@path`
attachments."""

import os
import shutil
import tempfile
import unittest
from unittest import mock

import sublime
import sublime_plugin

from tests.support import AGENTS_DIR, HostTestCase, agents
from tests.test_agents_acp import fake_command
from tests.test_agents_chat import FakeBackend, StubView
from tests.test_agents_options import Listen, wait_until

acp = agents("backends.acp")
chat = agents("chat")
commands = agents("agents")
completion = agents("completion")


class TriggerTests(unittest.TestCase):
    def test_a_slash_typed_into_an_empty_input(self):
        self.assertEqual(completion.trigger("/", 1, 0), "/")
        self.assertIsNone(completion.trigger("a/", 2, 1))
        self.assertIsNone(completion.trigger("/", 1, 2))  # deleted down to "/"

    def test_an_at_at_the_start_or_after_a_space(self):
        self.assertEqual(completion.trigger("@", 1, 0), "@")
        self.assertEqual(completion.trigger("see @", 5, 4), "@")
        self.assertEqual(completion.trigger("a\n@", 3, 2), "@")
        self.assertEqual(completion.trigger("x @ y", 3, 4), "@")  # typed mid-text
        self.assertIsNone(completion.trigger("me@", 3, 2))         # an email address
        self.assertIsNone(completion.trigger("@ab", 3, 2))

    def test_only_a_one_character_insertion_counts(self):
        self.assertIsNone(completion.trigger("see @", 5, 0))  # pasted
        self.assertIsNone(completion.trigger("@", 1, 1))


class CommandTests(unittest.TestCase):
    def test_the_chats_commands_come_first_and_win_a_clash(self):
        agent = [{"name": "compact", "description": "Summarize", "hint": "<how>"},
                 {"name": "clear", "description": "agent clear", "hint": ""}]
        listed = completion.command_list(agent)
        self.assertEqual([c["name"] for c in listed], ["clear", "compact"])
        self.assertEqual(completion.command_rows(listed),
                         [["/clear", "Clear the chat and start a new session"],
                          ["/compact <how>", "Summarize"]])
        self.assertEqual(completion.command_text(listed[1]), "/compact ")

    def test_local_commands(self):
        self.assertEqual(completion.local_command(" /clear "), "clear")
        self.assertIsNone(completion.local_command("/clear now"))
        self.assertIsNone(completion.local_command("/compact"))

    def test_the_agents_commands_are_parsed(self):
        raw = [{"name": "compact", "description": "Summarize", "input": {"hint": "<how>"}},
               {"name": "/init", "description": "Write it", "input": None},
               {"description": "no name"}, "junk"]
        self.assertEqual(acp.available_commands(raw), [
            {"name": "compact", "description": "Summarize", "hint": "<how>"},
            {"name": "init", "description": "Write it", "hint": ""}])
        self.assertEqual(acp.available_commands(None), [])


class FileTests(unittest.TestCase):
    def setUp(self):
        self.root = os.path.realpath(tempfile.mkdtemp(prefix="hl-compl-"))
        self.addCleanup(shutil.rmtree, self.root, True)

    def write(self, rel, text="x", mode="w"):
        path = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, mode) as fh:
            fh.write(text)
        return path

    def test_project_files_list_shallow_ones_first_and_skip_hidden_and_build_folders(self):
        for rel in ("b.txt", "a/z.py", "a/b/deep.rs", ".git/HEAD", "node_modules/x.js",
                    ".env", "target/debug/out"):
            self.write(rel)
        self.assertEqual(completion.project_files(self.root),
                         ["b.txt", "a/z.py", "a/b/deep.rs"])
        self.assertEqual(completion.project_files(self.root, limit=2), ["b.txt", "a/z.py"])
        self.assertEqual(completion.project_files(None), [])

    def test_the_listing_stops_after_its_time(self):
        self.write("a/one")
        ticks = iter([0, 0, 5, 5, 5, 5])
        self.assertEqual(completion.project_files(self.root, seconds=1,
                                                  clock=lambda: next(ticks)), [])

    def test_file_rows_offer_the_keywords_then_open_files_then_the_project(self):
        home = os.path.expanduser("~")
        rows, names = completion.file_rows(
            [os.path.join(self.root, "src", "a.rs"), os.path.join(home, "notes.md"), "/etc/x"],
            self.root, ["src/a.rs", "b.txt"])
        self.assertEqual(names, ["selection", "file", "src/a.rs", "~/notes.md", "/etc/x",
                                 "b.txt"])
        self.assertEqual(rows[0], "@selection \u2014 the selection in the editor")
        self.assertEqual(rows[2], "@src/a.rs \u2014 open")
        self.assertEqual(rows[-1], "@b.txt")
        self.assertEqual(completion.mention_text("b.txt"), "b.txt ")

    def test_resolve_drops_trailing_punctuation_only_when_needed(self):
        path = self.write("src/a.rs")
        self.write("v1.")
        self.assertEqual(completion.resolve("src/a.rs,", self.root), (path, "src/a.rs"))
        self.assertEqual(completion.resolve("v1.", self.root)[1], "v1.")
        self.assertEqual(completion.resolve(path, None), (path, path))
        self.assertEqual(completion.resolve("missing.rs", self.root), (None, None))
        self.assertEqual(completion.resolve("src", self.root), (None, None))  # a folder

    def test_attach_paths_appends_each_named_file_once(self):
        self.write("src/a.rs", "fn a() {}")
        reads = []

        def read(path):
            reads.append(path)
            with open(path) as fh:
                return fh.read()
        text, notes = completion.attach_paths(
            "fix @src/a.rs and @src/a.rs, not @nope or me@src/a.rs or @file", self.root, read)
        self.assertEqual(text, "fix @src/a.rs and @src/a.rs, not @nope or me@src/a.rs or @file"
                               '\n\n<file path="src/a.rs">\nfn a() {}\n</file>')
        self.assertEqual(notes, ["src/a.rs (9 B)"])
        self.assertEqual(len(reads), 1)

    def test_mentions_are_taken_from_the_source_text(self):
        self.write("property", "not this")
        text, notes = completion.attach_paths("code: @property", self.root,
                                              lambda p: "x", source="code: (inlined)")
        self.assertEqual((text, notes), ("code: @property", []))

    def test_unreadable_binary_and_big_files(self):
        self.write("a.bin")
        self.write("gone.txt")
        self.write("big.txt")

        def read(path):
            name = os.path.basename(path)
            if name == "a.bin":
                raise UnicodeDecodeError("utf-8", b"\xff", 0, 1, "bad")
            if name == "gone.txt":
                raise OSError(2, "No such file")
            return "y" * (completion.ATTACH_CAP_BYTES + 10)
        text, notes = completion.attach_paths("@a.bin @gone.txt @big.txt", self.root, read)
        self.assertEqual(notes, ["@a.bin is not text: left out",
                                 "@gone.txt could not be read: No such file",
                                 "big.txt (200.0 KB), truncated to 200 KB"])
        self.assertIn("[truncated]\n</file>", text)
        self.assertNotIn("a.bin\">", text)


class KeywordTests(unittest.TestCase):
    def test_at_file_is_a_keyword_only_on_its_own(self):
        view = StubView("body")
        for text in ("@file.rs", "@file/x", "@files", "@file-list"):
            self.assertEqual(chat.expand_context(text, view), (text, []))
        self.assertIn("<file", chat.expand_context("see @file.", view)[0])


class SessionCommandTests(unittest.TestCase):
    def test_an_agent_names_its_commands_after_it_starts(self):
        tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-cmds-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        session = acp.AcpBackend("fake", {"title": "Fake", "command": fake_command("config")}) \
            .start_session({"cwd": tmp})
        self.addCleanup(session.close)
        listen = Listen()
        session.add_listener(listen)
        self.assertEqual(session.commands, [])
        session.start()
        self.assertTrue(wait_until(lambda: "commands" in listen.kinds()))
        self.assertEqual([c["name"] for c in session.commands], ["compact", "init"])
        self.assertEqual(session.commands[0]["hint"], "<optional instructions>")


class ChatCompletionTests(HostTestCase):
    def setUp(self):
        super().setUp()
        sublime_plugin._BUILTIN_PACKAGES["Hyperlime Agents"] = AGENTS_DIR
        self.load()
        self.wid = sorted(self.editor.windows)[0]
        self.win = sublime.Window(self.wid)
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-chatcompl-"))
        self.editor.windows[self.wid]["folders"] = [self.tmp]
        self.backend = FakeBackend()

    def tearDown(self):
        for controller in list(chat._chats.values()):
            controller._close_session()
        chat._chats.clear()
        chat._input_views.clear()
        shutil.rmtree(self.tmp, ignore_errors=True)
        super().tearDown()

    def open(self, backend=None):
        return chat.open_chat(self.win, backend or self.backend, self.tmp)

    def input(self, c):
        return sublime.View(c._input_id)

    def type(self, c, text):
        """Types ``text`` at the end of the input, one character at a time; a
        trigger character fires the panel's trigger token, as the editor
        does."""
        panel = self.editor.side_panels[(self.wid, c.id)]
        data = self.editor.views[c._input_id]
        for ch in text:
            data["text"] += ch
            data["sel"] = [[len(data["text"]), len(data["text"])]]
            if ch in panel["triggers"]:
                self.editor.fire(panel["trigger_token"], ch)

    def text(self, c):
        return self.editor.views[c._input_id]["text"]

    def submit(self, c, text):
        self.editor.fire(self.editor.side_panels[(self.wid, c.id)]["submit_token"], text)

    def write(self, rel, text):
        path = os.path.join(self.tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as fh:
            fh.write(text)
        return path

    def test_typing_a_slash_lists_the_commands_and_inserts_the_pick(self):
        c = self.open(acp.AcpBackend("fake", {"title": "Fake",
                                              "command": fake_command("config")}))
        self.assertTrue(wait_until(lambda: c._session.commands))
        with mock.patch.object(self.win, "_quick_panel") as panel:
            self.type(c, "/")
        rows, on_select = panel.call_args[0][:2]
        self.assertEqual([r[0] for r in rows],
                         ["/clear", "/compact <optional instructions>", "/init"])
        # (items, on_select, flags, selected_index, on_highlight, placeholder, place)
        self.assertEqual(panel.call_args[0][5:], ("Command", "input"))
        on_select(1)
        self.assertEqual(self.text(c), "/compact ")

    def test_the_chat_asks_for_slash_and_at(self):
        c = self.open()
        panel = self.editor.side_panels[(self.wid, c.id)]
        self.assertEqual(panel["triggers"], "/@")
        self.assertIsNotNone(panel["trigger_token"])

    def test_a_slash_or_at_inside_a_word_opens_nothing(self):
        c = self.open()
        with mock.patch.object(self.win, "_quick_panel") as panel:
            self.type(c, "src/a me@x a/")
        panel.assert_not_called()

    def test_a_cancelled_list_inserts_nothing(self):
        c = self.open()
        with mock.patch.object(self.win, "_quick_panel") as panel:
            self.type(c, "/")
            self.assertTrue(wait_until(lambda: panel.called))
        self.assertEqual([r[0] for r in panel.call_args[0][0]], ["/clear"])
        panel.call_args[0][1](-1)
        self.assertEqual(self.text(c), "/")

    def test_typing_an_at_lists_files_and_inserts_the_pick(self):
        self.write("src/main.rs", "fn main() {}")
        self.write("README.md", "# hi")
        self.win.open_file(os.path.join(self.tmp, "src", "main.rs"))
        c = self.open()
        with mock.patch.object(self.win, "_quick_panel") as panel:
            self.type(c, "look at @")
            self.assertTrue(wait_until(lambda: panel.called))
        self.assertEqual(panel.call_count, 1)  # only the @ opened it
        rows, on_select = panel.call_args[0][:2]
        self.assertEqual([r.split(" ")[0] for r in rows],
                         ["@selection", "@file", "@src/main.rs", "@README.md"])
        on_select(2)
        self.assertEqual(self.text(c), "look at @src/main.rs ")

    def test_an_at_path_attaches_the_buffer_with_its_unsaved_edits(self):
        path = self.write("src/main.rs", "on disk")
        self.write("notes.txt", "plain notes")
        view = self.win.open_file(path)
        self.editor.views[view.view_id]["text"] = "unsaved"
        c = self.open()
        self.submit(c, "check @src/main.rs and @notes.txt.")
        self.assertTrue(wait_until(lambda: self.backend.prompts))
        self.assertEqual(self.backend.prompts[0],
                         "check @src/main.rs and @notes.txt."
                         '\n\n<file path="src/main.rs">\nunsaved\n</file>'
                         '\n\n<file path="notes.txt">\nplain notes\n</file>')
        user = c.entries[0]
        self.assertEqual(user.text, "check @src/main.rs and @notes.txt.")
        self.assertEqual(user.notes, ["src/main.rs (7 B)", "notes.txt (11 B)"])

    def test_a_binary_file_is_left_out(self):
        with open(os.path.join(self.tmp, "img.png"), "wb") as fh:
            fh.write(b"\x89PNG\r\n\x1a\n\xff\xfe")
        c = self.open()
        with mock.patch.object(chat.sublime, "status_message") as status:
            self.submit(c, "see @img.png")
        self.assertTrue(wait_until(lambda: self.backend.prompts))
        self.assertEqual(self.backend.prompts[0], "see @img.png")
        status.assert_called_with("Hyperlime Agents: @img.png is not text: left out")

    def test_slash_clear_clears_the_chat_and_is_not_sent(self):
        c = self.open()
        self.submit(c, "hello")
        self.assertTrue(wait_until(lambda: not c.busy and c.entries))
        self.submit(c, "/clear")
        self.assertEqual(c.entries, [])
        self.assertEqual(self.backend.prompts, ["hello"])
        self.assertEqual(len(self.backend.sessions), 2)

    def test_other_slash_commands_go_to_the_agent(self):
        c = self.open()
        self.submit(c, "/compact keep the plan")
        self.assertTrue(wait_until(lambda: self.backend.prompts))
        self.assertEqual(self.backend.prompts, ["/compact keep the plan"])


if __name__ == "__main__":
    unittest.main()
