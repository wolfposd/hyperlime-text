"""Hyperlime-only API: side panels (right panel tabs) and view outlines.

Not part of Sublime's API, so plugins that must also run in Sublime should
guard the import. See "Side panels (Hyperlime only)" in
``docs/plugin-protocol.md``.

    import hyperlime
    panel = hyperlime.SidePanel.create(window, "agents.chat.1", "Chat", hyperlime.CHAT,
                                       on_submit=send_prompt)
    panel.show(focus=True)

Callbacks run on the host's main thread. An exception in one is logged to the
console and does not reach the host loop. A panel's callbacks stay registered
until the panel is closed (``close()``, or the user closes its tab, which
runs ``on_close``). Panels are not closed when a plugin is unloaded or
reloaded; re-creating a panel with the same id replaces its callbacks. The
editor removes all plugin panels when the plugin host restarts.
"""

import sublime
import _hl_ipc

TREE = "tree"
HTML = "html"
CHAT = "chat"
KINDS = (TREE, HTML, CHAT)

# The built-in Outline panel: always present, not closable, not replaceable.
OUTLINE_ID = "outline"

# (window_id, panel_id) -> SidePanel, for panels this host created.
_panels = {}


def _check_kind(kind):
    if kind not in KINDS:
        raise ValueError("unknown side panel kind %r (use hyperlime.TREE, HTML or CHAT)" % (kind,))
    return kind


def _window_id(window):
    if isinstance(window, sublime.Window):
        return window.window_id
    if isinstance(window, int):
        return window
    raise TypeError("expected a sublime.Window, got %r" % (window,))


def _region_pair(region):
    """sublime.Region or (a, b) -> JSON ``[a, b]``; None stays None."""
    if region is None:
        return None
    if isinstance(region, sublime.Region):
        return [region.begin(), region.end()]
    if isinstance(region, (tuple, list)) and len(region) == 2:
        return [int(region[0]), int(region[1])]
    raise TypeError("region must be a sublime.Region or an (a, b) pair, got %r" % (region,))


def _item_json(item):
    """A TreeItem or a dict in the item schema -> JSON item (recursive)."""
    if isinstance(item, TreeItem):
        return item.to_json()
    if isinstance(item, dict):
        if "id" not in item or "label" not in item:
            raise ValueError("tree item needs 'id' and 'label': %r" % (item,))
        out = dict(item)
        out["id"] = str(out["id"])
        out["label"] = str(out["label"])
        if out.get("region") is not None:
            out["region"] = _region_pair(out["region"])
        if out.get("children"):
            out["children"] = [_item_json(c) for c in out["children"]]
        else:
            out.pop("children", None)
        return out
    raise TypeError("tree item must be a TreeItem or a dict, got %r" % (item,))


class TreeItem(object):
    """A row of a tree panel, or of a view outline.

    ``region`` is a ``sublime.Region`` or an ``(a, b)`` pair of character
    offsets (only meaningful for outlines). ``children`` holds TreeItems or
    dicts.
    """

    def __init__(self, id, label, kind=None, annotation=None, region=None, children=()):
        self.id = str(id)
        self.label = str(label)
        self.kind = kind
        self.annotation = annotation
        self.region = region
        self.children = list(children or ())

    def __repr__(self):
        return "TreeItem(%r, %r)" % (self.id, self.label)

    def to_json(self):
        d = {"id": self.id, "label": self.label}
        if self.kind is not None:
            d["kind"] = self.kind
        if self.annotation is not None:
            d["annotation"] = self.annotation
        region = _region_pair(self.region)
        if region is not None:
            d["region"] = region
        if self.children:
            d["children"] = [_item_json(c) for c in self.children]
        return d


def _safe(what, fn):
    """Wrap a plugin callback so its exceptions are logged, not raised."""
    def run(*args):
        try:
            fn(*args)
        except Exception:
            _hl_ipc.log_exception("side panel %s callback failed:" % what)
    return run


POINTER = "pointer"
INPUT = "input"


def show_menu(window, items, on_select, selected_index=-1, placeholder=None,
              on_highlight=None, at=POINTER):
    """``window.show_quick_panel`` shown as a menu instead of at the top of
    the window. ``at``: ``POINTER``, like a dropdown where the mouse last went
    down (for pickers opened by clicking a link or button; opened from the
    keyboard it would show wherever the last click was), or ``INPUT``, just
    above the chat input that has the focus, growing upward (for completions
    typed there; the top of the window when no chat input has the focus).
    Items, callbacks and ``selected_index`` are as for ``show_quick_panel``."""
    if at not in (POINTER, INPUT):
        raise ValueError("at must be hyperlime.POINTER or hyperlime.INPUT")
    window._quick_panel(items, on_select, 0, selected_index, on_highlight, placeholder, at)


def node_path():
    """The Node.js that "Install Node.js" downloads, for plugins that run
    npm tools: a dict with ``bin`` (the folder with ``node`` and ``npx``, or
    None while it is not installed), ``npm_cache`` (a cache folder for npm),
    ``version`` (the version it installs) and ``installable`` (there is a
    download for this system)."""
    return dict(_hl_ipc.call("app.node_path") or {})


class SidePanel(object):
    """A tab of the window's right panel. Create with :meth:`create`, look up
    with :meth:`find`; instances are shared per (window, id)."""

    def __init__(self, window_id, panel_id, title, kind):
        self._window_id = window_id
        self._id = panel_id
        self._title = title
        self._kind = kind
        self._group = []  # tokens of the callbacks currently registered

    # -- construction -------------------------------------------------------

    @classmethod
    def create(cls, window, panel_id, title, kind,
               on_select=None, on_navigate=None, on_submit=None, on_close=None,
               on_trigger=None, triggers=""):
        """Add the panel (or update it if ``panel_id`` already exists in
        ``window``: its title and callbacks change, its content stays).
        Adds a tab without activating it. Raises ValueError for an unknown
        kind, a changed kind or the reserved id ``outline``.

        A chat's ``on_trigger(character)`` runs after one of the ASCII
        characters in ``triggers`` was typed into its input (and inserted),
        however the keyboard produced it: say, to open a completion list."""
        wid = _window_id(window)
        panel_id = str(panel_id)
        _check_kind(kind)
        if panel_id == OUTLINE_ID:
            raise ValueError("the side panel id %r is reserved" % (OUTLINE_ID,))
        key = (wid, panel_id)
        panel = _panels.get(key)
        if panel is not None and panel._kind != kind:
            raise ValueError("side panel %r is a %s panel; its kind cannot change"
                             % (panel_id, panel._kind))

        # Fresh tokens for the new callbacks; they are dropped again if the
        # editor refuses the request.
        group = []
        params = {"window_id": wid, "panel_id": panel_id, "title": str(title),
                  "kind": kind}
        if on_select is not None:
            params["select_token"] = sublime._new_token(
                _safe("on_select", on_select), group, False)
        if on_navigate is not None:
            params["navigate_token"] = sublime._new_token(
                _safe("on_navigate", on_navigate), group, False)
        if on_submit is not None:
            params["submit_token"] = sublime._new_token(
                _safe("on_submit", on_submit), group, False)
        if on_trigger is not None and triggers:
            params["trigger_token"] = sublime._new_token(
                _safe("on_trigger", on_trigger), group, False)
            params["triggers"] = str(triggers)
        # Always registered: a user close must clean up the registry even
        # without an on_close. The close token is the group's terminal one.
        if panel is None:
            panel = cls(wid, panel_id, title, kind)
        params["close_token"] = sublime._new_token(
            _safe("on_close", lambda: panel._closed_by_user(on_close)), group, True)
        try:
            _hl_ipc.call("window.create_side_panel", **params)
        except BaseException:
            sublime._drop_tokens(group)
            raise

        sublime._drop_tokens(panel._group)
        panel._group = group
        panel._title = str(title)
        _panels[key] = panel
        return panel

    @classmethod
    def find(cls, window, panel_id):
        """The panel with ``panel_id`` in ``window``, or None. Built-in and
        other hosts' panels come back without callbacks."""
        wid = _window_id(window)
        panel = _panels.get((wid, str(panel_id)))
        if panel is not None:
            return panel
        for info in _editor_panels(wid):
            if info["panel_id"] == str(panel_id):
                return cls(wid, info["panel_id"], info["title"], info["kind"])
        return None

    # -- properties ---------------------------------------------------------

    @property
    def id(self):
        return self._id

    @property
    def window(self):
        return sublime.Window(self._window_id)

    @property
    def kind(self):
        return self._kind

    def title(self):
        return self._title

    def __repr__(self):
        return "SidePanel(%d, %r, %r)" % (self._window_id, self._id, self._kind)

    # -- commands -----------------------------------------------------------

    def _call(self, method, **params):
        return _hl_ipc.call(method, window_id=self._window_id, panel_id=self._id, **params)

    def show(self, focus=False):
        """Show the right panel and activate this tab."""
        self._call("side_panel.show", focus=bool(focus))

    def close(self):
        """Remove the tab and drop its callbacks. ``on_close`` does not run."""
        self._call("side_panel.close")
        self._forget()

    def set_tree(self, items):
        """Replace the rows of a tree panel. ``items``: TreeItems or dicts."""
        self._require(TREE, "set_tree")
        self._call("side_panel.set_tree", items=[_item_json(i) for i in items])

    def set_html(self, html, follow=True):
        """Replace the page of an html or chat panel (minihtml). A chat whose
        end is in view stays at its end, unless ``follow`` is false."""
        self._require_html("set_html")
        self._call("side_panel.set_html", html=str(html), follow=bool(follow))

    def append_html(self, html):
        """Append minihtml to the page (for streamed output)."""
        self._require_html("append_html")
        self._call("side_panel.append_html", html=str(html))

    def input_view(self):
        """The chat input, as a ``sublime.View``. Chat panels only."""
        self._require(CHAT, "input_view")
        view_id = self._call("side_panel.input_view")
        if not view_id:
            raise RuntimeError("side panel %r has no input view" % (self._id,))
        return sublime.View(view_id)

    # -- internals ----------------------------------------------------------

    def _require(self, kind, what):
        if self._kind != kind:
            raise ValueError("%s needs a %s panel, %r is a %s panel"
                             % (what, kind, self._id, self._kind))

    def _require_html(self, what):
        if self._kind not in (HTML, CHAT):
            raise ValueError("%s needs an html or chat panel, %r is a %s panel"
                             % (what, self._id, self._kind))

    def _forget(self):
        sublime._drop_tokens(self._group)
        self._group = []
        if _panels.get((self._window_id, self._id)) is self:
            del _panels[(self._window_id, self._id)]

    def _closed_by_user(self, on_close):
        # The terminal token has already dropped the group.
        self._forget()
        if on_close is not None:
            on_close()


def _editor_panels(window_id):
    return _hl_ipc.call("window.side_panels", window_id=window_id) or []


def side_panels(window):
    """All side panels of ``window``, the built-in Outline included."""
    wid = _window_id(window)
    out = []
    for info in _editor_panels(wid):
        panel = _panels.get((wid, info["panel_id"]))
        if panel is None:
            panel = SidePanel(wid, info["panel_id"], info["title"], info["kind"])
        out.append(panel)
    return out


def set_outline(view, items_or_none):
    """Replace the Outline tab's items for ``view`` with ``items`` (TreeItems
    or dicts). ``None`` goes back to the syntax outline. Cleared by the
    editor when the view closes."""
    items = None if items_or_none is None else [_item_json(i) for i in items_or_none]
    _hl_ipc.call("view.set_outline", view_id=view.view_id, items=items)
