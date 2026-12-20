"""sublime.message_dialog, ok_cancel_dialog, open_dialog and friends."""

import threading

from tests.support import HostTestCase, sublime


class DialogTests(HostTestCase):
    def on_callback(self, call):
        """Runs ``call(callback)`` and waits for its callback; returns the argument."""
        box, done = [], threading.Event()
        call(lambda *a: (box.append(a), done.set()))
        self.assertTrue(done.wait(5), "the callback never ran")
        self.assertEqual(len(box), 1)
        return box[0][0]

    def test_messages_reach_the_editor(self):
        sublime.message_dialog("hello")
        sublime.error_message("broken")
        self.assertEqual(self.editor.dialogs, [("message", "hello"), ("error", "broken")])

    def test_ok_cancel(self):
        self.assertIs(sublime.ok_cancel_dialog("sure?"), False)
        self.editor.dialog_answer = 1
        self.assertIs(sublime.ok_cancel_dialog("sure?", "Go", "Title"), True)
        self.assertEqual(self.editor.dialogs[-1], ("ok_cancel", "sure?", "Go", "Title"))

    def test_yes_no_cancel(self):
        self.assertEqual(sublime.yes_no_cancel_dialog("save?"), sublime.DIALOG_CANCEL)
        self.editor.dialog_answer = 1
        self.assertEqual(sublime.yes_no_cancel_dialog("save?"), sublime.DIALOG_YES)
        self.editor.dialog_answer = 2
        r = sublime.yes_no_cancel_dialog("save?", "Save", "Discard", "T")
        self.assertEqual(r, sublime.DIALOG_NO)
        self.assertEqual(self.editor.dialogs[-1], ("yes_no_cancel", "save?", "Save", "Discard", "T"))

    def test_open_dialog_gives_one_path_or_none(self):
        self.assertIsNone(self.on_callback(lambda cb: sublime.open_dialog(cb)))
        self.editor.dialog_paths = ["/a/b.txt"]
        got = self.on_callback(lambda cb: sublime.open_dialog(
            cb, file_types=[("Text", ["txt", "md"])], directory="/a"))
        self.assertEqual(got, "/a/b.txt")
        kind, params = self.editor.dialogs[-1][1:]
        self.assertEqual(kind, "open")
        self.assertEqual(params["file_types"], [["Text", ["txt", "md"]]])
        self.assertEqual(params["directory"], "/a")
        self.assertFalse(params["multi_select"])

    def test_open_dialog_multi_select_gives_a_list(self):
        self.editor.dialog_paths = ["/a", "/b"]
        got = self.on_callback(lambda cb: sublime.open_dialog(cb, multi_select=True))
        self.assertEqual(got, ["/a", "/b"])
        self.editor.dialog_paths = []
        self.assertIsNone(self.on_callback(lambda cb: sublime.open_dialog(cb, multi_select=True)))

    def test_open_dialog_passes_allow_folders(self):
        self.editor.dialog_paths = ["/a", "/proj"]
        got = self.on_callback(lambda cb: sublime.open_dialog(
            cb, multi_select=True, allow_folders=True))
        self.assertEqual(got, ["/a", "/proj"])
        kind, params = self.editor.dialogs[-1][1:]
        self.assertEqual(kind, "open")
        self.assertIs(params["allow_folders"], True)
        self.on_callback(lambda cb: sublime.open_dialog(cb))
        self.assertIs(self.editor.dialogs[-1][2]["allow_folders"], False)

    def test_save_dialog_passes_name_and_extension(self):
        self.editor.dialog_paths = ["/x/out.json"]
        got = self.on_callback(lambda cb: sublime.save_dialog(cb, name="out", extension="json"))
        self.assertEqual(got, "/x/out.json")
        kind, params = self.editor.dialogs[-1][1:]
        self.assertEqual((kind, params["name"], params["extension"]), ("save", "out", "json"))

    def test_select_folder_dialog(self):
        self.assertIsNone(self.on_callback(lambda cb: sublime.select_folder_dialog(cb)))
        self.editor.dialog_paths = ["/proj"]
        got = self.on_callback(lambda cb: sublime.select_folder_dialog(cb, directory="/"))
        self.assertEqual(got, "/proj")
        self.assertEqual(self.editor.dialogs[-1][1], "folder")
