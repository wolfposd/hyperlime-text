"""In-memory fake of the editor side of the plugin protocol (host -> editor
API). One text buffer per view, selections, settings dicts, edit tokens."""

import itertools
import json
import re

WORD = re.compile(r"\w")


class FakeEditor(object):
    def __init__(self):
        self.views = {}
        self.windows = {}
        self.window_settings = {}
        self.file_settings = {}
        self.calls = []
        self.notifications = []
        self.clipboard = ""
        self.status = []
        self.window_commands = []  # Window.run_command calls
        self.dialogs = []        # what the plugins asked the person
        self.dialog_answer = 0   # DIALOG_CANCEL; 1 yes / ok, 2 no
        self.dialog_paths = []   # what a file dialog returns
        self.quick_panels = []
        self.input_panels = []
        self.popups = []
        self.html_sheets = {}
        # (window_id, panel_id) -> plugin side panel state (see api_window_create_side_panel)
        self.side_panels = {}
        self.side_panel_shown = []  # (window_id, panel_id, focus) per side_panel.show
        self.outlines = {}          # view_id -> items (a view without one shows the syntax outline)
        self.image_sheets = {}  # sheet_id -> {"window", "path", "transient"}
        self.output_panels = {}
        self.resources = {}     # "Packages/Name/file" -> text
        self.host = None
        self._ids = itertools.count(100)
        self._tokens = itertools.count(1)
        self._phantom_ids = itertools.count(1)
        self.live_tokens = set()
        self.add_window()

    # -- test helpers ------------------------------------------------------

    def add_window(self):
        wid = next(self._ids)
        self.windows[wid] = {"views": [], "active": 0, "selected": [],
                             "layout": {"cols": [0.0, 1.0], "rows": [0.0, 1.0],
                                        "cells": [[0, 0, 1, 1]]}}
        return wid

    def add_view(self, text="", window=None):
        wid = window or sorted(self.windows)[0]
        vid = self._make_view(text, wid)
        self.windows[wid]["views"].append(vid)
        self.windows[wid]["active"] = vid
        return vid

    def _make_view(self, text, wid):
        """A view that belongs to ``wid`` but is not listed in its tabs (widgets
        such as a chat input)."""
        vid = next(self._ids)
        self.views[vid] = {"text": text, "sel": [[0, 0]], "settings": {}, "window": wid,
                           "regions": {}, "phantoms": {}, "status": {}, "name": None,
                           "scroll": [0.0, 0.0], "folds": [],
                           "scratch": False, "read_only": False, "encoding": "UTF-8",
                           "line_endings": "Unix", "path": None,
                           "syntax": {"path": "Packages/Plain Text/Plain Text.sublime-syntax",
                                      "name": "Plain Text", "scope": "text.plain",
                                      "hidden": False}}
        return vid

    def fire(self, token, *args):
        """Run the host's callback for ``token``, as the editor does when the user
        acts (a ``callback`` notification)."""
        self.host.handle_notification("callback", {"token": token, "args": list(args)})

    def user_close_side_panel(self, window_id, panel_id):
        """The user closes a plugin tab: the tab goes and its close token fires."""
        panel = self.side_panels.pop((window_id, panel_id))
        self.fire(panel["close_token"])

    def run_text_command(self, view_id, name, args=None):
        """Issue command.run to the host like the real editor would."""
        token = next(self._tokens)
        self.live_tokens.add(token)
        try:
            return self.host.handle_request("command.run", {
                "kind": "text", "name": name, "args": args, "window_id": 0,
                "view_id": view_id, "edit_token": token})
        finally:
            self.live_tokens.discard(token)

    def called(self, method):
        return [p for m, p in self.calls if m == method]

    # -- transport -----------------------------------------------------------

    def call(self, method, params):
        self.calls.append((method, params))
        fn = getattr(self, "api_" + method.replace(".", "_"), None)
        if fn is None:
            raise RuntimeError("unsupported method %s" % method)
        return fn(**params)

    def notify(self, method, params):
        self.notifications.append((method, params))

    # -- app ----------------------------------------------------------------------

    def api_app_packages_changed(self):
        self.packages_rescans = getattr(self, "packages_rescans", 0) + 1

    def api_app_windows(self):
        return sorted(self.windows)

    def api_app_active_window(self):
        return sorted(self.windows)[0] if self.windows else 0

    def api_app_message_dialog(self, message):
        self.dialogs.append(("message", message))
        self.status.append(message)

    def api_app_error_message(self, message):
        self.dialogs.append(("error", message))
        self.status.append(message)

    def api_app_ok_cancel_dialog(self, message, ok_title="", title=""):
        self.dialogs.append(("ok_cancel", message, ok_title, title))
        return self.dialog_answer == 1

    def api_app_yes_no_cancel_dialog(self, message, yes_title="", no_title="", title=""):
        self.dialogs.append(("yes_no_cancel", message, yes_title, no_title, title))
        return self.dialog_answer

    def api_app_file_dialog(self, kind, **params):
        self.dialogs.append(("file", kind, params))
        return list(self.dialog_paths)

    def api_app_status_message(self, message):
        self.status.append(message)

    def api_app_get_clipboard(self):
        return self.clipboard

    def api_app_set_clipboard(self, text):
        self.clipboard = text

    def api_app_run_command(self, name, args=None):
        pass

    def api_app_find_resources(self, pattern):
        import fnmatch
        return sorted(p for p in self.resources
                      if fnmatch.fnmatch(p.rsplit("/", 1)[-1], pattern))

    def api_app_load_resource(self, name):
        if name not in self.resources:
            raise RuntimeError("no such resource %s" % name)
        return self.resources[name]

    def api_app_score_selector(self, scope, selector):
        return 1 if selector in scope else 0

    FAKE_SYNTAXES = [
        {"path": "Packages/Plain Text/Plain Text.sublime-syntax", "name": "Plain Text",
         "scope": "text.plain", "hidden": False},
        {"path": "Packages/Python/Python.sublime-syntax", "name": "Python",
         "scope": "source.python", "hidden": False},
        {"path": "Packages/Rust/Rust.sublime-syntax", "name": "Rust",
         "scope": "source.rust", "hidden": False},
    ]

    def api_app_list_syntaxes(self):
        return [dict(s) for s in self.FAKE_SYNTAXES]

    def api_app_find_syntax_by_name(self, name):
        return [dict(s) for s in self.FAKE_SYNTAXES if s["name"] == name]

    def api_app_find_syntax_by_scope(self, scope):
        return [dict(s) for s in self.FAKE_SYNTAXES if s["scope"] == scope]

    FAKE_EXTS = {"Python": "py", "Rust": "rs", "Plain Text": "txt"}

    def _fake_syntax_for(self, path, first_line=""):
        if first_line.startswith("#!") and "python" in first_line:
            return dict(self.FAKE_SYNTAXES[1])
        for s in self.FAKE_SYNTAXES:
            ext = self.FAKE_EXTS[s["name"]]
            if path.endswith("." + ext) or path.endswith(s["name"]):
                return dict(s)
        return dict(self.FAKE_SYNTAXES[0])

    def api_app_find_syntax_for_file(self, path, first_line=""):
        return self._fake_syntax_for(path, first_line)

    def api_app_find_syntax_by_first_line(self, first_line):
        s = self._fake_syntax_for("", first_line)
        return [s] if first_line.startswith("#!") else []

    def api_app_syntax_from_path(self, path):
        return self._fake_syntax_for(path)

    # What app.node_path answers (tests change it).
    node_info = {"bin": None, "npm_cache": "/data/Local/Node/npm-cache",
                 "version": "26.15.1", "installable": True}

    def api_app_node_path(self):
        return dict(self.node_info)

    def api_app_ui_info(self):
        return {"system": "linux", "theme": "", "color_scheme": ""}

    # -- settings -------------------------------------------------------------------

    def _settings(self, target):
        if "view" in target:
            return self.views[target["view"]]["settings"]
        if "window" in target and target.get("template"):
            return self.window_settings.setdefault(("template", target["window"]), {})
        if "window" in target:
            return self.window_settings.setdefault(target["window"], {})
        return self.file_settings.setdefault(target["file"], {})

    def api_settings_get(self, target, key):
        return self._settings(target).get(key)

    def api_settings_has(self, target, key):
        return key in self._settings(target)

    def api_settings_set(self, target, key, value):
        self._settings(target)[key] = value

    def api_settings_erase(self, target, key):
        self._settings(target).pop(key, None)

    def api_settings_to_dict(self, target):
        return dict(self._settings(target))

    def api_settings_save(self, file):
        pass

    # -- window ---------------------------------------------------------------------

    def api_window_views(self, window_id, include_transient=False):
        w = self.windows[window_id]
        return [v for v in w["views"] if include_transient or v != w.get("transient")]

    def api_window_active_view(self, window_id):
        return self.windows[window_id]["active"]

    def api_window_show_quick_panel(self, window_id, **params):
        self.quick_panels.append(params)

    def api_window_show_input_panel(self, window_id, **params):
        self.input_panels.append(params)
        return 0

    def api_window_panels(self, window_id):
        return ["output." + n for n in self.output_panels]

    def api_window_create_output_panel(self, window_id, name, unlisted=False):
        if name not in self.output_panels:
            vid = next(self._ids)
            self.views[vid] = {"text": "", "sel": [[0, 0]], "settings": {}, "window": window_id,
                               "regions": {}, "phantoms": {}, "status": {}, "name": None,
                               "scroll": [0.0, 0.0], "folds": [], "scratch": True,
                               "read_only": False, "encoding": "UTF-8",
                               "line_endings": "Unix", "path": None,
                               "syntax": dict(self.FAKE_SYNTAXES[0])}
            self.output_panels[name] = vid
        return self.output_panels[name]

    def api_window_find_output_panel(self, window_id, name):
        return self.output_panels.get(name, 0)

    def api_window_destroy_output_panel(self, window_id, name):
        vid = self.output_panels.pop(name, None)
        self.views.pop(vid, None)

    def api_window_active_panel(self, window_id):
        return None

    def api_window_status_message(self, window_id, message):
        self.status.append(message)

    def api_window_run_command(self, window_id, name, args=None):
        self.window_commands.append((name, args))

    def api_window_layout(self, window_id):
        return dict(self.windows[window_id]["layout"])

    def api_window_get_layout(self, window_id):
        return dict(self.windows[window_id]["layout"])

    def api_window_set_layout(self, window_id, layout):
        self.windows[window_id]["layout"] = dict(layout)

    def api_window_sheets(self, window_id):
        html = [i for i, h in self.html_sheets.items() if h["window"] == window_id]
        images = self.api_window_image_sheets(window_id)
        return list(self.windows[window_id]["views"]) + html + images

    def api_window_image_sheets(self, window_id):
        return [i for i, h in self.image_sheets.items() if h["window"] == window_id]

    def api_window_open_file(self, window_id, path, flags=0):
        if path.lower().endswith((".png", ".jpg", ".jpeg", ".gif", ".svg")):
            for sid, h in self.image_sheets.items():
                if h["path"] == path:
                    return sid
            sid = next(self._ids)
            self.image_sheets[sid] = {"window": window_id, "path": path,
                                      "transient": bool(flags & 2)}
            self.windows[window_id]["active"] = sid
            return sid
        vid = self.add_view("", window=window_id)
        self.views[vid]["path"] = path
        return vid

    def api_window_selected_sheets_in_group(self, window_id, group):
        w = self.windows[window_id]
        if group != 0:
            return []
        if w["active"] in w["selected"]:
            return [s for s in self.api_window_sheets(window_id) if s in w["selected"]]
        return [w["active"]] if w["active"] else []

    def api_window_promote_sheet(self, window_id, sheet_id):
        if sheet_id in self.image_sheets:
            self.image_sheets[sheet_id]["transient"] = False

    def api_window_sheets_in_group(self, window_id, group):
        return self.api_window_sheets(window_id) if group == 0 else []

    def api_window_views_in_group(self, window_id, group):
        return list(self.windows[window_id]["views"]) if group == 0 else []

    def api_window_set_view_index(self, window_id, view_id, group, index):
        views = self.windows[window_id]["views"]
        if group == 0 and view_id in views:
            views.remove(view_id)
            views.insert(min(index, len(views)), view_id)

    def api_window_get_view_index(self, window_id, view_id):
        ids = self.api_window_sheets(window_id)
        return [0, ids.index(view_id)] if view_id in ids else [-1, -1]

    def api_window_active_group(self, window_id):
        return 0

    def api_window_focus_view(self, window_id, view_id):
        self.windows[window_id]["active"] = view_id
        self.windows[window_id]["selected"] = []

    def api_window_active_sheet_in_group(self, window_id, group):
        return self.windows[window_id]["active"]

    def api_window_html_sheets(self, window_id):
        return [i for i, h in self.html_sheets.items() if h["window"] == window_id]

    def api_window_new_html_sheet(self, window_id, name, contents, flags=0, group=-1):
        sid = next(self._ids)
        self.html_sheets[sid] = {"window": window_id, "name": name, "contents": contents,
                                 "open": True}
        self.windows[window_id]["active"] = sid
        return sid

    # -- side panels (Hyperlime only) ---------------------------------------

    BUILTIN_PANELS = ({"panel_id": "outline", "title": "Outline", "kind": "tree"},)
    SIDE_PANEL_KINDS = ("tree", "html", "chat")

    def _side_panel(self, window_id, panel_id):
        panel = self.side_panels.get((window_id, panel_id))
        if panel is None:
            raise RuntimeError("no side panel %r in window %r" % (panel_id, window_id))
        return panel

    def api_window_side_panels(self, window_id):
        out = [dict(p) for p in self.BUILTIN_PANELS]
        for (wid, pid), p in self.side_panels.items():
            if wid == window_id:
                out.append({"panel_id": pid, "title": p["title"], "kind": p["kind"]})
        return out

    def api_window_create_side_panel(self, window_id, panel_id, title, kind,
                                     select_token=None, navigate_token=None,
                                     submit_token=None, close_token=None,
                                     trigger_token=None, triggers=""):
        if kind not in self.SIDE_PANEL_KINDS:
            raise RuntimeError("unknown side panel kind %r" % (kind,))
        if panel_id == "outline":
            raise RuntimeError("the side panel id 'outline' is reserved")
        tokens = {"select_token": select_token, "navigate_token": navigate_token,
                  "submit_token": submit_token, "close_token": close_token,
                  "trigger_token": trigger_token, "triggers": triggers}
        panel = self.side_panels.get((window_id, panel_id))
        if panel is not None:
            if panel["kind"] != kind:
                raise RuntimeError("side panel %r is a %s panel; kind cannot change"
                                   % (panel_id, panel["kind"]))
            panel["title"] = title
            panel.update(tokens)  # content (html, tree, input view) is kept
        else:
            self.side_panels[(window_id, panel_id)] = dict(
                tokens, title=title, kind=kind, html="", tree=[], input_view=None)
        return panel_id

    def api_side_panel_show(self, window_id, panel_id, focus=False):
        self._side_panel(window_id, panel_id)
        self.side_panel_shown.append((window_id, panel_id, bool(focus)))

    def api_side_panel_close(self, window_id, panel_id):
        if panel_id == "outline":
            raise RuntimeError("the built-in outline cannot be closed")
        self._side_panel(window_id, panel_id)
        del self.side_panels[(window_id, panel_id)]  # no close token: the plugin asked

    def api_side_panel_set_tree(self, window_id, panel_id, items):
        panel = self._side_panel(window_id, panel_id)
        if panel["kind"] != "tree":
            raise RuntimeError("set_tree needs a tree panel")
        panel["tree"] = json.loads(json.dumps(items))  # JSON only, as on the wire

    def api_side_panel_set_html(self, window_id, panel_id, html, follow=True):
        panel = self._side_panel(window_id, panel_id)
        if panel["kind"] not in ("html", "chat"):
            raise RuntimeError("set_html needs an html or chat panel")
        panel["follow"] = follow
        panel["html"] = html

    def api_side_panel_append_html(self, window_id, panel_id, html):
        panel = self._side_panel(window_id, panel_id)
        if panel["kind"] not in ("html", "chat"):
            raise RuntimeError("append_html needs an html or chat panel")
        panel["html"] += html

    def api_side_panel_input_view(self, window_id, panel_id):
        panel = self._side_panel(window_id, panel_id)
        if panel["kind"] != "chat":
            raise RuntimeError("input_view needs a chat panel")
        if panel["input_view"] is None:
            panel["input_view"] = self._make_view("", window_id)
        return panel["input_view"]

    def api_view_set_outline(self, view_id, items=None):
        if items is None:
            self.outlines.pop(view_id, None)
        else:
            self.outlines[view_id] = json.loads(json.dumps(items))

    def api_sheet_kind(self, sheet_id):
        if sheet_id in self.image_sheets:
            return "image"
        return "html" if sheet_id in self.html_sheets else "text"

    def api_sheet_window(self, sheet_id):
        if sheet_id in self.image_sheets:
            return self.image_sheets[sheet_id]["window"]
        if sheet_id in self.html_sheets:
            h = self.html_sheets[sheet_id]
            return h["window"] if h["open"] else 0
        return self.views[sheet_id]["window"] if sheet_id in self.views else 0

    def api_sheet_name(self, sheet_id):
        if sheet_id in self.image_sheets:
            return self.image_sheets[sheet_id]["path"].rsplit("/", 1)[-1]
        if sheet_id in self.html_sheets:
            return self.html_sheets[sheet_id]["name"]
        return self.views[sheet_id]["name"]

    def api_sheet_set_name(self, sheet_id, name):
        if sheet_id in self.html_sheets:
            self.html_sheets[sheet_id]["name"] = name
        else:
            self.views[sheet_id]["name"] = name

    def api_sheet_set_contents(self, sheet_id, contents):
        self.html_sheets[sheet_id]["contents"] = contents

    def api_sheet_group(self, sheet_id):
        return 0

    def api_sheet_is_transient(self, sheet_id):
        return self.image_sheets.get(sheet_id, {}).get("transient", False)

    def api_sheet_is_selected(self, sheet_id):
        return any(sheet_id in self.api_window_selected_sheets_in_group(wid, 0)
                   for wid in self.windows)

    def api_sheet_close(self, sheet_id):
        if sheet_id in self.html_sheets:
            self.html_sheets[sheet_id]["open"] = False
            return True
        return False

    def api_window_select_sheets(self, window_id, sheet_ids):
        ids = [i for i in sheet_ids if i in self.api_window_sheets(window_id)]
        if ids:
            self.windows[window_id]["active"] = ids[-1]
            self.windows[window_id]["selected"] = ids

    def api_window_lookup_symbol_in_index(self, window_id, symbol):
        return self._symbols(window_id, symbol)

    def api_window_lookup_symbol_in_open_files(self, window_id, symbol):
        return self._symbols(window_id, symbol)

    def api_window_lookup_references_in_index(self, window_id, symbol):
        return self._references(window_id, symbol)

    def api_window_lookup_references_in_open_files(self, window_id, symbol):
        return self._references(window_id, symbol)

    def api_window_symbol_locations(self, window_id, symbol, source=0, type=0):
        out = []
        if type in (0, 1):
            out += [dict(d, type=1) for d in self._symbols(window_id, symbol)]
        if type in (0, 2):
            out += self._references(window_id, symbol)
        return out

    def _references(self, window_id, symbol):
        """Calls: ``name(`` not preceded by def/fn."""
        out = []
        for vid in self.windows[window_id]["views"]:
            v = self.views[vid]
            if v["path"] is None:
                continue
            for m in re.finditer(r"(?<!def )(?<!fn )\b(\w+)\(", v["text"]):
                if m.group(1) != symbol:
                    continue
                before = v["text"][:m.start(1)]
                out.append({"path": v["path"], "display_name": v["path"],
                            "row": before.count("\n"),
                            "col": m.start(1) - (before.rfind("\n") + 1),
                            "syntax": "Plain Text", "type": 2})
        return out

    def _symbols(self, window_id, symbol):
        out = []
        for vid in self.windows[window_id]["views"]:
            v = self.views[vid]
            if v["path"] is None:
                continue
            for m in re.finditer(r"\b(?:def|fn)\s+(\w+)", v["text"]):
                if m.group(1) == symbol:
                    row = v["text"].count("\n", 0, m.start(1))
                    col = m.start(1) - (v["text"].rfind("\n", 0, m.start(1)) + 1)
                    out.append({"path": v["path"], "display_name": v["path"],
                                "row": row, "col": col,
                                "syntax": v["syntax"]["name"]})
        return out

    # -- view -------------------------------------------------------------------------

    def _v(self, view_id):
        return self.views[view_id]

    def api_view_is_valid(self, view_id):
        return view_id in self.views

    def api_view_window(self, view_id):
        return self._v(view_id)["window"]

    def api_view_size(self, view_id):
        return len(self._v(view_id)["text"])

    def api_view_substr(self, view_id, region):
        return self._v(view_id)["text"][region[0]:region[1]]

    def api_view_sel(self, view_id):
        return [list(r) for r in self._v(view_id)["sel"]]

    def api_view_sel_set(self, view_id, regions):
        self._v(view_id)["sel"] = [list(r) for r in regions]

    def _check(self, token):
        if token not in self.live_tokens:
            raise ValueError("invalid edit")

    def api_view_insert(self, view_id, edit_token, point, text):
        self._check(edit_token)
        v = self._v(view_id)
        v["text"] = v["text"][:point] + text + v["text"][point:]
        v["sel"] = [[a + len(text) if a >= point else a, b + len(text) if b >= point else b]
                    for a, b in v["sel"]]
        return len(text)

    def api_view_erase(self, view_id, edit_token, region):
        self._check(edit_token)
        v = self._v(view_id)
        v["text"] = v["text"][:region[0]] + v["text"][region[1]:]

    def api_view_replace(self, view_id, edit_token, region, text):
        self._check(edit_token)
        v = self._v(view_id)
        v["text"] = v["text"][:region[0]] + text + v["text"][region[1]:]

    def api_view_run_command(self, view_id, name, args=None):
        v = self._v(view_id)
        if name == "append":  # built in to the editor
            v["text"] += (args or {})["characters"]
        elif name == "select_all":
            v["sel"] = [[0, len(v["text"])]]
        elif name == "left_delete":
            a, b = v["sel"][0]
            if a != b:
                v["text"] = v["text"][:min(a, b)] + v["text"][max(a, b):]
                v["sel"] = [[min(a, b), min(a, b)]]
        elif name == "insert_snippet":
            self._insert_snippet(v, args or {})
        elif name == "insert":
            self._insert_text(v, (args or {}).get("characters", ""))
        elif name == "save":  # the editor's save: a file-backed view writes its buffer
            if v["path"]:
                with open(v["path"], "w", encoding="utf-8", newline="") as fh:
                    fh.write(v["text"])
        else:
            self.run_text_command(view_id, name, args)

    def _insert_text(self, v, text):
        """Replace every selection with ``text`` (back to front)."""
        for a, b in sorted((sorted(r) for r in v["sel"]), reverse=True):
            v["text"] = v["text"][:a] + text + v["text"][b:]
        a = sorted(v["sel"][0])[0]
        v["sel"] = [[a + len(text), a + len(text)]]

    SNIPPET_FIELD = re.compile(r"\$\{(\d+)(?::([^}]*))?\}|\$(\d+)")

    def _insert_snippet(self, v, args):
        """A snippet without field cycling: defaults are inserted, the caret
        goes to ``$0`` (else the end)."""
        contents = args.get("contents", "")
        for k, val in (args.get("snippet_args") or {}).items():
            contents = contents.replace("$" + k, str(val))
        out, caret, last = [], None, 0
        for m in self.SNIPPET_FIELD.finditer(contents):
            out.append(contents[last:m.start()])
            last = m.end()
            n = m.group(1) or m.group(3)
            if n == "0" and caret is None:
                caret = sum(len(x) for x in out)
            out.append(m.group(2) or "" if m.group(1) else "")
        out.append(contents[last:])
        text = "".join(out)
        a = sorted(v["sel"][0])[0]
        for x, y in sorted((sorted(r) for r in v["sel"]), reverse=True):
            v["text"] = v["text"][:x] + text + v["text"][y:]
        pos = a + (len(text) if caret is None else caret)
        v["sel"] = [[pos, pos]]

    def api_view_split_by_newlines(self, view_id, region):
        t = self._v(view_id)["text"]
        out, pos = [], region[0]
        for part in t[region[0]:region[1]].split("\n"):
            out.append([pos, pos + len(part)])
            pos += len(part) + 1
        return out

    def api_view_meta_info(self, view_id, key, point):
        return self._v(view_id).get("meta", {}).get(key)

    def api_view_is_auto_complete_visible(self, view_id):
        return False

    def api_view_line(self, view_id, region):
        t = self._v(view_id)["text"]
        a = t.rfind("\n", 0, region[0]) + 1
        b = t.find("\n", region[1])
        return [a, len(t) if b < 0 else b]

    def api_view_full_line(self, view_id, region):
        a, b = self.api_view_line(view_id, region)
        t = self._v(view_id)["text"]
        return [a, min(b + 1, len(t))]

    def api_view_word(self, view_id, region):
        t = self._v(view_id)["text"]
        a, b = region
        while a > 0 and WORD.match(t[a - 1]):
            a -= 1
        while b < len(t) and WORD.match(t[b]):
            b += 1
        return [a, b]

    SEPS = "./\\()\"'-:,.;<>~!@#$%^&*|+=[]{}`~?"

    def api_view_classify(self, view_id, point):
        t = self._v(view_id)["text"]
        c = 0
        prev = t[point - 1] if point > 0 else ""
        cur = t[point] if point < len(t) else ""

        def is_word(ch):
            return bool(ch) and bool(WORD.match(ch))

        def is_punct(ch):
            return bool(ch) and ch in self.SEPS

        if is_word(cur) and not is_word(prev):
            c |= 1
        if is_word(prev) and not is_word(cur):
            c |= 2
        if is_punct(cur) and not is_punct(prev):
            c |= 4
        if is_punct(prev) and not is_punct(cur):
            c |= 8
        if is_word(prev) and is_word(cur) and (
                (prev.islower() and cur.isupper())
                or (prev.isalpha() != cur.isalpha())):
            c |= 16 | 32
        a = t.rfind("\n", 0, point) + 1
        b = t.find("\n", point)
        b = len(t) if b < 0 else b
        if point == a:
            c |= 64
        if point == b:
            c |= 128
        if a == b:
            c |= 256
        return c

    def _flags(self, pattern, flags):
        if flags & 1:
            pattern = re.escape(pattern)
        rx = re.compile(pattern, re.M | (re.I if flags & 2 else 0))
        if flags & 4:  # WHOLEWORD (approximated with \w boundaries here)
            rx = re.compile(r"(?<!\w)(?:%s)(?!\w)" % rx.pattern, rx.flags)
        return rx

    def api_view_find(self, view_id, pattern, start_point, flags):
        t = self._v(view_id)["text"]
        rx = self._flags(pattern, flags)
        if flags & 8:  # REVERSE
            best = None
            for m in rx.finditer(t):
                if m.end() <= start_point:
                    best = m
                else:
                    break
            if best is None and flags & 16:  # WRAP
                best = list(rx.finditer(t))[-1] if list(rx.finditer(t)) else None
            return [best.start(), best.end()] if best else [-1, -1]
        m = rx.search(t, start_point)
        if m is None and flags & 16:  # WRAP
            m = rx.search(t)
        return [m.start(), m.end()] if m else [-1, -1]

    def api_view_find_all(self, view_id, pattern, flags):
        rx = self._flags(pattern, flags)
        return [[m.start(), m.end()] for m in rx.finditer(self._v(view_id)["text"])]

    def _line_scopes(self, view_id):
        """Fake scope per line: plain text plus keyword / function markers."""
        out = []
        for line in self._lines(view_id):
            text = self._v(view_id)["text"][line[0]:line[1]]
            scope = "text.plain"
            if re.search(r"\b(def|pass|return|if|else|fn)\b", text):
                scope += " keyword"
            m = re.match(r"\s*(?:def|fn)\s+(\w+)", text)
            if m:
                scope += " entity.name.function"
            out.append(scope)
        return out

    def api_view_match_selector(self, view_id, point, selector):
        return selector in self._v(view_id)["syntax"]["scope"]

    def api_window_new_file(self, window_id, syntax=None):
        vid = self.add_view("", window=window_id)
        self.windows[window_id]["views"].append(vid)
        return vid

    def api_view_find_by_selector(self, view_id, selector):
        # Regions of the lines whose fake scope contains the selector,
        # merged when adjacent.
        out = []
        lines = self._lines(view_id)
        for i, scope in enumerate(self._line_scopes(view_id)):
            if selector not in scope:
                continue
            a, b = lines[i]
            b = min(b + 1, len(self._v(view_id)["text"]))  # include the newline
            if out and out[-1][1] == a:
                out[-1][1] = b
            else:
                out.append([a, b])
        return out

    def api_view_find_by_class(self, view_id, point, forward, classes, separators="",
                               sub_word_boundaries=None):
        t = self._v(view_id)["text"]
        size = len(t)
        pt = point
        step = 1 if forward else -1
        while True:
            pt += step
            if pt <= 0:
                return 0
            if pt >= size:
                return size
            if self.api_view_classify(view_id, pt) & classes:
                if separators:
                    ch = t[pt:pt + 1] if forward else t[pt - 1:pt]
                    if ch and ch in separators:
                        continue
                return pt

    def api_view_expand_by_class(self, view_id, region, classes, separators="",
                                 sub_word_boundaries=None):
        t = self._v(view_id)["text"]
        size = len(t)
        begin, end = region

        def stop(pt, forward):
            if not self.api_view_classify(view_id, pt) & classes:
                return False
            if separators:
                ch = t[pt:pt + 1] if forward else t[pt - 1:pt]
                if ch and ch in separators:
                    return False
            return True

        while begin > 0 and not stop(begin, False):
            begin -= 1
        while end < size and not stop(end, True):
            end += 1
        return [begin, end]

    # -- fake viewport / folding geometry (fixed metrics: 20px lines, 6px
    #    cells, 40px gutter + 4px pad, 1000x700 viewport) -----------------------

    LH = 20.0
    CELL = 6.0
    GUTTER = 44.0
    SIZE = (1000.0, 700.0)

    def _lines(self, view_id):
        t = self._v(view_id)["text"]
        out = []
        start = 0
        for i, ch in enumerate(t):
            if ch == "\n":
                out.append((start, i))
                start = i + 1
        out.append((start, len(t)))
        return out

    def api_view_line_height(self, view_id):
        return self.LH

    def api_view_em_width(self, view_id):
        return 10.0

    def api_view_viewport_position(self, view_id):
        return list(self._v(view_id)["scroll"])

    def api_view_set_viewport_position(self, view_id, xy, animate=True):
        self._v(view_id)["scroll"] = [max(0.0, xy[0]), max(0.0, xy[1])]

    def api_view_viewport_extent(self, view_id):
        return list(self.SIZE)

    def api_view_layout_extent(self, view_id):
        w = self.GUTTER + max((b - a for a, b in self._lines(view_id)), default=0) * self.CELL
        return [w, len(self._lines(view_id)) * self.LH]

    def _point_geom(self, view_id, pt):
        lines = self._lines(view_id)
        row = next(i for i, (a, b) in enumerate(lines) if a <= pt <= b)
        return lines[row][0], row

    def api_view_text_to_layout(self, view_id, point):
        a, row = self._point_geom(view_id, point)
        return [self.GUTTER + (point - a) * self.CELL, row * self.LH]

    def api_view_layout_to_text(self, view_id, xy):
        lines = self._lines(view_id)
        row = min(max(int(xy[1] / self.LH), 0), len(lines) - 1)
        col = max(int(round((xy[0] - self.GUTTER) / self.CELL)), 0)
        a, b = lines[row]
        return min(a + col, b)

    def api_view_text_to_window(self, view_id, point):
        x, y = self.api_view_text_to_layout(view_id, point)
        sx, sy = self._v(view_id)["scroll"]
        return [x - sx, y - sy]

    def api_view_window_to_text(self, view_id, xy):
        sx, sy = self._v(view_id)["scroll"]
        return self.api_view_layout_to_text(view_id, [xy[0] + sx, xy[1] + sy])

    def api_view_visible_region(self, view_id):
        lines = self._lines(view_id)
        sy = self._v(view_id)["scroll"][1]
        first = min(int(sy / self.LH), len(lines) - 1)
        rows = int(self.SIZE[1] / self.LH) + 1
        last = min(first + rows, len(lines)) - 1
        return [lines[first][0], lines[last][1]]

    def api_view_show(self, view_id, region, show_surrounds=True, keep_to_left=True,
                      animate=True):
        a, _ = self._point_geom(view_id, region[0])
        sy = max(0.0, a * self.LH - (2 * self.LH if show_surrounds else 0.0))
        sy = min(sy, max(0.0, len(self._lines(view_id)) * self.LH - self.SIZE[1]))
        self._v(view_id)["scroll"][1] = sy

    def api_view_show_at_center(self, view_id, region, animate=True):
        a, row = self._point_geom(view_id, region[0])
        self._v(view_id)["scroll"][1] = max(
            0.0, (row + 0.5) * self.LH - self.SIZE[1] / 2.0)

    # -- scopes (fake: one scope per line) ---------------------------------------

    def api_view_extract_scope(self, view_id, point):
        t = self._v(view_id)["text"]
        a = t.rfind("\n", 0, point) + 1
        b = t.find("\n", point)
        return [a, len(t) if b < 0 else b]

    def api_view_context_backtrace(self, view_id, point):
        return ["text.plain"]

    def api_view_style_for_scope(self, view_id, scope):
        return {"foreground": "#ffffff"}

    # -- folds / indentation -------------------------------------------------------

    def api_view_fold(self, view_id, regions):
        v = self._v(view_id)
        before = len(v["folds"])
        for a, b in regions:
            if a < b and [a, b] not in v["folds"]:
                v["folds"].append([a, b])
        return len(v["folds"]) > before

    def api_view_unfold(self, view_id, regions):
        v = self._v(view_id)
        gone = [f for f in v["folds"]
                if any(r[0] <= f[1] and r[1] >= f[0] for r in regions)]
        v["folds"] = [f for f in v["folds"] if f not in gone]
        return gone

    def api_view_folded_regions(self, view_id):
        return [list(f) for f in self._v(view_id)["folds"]]

    def api_view_is_folded(self, view_id, region):
        return any(f[0] <= region[0] and region[1] <= f[1]
                   for f in self._v(view_id)["folds"])

    def _indent(self, line):
        n = 0
        for ch in line:
            if ch == " ":
                n += 1
            elif ch == "\t":
                n += 4 - n % 4
            else:
                break
        return n

    def api_view_indentation_level(self, view_id, point):
        t = self._v(view_id)["text"]
        a = t.rfind("\n", 0, point) + 1
        b = t.find("\n", a)
        return self._indent(t[a:len(t) if b < 0 else b]) // 4

    def api_view_indented_region(self, view_id, point):
        t = self._v(view_id)["text"]
        lines = self._lines(view_id)
        row = next(i for i, (a, b) in enumerate(lines) if a <= point <= b)
        ind = self._indent(t[lines[row][0]:lines[row][1]])
        first = row
        while first > 0 and self._indent(t[lines[first - 1][0]:lines[first - 1][1]]) >= ind:
            first -= 1
        last = row
        while last + 1 < len(lines) and self._indent(
                t[lines[last + 1][0]:lines[last + 1][1]]) >= ind:
            last += 1
        return [lines[first][0], lines[last][1]]

    def api_view_rowcol(self, view_id, point):
        t = self._v(view_id)["text"][:point]
        return [t.count("\n"), point - (t.rfind("\n") + 1)]

    def api_view_set_status(self, view_id, key, value):
        self._v(view_id)["status"][key] = value

    def api_view_change_count(self, view_id):
        return self._v(view_id).get("change_count", 0)

    def api_view_scope_name(self, view_id, point):
        return self._v(view_id)["syntax"]["scope"] + " "

    def api_window_active_view_in_group(self, window_id, group):
        w = self.windows[window_id]
        return w["active"] if group == 0 else 0

    def api_window_folders(self, window_id):
        return list(self.windows[window_id].get("folders", []))

    def api_window_project_data(self, window_id):
        w = self.windows[window_id]
        if "project_data" in w:
            return w["project_data"]
        folders = w.get("folders")
        return {"folders": [{"path": f} for f in folders]} if folders else None

    def api_window_set_project_data(self, window_id, data):
        self.windows[window_id]["project_data"] = data
        return None

    def api_window_project_file_name(self, window_id):
        return self.windows[window_id].get("project_file")

    def api_window_workspace_file_name(self, window_id):
        project = self.windows[window_id].get("project_file")
        return project[: -len("sublime-project")] + "sublime-workspace" if project else None

    def api_window_ui_state(self, window_id):
        state = {"sidebar": False, "minimap": True, "status_bar": True, "tabs": True,
                 "menu": True}
        state.update(self.windows[window_id].get("ui", {}))
        return state

    def api_window_set_ui_visible(self, window_id, part, flag):
        self.windows[window_id].setdefault("ui", {})[part] = flag

    def api_window_transient_in_group(self, window_id, group, views_only=False):
        t = self.windows[window_id].get("transient")
        return t if t and group == 0 else 0

    def _view_symbols(self, view_id, key):
        return self._v(view_id).get("symbols", {}).get(key, [])

    def api_view_symbols(self, view_id):
        return self._view_symbols(view_id, "symbols")

    def api_view_indexed_symbols(self, view_id):
        return self._view_symbols(view_id, "indexed_symbols")

    def api_view_indexed_references(self, view_id):
        return self._view_symbols(view_id, "indexed_references")

    def api_view_symbol_regions(self, view_id):
        return self._view_symbols(view_id, "symbol_regions")

    def api_view_overwrite_status(self, view_id):
        return self._v(view_id).get("overwrite", False)

    def api_view_set_overwrite_status(self, view_id, flag):
        self._v(view_id)["overwrite"] = bool(flag)

    def api_view_clear_undo_stack(self, view_id):
        self._v(view_id)["undo_cleared"] = self._v(view_id).get("undo_cleared", 0) + 1

    def api_view_transform_region_from(self, view_id, region, change_count):
        v = self._v(view_id)
        shift = v.get("change_count", 0) - change_count
        return [region[0] + shift, region[1] + shift]

    def api_window_extract_variables(self, window_id):
        return {"packages": "", "platform": "Linux"}

    def api_view_element(self, view_id):
        return None

    def api_view_is_loading(self, view_id):
        return False

    def api_window_num_groups(self, window_id):
        return len(self.windows[window_id]["layout"]["cells"])

    def api_view_erase_status(self, view_id, key):
        self._v(view_id)["status"].pop(key, None)

    def api_view_buffer_id(self, view_id):
        return self._v(view_id).get("buffer", view_id)

    def api_view_clones(self, view_id):
        buf = self.api_view_buffer_id(view_id)
        return [v for v, d in self.views.items()
                if v != view_id and d.get("buffer", v) == buf]

    def api_view_is_primary(self, view_id):
        return self.api_view_buffer_id(view_id) == view_id

    def api_view_style(self, view_id):
        return {"background": "#102030", "foreground": "#eeeeee", "caret": "#ffffff"}

    def api_view_export_html(self, view_id, **params):
        self.exports = getattr(self, "exports", [])
        self.exports.append(params)
        return "<html>%s</html>" % self._v(view_id)["text"]

    def api_view_text_point(self, view_id, row, col):
        lines = self._v(view_id)["text"].split("\n")
        if row < 0:
            return 0
        if row >= len(lines):
            return len(self._v(view_id)["text"])
        return sum(len(l) + 1 for l in lines[:row]) + min(max(col, 0), len(lines[row]))

    def api_view_get_status(self, view_id, key):
        return self._v(view_id)["status"].get(key, "")

    def api_view_file_name(self, view_id):
        return self._v(view_id)["path"]

    def api_view_name(self, view_id):
        return self._v(view_id)["name"]

    def api_view_set_name(self, view_id, name):
        self._v(view_id)["name"] = name

    def api_view_is_read_only(self, view_id):
        return self._v(view_id)["read_only"]

    def api_view_set_read_only(self, view_id, flag):
        self._v(view_id)["read_only"] = bool(flag)

    def api_view_is_scratch(self, view_id):
        return self._v(view_id)["scratch"]

    def api_view_set_scratch(self, view_id, flag):
        self._v(view_id)["scratch"] = bool(flag)

    def api_view_retarget(self, view_id, new_fname):
        self._v(view_id)["path"] = new_fname

    def api_view_close(self, view_id):
        v = self._v(view_id)
        self.windows[v["window"]]["views"].remove(view_id)
        if self.windows[v["window"]]["active"] == view_id:
            self.windows[v["window"]]["active"] = (
                self.windows[v["window"]]["views"][0]
                if self.windows[v["window"]]["views"] else 0)
        del self.views[view_id]
        self.outlines.pop(view_id, None)
        return True

    def api_view_sheet(self, view_id):
        if view_id not in self.views:
            return 0
        v = self._v(view_id)
        return view_id if view_id in self.windows[v["window"]]["views"] else 0

    def api_view_encoding(self, view_id):
        return self._v(view_id)["encoding"]

    def api_view_set_encoding(self, view_id, encoding):
        self._v(view_id)["encoding"] = encoding

    def api_view_line_endings(self, view_id):
        return self._v(view_id)["line_endings"]

    def api_view_set_line_endings(self, view_id, line_endings):
        if line_endings not in ("Unix", "Windows", "CR"):
            raise RuntimeError("unknown line endings %s" % line_endings)
        self._v(view_id)["line_endings"] = line_endings

    def api_view_syntax(self, view_id):
        return dict(self._v(view_id)["syntax"])

    def api_view_assign_syntax(self, view_id, syntax):
        for s in self.FAKE_SYNTAXES:
            if syntax == s["path"] or syntax == "scope:" + s["scope"]:
                self._v(view_id)["syntax"] = dict(s)
                return None
        raise RuntimeError("unknown syntax %s" % syntax)

    def api_view_add_regions(self, view_id, key, regions, scope="", icon="", flags=0,
                            annotations=None, annotation_color="", navigate_token=None,
                            close_token=None):
        self._v(view_id)["regions"][key] = {
            "regions": [list(r) for r in regions], "scope": scope, "icon": icon,
            "flags": flags, "annotations": list(annotations or []),
            "annotation_color": annotation_color,
            "navigate_token": navigate_token, "close_token": close_token}

    def api_view_get_regions(self, view_id, key):
        return [list(r) for r in self._v(view_id)["regions"].get(key, {}).get("regions", [])]

    def api_view_erase_regions(self, view_id, key):
        self._v(view_id)["regions"].pop(key, None)

    def api_view_add_phantom(self, view_id, key, region, content, layout,
                             navigate_token=None):
        pid = next(self._phantom_ids)
        self._v(view_id)["phantoms"].setdefault(key, []).append({
            "id": pid, "region": list(region), "content": content,
            "layout": layout, "navigate_token": navigate_token})
        return pid

    def api_view_erase_phantoms(self, view_id, key):
        self._v(view_id)["phantoms"].pop(key, None)

    def api_view_erase_phantom_by_id(self, view_id, id):
        for key in list(self._v(view_id)["phantoms"]):
            self._v(view_id)["phantoms"][key] = [
                p for p in self._v(view_id)["phantoms"][key] if p["id"] != id]

    def api_view_query_phantom(self, view_id, id):
        for lst in self._v(view_id)["phantoms"].values():
            for p in lst:
                if p["id"] == id:
                    return list(p["region"])
        return [-1, -1]

    def api_view_query_phantoms(self, view_id, ids):
        return [self.api_view_query_phantom(view_id, pid) for pid in ids]

    def api_view_show_popup(self, view_id, **params):
        self.popups = [params]

    def api_view_update_popup(self, view_id, **params):
        if self.popups:
            self.popups[0].update(params)

    def api_view_hide_popup(self, view_id):
        self.popups = []

    def api_view_is_popup_visible(self, view_id):
        return bool(self.popups)
