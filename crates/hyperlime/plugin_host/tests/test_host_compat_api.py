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

    def test_window_views_leaves_out_the_preview_view_unless_asked(self):
        a = self.editor.add_view("a")
        b = self.editor.add_view("b")
        wid = self.editor.views[a]["window"]
        window = sublime.Window(wid)
        self.assertEqual([v.id() for v in window.views()], [a, b])
        self.editor.windows[wid]["transient"] = b
        self.assertEqual([v.id() for v in window.views()], [a])
        self.assertEqual([v.id() for v in window.views(include_transient=True)], [a, b])
        # Sublime's parameter is keyword-only.
        with self.assertRaises(TypeError):
            window.views(True)

    def test_default_history_list_records_jumps(self):
        from sublime import Region
        vid = self.editor.add_view("hello world")
        wid = self.editor.views[vid]["window"]
        self.write("Hist/plugin.py", "from Default.history_list import get_jump_history, "
                   "get_jump_history_for_view\n")
        res = self.load()
        self.assertEqual(res["errors"], [])
        from Default.history_list import get_jump_history, get_jump_history_for_view
        view = sublime.View(vid)
        self.assertIs(get_jump_history(wid), get_jump_history(wid))
        self.assertIs(get_jump_history_for_view(view), get_jump_history(wid))
        view.sel().clear()
        view.sel().add(Region(2, 4))
        get_jump_history(wid).push_selection(view)
        get_jump_history(wid).push_selection(view, [Region(6, 6), (8, 9)])
        recorded = [p["args"] for p in self.editor.called("view.run_command")
                    if p["name"] == "add_jump_record"]
        self.assertEqual(recorded, [{"selection": [(2, 4)]},
                                    {"selection": [(6, 6), (8, 9)]}])
        get_jump_history(wid).jump_back()
        get_jump_history(wid).jump_forward()
        self.assertEqual([n for n, _ in self.editor.window_commands],
                         ["jump_back", "jump_forward"])

    def test_default_comment_builds_comment_data(self):
        self.write("Cmt/plugin.py", "from Default.comment import build_comment_data\n")
        self.assertEqual(self.load()["errors"], [])
        from Default.comment import build_comment_data
        vid = self.editor.add_view("x")
        view = sublime.View(vid)
        self.assertEqual(build_comment_data(view, 0), ([], []))
        var = lambda n, v: {"name": n, "value": v}
        self.editor.views[vid]["meta"] = {"shellVariables": [
            var("TM_COMMENT_START", "// "),
            var("TM_COMMENT_START_2", "/*"), var("TM_COMMENT_END_2", "*/"),
            var("TM_COMMENT_DISABLE_INDENT_2", "yes"),
            var("TM_COMMENT_START_3", "<!--"), var("TM_COMMENT_END_3", "-->"),
            var("TM_COMMENT_START_5", "unreachable"),
            var("UNRELATED", "1")]}
        self.assertEqual(build_comment_data(view, 0), (
            [("// ", False)], [("/*", "*/", True), ("<!--", "-->", False)]))
        self.assertEqual(view.meta_info("increaseIndentPattern", 0), None)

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

    def test_a_late_text_change_has_its_own_change_count(self):
        self.write("Tcl3/plugin.py", """
            import sublime_plugin
            SEEN = []
            class L(sublime_plugin.TextChangeListener):
                @classmethod
                def is_applicable(cls, buffer):
                    return True
                def on_text_changed(self, changes):
                    SEEN.append((self.buffer.primary_view().change_count(), changes[0].str))
            """)
        self.assertEqual(self.load()["errors"], [])
        vid = self.editor.add_view("abc")
        self.editor.windows[self.editor.views[vid]["window"]]["views"].append(vid)
        self.host.handle_notification("event", {"name": "on_load", "view_id": vid})
        self.editor.views[vid]["change_count"] = 9  # typed on already
        pos = {"pt": 1, "row": 0, "col": 1, "col_utf16": 1, "col_utf8": 1}
        for count, text in ((8, "X"), (9, "Y")):
            self.host.handle_notification("event", {
                "name": "on_text_changed", "view_id": vid, "change_count": count,
                "changes": [{"a": pos, "b": pos, "str": text, "len_utf16": 0, "len_utf8": 0}]})
        self.assertEqual(sys.modules["Tcl3.plugin"].SEEN, [(8, "X"), (9, "Y")])
        self.assertEqual(sublime.View(vid).change_count(), 9)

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
