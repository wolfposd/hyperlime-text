"""hyperlime: side panels (right panel tabs) and view outlines."""

import unittest
from unittest import mock

import _hl_ipc
import hyperlime
from tests.support import HostTestCase, sublime

Region = sublime.Region


class SidePanelTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.wid = sorted(self.editor.windows)[0]
        self.win = sublime.Window(self.wid)

    def tokens_of(self, panel_id):
        return {k: v for k, v in self.editor.side_panels[(self.wid, panel_id)].items()
                if k.endswith("_token") and v is not None}

    # -- creation, listing, lookup ----------------------------------------------

    def test_create_list_find(self):
        tree = hyperlime.SidePanel.create(self.win, "t1", "Tree One", hyperlime.TREE)
        html = hyperlime.SidePanel.create(self.win, "h1", "Page", hyperlime.HTML)
        chat = hyperlime.SidePanel.create(self.win, "c1", "Chat", hyperlime.CHAT)
        self.assertEqual((tree.id, tree.kind, tree.title()), ("t1", "tree", "Tree One"))
        self.assertEqual(chat.window, self.win)
        self.assertEqual([(p.id, p.kind) for p in hyperlime.side_panels(self.win)],
                         [("outline", "tree"), ("t1", "tree"), ("h1", "html"), ("c1", "chat")])
        self.assertIs(hyperlime.SidePanel.find(self.win, "h1"), html)
        self.assertIsNone(hyperlime.SidePanel.find(self.win, "missing"))
        self.assertEqual(hyperlime.side_panels(self.win)[1], tree)

    def test_builtin_outline_found_without_callbacks(self):
        outline = hyperlime.SidePanel.find(self.win, "outline")
        self.assertEqual((outline.id, outline.kind, outline.title()), ("outline", "tree", "Outline"))
        self.assertEqual(self.editor.side_panels, {})

    def test_bad_arguments(self):
        with self.assertRaises(ValueError):
            hyperlime.SidePanel.create(self.win, "x", "X", "list")
        with self.assertRaises(ValueError):
            hyperlime.SidePanel.create(self.win, "outline", "X", hyperlime.TREE)
        self.assertEqual(self.editor.side_panels, {})

    def test_update_keeps_content_and_swaps_callbacks(self):
        first, second = [], []
        panel = hyperlime.SidePanel.create(self.win, "h1", "Page", hyperlime.HTML,
                                           on_navigate=lambda href: first.append(href))
        panel.set_html("<p>kept</p>")
        old_token = self.tokens_of("h1")["navigate_token"]

        again = hyperlime.SidePanel.create(self.win, "h1", "Renamed", hyperlime.HTML,
                                           on_navigate=lambda href: second.append(href))
        self.assertIs(again, panel)
        self.assertEqual(panel.title(), "Renamed")
        self.assertEqual(self.editor.side_panels[(self.wid, "h1")]["title"], "Renamed")
        self.assertEqual(self.editor.side_panels[(self.wid, "h1")]["html"], "<p>kept</p>")
        self.assertNotIn(old_token, sublime._callbacks)

        self.editor.fire(self.tokens_of("h1")["navigate_token"], "subl:x")
        self.assertEqual((first, second), ([], ["subl:x"]))

    def test_update_cannot_change_kind(self):
        hyperlime.SidePanel.create(self.win, "p", "P", hyperlime.HTML)
        with self.assertRaises(ValueError):
            hyperlime.SidePanel.create(self.win, "p", "P", hyperlime.CHAT)
        self.assertEqual(self.editor.side_panels[(self.wid, "p")]["kind"], "html")

    # -- content ---------------------------------------------------------------

    def test_set_tree_converts_items(self):
        panel = hyperlime.SidePanel.create(self.win, "t", "T", hyperlime.TREE)
        panel.set_tree([
            hyperlime.TreeItem("a", "Alpha", kind="class", region=Region(3, 9),
                               children=[{"id": "a.m", "label": "m", "region": (10, 12)}]),
            {"id": "b", "label": "Beta", "region": Region(20, 25), "annotation": "x"},
            hyperlime.TreeItem("c", "Gamma"),
        ])
        self.assertEqual(self.editor.side_panels[(self.wid, "t")]["tree"], [
            {"id": "a", "label": "Alpha", "kind": "class", "region": [3, 9],
             "children": [{"id": "a.m", "label": "m", "region": [10, 12]}]},
            {"id": "b", "label": "Beta", "annotation": "x", "region": [20, 25]},
            {"id": "c", "label": "Gamma"},
        ])

    def test_tree_item_json(self):
        item = hyperlime.TreeItem(7, "Seven", children=[hyperlime.TreeItem("8", "Eight")])
        self.assertEqual(item.to_json(), {
            "id": "7", "label": "Seven", "children": [{"id": "8", "label": "Eight"}]})
        with self.assertRaises(ValueError):
            hyperlime._item_json({"label": "no id"})
        with self.assertRaises(TypeError):
            hyperlime.TreeItem("z", "Z", region="0-3").to_json()

    def test_set_tree_needs_tree_panel(self):
        html = hyperlime.SidePanel.create(self.win, "h", "H", hyperlime.HTML)
        with self.assertRaises(ValueError):
            html.set_tree([])

    def test_html_set_and_append(self):
        page = hyperlime.SidePanel.create(self.win, "h", "H", hyperlime.HTML)
        page.set_html("<p>one</p>")
        page.append_html("<p>two</p>")
        self.assertEqual(self.editor.side_panels[(self.wid, "h")]["html"], "<p>one</p><p>two</p>")
        page.set_html("<p>reset</p>")
        self.assertEqual(self.editor.side_panels[(self.wid, "h")]["html"], "<p>reset</p>")

    def test_chat_accepts_html_but_tree_does_not(self):
        chat = hyperlime.SidePanel.create(self.win, "c", "C", hyperlime.CHAT)
        chat.append_html("<b>hi</b>")
        self.assertEqual(self.editor.side_panels[(self.wid, "c")]["html"], "<b>hi</b>")
        tree = hyperlime.SidePanel.create(self.win, "t", "T", hyperlime.TREE)
        with self.assertRaises(ValueError):
            tree.set_html("<p>no</p>")
        with self.assertRaises(ValueError):
            tree.append_html("<p>no</p>")

    def test_input_view_is_a_view_not_in_the_tabs(self):
        chat = hyperlime.SidePanel.create(self.win, "c", "C", hyperlime.CHAT)
        view = chat.input_view()
        self.assertIsInstance(view, sublime.View)
        self.assertEqual(view.view_id, self.editor.side_panels[(self.wid, "c")]["input_view"])
        self.assertEqual(chat.input_view(), view)
        self.assertNotIn(view, self.win.views())
        self.assertEqual(view.window(), self.win)

    def test_input_view_chat_only(self):
        tree = hyperlime.SidePanel.create(self.win, "t", "T", hyperlime.TREE)
        with self.assertRaises(ValueError):
            tree.input_view()

    def test_show(self):
        chat = hyperlime.SidePanel.create(self.win, "c", "C", hyperlime.CHAT)
        chat.show()
        chat.show(focus=True)
        self.assertEqual(self.editor.side_panel_shown, [(self.wid, "c", False), (self.wid, "c", True)])

    # -- callbacks -------------------------------------------------------------

    def test_select_navigate_submit_reach_the_functions(self):
        got = []
        panel = hyperlime.SidePanel.create(
            self.win, "all", "All", hyperlime.CHAT,
            on_select=lambda item_id, how: got.append(("select", item_id, how)),
            on_navigate=lambda href: got.append(("navigate", href)),
            on_submit=lambda text: got.append(("submit", text)))
        self.assertIs(panel.kind, hyperlime.CHAT)
        self.editor.fire(self.tokens_of("all")["select_token"], "one", "preview")
        self.editor.fire(self.tokens_of("all")["select_token"], "two", "open")
        self.editor.fire(self.tokens_of("all")["navigate_token"], "https://example.com")
        self.editor.fire(self.tokens_of("all")["submit_token"], "hello\nworld")
        self.assertEqual(got, [("select", "one", "preview"), ("select", "two", "open"),
                               ("navigate", "https://example.com"), ("submit", "hello\nworld")])

    def test_on_trigger_gets_the_typed_character(self):
        got = []
        hyperlime.SidePanel.create(self.win, "trig", "T", hyperlime.CHAT,
                                   on_trigger=got.append, triggers="/@")
        panel = self.editor.side_panels[(self.wid, "trig")]
        self.assertEqual(panel["triggers"], "/@")
        self.editor.fire(panel["trigger_token"], "@")
        self.assertEqual(got, ["@"])
        # Without characters (or a callback) there is no trigger token.
        hyperlime.SidePanel.create(self.win, "trig2", "U", hyperlime.CHAT, on_trigger=got.append)
        self.assertIsNone(self.editor.side_panels[(self.wid, "trig2")]["trigger_token"])

    def test_missing_callbacks_get_no_tokens(self):
        hyperlime.SidePanel.create(self.win, "bare", "Bare", hyperlime.TREE)
        self.assertEqual(set(self.tokens_of("bare")), {"close_token"})

    def test_user_close_runs_on_close_and_drops_tokens(self):
        closed = []
        panel = hyperlime.SidePanel.create(self.win, "c", "C", hyperlime.CHAT,
                                           on_submit=lambda t: None,
                                           on_close=lambda: closed.append(True))
        tokens = list(self.tokens_of("c").values())
        self.editor.user_close_side_panel(self.wid, "c")
        self.assertEqual(closed, [True])
        for t in tokens:
            self.assertNotIn(t, sublime._callbacks)
        self.assertIsNone(hyperlime.SidePanel.find(self.win, "c"))
        self.assertEqual(hyperlime.side_panels(self.win)[0].id, "outline")
        self.assertIsNot(hyperlime.SidePanel.find(self.win, "outline"), panel)

    def test_close_drops_tokens_without_on_close(self):
        closed = []
        panel = hyperlime.SidePanel.create(self.win, "t", "T", hyperlime.TREE,
                                           on_select=lambda i, h: None,
                                           on_close=lambda: closed.append(True))
        tokens = list(self.tokens_of("t").values())
        panel.close()
        self.assertEqual(closed, [])  # the plugin closed it: no close callback
        self.assertNotIn((self.wid, "t"), self.editor.side_panels)
        for t in tokens:
            self.assertNotIn(t, sublime._callbacks)
            self.assertFalse(sublime._run_callback(t, []))
        self.assertIsNone(hyperlime.SidePanel.find(self.win, "t"))

    def test_callback_exception_is_logged_not_raised(self):
        def boom(item_id, how):
            raise ValueError("plugin bug")

        hyperlime.SidePanel.create(self.win, "t", "T", hyperlime.TREE, on_select=boom)
        with mock.patch.object(_hl_ipc, "log_exception") as logged:
            self.editor.fire(self.tokens_of("t")["select_token"], "x", "open")
        self.assertEqual(logged.call_count, 1)
        self.assertIn("on_select", logged.call_args[0][0])

    def test_builtin_outline_cannot_be_closed(self):
        with self.assertRaises(RuntimeError):
            hyperlime.SidePanel.find(self.win, "outline").close()

    # -- outlines --------------------------------------------------------------

    def test_set_outline_and_clear(self):
        view = sublime.View(self.editor.add_view("class A:\n    pass\n", window=self.wid))
        hyperlime.set_outline(view, [
            hyperlime.TreeItem("A", "A", kind="class", region=Region(0, 7)),
            {"id": "A.f", "label": "f", "kind": "method", "region": Region(8, 12)},
        ])
        self.assertEqual(self.editor.outlines[view.view_id], [
            {"id": "A", "label": "A", "kind": "class", "region": [0, 7]},
            {"id": "A.f", "label": "f", "kind": "method", "region": [8, 12]},
        ])
        hyperlime.set_outline(view, [])
        self.assertEqual(self.editor.outlines[view.view_id], [])
        hyperlime.set_outline(view, None)
        self.assertNotIn(view.view_id, self.editor.outlines)

    def test_outline_dropped_with_its_view(self):
        view = sublime.View(self.editor.add_view("x", window=self.wid))
        hyperlime.set_outline(view, [hyperlime.TreeItem("x", "x")])
        view.close()
        self.assertNotIn(view.view_id, self.editor.outlines)


if __name__ == "__main__":
    unittest.main()
