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
                           "regions": {}, "status": {}, "name": None,
                           "scroll": [0.0, 0.0], "folds": []}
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

    def api_window_panels(self, window_id):
        return []

    def api_window_active_panel(self, window_id):
        return None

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
        return re.compile(pattern, re.M | (re.I if flags & 2 else 0))

    def api_view_find(self, view_id, pattern, start_point, flags):
        m = self._flags(pattern, flags).search(self._v(view_id)["text"], start_point)
        return [m.start(), m.end()] if m else [-1, -1]

    def api_view_find_all(self, view_id, pattern, flags):
        rx = self._flags(pattern, flags)
        return [[m.start(), m.end()] for m in rx.finditer(self._v(view_id)["text"])]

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

    def api_view_get_status(self, view_id, key):
        return self._v(view_id)["status"].get(key, "")

    def api_view_file_name(self, view_id):
        return None

    def api_view_name(self, view_id):
        return self._v(view_id)["name"]
