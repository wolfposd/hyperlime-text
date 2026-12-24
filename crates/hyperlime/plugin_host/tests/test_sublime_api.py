import unittest

from tests.support import HostTestCase, sublime, sublime_plugin

Region = sublime.Region


class RegionTests(unittest.TestCase):
    def test_basics(self):
        r = Region(5, 2)
        self.assertEqual((r.begin(), r.end(), r.size()), (2, 5, 3))
        self.assertFalse(r.empty())
        self.assertTrue(Region(3).empty())
        self.assertEqual(len(r), 3)
        self.assertTrue(Region(3))  # cursors are truthy

    def test_equality_hash_order(self):
        self.assertEqual(Region(1, 2), Region(1, 2))
        self.assertNotEqual(Region(1, 2), Region(2, 1))
        self.assertEqual(len({Region(1, 2), Region(1, 2)}), 1)
        self.assertLess(Region(1, 2), Region(1, 3))
        self.assertEqual(tuple(Region(4, 1)), (4, 1))

    def test_contains_intersects(self):
        r = Region(2, 6)
        self.assertTrue(r.contains(2) and r.contains(6) and not r.contains(7))
        self.assertTrue(r.contains(Region(3, 4)))
        self.assertFalse(r.contains(Region(3, 9)))
        self.assertTrue(r.intersects(Region(5, 9)))
        self.assertFalse(r.intersects(Region(6, 9)))
        self.assertTrue(r.intersects(Region(4)))

    def test_cover_cut_intersection(self):
        self.assertEqual(Region(1, 3).cover(Region(5, 9)), Region(1, 9))
        self.assertEqual(Region(2, 8).cut(Region(4, 5)), [Region(2, 4), Region(5, 8)])
        self.assertEqual(Region(2, 8).cut(Region(0, 10)), [])
        self.assertEqual(Region(2, 8).cut(Region(20, 30)), [Region(2, 8)])
        self.assertEqual(Region(2, 8).intersection(Region(5, 12)), Region(5, 8))
        self.assertTrue(Region(2, 3).intersection(Region(5, 6)).empty())


class ViewApiTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.vid = self.editor.add_view("hello world\nsecond line\n")
        self.view = sublime.View(self.vid)

    def test_utf16_positions(self):
        vid = self.editor.add_view("a\U0001F600b\nx\n")
        v = sublime.View(vid)
        self.assertEqual(v.rowcol_utf16(2), (0, 3))   # after the emoji: 1 + 2 units
        self.assertEqual(v.rowcol_utf8(2), (0, 5))
        self.assertEqual(v.text_point_utf16(0, 3), 2)
        self.assertEqual(v.text_point_utf16(1, 1), 5)
        self.assertEqual(v.text_point_utf16(0, 99, clamp_column=True), 3)

    def test_selection_ops(self):
        sel = self.view.sel()
        self.assertEqual(list(sel), [Region(0, 0)])
        sel.clear()
        self.assertEqual(len(sel), 0)
        sel.add(Region(2, 5))
        sel.add(4)           # inside the region: merged away
        sel.add(Region(8, 10))
        self.assertEqual(list(sel), [Region(2, 5), Region(8, 10)])
        sel.add(Region(5, 8))  # touching non-empty regions stay separate
        self.assertEqual(list(sel), [Region(2, 5), Region(5, 8), Region(8, 10)])
        sel.add(Region(4, 9))  # overlapping: merged
        self.assertEqual(list(sel), [Region(2, 10)])
        self.assertTrue(sel.contains(Region(3, 4)))
        self.assertEqual(sel[0], Region(2, 10))
        sel.subtract(Region(4, 6))
        self.assertEqual(list(sel), [Region(2, 4), Region(6, 10)])
        sel.add_all([Region(20), Region(15)])
        self.assertEqual([r.a for r in sel][-2:], [15, 20])
        self.assertTrue(self.view.has_non_empty_selection_region())
        # the editor stores exactly what the Selection computed
        self.assertEqual(self.editor.views[self.vid]["sel"][0], [2, 4])

    def test_reversed_selection_kept(self):
        sel = self.view.sel()
        sel.clear()
        sel.add(Region(8, 3))
        self.assertEqual(sel[0], Region(8, 3))

    def test_substr_and_geometry(self):
        v = self.view
        self.assertEqual(v.substr(Region(0, 5)), "hello")
        self.assertEqual(v.substr(4), "o")
        self.assertEqual(v.size(), 24)
        self.assertEqual(v.line(3), Region(0, 11))
        self.assertEqual(v.full_line(3), Region(0, 12))
        self.assertEqual(v.word(14), Region(12, 18))
        self.assertEqual(v.rowcol(14), (1, 2))
        self.assertEqual(v.find("world", 0), Region(6, 11))
        self.assertEqual(v.find("nope", 0), Region(-1, -1))

    def test_read_only_and_syntax_assignment(self):
        v = self.view
        self.assertFalse(v.is_read_only())
        v.set_read_only(True)
        self.assertTrue(v.is_read_only())
        self.assertEqual(self.editor.called("view.set_read_only"),
                         [{"view_id": self.vid, "flag": True}])
        v.set_read_only(False)
        v.assign_syntax(sublime.Syntax("Packages/Rust/Rust.sublime-syntax", "Rust",
                                       False, "source.rust"))
        self.assertEqual(self.editor.called("view.assign_syntax")[-1]["syntax"],
                         "Packages/Rust/Rust.sublime-syntax")
        v.set_syntax_file("Packages/Python/Python.sublime-syntax")
        self.assertEqual(self.editor.called("view.assign_syntax")[-1]["syntax"],
                         "Packages/Python/Python.sublime-syntax")
        self.assertEqual(v.syntax().name, "Python")

    def test_handles_map_zero_to_none(self):
        wid = self.editor.add_window()  # empty window: no active view
        self.assertIsNone(sublime.Window(wid).active_view())
        self.assertEqual(self.view.window().id(), self.editor.views[self.vid]["window"])

    def test_find_all_with_format(self):
        v = self.sub_view("a1 b22 c333")
        out = []
        regions = v.find_all(r"([a-z])(\d+)", 0, "$2-$1", out)
        self.assertEqual(regions, [Region(0, 2), Region(3, 6), Region(7, 11)])
        self.assertEqual(out, ["1-a", "22-b", "333-c"])
        out = []
        v.find_all("a1", sublime.LITERAL, "<$0>", out)
        self.assertEqual(out, ["<a1>"])

    def sub_view(self, text):
        return sublime.View(self.editor.add_view(text))

    def test_expand_by_class(self):
        v = self.sub_view("foo bar_baz qux")
        r = v.expand_by_class(6, sublime.CLASS_WORD_START | sublime.CLASS_WORD_END)
        self.assertEqual(r, Region(4, 11))

    def test_find_by_class(self):
        v = self.sub_view("foo.bar baz")
        self.assertEqual(v.find_by_class(0, True, sublime.CLASS_PUNCTUATION_START), 3)
        self.assertEqual(v.find_by_class(4, True, sublime.CLASS_WORD_START), 8)
        self.assertEqual(v.find_by_class(11, True, sublime.CLASS_WORD_START), 11)
        # backward from the end: last word start is 8
        self.assertEqual(v.find_by_class(11, False, sublime.CLASS_WORD_START), 8)
        self.assertEqual(v.find_by_class(0, False, sublime.CLASS_WORD_START), 0)
        # separators are skipped
        self.assertEqual(
            v.find_by_class(0, True, sublime.CLASS_PUNCTUATION_START, separators="."),
            11)

    def test_classify(self):
        v = self.sub_view("ab  cd\n\n")
        self.assertEqual(v.classify(0), sublime.CLASS_WORD_START | sublime.CLASS_LINE_START)
        self.assertEqual(v.classify(3), 0)  # between two spaces: no bits
        self.assertEqual(v.classify(6), sublime.CLASS_WORD_END | sublime.CLASS_LINE_END)
        self.assertEqual(v.classify(7), sublime.CLASS_LINE_START | sublime.CLASS_LINE_END
                         | sublime.CLASS_EMPTY_LINE)

    def test_viewport_and_layout(self):
        v = self.sub_view("aaa\nbb\ncccc\ndd\n")
        self.assertEqual(v.line_height(), 20.0)
        self.assertEqual(v.em_width(), 10.0)
        self.assertEqual(v.viewport_position(), (0.0, 0.0))
        self.assertEqual(v.viewport_extent(), (1000.0, 700.0))
        self.assertEqual(v.layout_extent(), (44.0 + 4 * 6.0, 5 * 20.0))  # trailing empty line
        self.assertEqual(v.text_to_layout(9), (44.0 + 2 * 6.0, 2 * 20.0))  # "cccc" line, col 2
        self.assertEqual(v.layout_to_text([44.0 + 2 * 6.0, 2 * 20.0]), 9)
        self.assertEqual(v.visible_region(), Region(0, 15))  # incl. the empty last line
        v.set_viewport_position((0.0, 40.0))
        self.assertEqual(v.viewport_position(), (0.0, 40.0))
        self.assertEqual(v.visible_region(), Region(7, 15))
        x, y = v.text_to_window(9)
        self.assertEqual((x, y), (56.0, 0.0))
        self.assertEqual(v.window_to_text([x, y]), 9)

    def test_show_scrolls(self):
        v = self.sub_view("x\n" * 100)
        v.show(Region(180, 181))  # line 90; clamped to the max scroll
        self.assertEqual(v.viewport_position()[1], 1320.0)
        v.show_at_center(Region(100, 101))  # line 50 centered
        self.assertEqual(v.viewport_position()[1], 660.0)

    def test_scopes_folds_and_indentation(self):
        v = self.sub_view("if x:\n    a\n    b\ny\n")
        self.assertEqual(v.extract_scope(6), Region(6, 11))
        self.assertEqual(v.context_backtrace(0), ["text.plain"])
        st = v.style_for_scope("text.plain")
        self.assertEqual(st, {"foreground": "#ffffff"})
        self.assertTrue(v.fold(Region(6, 17)))
        self.assertEqual(v.folded_regions(), [Region(6, 17)])
        self.assertTrue(v.is_folded(Region(7, 9)))
        self.assertFalse(v.is_folded(Region(0, 3)))
        self.assertEqual(v.unfold(Region(8, 9)), [Region(6, 17)])
        self.assertEqual(v.folded_regions(), [])
        self.assertEqual(v.indentation_level(6), 1)
        self.assertEqual(v.indentation_level(0), 0)
        self.assertEqual(v.indented_region(6), Region(6, 17))

    def test_settings(self):
        s = self.view.settings()
        self.assertEqual(s.get("tab_size", 4), 4)
        s.set("tab_size", 2)
        self.assertEqual(s.get("tab_size", 4), 2)
        self.assertTrue(s.has("tab_size"))
        s.erase("tab_size")
        self.assertFalse(s.has("tab_size"))
        # One nonzero id per target.
        self.assertNotEqual(s.settings_id, 0)
        self.assertEqual(self.view.settings().settings_id, s.settings_id)
        self.assertEqual(self.view.settings(), s)
        other = sublime.load_settings("Other.sublime-settings")
        self.assertNotEqual(other.settings_id, s.settings_id)

    def test_settings_on_change(self):
        s = sublime.load_settings("Foo.sublime-settings")
        hits = []
        s.add_on_change("k", lambda: hits.append(s.get("k")))
        s.set("k", 1)
        sublime_plugin.dispatch_event({"name": "settings_changed",
                                       "target": {"file": "Foo.sublime-settings"}})
        sublime_plugin.dispatch_event({"name": "settings_changed",
                                       "target": {"file": "Foo.sublime-settings"}})
        self.assertEqual(hits, [1])  # only fires when the value changed

    def test_on_change_tag_fires_for_any_key(self):
        s = sublime.load_settings("Bar.sublime-settings")
        hits = []
        s.add_on_change("my_tag", lambda: hits.append(1))
        s.set("anything", True)
        s.erase("anything")
        self.assertEqual(hits, [1, 1])
        s.clear_on_change("my_tag")
        s.set("anything", 2)
        self.assertEqual(hits, [1, 1])

    def test_a_closed_view_is_not_a_settings_change(self):
        s = self.view.settings()
        s.set("k", 1)
        hits = []
        s.add_on_change("t", lambda: hits.append(1))
        # The editor answers {} for the settings of a view that is gone.
        self.editor.views[self.view.id()]["settings"] = {}
        sublime_plugin.dispatch_event({"name": "settings_changed", "target": None})
        self.assertEqual(hits, [])

    def test_module_functions(self):
        sublime.set_clipboard("clip")
        self.assertEqual(sublime.get_clipboard(), "clip")
        got = []
        sublime.get_clipboard_async(got.append)
        sublime.status_message("hi")
        self.assertEqual(self.editor.status, ["hi"])
        self.assertEqual(sublime.platform(), "linux")
        self.assertEqual(sublime.version(), "4200")
        self.assertEqual(sublime.score_selector("source.python", "source"), 1)
        self.assertIs(sublime.ok_cancel_dialog("really?"), False)
        self.assertEqual(sublime.active_window().id(), sorted(self.editor.windows)[0])
        self.assertEqual(sublime.packages_path(), self.packages)
        with self.assertRaises(FileNotFoundError):
            sublime.load_binary_resource("Packages/Nope/none.bin")

    def test_values(self):
        self.assertEqual(sublime.decode_value('{"a": 1, // c\n "b": [1, 2,], /* x */}'),
                         {"a": 1, "b": [1, 2]})
        self.assertEqual(sublime.decode_value('{"u": "http://x"}'), {"u": "http://x"})
        self.assertEqual(sublime.expand_variables("${a}/${b:dflt}/$a", {"a": "X"}), "X/dflt/X")
        self.assertEqual(sublime.decode_value(sublime.encode_value({"k": [1]}, True)), {"k": [1]})

    def test_constants_present(self):
        for name in ("OP_EQUAL", "OP_REGEX_CONTAINS", "CLASS_WORD_START", "CLASS_EMPTY_LINE",
                     "LITERAL", "IGNORECASE", "DRAW_NO_FILL", "HIDDEN", "PERSISTENT",
                     "ENCODED_POSITION", "TRANSIENT", "LAYOUT_BELOW", "KIND_SNIPPET",
                     "MONOSPACE_FONT", "HOVER_TEXT", "INHIBIT_WORD_COMPLETIONS"):
            self.assertTrue(hasattr(sublime, name), name)

    def test_phantoms_add_query_erase(self):
        v = self.view
        pid = v.add_phantom("k", Region(0, 1), "<b>x</b>", sublime.LAYOUT_BELOW,
                            on_navigate=lambda href: None)
        self.assertIsInstance(pid, int)
        self.assertEqual(v.query_phantom(pid), Region(0, 1))
        self.assertEqual(v.query_phantom(999), Region(-1, -1))
        self.assertEqual(v.query_phantoms([pid, 999]), [Region(0, 1), Region(-1, -1)])
        # The on_navigate callback got a token registered.
        adds = self.editor.called("view.add_phantom")
        self.assertEqual(adds[-1]["key"], "k")
        self.assertEqual(adds[-1]["region"], [0, 1])
        self.assertEqual(adds[-1]["layout"], sublime.LAYOUT_BELOW)
        self.assertIn("navigate_token", adds[-1])
        v.erase_phantom_by_id(pid)
        self.assertEqual(v.query_phantom(pid), Region(-1, -1))
        pid2 = v.add_phantom("k", Region(2), "y", sublime.LAYOUT_BLOCK)
        v.erase_phantoms("k")
        self.assertEqual(v.query_phantom(pid2), Region(-1, -1))

    def test_phantom_set_update_diffs(self):
        v = self.view
        ps = sublime.PhantomSet(v, "k")
        p1 = sublime.Phantom(Region(0, 1), "<b>a</b>", sublime.LAYOUT_BELOW)
        p2 = sublime.Phantom(Region(2), "<i>b</i>", sublime.LAYOUT_BLOCK)
        ps.update([p1, p2])
        self.assertEqual(len(ps.phantoms), 2)
        self.assertIsNotNone(p1.id)
        self.assertIsNotNone(p2.id)
        self.assertEqual(len(self.editor.called("view.add_phantom")), 2)
        # Same (region, content, layout): nothing is re-added or erased.
        ps.update([sublime.Phantom(Region(0, 1), "<b>a</b>", sublime.LAYOUT_BELOW), p2])
        self.assertEqual(len(self.editor.called("view.add_phantom")), 2)
        self.assertEqual(len(self.editor.called("view.erase_phantom_by_id")), 0)
        self.assertEqual(ps.phantoms[0].id, p1.id)
        # Changed content: the old phantom is erased, a new one added.
        p3 = sublime.Phantom(Region(0, 1), "<b>c</b>", sublime.LAYOUT_BELOW)
        ps.update([p3, p2])
        self.assertEqual(len(self.editor.called("view.add_phantom")), 3)
        self.assertEqual(len(self.editor.called("view.erase_phantom_by_id")), 1)
        self.assertEqual(self.editor.called("view.erase_phantom_by_id")[-1]["id"], p1.id)
        self.assertEqual(ps.phantoms[0].id, p3.id)
        self.assertEqual(v.query_phantom(p1.id), Region(-1, -1))
        self.assertEqual(v.query_phantom(p3.id), Region(0, 1))
        # Empty update erases everything.
        ps.update([])
        self.assertEqual(ps.phantoms, [])
        self.assertEqual(len(self.editor.called("view.erase_phantom_by_id")), 3)

    def test_add_regions_annotations(self):
        v = self.view
        navs = []
        closes = []
        v.add_regions("ann", [Region(0, 5), Region(6, 9)], "region.redish", "dot",
                      annotations=["<b>one</b>", "<a href='x'>two</a>"],
                      annotation_color="#FF0000",
                      on_navigate=navs.append, on_close=lambda: closes.append(1))
        calls = self.editor.called("view.add_regions")
        self.assertEqual(calls[-1]["annotations"], ["<b>one</b>", "<a href='x'>two</a>"])
        self.assertEqual(calls[-1]["annotation_color"], "#FF0000")
        self.assertIn("navigate_token", calls[-1])
        self.assertIn("close_token", calls[-1])
        self.assertEqual(v.get_regions("ann"), [Region(0, 5), Region(6, 9)])
        v.erase_regions("ann")
        self.assertEqual(v.get_regions("ann"), [])


if __name__ == "__main__":
    unittest.main()


class F3ApiTests(HostTestCase):
    """The F3 gaps: find flags, find_by_selector, syntaxes, sheets/layout,
    view flags, symbol lookups — through sublime.py against the fake editor."""

    def setUp(self):
        super().setUp()
        self.vid = self.editor.add_view("def foo():\n    pass\ncat scat\n")
        self.view = sublime.View(self.vid)
        self.win = self.view.window()

    def test_find_flags_constants(self):
        self.assertEqual((sublime.LITERAL, sublime.IGNORECASE, sublime.WHOLEWORD,
                          sublime.REVERSE, sublime.WRAP), (1, 2, 4, 8, 16))

    def test_find_flags(self):
        v = self.view
        # "cat scat" is at 20..28: "cat" 20..23, "scat" 24..28.
        # WHOLEWORD skips the one inside "scat"
        self.assertEqual(v.find("cat", 0, sublime.WHOLEWORD), Region(20, 23))
        self.assertEqual(v.find("cat", 0), Region(20, 23))
        self.assertEqual(v.find("cat", 24), Region(25, 28))  # inside "scat"
        # REVERSE
        self.assertEqual(v.find("cat", v.size(), sublime.REVERSE), Region(25, 28))
        self.assertEqual(v.find("cat", 24, sublime.REVERSE), Region(20, 23))
        self.assertEqual(v.find("cat", 20, sublime.REVERSE), Region(-1, -1))
        # WRAP
        self.assertEqual(v.find("cat", v.size(), sublime.WRAP), Region(20, 23))
        self.assertEqual(v.find("cat", v.size(), 0), Region(-1, -1))
        # find_all with WHOLEWORD
        self.assertEqual(v.find_all("cat", sublime.WHOLEWORD), [Region(20, 23)])

    def test_find_by_selector(self):
        v = self.view
        # The two keyword lines are adjacent, so they merge.
        self.assertEqual(v.find_by_selector("keyword"), [Region(0, 20)])
        self.assertEqual(v.find_by_selector("entity.name.function"), [Region(0, 11)])
        self.assertEqual(v.find_by_selector("text.plain"), [Region(0, 29)])
        self.assertEqual(v.find_by_selector("no.such.scope"), [])

    def test_syntax_functions(self):
        self.assertEqual([s.name for s in sublime.list_syntaxes()],
                         ["Plain Text", "Python", "Rust"])
        self.assertEqual([s.path for s in sublime.find_syntax_by_name("Rust")],
                         ["Packages/Rust/Rust.sublime-syntax"])
        self.assertEqual(sublime.find_syntax_by_name("Nope"), [])
        self.assertEqual(sublime.find_syntax_by_scope("source.python")[0].name, "Python")
        self.assertEqual(sublime.find_syntax_for_file("/x/main.rs").name, "Rust")
        self.assertEqual(
            sublime.find_syntax_for_file("/x/run", "#!/usr/bin/env python3").name,
            "Python")
        self.assertEqual(sublime.syntax_from_path("/x/a.py").scope, "source.python")
        syn = self.view.syntax()
        self.assertEqual((syn.name, syn.scope), ("Plain Text", "text.plain"))
        self.view.assign_syntax("scope:source.python")
        self.assertEqual(self.view.syntax().name, "Python")
        self.view.assign_syntax("Packages/Rust/Rust.sublime-syntax")
        self.assertEqual(self.view.syntax().name, "Rust")
        with self.assertRaises(RuntimeError):
            self.view.assign_syntax("Packages/Nope/Nope.sublime-syntax")

    def test_window_layout_and_sheets(self):
        w = self.win
        self.assertEqual(w.get_layout()["cells"], [[0, 0, 1, 1]])
        self.assertEqual(w.layout(), w.get_layout())
        w.set_layout({"cols": [0.0, 0.5, 1.0], "rows": [0.0, 1.0],
                      "cells": [[0, 0, 1, 1], [1, 0, 2, 1]]})
        self.assertEqual(w.layout()["cols"], [0.0, 0.5, 1.0])
        self.assertEqual([s.id() for s in w.sheets()], [self.vid])
        v2 = sublime.View(self.editor.add_view("x"))
        self.assertEqual([s.id() for s in w.sheets()], [self.vid, v2.id()])
        w.select_sheets([v2.sheet()])
        self.assertEqual(w.active_view().id(), v2.id())
        self.assertEqual(w.active_sheet().id(), v2.id())
        self.assertEqual(self.view.sheet().id(), self.vid)
        self.assertEqual(self.view.sheet().view().id(), self.vid)
        self.assertEqual(v2.sheet().window().id(), self.win.id())

    def test_html_sheets(self):
        w = self.win
        sh = w.new_html_sheet("Docs", "<p>hi</p>")
        self.assertIsInstance(sh, sublime.HtmlSheet)
        self.assertIsInstance(sh, sublime.Sheet)
        self.assertEqual(sh.name(), "Docs")
        self.assertIsNone(sh.view())
        self.assertEqual(sh.window().id(), w.id())
        self.assertEqual(sh.group(), 0)
        sh.set_contents("<p>changed</p>")
        self.assertEqual(self.editor.html_sheets[sh.id()]["contents"], "<p>changed</p>")
        sh.set_name("Renamed")
        self.assertEqual(sh.name(), "Renamed")
        kinds = [type(s).__name__ for s in w.sheets()]
        self.assertEqual(kinds, ["TextSheet", "HtmlSheet"])
        self.assertEqual(w.sheets()[1], sh)
        self.assertEqual(w.active_sheet(), sh)
        self.assertEqual(w.get_sheet_index(sh), (0, 1))
        self.assertEqual(len(w.sheets_in_group(0)), 2)
        # An HTML sheet is not a view.
        self.assertEqual([v.id() for v in w.views()], [self.vid])
        closed = []
        sh.close(closed.append)
        self.assertEqual(closed, [True])
        self.assertIsNone(sh.window())

    def test_selected_sheets_and_focus_sheet(self):
        w = self.win
        sh = w.new_html_sheet("Docs", "<p>hi</p>")
        self.assertEqual(w.selected_sheets_in_group(0), [sh])
        self.assertEqual(w.selected_sheets(), [sh])
        w.focus_sheet(w.sheets()[0])
        self.assertEqual(w.active_sheet().id(), w.sheets()[0].id())

    def test_multi_selected_sheets(self):
        w = self.win
        sh = w.new_html_sheet("Docs", "<p>hi</p>")
        text = w.sheets()[0]
        w.select_sheets([text, sh])
        self.assertEqual(w.selected_sheets_in_group(0), [text, sh])
        self.assertEqual(w.selected_sheets(), [text, sh])
        self.assertEqual([type(s).__name__ for s in w.selected_sheets()],
                         ["TextSheet", "HtmlSheet"])
        self.assertTrue(text.is_selected())
        self.assertTrue(sh.is_selected())
        self.assertEqual(w.active_sheet(), sh)
        # A plain focus selects only that sheet.
        w.focus_sheet(text)
        self.assertEqual(w.selected_sheets(), [text])
        self.assertFalse(sh.is_selected())

    def test_open_file_on_an_image_gives_an_image_sheet(self):
        w = self.win
        img = w.open_file("/tmp/pic.PNG", sublime.TRANSIENT)
        self.assertIsInstance(img, sublime.ImageSheet)
        self.assertIsNone(img.view())
        self.assertTrue(img.is_transient())
        self.assertEqual(img.name(), "pic.PNG")
        self.assertIn(img, w.sheets())
        self.assertIsInstance(w.sheets()[-1], sublime.ImageSheet)
        w.promote_sheet(img)
        self.assertFalse(img.is_transient())
        w.promote_sheet(None)
        view = w.open_file("/tmp/notes.txt")
        self.assertIsInstance(view, sublime.View)

    def test_sublime_api_shim(self):
        import sublime_api
        sid = sublime_api.window_new_html_sheet(self.win.id(), "Tree", "", 0, -1)
        sublime_api.html_sheet_set_contents(sid, "<p>x</p>")
        self.assertEqual(self.editor.html_sheets[sid]["contents"], "<p>x</p>")
        self.assertEqual(sublime.HtmlSheet(sid).name(), "Tree")

    def test_view_flags(self):
        v = self.view
        v.set_name("Tab Name")
        self.assertEqual(v.name(), "Tab Name")
        self.assertFalse(v.is_read_only())
        v.set_read_only(True)
        self.assertTrue(v.is_read_only())
        self.assertFalse(v.is_scratch())
        v.set_scratch(True)
        self.assertTrue(v.is_scratch())
        v.set_scratch(False)
        self.assertFalse(v.is_scratch())
        v.retarget("/tmp/other.py")
        self.assertEqual(v.file_name(), "/tmp/other.py")
        self.assertEqual(v.encoding(), "UTF-8")
        v.set_encoding("UTF-16LE")
        self.assertEqual(v.encoding(), "UTF-16LE")
        v.set_line_endings("Windows")
        self.assertEqual(v.line_endings(), "Windows")
        with self.assertRaises(RuntimeError):
            v.set_line_endings("Nope")
        self.assertTrue(v.close())
        self.assertFalse(v.is_valid())
        self.assertIsNone(v.sheet())

    def test_symbol_lookups(self):
        v = self.view
        v.retarget("/tmp/proj/main.py")
        locs = self.win.lookup_symbol_in_open_files("foo")
        self.assertEqual(len(locs), 1)
        loc = locs[0]
        self.assertEqual((loc.path, loc.row, loc.col, loc.syntax),
                         ("/tmp/proj/main.py", 0, 4, "Plain Text"))
        self.assertEqual(self.win.lookup_symbol_in_index("foo")[0].row, 0)
        self.assertEqual(self.win.lookup_symbol_in_open_files("nope"), [])
        self.assertEqual(self.win.symbol_locations("foo")[0].col, 4)

    def test_reference_lookups_and_symbol_location_filters(self):
        v = self.view
        v.retarget("/tmp/proj/main.py")
        self.editor.views[self.vid]["text"] += "foo(1)\nx = foo(2)\n"
        refs = self.win.lookup_references_in_index("foo")
        self.assertEqual([(r.row, r.col, r.type) for r in refs], [(3, 0, 2), (4, 4, 2)])
        self.assertEqual(len(self.win.lookup_references_in_open_files("foo")), 2)
        both = self.win.symbol_locations("foo")
        self.assertEqual(sorted(l.type for l in both), [1, 2, 2])
        only_refs = self.win.symbol_locations(
            "foo", sublime.SYMBOL_SOURCE_INDEX, sublime.SYMBOL_TYPE_REFERENCE)
        self.assertEqual(len(only_refs), 2)

    def test_env_and_settings_edges(self):
        self.assertEqual(sublime.executable_path(), "/usr/bin/hyperlime")
        s = sublime.load_settings("some/dir/Preferences.sublime-settings")
        s.set("k", 7)
        # The directory part is dropped: same object as the plain name.
        self.assertEqual(sublime.load_settings("Preferences.sublime-settings").get("k"), 7)
