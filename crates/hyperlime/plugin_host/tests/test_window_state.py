"""Window UI visibility, workspace and transient sheets, view change ids and
undo stack, and the small module-level additions."""

from tests.support import HostTestCase, sublime

Region = sublime.Region


class WindowStateTests(HostTestCase):
    def window(self):
        return sublime.active_window()

    def test_visibility_round_trips(self):
        w = self.window()
        self.assertFalse(w.is_sidebar_visible())
        self.assertTrue(w.is_minimap_visible())
        self.assertTrue(w.is_status_bar_visible())
        self.assertTrue(w.get_tabs_visible())
        self.assertTrue(w.is_menu_visible())
        w.set_sidebar_visible(True)
        w.set_minimap_visible(False)
        w.set_status_bar_visible(False)
        w.set_tabs_visible(False)
        w.set_menu_visible(False)
        self.assertTrue(w.is_sidebar_visible())
        self.assertFalse(w.is_minimap_visible())
        self.assertFalse(w.is_status_bar_visible())
        self.assertFalse(w.get_tabs_visible())
        self.assertFalse(w.is_menu_visible())

    def test_set_sidebar_visible_accepts_animate(self):
        w = self.window()
        w.set_sidebar_visible(True, animate=False)
        self.assertTrue(w.is_sidebar_visible())

    def test_hwnd_is_zero(self):
        self.assertEqual(self.window().hwnd(), 0)

    def test_workspace_file_name_follows_the_project(self):
        w = self.window()
        self.assertIsNone(w.workspace_file_name())
        self.editor.windows[w.id()]["project_file"] = "/p/app.sublime-project"
        self.assertEqual(w.workspace_file_name(), "/p/app.sublime-workspace")

    def test_template_settings_are_separate_from_window_settings(self):
        w = self.window()
        w.settings().set("a", 1)
        t = w.template_settings()
        self.assertIsNone(t.get("a"))
        t.set("a", 2)
        self.assertEqual((w.settings().get("a"), t.get("a")), (1, 2))
        self.assertNotEqual(w.settings(), t)

    def test_transient_sheet_and_view(self):
        w = self.window()
        self.assertIsNone(w.transient_sheet_in_group(0))
        self.assertIsNone(w.transient_view_in_group(0))
        v = self.editor.add_view("x")
        self.editor.windows[w.id()]["transient"] = v
        self.assertEqual(w.transient_view_in_group(0).id(), v)
        self.assertEqual(w.transient_sheet_in_group(0).id(), v)
        self.assertIsNone(w.transient_view_in_group(1))


class ViewStateTests(HostTestCase):
    def test_change_id_and_transform_region_from(self):
        vid = self.editor.add_view("hello")
        view = sublime.View(vid)
        before = view.change_id()
        self.assertEqual(len(before), 3)
        self.editor.views[vid]["change_count"] = 2
        self.assertEqual(view.transform_region_from(Region(1, 3), before), Region(3, 5))

    def test_clear_undo_stack_reaches_the_editor(self):
        vid = self.editor.add_view("hello")
        sublime.View(vid).clear_undo_stack()
        self.assertEqual(self.editor.views[vid]["undo_cleared"], 1)

    def test_overwrite_status_round_trips(self):
        view = sublime.View(self.editor.add_view("x"))
        self.assertFalse(view.overwrite_status())
        view.set_overwrite_status(True)
        self.assertTrue(view.overwrite_status())


class ModuleTests(HostTestCase):
    def test_set_clipboard_async(self):
        sublime.set_clipboard_async("later")
        self.assertEqual(sublime.get_clipboard(), "later")

    def test_find_syntax_by_first_line(self):
        found = sublime.find_syntax_by_first_line("#!/usr/bin/env python")
        self.assertEqual(len(found), 1)
        self.assertEqual(found[0].name, "Python")
        self.assertEqual(sublime.find_syntax_by_first_line("plain text"), [])

    def test_log_fps_is_accepted(self):
        sublime.log_fps(True)


class SymbolTests(HostTestCase):
    def test_view_symbols_become_regions_and_names(self):
        vid = self.editor.add_view("x")
        self.editor.views[vid]["symbols"] = {
            "symbols": [[[3, 9], "helper"]],
            "indexed_symbols": [[[3, 9], "helper"], [[19, 23], "main"]],
            "indexed_references": [[[32, 38], "helper"]],
            "symbol_regions": [
                {"name": "helper", "region": [3, 9], "syntax": "Rust", "type": 1,
                 "kind": [3, "f", "function"]},
                {"name": "helper", "region": [32, 38], "syntax": "Rust", "type": 2,
                 "kind": None},
            ],
        }
        view = sublime.View(vid)
        self.assertEqual(view.symbols(), [(Region(3, 9), "helper")])
        self.assertEqual([n for _, n in view.indexed_symbols()], ["helper", "main"])
        self.assertEqual(view.indexed_references(), [(Region(32, 38), "helper")])
        regions = view.symbol_regions()
        self.assertEqual([(r.name, r.region, r.type) for r in regions],
                         [("helper", Region(3, 9), 1), ("helper", Region(32, 38), 2)])
        self.assertEqual(regions[0].kind, (3, "f", "function"))
        self.assertEqual(regions[0].syntax, "Rust")
        self.assertIsNone(regions[1].kind)

    def test_no_symbols_gives_empty_lists(self):
        view = sublime.View(self.editor.add_view("x"))
        self.assertEqual(
            (view.symbols(), view.indexed_symbols(), view.indexed_references(),
             view.symbol_regions()), ([], [], [], []))
