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
        self.assertFalse(sublime.ok_cancel_dialog("really?"))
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

    def test_phantom_stubs(self):
        ps = sublime.PhantomSet(self.view, "k")
        ps.update([sublime.Phantom(Region(0, 1), "<b>x</b>", sublime.LAYOUT_INLINE)])
        self.assertEqual(len(ps.phantoms), 1)


if __name__ == "__main__":
    unittest.main()
