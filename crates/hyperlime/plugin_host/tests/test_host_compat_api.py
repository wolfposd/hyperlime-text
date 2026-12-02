"""API surface added for real-package compatibility: flag enums, libraries,
the ``Default`` modules, ``TextChangeListener``, command queries with events."""

import os
import sys

from tests.support import HostTestCase, sublime, sublime_plugin


class EnumTest(HostTestCase):
    def test_flag_enums_are_ints_matching_the_constants(self):
        self.assertEqual(sublime.RegionFlags.HIDDEN, sublime.HIDDEN)
        self.assertEqual(sublime.RegionFlags.DRAW_NO_FILL | sublime.RegionFlags.HIDDEN,
                         sublime.DRAW_NO_FILL | sublime.HIDDEN)
        self.assertEqual(int(sublime.RegionFlags(0)), 0)
        self.assertEqual(sublime.AutoCompleteFlags.INHIBIT_REORDER, sublime.INHIBIT_REORDER)
        self.assertEqual(sublime.CompletionFlags.KEEP_PREFIX, sublime.COMPLETION_FLAG_KEEP_PREFIX)
        self.assertEqual(sublime.HoverZone.TEXT, sublime.HOVER_TEXT)
        self.assertEqual(sublime.PhantomLayout.BELOW, sublime.LAYOUT_BELOW)
        self.assertEqual(sublime.PointClassification.WORD_START, sublime.CLASS_WORD_START)
        self.assertEqual(sublime.QueryOperator.REGEX_CONTAINS, sublime.OP_REGEX_CONTAINS)

    def test_kind_is_a_named_tuple(self):
        self.assertIsInstance(sublime.KIND_FUNCTION, sublime.Kind)
        self.assertEqual(sublime.KIND_FUNCTION.letter, "f")
        self.assertEqual(sublime.KIND_FUNCTION[2], "Function")

    def test_command_url_and_format(self):
        self.assertEqual(sublime.format_command("a"), "a")
        self.assertEqual(sublime.format_command("a", {"x": 1}), 'a {"x": 1}')
        self.assertTrue(sublime.command_url("a", {"x": 1}).startswith("subl:a"))


class PackageSupportTest(HostTestCase):
    def test_library_dir_beside_packages_is_importable(self):
        import shutil
        import tempfile
        data = os.path.realpath(tempfile.mkdtemp(prefix="hl-data-"))
        self.addCleanup(shutil.rmtree, data, True)
        packages = os.path.join(data, "Packages")
        lib = os.path.join(data, "Lib", "python38", "hl_lib_probe")
        os.makedirs(lib)
        os.makedirs(os.path.join(packages, "Uses"))
        with open(os.path.join(lib, "__init__.py"), "w") as fh:
            fh.write("VALUE = 41\n")
        with open(os.path.join(packages, "Uses", "plugin.py"), "w") as fh:
            fh.write("import hl_lib_probe\nassert hl_lib_probe.VALUE == 41\n")
        sublime._init(packages_path=packages, installed_packages_path=self.installed,
                      cache_path="", user_dir=os.path.join(packages, "User"),
                      executable_path="/usr/bin/hyperlime")
        res = self.load()
        self.assertEqual(res["errors"], [])
        self.assertIn("Uses.plugin", res["loaded"])

    def test_default_paste_from_history(self):
        self.write("Clip/plugin.py", """
            from Default.paste_from_history import ClipboardHistory
            h = ClipboardHistory()
            h.push_text("one\\ntwo")
            h.push_text("")
            h.push_text("second")
            h.push_text("one\\ntwo")
            assert not h.empty()
            assert [t for _, t in h.get()] == ["one\\ntwo", "second"], h.get()
            assert h.get()[0][0] == "one"
            """)
        res = self.load()
        self.assertEqual(res["errors"], [])

    def test_loose_default_package_is_not_shadowed(self):
        self.write("Default/paste_from_history.py", "class ClipboardHistory:\n    MARK = 1\n")
        self.write("Clip/plugin.py", """
            from Default.paste_from_history import ClipboardHistory
            assert ClipboardHistory.MARK == 1
            """)
        res = self.load()
        self.assertEqual(res["errors"], [])

    def test_sublime_api_module_imports(self):
        self.write("Api/plugin.py", """
            import sublime_api
            try:
                sublime_api.not_a_real_function
            except AttributeError:
                pass
            else:
                raise AssertionError("expected AttributeError")
            """)
        self.assertEqual(self.load()["errors"], [])

    def test_text_change_listener_and_buffer(self):
        self.write("Tcl/plugin.py", """
            import sublime, sublime_plugin
            class L(sublime_plugin.TextChangeListener):
                pass
            l = L()
            assert L.is_applicable(None)
            assert not l.is_attached()
            b = sublime.Buffer(5)
            l.attach(b)
            assert l.is_attached() and b.buffer_id == 5
            l.detach()
            assert not l.is_attached()
            """)
        self.assertEqual(self.load()["errors"], [])

    def test_text_change_listeners_attach_and_get_changes(self):
        self.write("Tcl2/plugin.py", """
            import sublime_plugin
            SEEN = []
            class L(sublime_plugin.TextChangeListener):
                @classmethod
                def is_applicable(cls, buffer):
                    return buffer.buffer_id % 2 == 0 or True
                def on_text_changed(self, changes):
                    SEEN.append((self.buffer.buffer_id, changes))
            """)
        self.assertEqual(self.load()["errors"], [])
        vid = self.editor.add_view("abc")
        self.editor.windows[self.editor.views[vid]["window"]]["views"].append(vid)
        self.host.handle_notification("event", {"name": "on_load", "view_id": vid})
        mod = sys.modules["Tcl2.plugin"]
        pos = {"pt": 1, "row": 0, "col": 1, "col_utf16": 1, "col_utf8": 1}
        self.host.handle_notification("event", {
            "name": "on_text_changed", "view_id": vid,
            "changes": [{"a": pos, "b": pos, "str": "X", "len_utf16": 0, "len_utf8": 0}]})
        self.assertEqual(len(mod.SEEN), 1)
        bid, changes = mod.SEEN[0]
        self.assertEqual(bid, vid)
        self.assertEqual(changes[0].a.pt, 1)
        self.assertEqual(changes[0].str, "X")
        self.assertEqual(changes[0].len_utf16, 0)
        # Closing the view detaches the listener.
        self.host.handle_notification("event", {"name": "on_close", "view_id": vid})
        self.assertNotIn(vid, sublime_plugin._text_listeners)

    def test_view_event_listeners_mapping(self):
        self.write("Vel/plugin.py", """
            import sublime_plugin
            class V(sublime_plugin.ViewEventListener):
                def on_modified(self):
                    pass
            """)
        self.assertEqual(self.load()["errors"], [])
        vid = self.editor.add_view("x")
        self.editor.windows[self.editor.views[vid]["window"]]["views"].append(vid)
        self.host.handle_notification("event", {"name": "on_load", "view_id": vid})
        lst = sublime_plugin.view_event_listeners.get(vid)
        self.assertEqual(len(lst), 1)
        self.assertEqual(len(sublime_plugin.view_event_listeners), 1)


class QueryEventTest(HostTestCase):
    def test_want_event_commands_get_an_event_in_queries(self):
        self.write("Ev/plugin.py", """
            import sublime_plugin
            class HlEvCommand(sublime_plugin.WindowCommand):
                def want_event(self):
                    return True
                def is_enabled(self, event):
                    return isinstance(event, dict)
                def run(self, event=None):
                    pass
            """)
        self.assertEqual(self.load()["errors"], [])
        wid = sorted(self.editor.windows)[0]
        res = self.host.handle_request("command.query", {
            "kind": "window", "name": "hl_ev", "args": {}, "window_id": wid,
            "what": "is_enabled"})
        self.assertIs(res, True)
