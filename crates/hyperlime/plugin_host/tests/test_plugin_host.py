import os
import sys
import threading
import time
import unittest

from tests.support import HostTestCase, sublime, sublime_plugin

Region = sublime.Region


class NamingTests(unittest.TestCase):
    def test_command_names(self):
        n = sublime_plugin._command_name
        self.assertEqual(n("ExampleCommand"), "example")
        self.assertEqual(n("FooBarBazCommand"), "foo_bar_baz")
        self.assertEqual(n("HTMLToTextCommand"), "html_to_text")
        self.assertEqual(n("Plain"), "plain")

        class MyThingCommand(sublime_plugin.TextCommand):
            pass
        self.assertEqual(MyThingCommand.name(), "my_thing")


COMMANDS = '''
import sublime, sublime_plugin

class InsertHelloCommand(sublime_plugin.TextCommand):
    def run(self, edit, text="Hello", at=0):
        n = self.view.insert(edit, at, text)
        self.view.settings().set("last_len", n)

class UpperWordCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        for r in self.view.sel():
            w = self.view.word(r)
            self.view.replace(edit, w, self.view.substr(w).upper())

    def is_enabled(self, only=None):
        return only != "never"

    def is_visible(self):
        return False

    def is_checked(self):
        return True

    def description(self, **kw):
        return "Upper " + str(kw.get("only"))

class ShowMsgCommand(sublime_plugin.WindowCommand):
    def run(self, msg):
        self.window.status_message(msg)

class PingCommand(sublime_plugin.ApplicationCommand):
    def run(self):
        sublime.status_message("pong")

class BoomCommand(sublime_plugin.ApplicationCommand):
    def run(self):
        raise RuntimeError("boom")
'''


class CommandTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.write("Demo/commands.py", COMMANDS)
        self.vid = self.editor.add_view("abc def")

    def test_load_registers_and_pushes(self):
        res = self.load()
        self.assertEqual(res, {"loaded": ["Demo.commands"], "errors": [], "hooks": [], "wants_newer": []})
        self.assertEqual(self.command_names(), {
            "text": ["insert_hello", "upper_word"],
            "window": ["exec", "show_msg"],
            "application": ["boom", "ping"],
            "hooks": []})

    def test_text_command_inserts_and_reads_back(self):
        self.load()
        res = self.editor.run_text_command(self.vid, "insert_hello", {"text": "XY", "at": 3})
        self.assertEqual(res, {"ran": True})
        view = sublime.View(self.vid)
        self.assertEqual(view.substr(Region(0, view.size())), "abcXY def")
        self.assertEqual(view.settings().get("last_len"), 2)
        sent = self.editor.called("view.insert")[0]
        self.assertEqual((sent["point"], sent["text"]), (3, "XY"))

    def test_text_command_uses_selection(self):
        self.load()
        self.editor.api_view_sel_set(self.vid, [[5, 5]])
        self.editor.run_text_command(self.vid, "upper_word")
        self.assertEqual(self.editor.views[self.vid]["text"], "abc DEF")

    def test_edit_token_must_be_live(self):
        view = sublime.View(self.vid)
        with self.assertRaises(ValueError):
            view.insert(sublime.Edit(12345), 0, "x")

    def test_window_and_application_commands(self):
        self.load()
        wid = self.editor.api_app_active_window()
        r = self.host.handle_request("command.run", {
            "kind": "window", "name": "show_msg", "args": {"msg": "m1"}, "window_id": wid,
            "view_id": 0})
        self.assertEqual(r, {"ran": True})
        r = self.host.handle_request("command.run", {
            "kind": "application", "name": "ping", "args": None, "window_id": 0, "view_id": 0})
        self.assertEqual(r, {"ran": True})
        self.assertEqual(self.editor.status, ["m1", "pong"])

    def test_unknown_and_failing_commands(self):
        self.load()
        self.assertEqual(self.host.handle_request("command.run", {
            "kind": "application", "name": "nope", "args": None}), {"ran": False})
        self.assertEqual(self.host.handle_request("command.run", {
            "kind": "application", "name": "boom", "args": None}), {"ran": True})

    def test_query(self):
        self.load()

        def q(what, args=None):
            return self.host.handle_request("command.query", {
                "kind": "text", "name": "upper_word", "args": args, "window_id": 0,
                "view_id": self.vid, "what": what})
        self.assertIs(q("is_enabled"), True)
        self.assertIs(q("is_enabled", {"only": "never"}), False)
        self.assertIs(q("is_visible"), False)
        self.assertIs(q("is_checked"), True)
        self.assertEqual(q("description", {"only": "x"}), "Upper x")
        self.assertIsNone(self.host.handle_request("command.query", {
            "kind": "text", "name": "missing", "args": None, "view_id": self.vid,
            "what": "is_enabled"}))

    def test_unknown_method_is_an_error(self):
        with self.assertRaises(ValueError):
            self.host.handle_request("nope.nothing", {})


LISTENERS = '''
import threading
import sublime, sublime_plugin

LOG = []

class Rec(sublime_plugin.EventListener):
    def on_modified(self, view):
        LOG.append(("sync", "on_modified", view.id(), threading.current_thread().name))
    def on_modified_async(self, view):
        LOG.append(("async", "on_modified", view.id(), threading.current_thread().name))
    def on_post_text_command(self, view, name, args):
        LOG.append(("sync", "post_text", name, args))
    def on_new_window(self, window):
        LOG.append(("sync", "new_window", window.id()))
    def on_close(self, view):
        LOG.append(("sync", "close", view.id()))
    def on_hover(self, view, point, hover_zone):
        LOG.append(("sync", "hover", view.id(), point, hover_zone))
    def on_query_context(self, view, key, operator, operand, match_all):
        if key == "hl_a":
            return operand == 1
        return None
    def on_text_command(self, view, name, args):
        if name == "old":
            return ("new", {"x": 1})
        if name == "str":
            return "just_name"
        return None
    def on_window_command(self, window, name, args):
        if name == "wold":
            return ("wnew", None)

class Second(sublime_plugin.EventListener):
    def on_query_context(self, view, key, operator, operand, match_all):
        if key == "hl_a":
            return True      # must lose against the first listener
        if key == "hl_b":
            return False
        return None

class PerView(sublime_plugin.ViewEventListener):
    created = []
    @classmethod
    def is_applicable(cls, settings):
        return settings.get("syntax_ok") is True
    def __init__(self, view):
        super().__init__(view)
        PerView.created.append(view.id())
    def on_modified(self):
        LOG.append(("sync", "pv_modified", self.view.id()))
    def on_modified_async(self):
        LOG.append(("async", "pv_modified", self.view.id()))
    def on_query_context(self, key, operator, operand, match_all):
        if key == "hl_c":
            return True
'''


class EventTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.write("Ev/listeners.py", LISTENERS)
        self.v1 = self.editor.add_view("one")
        self.editor.views[self.v1]["settings"]["syntax_ok"] = True
        self.v2 = self.editor.add_view("two")
        self.load()
        self.mod = __import__("Ev.listeners", fromlist=["LOG"])

    def wait_log(self, entry, timeout=5):
        end = time.time() + timeout
        while time.time() < end:
            if entry in self.mod.LOG or any(e[:3] == entry[:3] for e in self.mod.LOG
                                            if len(entry) == 3 and e[:3] == entry):
                return
            time.sleep(0.01)
        self.fail("%r not logged: %r" % (entry, self.mod.LOG))

    def test_sync_and_async_dispatch(self):
        self.host.handle_notification("event", {"name": "on_modified", "view_id": self.v1})
        kinds = [(e[0], e[1]) for e in self.mod.LOG]
        self.assertIn(("sync", "on_modified"), kinds)
        self.assertIn(("sync", "pv_modified"), kinds)  # applicable view
        deadline = time.time() + 5
        while time.time() < deadline and len([e for e in self.mod.LOG if e[0] == "async"]) < 2:
            time.sleep(0.01)
        asyncs = [e for e in self.mod.LOG if e[0] == "async"]
        self.assertEqual(sorted(e[1] for e in asyncs), ["on_modified", "pv_modified"])
        thread_names = [e[3] for e in asyncs if len(e) > 3]
        self.assertEqual(thread_names, ["hl-async"])

    def test_view_listener_applicability_and_cleanup(self):
        self.host.handle_notification("event", {"name": "on_modified", "view_id": self.v2})
        self.assertNotIn(("sync", "pv_modified", self.v2), self.mod.LOG)
        self.assertEqual(self.mod.PerView.created, [self.v1])  # created once, at load
        self.host.handle_notification("event", {"name": "on_close", "view_id": self.v1})
        self.assertNotIn(self.v1, sublime_plugin._view_listeners)

    def test_other_events(self):
        self.host.handle_notification("event", {
            "name": "on_post_text_command", "view_id": self.v1, "command": "foo", "args": {"a": 1}})
        self.host.handle_notification("event", {"name": "on_new_window", "window_id": 5})
        self.assertIn(("sync", "post_text", "foo", {"a": 1}), self.mod.LOG)
        self.assertIn(("sync", "new_window", 5), self.mod.LOG)

    def test_on_hover(self):
        self.host.handle_notification("event", {
            "name": "on_hover", "view_id": self.v1, "point": 3, "hover_zone": 1})
        self.assertIn(("sync", "hover", self.v1, 3, 1), self.mod.LOG)

    def test_query_context(self):
        def q(key, operand=True, view=None):
            return self.host.handle_request("event.query_context", {
                "view_id": view or self.v2, "key": key, "operator": sublime.OP_EQUAL,
                "operand": operand, "match_all": False})
        self.assertIsNone(q("unknown_key"))
        self.assertIs(q("hl_a", 1), True)
        self.assertIs(q("hl_a", 2), False)      # first listener answers, the second is ignored
        self.assertIs(q("hl_b"), False)
        self.assertIsNone(q("hl_c", view=self.v2))
        self.assertIs(q("hl_c", view=self.v1), True)  # view listener

    def test_on_text_command_rewrite(self):
        def r(name, args=None):
            return self.host.handle_request("event.on_text_command", {
                "view_id": self.v1, "name": name, "args": args})
        self.assertEqual(r("old"), ["new", {"x": 1}])
        self.assertEqual(r("str"), ["just_name", None])
        self.assertIsNone(r("other"))
        self.assertEqual(self.host.handle_request("event.on_window_command", {
            "window_id": 1, "name": "wold", "args": None}), ["wnew", None])
        self.assertIsNone(self.host.handle_request("event.on_window_command", {
            "window_id": 1, "name": "else", "args": None}))


COMPLETIONS = '''
import sublime, sublime_plugin

LISTS = []

class First(sublime_plugin.EventListener):
    def on_query_completions(self, view, prefix, locations):
        if prefix == "none":
            return None
        if prefix == "boom":
            raise ValueError("boom")
        if prefix == "late":
            c = sublime.CompletionList()
            LISTS.append(c)
            return c
        return (["plain", ["pair\\tAnno", "pair($1)"],
                 sublime.CompletionItem.command_completion("cmd", "insert", {"characters": "x"}),
                 sublime.CompletionItem("kp", completion="!", kind=sublime.KIND_FUNCTION,
                                        flags=sublime.COMPLETION_FLAG_KEEP_PREFIX),
                 42],
                sublime.INHIBIT_WORD_COMPLETIONS)

class Second(sublime_plugin.ViewEventListener):
    def on_query_completions(self, prefix, locations):
        if prefix in ("none", "boom", "late"):
            return None
        return sublime.CompletionList(["v%d" % locations[0]], sublime.INHIBIT_REORDER)
'''


class CompletionTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.write("Comp/comp.py", COMPLETIONS)
        self.v = self.editor.add_view("text")
        self.load()
        self.mod = __import__("Comp.comp", fromlist=["LISTS"])

    def q(self, prefix, qid=7):
        return self.host.handle_request("event.query_completions", {
            "view_id": self.v, "prefix": prefix, "locations": [3], "query_id": qid})

    def test_hook_is_reported(self):
        self.assertIn("on_query_completions", sublime_plugin.listener_hooks())

    def test_view_event_listener_hooks_are_reported(self):
        # LSP's hover, completions and context keys live in a
        # ViewEventListener; the editor only asks for hooks it was told of.
        self.write("VL/vl.py", """
            import sublime_plugin

            class Hover(sublime_plugin.ViewEventListener):
                def on_hover(self, point, hover_zone):
                    pass

                def on_query_completions_async(self, prefix, locations):
                    return None
            """)
        res = self.load()
        self.assertEqual(res["errors"], [])
        hooks = sublime_plugin.listener_hooks()
        self.assertIn("on_hover", hooks)
        self.assertIn("on_query_completions", hooks)
        self.assertEqual(res["hooks"], hooks)

    def test_items_and_flags(self):
        r = self.q("p")
        self.assertEqual(r["pending"], 0)
        self.assertEqual(r["flags"], sublime.INHIBIT_WORD_COMPLETIONS | sublime.INHIBIT_REORDER)
        items = r["items"]
        self.assertEqual([i["trigger"] for i in items], ["plain", "pair", "cmd", "kp", "v3"])
        self.assertEqual(items[0]["format"], sublime.COMPLETION_FORMAT_TEXT)
        self.assertEqual(items[0]["completion"], "plain")
        self.assertEqual(items[1]["annotation"], "Anno")
        self.assertEqual(items[1]["completion"], "pair($1)")
        self.assertEqual(items[1]["format"], sublime.COMPLETION_FORMAT_SNIPPET)
        self.assertEqual(items[2]["format"], sublime.COMPLETION_FORMAT_COMMAND)
        self.assertEqual(items[2]["completion"], 'insert {"characters": "x"}')
        self.assertEqual(items[3]["kind"], [sublime.KIND_ID_FUNCTION, "f", "Function"])
        self.assertEqual(items[3]["flags"], sublime.COMPLETION_FLAG_KEEP_PREFIX)

    def test_nobody_answers(self):
        self.assertIsNone(self.q("none"))
        self.assertIsNone(self.q("boom"))  # the error is logged, not raised

    def test_late_list_sends_an_update(self):
        r = self.q("late", qid=11)
        self.assertEqual(r, {"items": [], "flags": 0, "pending": 1})
        self.mod.LISTS[-1].set_completions(["later"], sublime.INHIBIT_EXPLICIT_COMPLETIONS)
        ups = [p for m, p in self.editor.notifications if m == "completions.update"]
        self.assertEqual(len(ups), 1)
        self.assertEqual(ups[0]["query_id"], 11)
        self.assertEqual(ups[0]["flags"], sublime.INHIBIT_EXPLICIT_COMPLETIONS)
        self.assertEqual([i["trigger"] for i in ups[0]["items"]], ["later"])
        # A second set_completions is not sent again.
        self.mod.LISTS[-1].set_completions(["again"])
        ups = [p for m, p in self.editor.notifications if m == "completions.update"]
        self.assertEqual(len(ups), 1)


class DisabledCommandTests(HostTestCase):
    SRC = """
import sublime_plugin

class GateCommand(sublime_plugin.ApplicationCommand):
    ran = 0
    def is_enabled(self, allow=False):
        return allow
    def run(self, allow=False):
        GateCommand.ran += 1
"""

    def test_a_command_that_is_not_enabled_does_not_run(self):
        self.write("Gate/gate.py", self.SRC)
        self.load()
        import sublime_plugin
        res = sublime_plugin.run_command("application", "gate", {})
        self.assertEqual(res, {"ran": False, "disabled": True})
        res = sublime_plugin.run_command("application", "gate", {"allow": True})
        self.assertEqual(res, {"ran": True})
        mod = sys.modules["Gate.gate"]
        self.assertEqual(mod.GateCommand.ran, 1)


class LoadingTests(HostTestCase):
    def test_ignored_packages_and_reconcile(self):
        self.write("Pkg/plugin.py", """
            import sublime_plugin
            class PkgThingCommand(sublime_plugin.ApplicationCommand):
                def run(self):
                    pass
        """)
        prefs = sublime.load_settings("Preferences.sublime-settings")
        prefs.set("ignored_packages", ["Pkg"])
        res = self.load()
        self.assertEqual(res["loaded"], [])
        self.assertNotIn("pkg_thing", sublime_plugin.command_names()["application"])
        # Package Control un-ignores a package after installing it.
        prefs.set("ignored_packages", [])
        deadline = time.time() + 5
        while "pkg_thing" not in sublime_plugin.command_names()["application"]:
            self.assertLess(time.time(), deadline, "package was not loaded")
            time.sleep(0.02)
        self.assertGreaterEqual(getattr(self.editor, "packages_rescans", 0), 1)
        prefs.set("ignored_packages", ["Pkg"])
        deadline = time.time() + 5
        while "pkg_thing" in sublime_plugin.command_names()["application"]:
            self.assertLess(time.time(), deadline, "package was not unloaded")
            time.sleep(0.02)
        self.assertNotIn("Pkg.plugin", sys.modules)

    def test_builtin_default_sort_is_importable(self):
        # Package Control locates the default packages via Default.sort.
        self.write("Pkg/plugin.py", """
            import os
            import Default.sort as m
            ORIGIN = m.__spec__.origin
        """)
        res = self.load()
        self.assertEqual(res["errors"], [])
        self.assertEqual(res["loaded"], ["Pkg.plugin"])
        origin = sys.modules["Pkg.plugin"].ORIGIN
        self.assertTrue(os.path.isdir(os.path.dirname(os.path.dirname(origin))))

    def test_relative_import_and_hooks_order(self):
        self.write("Pkg/helpers.py", "VALUE = 41\n")
        self.write("Pkg/plugin.py", '''
            import sublime, sublime_plugin
            from .helpers import VALUE
            from . import helpers
            SEEN = {}

            def plugin_loaded():
                SEEN["loaded"] = True
                SEEN["value"] = VALUE + 1

            def plugin_unloaded():
                SEEN["unloaded"] = True

            class ValueCommand(sublime_plugin.ApplicationCommand):
                def run(self):
                    sublime.status_message(str(helpers.VALUE))
        ''')
        self.write("Pkg/sub/__init__.py", "")
        self.write("Pkg/sub/deep.py", "X = 1\n")
        res = self.load()
        # helpers.py is a top-level file, so it is loaded as a plugin too
        self.assertEqual(res["loaded"], ["Pkg.helpers", "Pkg.plugin"])
        self.assertEqual(res["errors"], [])
        import sys
        mod = sys.modules["Pkg.plugin"]
        self.assertEqual(mod.SEEN, {"loaded": True, "value": 42})
        self.host.handle_request("command.run", {"kind": "application", "name": "value",
                                                 "args": None})
        self.assertEqual(self.editor.status, ["41"])
        self.host.handle_request("host.shutdown", {})
        self.assertTrue(mod.SEEN.get("unloaded"))
        self.assertTrue(self.host.exit_requested)

    def test_commands_pushed_before_plugin_loaded(self):
        self.write("Pkg/p.py", '''
            import sublime_plugin
            SNAP = []
            def plugin_loaded():
                import _hl_ipc
                SNAP.append(list(_hl_ipc.get_backend().notifications))
            class AaaCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
        ''')
        self.load()
        import sys
        snap = sys.modules["Pkg.p"].SNAP[0]
        self.assertEqual(snap[0][0], "commands.changed")
        self.assertEqual(snap[0][1]["application"], ["aaa"])

    def test_import_errors_are_reported_and_skipped(self):
        self.write("Bad/broken.py", "import does_not_exist_zzz\n")
        self.write("Bad/syntax.py", "def (:\n")
        self.write("Good/ok.py", '''
            import sublime_plugin
            class FineCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
        ''')
        res = self.load()
        self.assertEqual(res["loaded"], ["Good.ok"])
        self.assertEqual(len(res["errors"]), 2)
        self.assertTrue(any("Bad.broken" in e and "does_not_exist_zzz" in e for e in res["errors"]))
        self.assertTrue(any("Bad.syntax" in e for e in res["errors"]))
        self.assertEqual(self.command_names()["application"], ["fine"])

    def test_imported_commands_are_registered_in_importing_module(self):
        self.write("Pkg/impl.py", '''
            import sublime_plugin
            class ImplCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
        ''')
        self.write("Pkg/main.py", "from .impl import *\n")
        self.load()
        self.assertEqual(self.command_names()["application"], ["impl"])

    def test_reload_single_file(self):
        path = self.write("Rl/p.py", '''
            import sublime_plugin
            LOG = []
            def plugin_unloaded(): print("bye-old")
            class OneCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
            class KeepCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
        ''')
        self.write("Rl/other.py", '''
            import sublime_plugin
            class OtherCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
        ''')
        self.load()
        self.assertEqual(self.command_names()["application"], ["keep", "one", "other"])
        self.write("Rl/p.py", '''
            import sublime_plugin
            class TwoCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
            class KeepCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
        ''')
        res = self.host.handle_request("plugins.reload", {"path": path})
        self.assertEqual(res, {"loaded": ["Rl.p"], "errors": [], "hooks": [], "wants_newer": []})
        self.assertEqual(self.command_names()["application"], ["keep", "other", "two"])

    def test_reload_with_error_unregisters(self):
        path = self.write("Rl/p.py", '''
            import sublime_plugin
            class OneCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
        ''')
        self.load()
        self.write("Rl/p.py", "raise RuntimeError('nope')\n")
        res = self.host.handle_request("plugins.reload", {"path": path})
        self.assertEqual(res["loaded"], [])
        self.assertEqual(len(res["errors"]), 1)
        self.assertEqual(self.command_names()["application"], [])

    def test_reload_deleted_file_and_nested_file(self):
        p = self.write("Rl/p.py", '''
            import sublime_plugin
            from .lib import util
            class UseCommand(sublime_plugin.ApplicationCommand):
                def run(self): pass
        ''')
        self.write("Rl/lib/__init__.py", "")
        util = self.write("Rl/lib/util.py", "N = 1\n")
        self.load()
        import sys
        self.assertEqual(sys.modules["Rl.lib.util"].N, 1)
        self.write("Rl/lib/util.py", "N = 2\n")
        res = self.host.handle_request("plugins.reload", {"path": util})
        self.assertEqual(res["errors"], [])
        self.assertEqual(sys.modules["Rl.lib.util"].N, 2)
        self.assertEqual(self.command_names()["application"], ["use"])
        os.remove(p)
        res = self.host.handle_request("plugins.reload", {"path": p})
        self.assertEqual(res, {"loaded": [], "errors": [], "hooks": [], "wants_newer": []})
        self.assertEqual(self.command_names()["application"], [])

    def test_reload_outside_packages(self):
        res = self.host.handle_request("plugins.reload", {"path": "/etc/passwd"})
        self.assertEqual(res["loaded"], [])
        self.assertTrue(res["errors"])


class CallbackTests(HostTestCase):
    def test_quick_panel_select(self):
        win = sublime.Window(self.editor.api_app_active_window())
        picked = []
        highlighted = []
        win.show_quick_panel(["a", ["b", "detail"], sublime.QuickPanelItem("c", "d")],
                             picked.append, selected_index=1, on_highlight=highlighted.append,
                             placeholder="pick")
        qp = self.editor.quick_panels[0]
        self.assertEqual(qp["items"][0], "a")
        self.assertEqual(qp["items"][1], ["b", "detail"])
        self.assertEqual(qp["items"][2]["trigger"], "c")
        self.assertEqual((qp["selected_index"], qp["placeholder"]), (1, "pick"))
        self.host.handle_notification("callback", {"token": qp["highlight_token"], "args": [2]})
        self.host.handle_notification("callback", {"token": qp["token"], "args": [2]})
        self.assertEqual((highlighted, picked), ([2], [2]))
        # tokens are dropped after the terminal call
        self.host.handle_notification("callback", {"token": qp["token"], "args": [0]})
        self.host.handle_notification("callback", {"token": qp["highlight_token"], "args": [0]})
        self.assertEqual((highlighted, picked), ([2], [2]))

    def test_quick_panel_cancel(self):
        win = sublime.Window(self.editor.api_app_active_window())
        picked = []
        win.show_quick_panel(["a"], picked.append)
        self.host.handle_notification("callback", {
            "token": self.editor.quick_panels[0]["token"], "args": [-1]})
        self.assertEqual(picked, [-1])

    def test_input_panel(self):
        win = sublime.Window(self.editor.api_app_active_window())
        done, change, cancel = [], [], []
        self.assertIsNone(win.show_input_panel("Name:", "x", done.append, change.append,
                                               lambda: cancel.append(1)))
        ip = self.editor.input_panels[0]
        self.host.handle_notification("callback", {"token": ip["change_token"], "args": ["xy"]})
        self.host.handle_notification("callback", {"token": ip["done_token"], "args": ["xyz"]})
        self.host.handle_notification("callback", {"token": ip["cancel_token"], "args": []})
        self.assertEqual((done, change, cancel), (["xyz"], ["xy"], []))

    def test_popup_navigate_and_hide(self):
        view = sublime.View(self.editor.add_view("pop"))
        nav, hid = [], []
        self.assertFalse(view.is_popup_visible())
        view.show_popup("<b>Hi</b>", sublime.HIDE_ON_CHARACTER_EVENT,
                        on_navigate=nav.append, on_hide=lambda: hid.append(1))
        self.assertTrue(view.is_popup_visible())
        pop = self.editor.popups[0]
        self.assertEqual(pop["content"], "<b>Hi</b>")
        self.assertEqual(pop["flags"], sublime.HIDE_ON_CHARACTER_EVENT)
        self.assertEqual((pop["location"], pop["max_width"], pop["max_height"]), (-1, 320, 240))
        self.host.handle_notification("callback",
                                      {"token": pop["navigate_token"], "args": ["subl:go"]})
        self.assertEqual(nav, ["subl:go"])
        # navigate is non-terminal, so the token still fires
        self.host.handle_notification("callback",
                                      {"token": pop["navigate_token"], "args": ["again"]})
        self.assertEqual(nav, ["subl:go", "again"])
        self.host.handle_notification("callback", {"token": pop["hide_token"], "args": []})
        self.assertEqual(hid, [1])
        # the terminal hide token dropped the whole group
        self.host.handle_notification("callback",
                                      {"token": pop["navigate_token"], "args": ["x"]})
        self.assertEqual(nav, ["subl:go", "again"])
        view.update_popup("<i>new</i>")
        self.assertEqual(self.editor.popups[0]["content"], "<i>new</i>")
        view.hide_popup()
        self.assertFalse(view.is_popup_visible())
        view.update_popup("<i>gone</i>")   # no visible popup: must not crash
        self.assertFalse(view.is_popup_visible())


class TimerTests(HostTestCase):
    def test_set_timeout_runs_on_main_thread(self):
        box = []
        done = threading.Event()

        def cb():
            box.append(threading.current_thread().name)
            done.set()
        start = time.monotonic()
        sublime.set_timeout(cb, 50)
        self.assertTrue(done.wait(5))
        self.assertEqual(box, ["hl-main"])
        self.assertGreaterEqual(time.monotonic() - start, 0.04)

    def test_set_timeout_async_and_order(self):
        order = []
        done = threading.Event()
        sublime.set_timeout_async(lambda: (order.append("late"), done.set()), 80)
        sublime.set_timeout_async(lambda: order.append("early"), 10)
        self.assertTrue(done.wait(5))
        self.assertEqual(order, ["early", "late"])

    def test_main_thread_call_serves_requests_while_waiting(self):
        """A main-thread API call keeps serving incoming editor requests."""
        from _hl_ipc import Channel
        import io

        served = []

        class Handler(object):
            exit_requested = False

            def handle_request(self, method, params):
                served.append(method)
                return {"echo": params}

            def handle_notification(self, method, params):
                served.append(method)

        class Pipe(object):
            """Line-buffered in-memory pipe usable as rfile and wfile."""
            def __init__(self):
                self.q = __import__("queue").Queue()

            def write(self, s):
                self.q.put(s)

            def flush(self):
                pass

            def __iter__(self):
                while True:
                    s = self.q.get()
                    if s is None:
                        return
                    yield s

        to_host, from_host = Pipe(), Pipe()
        ch = Channel(to_host, from_host, self.dispatcher, Handler())
        ch.start_reader()
        import json

        def editor_side():
            # wait for host's request, send a nested request first, then answer
            msg = json.loads(next(iter(from_host)))
            to_host.write(json.dumps({"id": 77, "method": "ping", "params": {"a": 1}}) + "\n")
            nested = json.loads(next(iter(from_host)))
            assert nested == {"id": 77, "result": {"echo": {"a": 1}}}, nested
            to_host.write(json.dumps({"id": msg["id"], "result": "done"}) + "\n")
        t = threading.Thread(target=editor_side)
        t.start()
        result = self.on_main(lambda: ch.call("app.thing", {"x": 1}))
        t.join(5)
        self.assertEqual(result, "done")
        self.assertEqual(served, ["ping"])
        to_host.write(None)


if __name__ == "__main__":
    unittest.main()


QUERY_LIST = '''
import sublime_plugin

class OnlyWhenFlag(sublime_plugin.TextCommand):
    def run(self, edit):
        pass
    def is_enabled(self):
        return self.view.settings().get("flag") is True
    def is_visible(self):
        return True
    def is_checked(self):
        return False
    def description(self):
        return "Only when the flag is set"
'''


class QueryListTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.write("Q/q.py", QUERY_LIST)
        self.vid = self.editor.add_view("x")
        self.load()

    def test_what_list_is_answered_as_an_object(self):
        r = self.host.handle_request("command.query", {
            "kind": "text", "name": "only_when_flag", "args": None, "window_id": 0,
            "view_id": self.vid, "what": ["is_enabled", "is_visible", "is_checked",
                                          "description"]})
        self.assertEqual(r, {"is_enabled": False, "is_visible": True, "is_checked": False,
                             "description": "Only when the flag is set"})
        self.editor.views[self.vid]["settings"]["flag"] = True
        r = self.host.handle_request("command.query", {
            "kind": "text", "name": "only_when_flag", "args": None, "window_id": 0,
            "view_id": self.vid, "what": ["is_enabled"]})
        self.assertEqual(r, {"is_enabled": True})


HOOKS = '''
import sublime_plugin

LOG = []

class Hooks(sublime_plugin.EventListener):
    def on_text_command(self, view, name, args):
        return None
    def on_window_command(self, window, name, args):
        return None
    def on_post_text_command(self, view, name, args):
        LOG.append(("post", name))
    def on_pre_save_async(self, view):
        LOG.append(("pre_save_async", view.id()))
'''


class HooksReportTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.write("H/hooks.py", HOOKS)

    def test_load_result_and_commands_changed_report_hooks(self):
        res = self.load()
        self.assertEqual(res["hooks"], ["on_post_text_command", "on_pre_save",
                                        "on_text_command", "on_window_command"])
        notes = [p for m, p in self.editor.notifications if m == "commands.changed"]
        self.assertEqual(notes[-1]["hooks"], res["hooks"])

    def test_no_listeners_means_no_hooks(self):
        os.remove(os.path.join(self.packages, "H", "hooks.py"))
        self.write("H/empty.py", "X = 1\n")
        res = self.load()
        self.assertEqual(res["hooks"], [])


PRE_SAVE = '''
import sublime, sublime_plugin

LOG = []

class FmtCommand(sublime_plugin.TextCommand):
    def run(self, edit):
        LOG.append("fmt")
        self.view.replace(edit, sublime.Region(0, self.view.size()), "formatted")

class Saver(sublime_plugin.EventListener):
    def on_pre_save(self, view):
        LOG.append("sync")
        view.run_command("fmt")          # plugin command: runs with the pre-save token
        view.run_command("native_thing") # unknown: forwarded to the editor
    def on_pre_save_async(self, view):
        LOG.append("async")
        view.settings().set("async_ran", True)
'''


class PreSaveTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.write("PS/ps.py", PRE_SAVE)
        self.vid = self.editor.add_view("raw text")
        self.load()
        self.mod = __import__("PS.ps", fromlist=["LOG"])

    def test_pre_save_waits_for_sync_and_async_and_edits(self):
        # the fake editor must accept the token for view.replace
        self.editor.live_tokens.add(99)
        try:
            r = self.host.handle_request("event.on_pre_save", {
                "view_id": self.vid, "edit_token": 99})
        finally:
            self.editor.live_tokens.discard(99)
        self.assertEqual(r, {})
        # both handlers ran before the answer
        self.assertEqual(self.mod.LOG, ["sync", "fmt", "async"])
        view = sublime.View(self.vid)
        self.assertEqual(view.substr(sublime.Region(0, view.size())), "formatted")
        self.assertIs(view.settings().get("async_ran"), True)
        # view.run_command of an unknown command was forwarded to the editor
        sent = [p for m, p in self.editor.calls if m == "view.run_command"]
        self.assertEqual([p["name"] for p in sent], ["native_thing"])
        # the pre-save edit state is cleared afterwards
        self.assertIsNone(sublime._pre_save_edit)

    def test_pre_save_without_token_and_no_view(self):
        self.assertEqual(self.host.handle_request("event.on_pre_save", {"view_id": 0}), {})
        r = self.host.handle_request("event.on_pre_save", {"view_id": self.vid})
        self.assertEqual(r, {})
        self.assertIn("sync", self.mod.LOG)


import zipfile  # noqa: E402

ZIPPED = '''
import sublime, sublime_plugin

class ZippedCommand(sublime_plugin.ApplicationCommand):
    def run(self):
        sublime.status_message("from zip")
'''

ZIPPED_LOOSE_WINS = '''
import sublime, sublime_plugin

class LooseCommand(sublime_plugin.ApplicationCommand):
    def run(self):
        sublime.status_message("from loose")
'''


class ZipPackageTests(HostTestCase):
    def make_zip(self, name, files):
        path = os.path.join(self.installed, name + ".sublime-package")
        with zipfile.ZipFile(path, "w") as z:
            for rel, src in files.items():
                z.writestr(rel, src)
        return path

    def test_plugin_loads_from_sublime_package_zip(self):
        self.make_zip("Zipped", {
            "zipped.py": ZIPPED,
            "helpers.py": "VALUE = 7\n",
            ".python-version": "3.8\n",
            "sub/dir.py": "X = 1\n",  # not top-level: not a plugin file
        })
        res = self.load()
        self.assertEqual(res["loaded"], ["Zipped.helpers", "Zipped.zipped"])
        self.assertEqual(res["errors"], [])
        self.assertEqual(self.command_names()["application"], ["zipped"])
        self.host.handle_request("command.run", {"kind": "application", "name": "zipped",
                                                 "args": None})
        self.assertEqual(self.editor.status, ["from zip"])
        # the package imported from the zip
        import sys
        self.assertEqual(sys.modules["Zipped.helpers"].VALUE, 7)
        self.assertTrue(sys.modules["Zipped"].__path__[0].endswith("Zipped.sublime-package"))

    def test_a_package_loads_after_the_one_its_name_extends(self):
        # As file names, "LSP-x.sublime-package" sorts before
        # "LSP.sublime-package"; LSP-x imports LSP, though.
        self.make_zip("Base", {"plugin.py": ZIPPED})
        self.make_zip("Base-helper", {"boot.py": "from Base.plugin import *\n"})
        self.write("Base-loose/boot.py", "from Base.plugin import *\n")
        res = self.load()
        self.assertEqual(res["errors"], [])
        self.assertEqual(res["loaded"],
                         ["Base.plugin", "Base-helper.boot", "Base-loose.boot"])

    def test_loose_package_overrides_zip_files(self):
        self.make_zip("Both", {"plugin.py": ZIPPED})
        self.write("Both/plugin.py", ZIPPED_LOOSE_WINS)
        res = self.load()
        self.assertEqual(res["loaded"], ["Both.plugin"])
        # the loose file won: the zip's command is not registered
        self.assertEqual(self.command_names()["application"], ["loose"])
        self.host.handle_request("command.run", {"kind": "application", "name": "loose",
                                                 "args": None})
        self.assertEqual(self.editor.status, ["from loose"])

    def test_loose_and_zip_files_merge(self):
        self.make_zip("Mixed", {"zipped.py": ZIPPED})
        self.write("Mixed/loose.py", ZIPPED_LOOSE_WINS.replace("Loose", "Loose"))
        res = self.load()
        self.assertEqual(sorted(res["loaded"]), ["Mixed.loose", "Mixed.zipped"])
        self.assertEqual(self.command_names()["application"], ["loose", "zipped"])

    def test_broken_zip_is_skipped(self):
        path = os.path.join(self.installed, "Broken.sublime-package")
        with open(path, "wb") as fh:
            fh.write(b"not a zip")
        self.write("Good/ok.py", ZIPPED_LOOSE_WINS)
        res = self.load()
        self.assertEqual(res["loaded"], ["Good.ok"])
        self.assertEqual(self.command_names()["application"], ["loose"])


INPUT_CHAIN = '''
import sublime, sublime_plugin

CONFIRMED = []

class PickCommand(sublime_plugin.WindowCommand):
    def input(self, args):
        return StageListInputHandler()

    def input_description(self):
        return "Pick a stage"

    def run(self, stage=None, note_text=None):
        sublime.set_clipboard("ran:%s:%s" % (stage, note_text))


class NoInputCommand(sublime_plugin.WindowCommand):
    def run(self):
        pass


class StageListInputHandler(sublime_plugin.ListInputHandler):
    def placeholder(self):
        return "Stage"

    def list_items(self):
        return [("One", 1),
                sublime.ListInputItem("Two", 2, details="the second", annotation="b"),
                sublime.QuickPanelItem("Three", "detail line", "c", sublime.KIND_TYPE),
                (["Row", "second line"], "row"),
                "plain"]

    def preview(self, item):
        return "you chose %r" % (item,)

    def validate(self, item):
        return item != 2

    def confirm(self, item):
        CONFIRMED.append(("stage", item))

    def next_input(self, args):
        if args.get("stage") == 9:
            return None
        return NoteTextInputHandler()


class NoteTextInputHandler(sublime_plugin.TextInputHandler):
    def placeholder(self):
        return "Note"

    def initial_text(self):
        return "hi"

    def initial_selection(self):
        return [(0, 2)]

    def description(self, text):
        return "Note: " + str(text)

    def preview(self, text):
        return sublime.Html("<b>%d</b> chars &amp; more" % len(text))

    def validate(self, text):
        return len(text) > 0

    def next_input(self, args):
        if args.get("note_text") == "back":
            return sublime_plugin.BackInputHandler()
        return None
'''


class InputHandlerTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.write("Chain/chain.py", INPUT_CHAIN)
        self.wid = self.editor.api_app_active_window()
        self.load()

    def query_input(self, name="pick", args=None):
        return self.host.handle_request("command.query", {
            "kind": "window", "name": name, "args": args, "window_id": self.wid,
            "view_id": 0, "what": "input"})

    def call(self, hid, method, arg=None):
        params = {"id": hid, "method": method}
        if arg is not None:
            params["arg"] = arg
        return self.host.handle_request("input.call", params)

    def test_query_input_returns_a_descriptor(self):
        desc = self.query_input()
        self.assertEqual(desc["name"], "stage_list")
        self.assertEqual(desc["type"], "list")
        self.assertEqual(desc["placeholder"], "Stage")
        self.assertEqual(desc["command_description"], "Pick a stage")
        self.assertIsInstance(desc["id"], int)
        # a command without input() answers None
        self.assertIsNone(self.query_input("no_input"))
        # ... also inside a what-list
        r = self.host.handle_request("command.query", {
            "kind": "window", "name": "pick", "args": None, "window_id": self.wid,
            "view_id": 0, "what": ["is_enabled", "input"]})
        self.assertEqual(r["is_enabled"], True)
        self.assertEqual(r["input"]["type"], "list")

    def test_list_items_normalisation(self):
        desc = self.query_input()
        r = self.call(desc["id"], "list_items")
        self.assertEqual(r["selected_index"], -1)
        items = r["items"]
        self.assertEqual([i["trigger"] for i in items],
                         ["One", "Two", "Three", "Row", "plain"])
        self.assertEqual(items[0]["value"], 1)
        self.assertEqual(items[1]["details"], ["the second"])
        self.assertEqual(items[1]["annotation"], "b")
        self.assertEqual(items[2]["value"], "Three")
        self.assertEqual(items[2]["kind"][1:], ["t", "Type"])  # KIND_TYPE letter/name
        self.assertEqual(items[3]["details"], ["second line"])
        self.assertEqual(items[3]["value"], "row")
        self.assertEqual(items[4]["value"], "plain")

    def test_list_items_tuple_form_selects_an_index(self):
        self.write("Chain/tup.py", '''
import sublime_plugin

class TupCommand(sublime_plugin.WindowCommand):
    def input(self, args):
        return TupListInputHandler()

class TupListInputHandler(sublime_plugin.ListInputHandler):
    def list_items(self):
        return (["a", "b"], 1)
''')
        self.load()
        desc = self.query_input("tup")
        r = self.call(desc["id"], "list_items")
        self.assertEqual(r, {"items": [
            {"trigger": "a", "details": [], "annotation": "", "kind": None, "value": "a"},
            {"trigger": "b", "details": [], "annotation": "", "kind": None, "value": "b"}],
            "selected_index": 1})

    def test_preview_validate_confirm_next_chain(self):
        desc = self.query_input()
        hid = desc["id"]
        self.assertEqual(self.call(hid, "preview", 1), "you chose 1")
        self.assertIs(self.call(hid, "validate", 2), False)
        self.assertIs(self.call(hid, "validate", 1), True)
        self.assertIsNone(self.call(hid, "confirm", 1))
        # confirm merged the value into the args next_input sees
        nxt = self.call(hid, "next", 1)
        self.assertEqual(nxt["name"], "note_text")
        self.assertEqual(nxt["type"], "text")
        self.assertEqual(nxt["initial_text"], "hi")
        self.assertEqual(nxt["initial_selection"], [[0, 2]])
        nid = nxt["id"]
        # Html preview is stripped to plain text
        self.assertEqual(self.call(nid, "preview", "ab"), "2 chars & more")
        self.assertEqual(self.call(nid, "description", "ab"), "Note: ab")
        self.assertIsNone(self.call(nid, "confirm", "yo"))
        self.assertIsNone(self.call(nid, "next", "yo"))  # chain over
        import sys
        chain_mod = sys.modules["Chain.chain"]
        self.assertEqual(chain_mod.CONFIRMED, [("stage", 1)])
        # the finished handlers can be dropped
        self.assertIsNone(self.call(hid, "drop"))
        with self.assertRaises(ValueError):
            self.call(hid, "preview", 1)

    def test_next_can_return_a_back_handler(self):
        desc = self.query_input()
        hid = desc["id"]
        self.call(hid, "confirm", 1)
        nxt = self.call(hid, "next", 1)
        self.call(nxt["id"], "confirm", "back")
        back = self.call(nxt["id"], "next", "back")
        self.assertEqual(back["type"], "back")
        self.assertIsNone(self.call(back["id"], "drop"))

    def test_cancel_calls_cancel_and_forgets(self):
        desc = self.query_input()
        self.write("Chain/cancel.py", '''
import sublime_plugin

CANCELLED = []

class CancelCommand(sublime_plugin.WindowCommand):
    def input(self, args):
        return CancelListInputHandler()

class CancelListInputHandler(sublime_plugin.ListInputHandler):
    def cancel(self):
        CANCELLED.append(1)
''')
        self.load()
        desc = self.query_input("cancel")
        self.assertIsNone(self.call(desc["id"], "cancel"))
        import sys
        self.assertEqual(sys.modules["Chain.cancel"].CANCELLED, [1])
        with self.assertRaises(ValueError):
            self.call(desc["id"], "cancel")

    def test_unknown_method_and_id_are_errors(self):
        desc = self.query_input()
        with self.assertRaises(ValueError):
            self.call(desc["id"], "frobnicate")
        with self.assertRaises(ValueError):
            self.call(424242, "preview", "x")

    def test_handler_name_default_strips_input_handler(self):
        class MyWidgetInputHandler(sublime_plugin.TextInputHandler):
            pass
        self.assertEqual(MyWidgetInputHandler().name(), "my_widget")
        self.assertEqual(sublime_plugin.BackInputHandler().type(), "back")


class DispatcherTests(unittest.TestCase):
    def test_pump_runs_only_nested_tasks_and_defers_the_rest(self):
        import _hl_ipc
        d = _hl_ipc.Dispatcher()
        order = []
        done = threading.Event()
        d.post_main(lambda: order.append("timer"))
        d.post_main(lambda: order.append("request"), nested=True)
        d.post_main(done.set, nested=True)
        d.pump_until(done)
        self.assertEqual(order, ["request"])
        d.post_main(lambda: order.append("later"))
        d.post_main(_hl_ipc._STOP)
        d.run_main_loop()
        self.assertEqual(order, ["request", "timer", "later"])
