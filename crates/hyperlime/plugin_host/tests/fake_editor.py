"""In-memory fake of the editor side of the plugin protocol (host -> editor
API). One text buffer per view, selections, settings dicts, edit tokens."""

import itertools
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
        self.quick_panels = []
        self.input_panels = []
        self.host = None
        self._ids = itertools.count(100)
        self._tokens = itertools.count(1)
        self.live_tokens = set()
        self.add_window()

    # -- test helpers ------------------------------------------------------

    def add_window(self):
        wid = next(self._ids)
        self.windows[wid] = {"views": [], "active": 0}
        return wid

    def add_view(self, text="", window=None):
        wid = window or sorted(self.windows)[0]
        vid = next(self._ids)
        self.views[vid] = {"text": text, "sel": [[0, 0]], "settings": {}, "window": wid,
                           "regions": {}, "status": {}, "name": None}
        self.windows[wid]["views"].append(vid)
        self.windows[wid]["active"] = vid
        return vid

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

    def api_app_windows(self):
        return sorted(self.windows)

    def api_app_active_window(self):
        return sorted(self.windows)[0] if self.windows else 0

    def api_app_status_message(self, message):
        self.status.append(message)

    def api_app_get_clipboard(self):
        return self.clipboard

    def api_app_set_clipboard(self, text):
        self.clipboard = text

    def api_app_run_command(self, name, args=None):
        pass

    def api_app_score_selector(self, scope, selector):
        return 1 if selector in scope else 0

    # -- settings -------------------------------------------------------------------

    def _settings(self, target):
        if "view" in target:
            return self.views[target["view"]]["settings"]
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

    def api_window_views(self, window_id):
        return list(self.windows[window_id]["views"])

    def api_window_active_view(self, window_id):
        return self.windows[window_id]["active"]

    def api_window_show_quick_panel(self, window_id, **params):
        self.quick_panels.append(params)

    def api_window_show_input_panel(self, window_id, **params):
        self.input_panels.append(params)
        return 0

    def api_window_status_message(self, window_id, message):
        self.status.append(message)

    def api_window_run_command(self, window_id, name, args=None):
        pass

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
        self.run_text_command(view_id, name, args)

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

    def api_view_classify(self, view_id, point):
        t = self._v(view_id)["text"]
        c = 0
        prev = t[point - 1] if point > 0 else ""
        cur = t[point] if point < len(t) else ""
        if cur and WORD.match(cur) and not (prev and WORD.match(prev)):
            c |= 1
        if prev and WORD.match(prev) and not (cur and WORD.match(cur)):
            c |= 2
        return c

    def _flags(self, pattern, flags):
        if flags & 1:
            pattern = re.escape(pattern)
        return re.compile(pattern, re.M | (re.I if flags & 2 else 0))

    def api_view_find(self, view_id, pattern, start_point, flags):
        m = self._flags(pattern, flags).search(self._v(view_id)["text"], start_point)
        return [m.start(), m.end()] if m else [-1, -1]

    def api_view_find_all(self, view_id, pattern, flags):
        rx = self._flags(pattern, flags)
        return [[m.start(), m.end()] for m in rx.finditer(self._v(view_id)["text"])]

    def api_view_rowcol(self, view_id, point):
        t = self._v(view_id)["text"][:point]
        return [t.count("\n"), point - (t.rfind("\n") + 1)]

    def api_view_set_status(self, view_id, key, value):
        self._v(view_id)["status"][key] = value

    def api_view_get_status(self, view_id, key):
        return self._v(view_id)["status"].get(key, "")

    def api_view_file_name(self, view_id):
        return None

    def api_view_name(self, view_id):
        return self._v(view_id)["name"]
