"""Hyperlime's implementation of the ``sublime`` module.

Written from the public Sublime Text API documentation. Everything that needs
the editor goes through :mod:`_hl_ipc` (``view.*``, ``window.*``, ``app.*``,
``settings.*`` requests, see ``docs/plugin-protocol.md``); the rest (regions,
selections, argument handling, ``find_all`` formatting, ...) is pure Python.

Handles are plain ints on the wire; ``0`` means "none" and becomes ``None``.
"""

import enum
import collections
import itertools
import json
import os
import re
import sys
import threading
import typing

import _hl_ipc

# File extensions that open in an ImageSheet rather than a text view.
_IMAGE_EXTENSIONS = (".png", ".jpg", ".jpeg", ".gif", ".svg")

# ---------------------------------------------------------------------------
# Constants. Where the public docs give no numeric value, the values below are
# Hyperlime's own and form part of the editor/host protocol.
# ---------------------------------------------------------------------------

# find / find_all flags (FindFlags in the public API docs)
LITERAL = 1
IGNORECASE = 2
WHOLEWORD = 4
REVERSE = 8
WRAP = 16

# Selector / context operators
OP_EQUAL = 0
OP_NOT_EQUAL = 1
OP_REGEX_MATCH = 2
OP_NOT_REGEX_MATCH = 3
OP_REGEX_CONTAINS = 4
OP_NOT_REGEX_CONTAINS = 5

# View.classify() / find_by_class() / expand_by_class() bits
CLASS_WORD_START = 1
CLASS_WORD_END = 2
CLASS_PUNCTUATION_START = 4
CLASS_PUNCTUATION_END = 8
CLASS_SUB_WORD_START = 16
CLASS_SUB_WORD_END = 32
CLASS_LINE_START = 64
CLASS_LINE_END = 128
CLASS_EMPTY_LINE = 256

# add_regions flags
DRAW_EMPTY = 1
HIDE_ON_MINIMAP = 2
DRAW_EMPTY_AS_OVERWRITE = 4
PERSISTENT = 8
DRAW_NO_FILL = 16
DRAW_NO_OUTLINE = 32
DRAW_SOLID_UNDERLINE = 64
DRAW_STIPPLED_UNDERLINE = 128
DRAW_SQUIGGLY_UNDERLINE = 256
HIDDEN = 512
NO_UNDO = 1024

# open_file / new_file flags
ENCODED_POSITION = 1
TRANSIENT = 2
FORCE_GROUP = 4
ADD_TO_SELECTION = 8
SEMI_TRANSIENT = 16
REPLACE_MRU = 32
CLEAR_TO_RIGHT = 64
FORCE_CLONE = 128

# show_quick_panel flags
MONOSPACE_FONT = 1
KEEP_OPEN_ON_FOCUS_LOST = 2
WANT_EVENT = 4

# popups / hover
HTML = 1
COOPERATE_WITH_AUTO_COMPLETE = 2
HIDE_ON_MOUSE_MOVE = 4
HIDE_ON_MOUSE_MOVE_AWAY = 8
KEEP_ON_SELECTION_MODIFIED = 16
HIDE_ON_CHARACTER_EVENT = 32
HOVER_TEXT = 1
HOVER_GUTTER = 2
HOVER_MARGIN = 3

# Phantom layouts
LAYOUT_INLINE = 0
LAYOUT_BELOW = 1
LAYOUT_BLOCK = 2

# Completions
INHIBIT_WORD_COMPLETIONS = 8
INHIBIT_EXPLICIT_COMPLETIONS = 16
DYNAMIC_COMPLETIONS = 32
INHIBIT_REORDER = 128
COMPLETION_FLAG_KEEP_PREFIX = 1
COMPLETION_FORMAT_TEXT = 0
COMPLETION_FORMAT_SNIPPET = 1
COMPLETION_FORMAT_COMMAND = 2

# Dialogs
DIALOG_CANCEL = 0
DIALOG_YES = 1
DIALOG_NO = 2

# Kinds (id, letter, name)
KIND_ID_AMBIGUOUS = 0
KIND_ID_KEYWORD = 1
KIND_ID_TYPE = 2
KIND_ID_FUNCTION = 3
KIND_ID_NAMESPACE = 4
KIND_ID_NAVIGATION = 5
KIND_ID_MARKUP = 6
KIND_ID_VARIABLE = 7
KIND_ID_SNIPPET = 8
KIND_ID_COLOR_REDISH = 9
KIND_ID_COLOR_ORANGISH = 10
KIND_ID_COLOR_YELLOWISH = 11
KIND_ID_COLOR_GREENISH = 12
KIND_ID_COLOR_CYANISH = 13
KIND_ID_COLOR_BLUISH = 14
KIND_ID_COLOR_PURPLISH = 15
KIND_ID_COLOR_PINKISH = 16
KIND_ID_COLOR_DARK = 17
KIND_ID_COLOR_LIGHT = 18

Kind = collections.namedtuple("Kind", ["id", "letter", "name"])

KIND_AMBIGUOUS = Kind(KIND_ID_AMBIGUOUS, "", "")
KIND_KEYWORD = Kind(KIND_ID_KEYWORD, "k", "Keyword")
KIND_TYPE = Kind(KIND_ID_TYPE, "t", "Type")
KIND_FUNCTION = Kind(KIND_ID_FUNCTION, "f", "Function")
KIND_NAMESPACE = Kind(KIND_ID_NAMESPACE, "a", "Namespace")
KIND_NAVIGATION = Kind(KIND_ID_NAVIGATION, "n", "Navigation")
KIND_MARKUP = Kind(KIND_ID_MARKUP, "m", "Markup")
KIND_VARIABLE = Kind(KIND_ID_VARIABLE, "v", "Variable")
KIND_SNIPPET = Kind(KIND_ID_SNIPPET, "s", "Snippet")

# Enum forms of the flag constants (``sublime.RegionFlags`` etc. in the public
# docs). They are ints, so they combine with the module-level constants and
# serialise as plain numbers.


class FindFlags(enum.IntFlag):
    NONE = 0
    LITERAL = LITERAL
    IGNORECASE = IGNORECASE
    WHOLEWORD = WHOLEWORD
    REVERSE = REVERSE
    WRAP = WRAP


class RegionFlags(enum.IntFlag):
    NONE = 0
    DRAW_EMPTY = DRAW_EMPTY
    HIDE_ON_MINIMAP = HIDE_ON_MINIMAP
    DRAW_EMPTY_AS_OVERWRITE = DRAW_EMPTY_AS_OVERWRITE
    PERSISTENT = PERSISTENT
    DRAW_NO_FILL = DRAW_NO_FILL
    HIDDEN = HIDDEN
    DRAW_NO_OUTLINE = DRAW_NO_OUTLINE
    DRAW_SOLID_UNDERLINE = DRAW_SOLID_UNDERLINE
    DRAW_STIPPLED_UNDERLINE = DRAW_STIPPLED_UNDERLINE
    DRAW_SQUIGGLY_UNDERLINE = DRAW_SQUIGGLY_UNDERLINE
    NO_UNDO = NO_UNDO


class NewFileFlags(enum.IntFlag):
    NONE = 0
    ENCODED_POSITION = ENCODED_POSITION
    TRANSIENT = TRANSIENT
    FORCE_GROUP = FORCE_GROUP
    ADD_TO_SELECTION = ADD_TO_SELECTION
    SEMI_TRANSIENT = SEMI_TRANSIENT
    REPLACE_MRU = REPLACE_MRU
    CLEAR_TO_RIGHT = CLEAR_TO_RIGHT
    FORCE_CLONE = FORCE_CLONE


class QuickPanelFlags(enum.IntFlag):
    NONE = 0
    MONOSPACE_FONT = MONOSPACE_FONT
    KEEP_OPEN_ON_FOCUS_LOST = KEEP_OPEN_ON_FOCUS_LOST
    WANT_EVENT = WANT_EVENT


class PopupFlags(enum.IntFlag):
    NONE = 0
    COOPERATE_WITH_AUTO_COMPLETE = COOPERATE_WITH_AUTO_COMPLETE
    HIDE_ON_MOUSE_MOVE = HIDE_ON_MOUSE_MOVE
    HIDE_ON_MOUSE_MOVE_AWAY = HIDE_ON_MOUSE_MOVE_AWAY
    KEEP_ON_SELECTION_MODIFIED = KEEP_ON_SELECTION_MODIFIED
    HIDE_ON_CHARACTER_EVENT = HIDE_ON_CHARACTER_EVENT


class AutoCompleteFlags(enum.IntFlag):
    NONE = 0
    INHIBIT_WORD_COMPLETIONS = INHIBIT_WORD_COMPLETIONS
    INHIBIT_EXPLICIT_COMPLETIONS = INHIBIT_EXPLICIT_COMPLETIONS
    DYNAMIC_COMPLETIONS = DYNAMIC_COMPLETIONS
    INHIBIT_REORDER = INHIBIT_REORDER


class CompletionFlags(enum.IntFlag):
    NONE = 0
    KEEP_PREFIX = COMPLETION_FLAG_KEEP_PREFIX


class PointClassification(enum.IntFlag):
    WORD_START = CLASS_WORD_START
    WORD_END = CLASS_WORD_END
    PUNCTUATION_START = CLASS_PUNCTUATION_START
    PUNCTUATION_END = CLASS_PUNCTUATION_END
    SUB_WORD_START = CLASS_SUB_WORD_START
    SUB_WORD_END = CLASS_SUB_WORD_END
    LINE_START = CLASS_LINE_START
    LINE_END = CLASS_LINE_END
    EMPTY_LINE = CLASS_EMPTY_LINE


class QueryOperator(enum.IntEnum):
    EQUAL = OP_EQUAL
    NOT_EQUAL = OP_NOT_EQUAL
    REGEX_MATCH = OP_REGEX_MATCH
    NOT_REGEX_MATCH = OP_NOT_REGEX_MATCH
    REGEX_CONTAINS = OP_REGEX_CONTAINS
    NOT_REGEX_CONTAINS = OP_NOT_REGEX_CONTAINS


ViewId = typing.NewType("ViewId", int)
BufferId = typing.NewType("BufferId", int)
WindowId = typing.NewType("WindowId", int)
Value = typing.Union[bool, int, float, str, list, dict, None]
ContextStackFrame = collections.namedtuple(
    "ContextStackFrame", ["context_name", "source_file", "source_location"])


class HoverZone(enum.IntEnum):
    TEXT = HOVER_TEXT
    GUTTER = HOVER_GUTTER
    MARGIN = HOVER_MARGIN


class PhantomLayout(enum.IntEnum):
    INLINE = LAYOUT_INLINE
    BELOW = LAYOUT_BELOW
    BLOCK = LAYOUT_BLOCK


class DialogResult(enum.IntEnum):
    CANCEL = DIALOG_CANCEL
    YES = DIALOG_YES
    NO = DIALOG_NO


class CompletionFormat(enum.IntEnum):
    TEXT = COMPLETION_FORMAT_TEXT
    SNIPPET = COMPLETION_FORMAT_SNIPPET
    COMMAND = COMPLETION_FORMAT_COMMAND


class KindId(enum.IntEnum):
    AMBIGUOUS = KIND_ID_AMBIGUOUS
    KEYWORD = KIND_ID_KEYWORD
    TYPE = KIND_ID_TYPE
    FUNCTION = KIND_ID_FUNCTION
    NAMESPACE = KIND_ID_NAMESPACE
    NAVIGATION = KIND_ID_NAVIGATION
    MARKUP = KIND_ID_MARKUP
    VARIABLE = KIND_ID_VARIABLE
    SNIPPET = KIND_ID_SNIPPET
    COLOR_REDISH = KIND_ID_COLOR_REDISH
    COLOR_ORANGISH = KIND_ID_COLOR_ORANGISH
    COLOR_YELLOWISH = KIND_ID_COLOR_YELLOWISH
    COLOR_GREENISH = KIND_ID_COLOR_GREENISH
    COLOR_CYANISH = KIND_ID_COLOR_CYANISH
    COLOR_BLUISH = KIND_ID_COLOR_BLUISH
    COLOR_PURPLISH = KIND_ID_COLOR_PURPLISH
    COLOR_PINKISH = KIND_ID_COLOR_PINKISH
    COLOR_DARK = KIND_ID_COLOR_DARK
    COLOR_LIGHT = KIND_ID_COLOR_LIGHT


class CompletionItemFlags(enum.IntFlag):
    NONE = 0
    KEEP_PREFIX = COMPLETION_FLAG_KEEP_PREFIX


SYMBOL_SOURCE_ANY = 0
SYMBOL_SOURCE_INDEX = 1
SYMBOL_SOURCE_OPEN_FILES = 2
SYMBOL_TYPE_ANY = 0
SYMBOL_TYPE_DEFINITION = 1
SYMBOL_TYPE_REFERENCE = 2


class SymbolSource(enum.IntEnum):
    ANY = SYMBOL_SOURCE_ANY
    INDEX = SYMBOL_SOURCE_INDEX
    OPEN_FILES = SYMBOL_SOURCE_OPEN_FILES


class SymbolType(enum.IntEnum):
    ANY = SYMBOL_TYPE_ANY
    DEFINITION = SYMBOL_TYPE_DEFINITION
    REFERENCE = SYMBOL_TYPE_REFERENCE

# ---------------------------------------------------------------------------
# Environment (filled by host.init)
# ---------------------------------------------------------------------------

_env = {
    "packages_path": "",
    "installed_packages_path": "",
    "cache_path": "",
    "user_dir": "",
    "executable_path": "",
    "platform": "linux",
    "arch": "x64",
    "version": 4200,
    "channel": "stable",
}


def _init(packages_path="", installed_packages_path="", cache_path="", user_dir="",
          executable_path="", platform="linux", arch="x64", version=4200,
          channel="stable", **_ignored):
    """Record the values given by ``host.init``."""
    _env.update(
        packages_path=packages_path, installed_packages_path=installed_packages_path,
        cache_path=cache_path, user_dir=user_dir, executable_path=executable_path,
        platform=platform, arch=arch, version=version, channel=channel)


# (view_id, edit_token) while the host serves an ``event.on_pre_save``
# request: plugin text commands run through ``View.run_command`` then use
# that token, so a formatter on save edits the buffer that gets written.
_pre_save_edit = None

# ``(thread, view id, change count)`` while ``on_text_changed`` handlers run. The
# events reach the host a little late: the person may have typed on, but the
# handlers must see the count that belongs to their change (LSP numbers the
# document's versions with it, and drops a change whose number it knows).
_text_change = None


def packages_path():
    """Path of the ``Packages`` directory."""
    return _env["packages_path"]


def installed_packages_path():
    """Path of the directory holding ``.sublime-package`` archives."""
    return _env["installed_packages_path"]


def cache_path():
    """Path of the cache directory."""
    return _env["cache_path"]


def executable_path():
    """Path of the editor executable."""
    return _env["executable_path"]


def platform():
    """``"osx"``, ``"linux"`` or ``"windows"``."""
    return _env["platform"]


def arch():
    """``"x32"``, ``"x64"`` or ``"arm64"``."""
    return _env["arch"]


def version():
    """The editor build number as a string."""
    return str(_env["version"])


def channel():
    """``"stable"`` or ``"dev"``."""
    return _env["channel"]


def log_message(msg):
    _hl_ipc.log(msg)


# ---------------------------------------------------------------------------
# Callback registry (quick panel / input panel callbacks)
# ---------------------------------------------------------------------------

_callbacks = {}
_callbacks_lock = threading.Lock()
_token_ids = itertools.count(1)

# Ids this host hands to the editor (callback tokens, input handler ids) carry
# the host's index above this many bits, so the editor can tell which of its
# plugin hosts an answer belongs to when it runs several (one per Python).
HOST_ID_SHIFT = 40


def _set_host_index(index):
    """Start this host's token ids at ``index << HOST_ID_SHIFT``."""
    global _token_ids
    _token_ids = itertools.count((int(index) << HOST_ID_SHIFT) + 1)


def _new_token(fn, group, terminal):
    """Register ``fn``; ``group`` is a list shared by sibling tokens that are
    all dropped once a ``terminal`` token fires."""
    token = next(_token_ids)
    group.append(token)
    with _callbacks_lock:
        _callbacks[token] = (fn, group, terminal)
    return token


def _run_callback(token, args):
    """Run the callback registered under ``token`` (``callback`` notification)."""
    with _callbacks_lock:
        entry = _callbacks.get(token)
        if entry is None:
            return False
        fn, group, terminal = entry
        if terminal:
            for t in group:
                _callbacks.pop(t, None)
    fn(*(args or []))
    return True


def _drop_tokens(tokens):
    """Forget callback tokens the editor no longer needs (unknown ones are
    ignored). Used when a side panel is closed or its callbacks replaced."""
    with _callbacks_lock:
        for t in tokens:
            _callbacks.pop(t, None)


# ---------------------------------------------------------------------------
# Timers, logging, dialogs, clipboard
# ---------------------------------------------------------------------------

def set_timeout(callback, delay=0):
    """Run ``callback`` on the main thread after ``delay`` milliseconds."""
    _hl_ipc.dispatcher.schedule(delay, callback, False)


def set_timeout_async(callback, delay=0):
    """Run ``callback`` on the async worker thread after ``delay`` ms."""
    _hl_ipc.dispatcher.schedule(delay, callback, True)


def status_message(string):
    """Show a message in the status bar."""
    _hl_ipc.call("app.status_message", message=str(string))


def error_message(string):
    """Show an error dialog (the status bar when the editor has no window)."""
    _hl_ipc.call("app.error_message", message=str(string))


def message_dialog(string):
    """Show a message dialog (the status bar when the editor has no window)."""
    _hl_ipc.call("app.message_dialog", message=str(string))


def ok_cancel_dialog(msg, ok_title="", title=""):
    """Ask a question with an OK and a Cancel button; True when OK was chosen."""
    return bool(_hl_ipc.call(
        "app.ok_cancel_dialog", message=str(msg), ok_title=ok_title or "", title=title or ""))


def yes_no_cancel_dialog(msg, yes_title="", no_title="", title=""):
    """Ask a question; returns ``DIALOG_YES``, ``DIALOG_NO`` or ``DIALOG_CANCEL``."""
    return _hl_ipc.call(
        "app.yes_no_cancel_dialog", message=str(msg), yes_title=yes_title or "",
        no_title=no_title or "", title=title or "")


def _file_dialog(kind, callback, **params):
    """Runs the dialog now and reports to ``callback`` on the main thread."""
    paths = _hl_ipc.call("app.file_dialog", kind=kind, **params) or []
    set_timeout(lambda: callback(paths), 0)
    return paths


def _file_types(file_types):
    return [[str(desc), [str(e) for e in exts]] for desc, exts in (file_types or [])]


def open_dialog(callback, file_types=[], directory=None, multi_select=False,
                allow_folders=False, flags=0):
    """Show a file chooser. ``callback`` gets the chosen path (a list of paths
    when ``multi_select``), or ``None`` when cancelled.

    With ``allow_folders`` the chooser also accepts folders (on macOS the panel
    allows both; on other platforms folders cannot be picked alongside files).
    """
    def done(paths):
        if not paths:
            callback(None)
        else:
            callback(list(paths) if multi_select else paths[0])

    _file_dialog("open", done, file_types=_file_types(file_types),
                 directory=directory, multi_select=bool(multi_select),
                 allow_folders=bool(allow_folders))


def save_dialog(callback, file_types=[], directory=None, name=None, extension=None):
    """Show a save chooser. ``callback`` gets the path or ``None``."""
    _file_dialog("save", lambda paths: callback(paths[0] if paths else None),
                 file_types=_file_types(file_types), directory=directory, name=name,
                 extension=extension)


def select_folder_dialog(callback, directory=None, multi_select=False):
    """Show a folder chooser. ``callback`` gets the folder (a list when
    ``multi_select``) or ``None``."""
    def done(paths):
        if not paths:
            callback(None)
        else:
            callback(list(paths) if multi_select else paths[0])

    _file_dialog("folder", done, directory=directory, multi_select=bool(multi_select))


def set_clipboard_async(text):
    """Replace the clipboard text without waiting for it."""
    set_clipboard(text)


def get_clipboard(size_limit=16777216):
    """Return the clipboard text (truncated to ``size_limit`` characters)."""
    text = _hl_ipc.call("app.get_clipboard") or ""
    return text[:size_limit]


def get_clipboard_async(callback, size_limit=16777216):
    """Callback form of :func:`get_clipboard`; ``callback`` runs on the main
    thread."""
    text = get_clipboard(size_limit)
    set_timeout(lambda: callback(text), 0)


def set_clipboard(text):
    """Replace the clipboard text."""
    _hl_ipc.call("app.set_clipboard", text=str(text))


def run_command(cmd, args=None):
    """Run an application command."""
    import sublime_plugin
    if sublime_plugin.run_own_command(cmd, args):
        return
    _hl_ipc.call("app.run_command", name=cmd, args=args)


def log_commands(flag):
    _hl_ipc.call("app.log_commands", flag=bool(flag))


def log_input(flag):
    _hl_ipc.call("app.log_input", flag=bool(flag))


def log_fps(flag):
    """No-op (no editor equivalent)."""


def log_result_regex(flag):
    """No-op (no editor equivalent)."""


def log_indexing(flag):
    """No-op."""


def log_build_systems(flag):
    """No-op."""


def windows():
    """All open windows."""
    return [Window(i) for i in _hl_ipc.call("app.windows") or []]


def active_window():
    """The frontmost window, or None."""
    wid = _hl_ipc.call("app.active_window")
    return Window(wid) if wid else None


def score_selector(scope, selector):
    """Score of ``selector`` against ``scope`` (0 = no match)."""
    return _hl_ipc.call("app.score_selector", scope=scope, selector=selector)


def ui_info():
    """Information about the user interface, with the top-level keys
    ``system``, ``theme`` and ``color_scheme``."""
    return dict(_hl_ipc.call("app.ui_info") or {})


def find_resources(pattern):
    """Resource paths (``Packages/...``) whose file name matches ``pattern``."""
    return list(_hl_ipc.call("app.find_resources", pattern=pattern) or [])


def load_resource(name):
    """Load a text resource. Raises ``FileNotFoundError`` if missing."""
    try:
        return _hl_ipc.call("app.load_resource", name=name)
    except RuntimeError as exc:
        raise FileNotFoundError("%s: %s" % (name, exc))


def load_binary_resource(name):
    """Load a resource as bytes (read from the packages directory).

    Raises ``FileNotFoundError`` if missing.
    """
    parts = name.replace("\\", "/").split("/")
    if parts and parts[0] == "Packages":
        path = os.path.join(packages_path(), *parts[1:])
        try:
            with open(path, "rb") as fh:
                return fh.read()
        except OSError:
            pass
    raise FileNotFoundError(name)


def load_settings(base_name):
    """Settings object for ``<base_name>`` (``X.sublime-settings``).

    The name is a file name, not a path: any directory part is dropped.
    """
    base_name = base_name.replace("\\", "/").rsplit("/", 1)[-1]
    return Settings({"file": base_name})


def save_settings(base_name):
    """Persist the user layer of ``base_name``."""
    _hl_ipc.call("settings.save", file=base_name)


# -- syntaxes / color schemes -------------------------------------------------

class Syntax(object):
    """Description of a syntax definition."""

    def __init__(self, path="", name="", hidden=False, scope=""):
        self.path = path
        self.name = name
        self.hidden = hidden
        self.scope = scope

    def __eq__(self, other):
        return isinstance(other, Syntax) and self.path == other.path

    def __hash__(self):
        return hash(self.path)

    def __repr__(self):
        return "Syntax(%r)" % (self.path,)


def _syntax_of(d):
    """Editor syntax dict -> :class:`Syntax` (``None`` for a null answer)."""
    if not d:
        return None
    return Syntax(d.get("path", ""), d.get("name", ""),
                  bool(d.get("hidden", False)), d.get("scope", ""))


def list_syntaxes():
    """All known syntaxes, as :class:`Syntax` objects."""
    return [_syntax_of(d) for d in _hl_ipc.call("app.list_syntaxes") or []]


def find_syntax_by_name(name):
    """Syntaxes whose name matches exactly."""
    return [_syntax_of(d) for d in
            _hl_ipc.call("app.find_syntax_by_name", name=name) or []]


def find_syntax_by_scope(scope):
    """Syntaxes whose base scope matches exactly."""
    return [_syntax_of(d) for d in
            _hl_ipc.call("app.find_syntax_by_scope", scope=scope) or []]


def find_syntax_by_first_line(first_line):
    """Syntaxes whose ``first_line_match`` matches ``first_line``."""
    return [_syntax_of(d) for d in
            _hl_ipc.call("app.find_syntax_by_first_line", first_line=first_line) or []]


def find_syntax_for_file(path, first_line=""):
    """The syntax a file would get (extension, settings, first line)."""
    return _syntax_of(_hl_ipc.call("app.find_syntax_for_file", path=path,
                                   first_line=first_line or ""))


def syntax_from_path(path):
    """The syntax for a specific path."""
    return _syntax_of(_hl_ipc.call("app.syntax_from_path", path=path))


class SymbolLocation(object):
    """A file that contains a symbol (see ``Window.symbol_locations``)."""

    def __init__(self, path, display_name, row, col, syntax, type=0, kind=None):
        self.path = path
        self.display_name = display_name
        self.row = row
        self.col = col
        self.syntax = syntax
        self.type = type
        self.kind = kind

    def __repr__(self):
        return "SymbolLocation(%r, %r, %d, %d)" % (
            self.display_name, self.syntax, self.row, self.col)


def _symbol_location_of(d):
    kind = d.get("kind")
    return SymbolLocation(d.get("path", ""), d.get("display_name", ""),
                          d.get("row", 0), d.get("col", 0), d.get("syntax", ""),
                          d.get("type", 0), tuple(kind) if kind else None)


class SymbolRegion(object):
    """A symbol or reference in a view (see ``View.symbol_regions``)."""

    def __init__(self, name, region, syntax, type, kind):
        self.name = name
        self.region = region
        self.syntax = syntax
        self.type = type
        self.kind = kind

    def __repr__(self):
        return "SymbolRegion(%r, %r, %r, %d)" % (self.name, self.region, self.syntax, self.type)


class Sheet(object):
    """A content container (a tab) within a window.

    Text sheets are identified by their view handle, so ``id()`` equals the
    view's id and ``view()`` is that view. HTML sheets (:class:`HtmlSheet`)
    have their own handle in the same number space and no view.
    """

    def __init__(self, sheet_id):
        self._id = sheet_id

    def _c(self, method, **params):
        return _hl_ipc.call("sheet." + method, sheet_id=self._id, **params)

    def id(self):
        return self._id

    def window(self):
        wid = self._c("window")
        return Window(wid) if wid else None

    def view(self):
        v = View(self._id)
        return v if v.is_valid() else None

    def name(self):
        return self._c("name")

    def set_name(self, name):
        """Set the tab's display name."""
        self._c("set_name", name=name)

    def file_name(self):
        v = self.view()
        return v.file_name() if v else None

    def is_semi_transient(self):
        return False

    def is_transient(self):
        return bool(self._c("is_transient"))

    def is_selected(self):
        return bool(self._c("is_selected"))

    def group(self):
        return self._c("group")

    def close(self, on_close=None):
        """Close the sheet; ``on_close(was_closed)`` is called when done."""
        ok = bool(self._c("close"))
        if on_close is not None:
            on_close(ok)

    def __eq__(self, other):
        return isinstance(other, Sheet) and other._id == self._id

    def __hash__(self):
        return hash(("sheet", self._id))

    def __repr__(self):
        return "%s(%d)" % (type(self).__name__, self._id)


HistoricPosition = collections.namedtuple(
    "HistoricPosition", ["pt", "row", "col", "col_utf16", "col_utf8"])
TextChange = collections.namedtuple("TextChange", ["a", "b", "len_utf16", "len_utf8", "str"])


def _utf16_len(text):
    return len(text.encode("utf-16-le")) // 2


class Buffer(object):
    """The text storage behind one or more views."""

    def __init__(self, buffer_id):
        self._id = buffer_id
        self.buffer_id = buffer_id

    def id(self):
        return self._id

    def file_name(self):
        v = self.primary_view()
        return v.file_name() if v else None

    def views(self):
        """The views of this buffer: the primary view, then its clones."""
        v = View(self._id)
        if not v.is_valid():
            return []
        return [v] + v.clones()

    def primary_view(self):
        views = self.views()
        return views[0] if views else None

    def __eq__(self, other):
        return isinstance(other, Buffer) and other._id == self._id

    def __hash__(self):
        return hash(("buffer", self._id))

    def __repr__(self):
        return "Buffer(%d)" % self._id


class TextSheet(Sheet):
    """A sheet holding a text view."""


class ImageSheet(Sheet):
    """A sheet displaying an image file (``Window.open_file`` on a PNG, JPEG,
    GIF or SVG file)."""


class HtmlSheet(Sheet):
    """A sheet displaying minihtml. Creating and updating it needs editor
    support (``window.new_html_sheet`` / ``sheet.set_contents``)."""

    def set_name(self, name):
        _hl_ipc.call("sheet.set_name", sheet_id=self._id, name=str(name))

    def set_contents(self, contents):
        _hl_ipc.call("sheet.set_contents", sheet_id=self._id, contents=str(contents))

    def __repr__(self):
        return "HtmlSheet(%d)" % self._id


def format_command(cmd, args=None):
    """``"cmd {json args}"``, the text form of a command with arguments."""
    if args is None:
        return cmd
    return "%s %s" % (cmd, json.dumps(args))


def command_url(cmd, args=None):
    """A ``subl:`` URL that runs the command when followed in a popup."""
    import urllib.parse
    return "subl:" + urllib.parse.quote(format_command(cmd, args), safe="")


def _buffers():
    """Every open buffer (private, used by some packages)."""
    return [v.buffer() for w in windows() for v in w.views()]


def list_color_schemes():
    return []


def load_color_scheme(name):
    return None


def get_macro():
    return []


# -- value encoding ----------------------------------------------------------

def _strip_json_extras(text):
    """Remove ``//`` / ``/* */`` comments and trailing commas outside strings."""
    out = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                    continue
                if text[j] == '"':
                    break
                j += 1
            out.append(text[i:j + 1])
            i = j + 1
        elif c == "/" and text[i + 1:i + 2] == "/":
            while i < n and text[i] != "\n":
                i += 1
        elif c == "/" and text[i + 1:i + 2] == "*":
            end = text.find("*/", i + 2)
            i = n if end < 0 else end + 2
        else:
            out.append(c)
            i += 1
    cleaned = "".join(out)
    # trailing commas: re-scan outside strings
    res = []
    i, n = 0, len(cleaned)
    while i < n:
        c = cleaned[i]
        if c == '"':
            j = i + 1
            while j < n:
                if cleaned[j] == "\\":
                    j += 2
                    continue
                if cleaned[j] == '"':
                    break
                j += 1
            res.append(cleaned[i:j + 1])
            i = j + 1
        elif c == ",":
            k = i + 1
            while k < n and cleaned[k] in " \t\r\n":
                k += 1
            if k < n and cleaned[k] in "]}":
                i += 1
            else:
                res.append(c)
                i += 1
        else:
            res.append(c)
            i += 1
    return "".join(res)


def decode_value(string):
    """Decode JSON that may contain comments and trailing commas."""
    return json.loads(_strip_json_extras(string))


def encode_value(value, pretty=False):
    """Encode ``value`` as JSON."""
    if pretty:
        return json.dumps(value, indent=4, ensure_ascii=False)
    return json.dumps(value, ensure_ascii=False)


_VAR_RE = re.compile(r"\$\{(\w+)(?::([^}]*))?\}|\$(\w+)")


def expand_variables(value, variables):
    """Expand ``${name}``, ``${name:default}`` and ``$name`` in ``value``
    (a string, list or dict, recursively)."""
    if isinstance(value, str):
        def repl(m):
            name = m.group(1) or m.group(3)
            if name in variables:
                return str(variables[name])
            if m.group(2) is not None:
                return m.group(2)
            return m.group(0)
        return _VAR_RE.sub(repl, value)
    if isinstance(value, list):
        return [expand_variables(v, variables) for v in value]
    if isinstance(value, dict):
        return dict((k, expand_variables(v, variables)) for k, v in value.items())
    return value


# ---------------------------------------------------------------------------
# Region
# ---------------------------------------------------------------------------

class Region(object):
    """A range of text from ``a`` to ``b``; ``a > b`` means reversed."""

    __slots__ = ("a", "b", "xpos")

    def __init__(self, a, b=None, xpos=-1):
        self.a = int(a)
        self.b = self.a if b is None else int(b)
        self.xpos = xpos

    def begin(self):
        return self.a if self.a < self.b else self.b

    def end(self):
        return self.b if self.a < self.b else self.a

    def size(self):
        return abs(self.b - self.a)

    def empty(self):
        return self.a == self.b

    def to_tuple(self):
        return (self.a, self.b)

    def contains(self, x):
        """Whether the point or region ``x`` lies within this region
        (end points inclusive)."""
        if isinstance(x, Region):
            return self.begin() <= x.begin() and x.end() <= self.end()
        return self.begin() <= x <= self.end()

    def intersects(self, region):
        """Whether the regions overlap. An empty region intersects when it
        lies within the other (end points inclusive)."""
        if self.empty() or region.empty():
            e, o = (self, region) if self.empty() else (region, self)
            return o.begin() <= e.a <= o.end()
        return self.begin() < region.end() and region.begin() < self.end()

    def intersection(self, region):
        """The overlapping part (an empty region if they do not overlap)."""
        start = max(self.begin(), region.begin())
        stop = min(self.end(), region.end())
        if start > stop:
            return Region(start, start)
        return Region(start, stop)

    def cover(self, region):
        """The smallest region covering both."""
        return Region(min(self.begin(), region.begin()), max(self.end(), region.end()))

    def cut(self, region):
        """This region minus ``region``: a list of 0, 1 or 2 regions."""
        if not self.intersects(region) or region.empty():
            return [Region(self.a, self.b)]
        pieces = []
        if region.begin() > self.begin():
            pieces.append(Region(self.begin(), region.begin()))
        if region.end() < self.end():
            pieces.append(Region(region.end(), self.end()))
        return pieces

    def __eq__(self, other):
        return isinstance(other, Region) and self.a == other.a and self.b == other.b

    def __ne__(self, other):
        return not self.__eq__(other)

    def __lt__(self, other):
        return (self.begin(), self.end()) < (other.begin(), other.end())

    def __le__(self, other):
        return (self.begin(), self.end()) <= (other.begin(), other.end())

    def __gt__(self, other):
        return (self.begin(), self.end()) > (other.begin(), other.end())

    def __ge__(self, other):
        return (self.begin(), self.end()) >= (other.begin(), other.end())

    def __hash__(self):
        return hash((self.a, self.b))

    def __len__(self):
        return self.size()

    def __bool__(self):
        # An empty region is still a region (``if region:`` must not be
        # False for a cursor).
        return True

    def __contains__(self, x):
        return self.contains(x)

    def __iter__(self):
        return iter((self.a, self.b))

    def __repr__(self):
        return "(%d, %d)" % (self.a, self.b)


def _rg(x):
    """Region / (a, b) / point -> JSON ``[a, b]``."""
    if isinstance(x, Region):
        return [x.begin(), x.end()] if x.a <= x.b else [x.a, x.b]
    if isinstance(x, (tuple, list)):
        return [int(x[0]), int(x[1])]
    return [int(x), int(x)]


def _region_of(pair):
    return Region(pair[0], pair[1])


def _regions_of(pairs):
    return [Region(p[0], p[1]) for p in pairs or []]


# ---------------------------------------------------------------------------
# Selection
# ---------------------------------------------------------------------------

def _merge_regions(regions):
    """Sort and merge overlapping regions (touching cursors included)."""
    ordered = sorted(regions, key=lambda r: (r.begin(), r.end()))
    out = []
    for r in ordered:
        if out:
            p = out[-1]
            if r.begin() < p.end() or (r.begin() == p.end() and (r.empty() or p.empty())):
                lo, hi = min(p.begin(), r.begin()), max(p.end(), r.end())
                source = r if p.empty() and not r.empty() else p
                out[-1] = Region(lo, hi) if source.a <= source.b else Region(hi, lo)
                continue
        out.append(Region(r.a, r.b))
    return out


class Selection(object):
    """The selection of a view: a sorted set of non-overlapping regions.

    Every mutating method reads ``view.sel``, computes the new list and writes
    it back with ``view.sel_set``.
    """

    def __init__(self, view_id):
        self._view_id = view_id

    def _get(self):
        return _regions_of(_hl_ipc.call("view.sel", view_id=self._view_id))

    def _set(self, regions):
        _hl_ipc.call("view.sel_set", view_id=self._view_id,
                     regions=[[r.a, r.b] for r in regions])

    def __len__(self):
        return len(self._get())

    def __getitem__(self, index):
        return self._get()[index]

    def __iter__(self):
        return iter(self._get())

    def __contains__(self, region):
        return self.contains(region)

    def __repr__(self):
        return "Selection(%r)" % (self._get(),)

    def is_valid(self):
        return True

    def clear(self):
        """Remove all regions."""
        self._set([])

    def add(self, x):
        """Add a region or point, merging overlaps."""
        if not isinstance(x, Region):
            x = Region(x)
        self._set(_merge_regions(self._get() + [x]))

    def add_all(self, regions):
        """Add several regions or points."""
        extra = [r if isinstance(r, Region) else Region(r) for r in regions]
        self._set(_merge_regions(self._get() + extra))

    def subtract(self, region):
        """Remove ``region`` from the selection, splitting regions."""
        if not isinstance(region, Region):
            region = Region(region)
        out = []
        for r in self._get():
            if region.empty():
                if not (r.empty() and r.a == region.a):
                    out.append(r)
            else:
                out.extend(r.cut(region))
        self._set(out)

    def contains(self, region):
        """Whether the point / region lies within one selected region."""
        if not isinstance(region, Region):
            region = Region(region)
        return any(r.contains(region) for r in self._get())


# ---------------------------------------------------------------------------
# Edit, Settings
# ---------------------------------------------------------------------------

class Edit(object):
    """Opaque handle for a running text command's undo group."""

    def __init__(self, token):
        self.edit_token = token

    def __repr__(self):
        return "Edit(%r)" % (self.edit_token,)


def _target_key(target):
    return json.dumps(target, sort_keys=True)


# target key -> {"target", "snapshot": values when last checked,
#                "tags": {tag: [callbacks]}}
_settings_listeners = {}


_settings_ids = {}


class Settings(object):
    """Settings of a view, a window (project) or a ``.sublime-settings`` file."""

    def __init__(self, target):
        self._target = target
        # Nonzero id, the same for every object on one target (Package
        # Control compares it against 0 to detect a dead settings object).
        key = _target_key(target)
        if key not in _settings_ids:
            _settings_ids[key] = len(_settings_ids) + 1
        self.settings_id = _settings_ids[key]

    def _c(self, method, **params):
        return _hl_ipc.call(method, target=self._target, **params)

    def __eq__(self, other):
        return isinstance(other, Settings) and other.settings_id == self.settings_id

    def __hash__(self):
        return self.settings_id

    def get(self, key, default=None):
        value = self._c("settings.get", key=key)
        return default if value is None else value

    def has(self, key):
        return bool(self._c("settings.has", key=key))

    __contains__ = has

    def set(self, key, value):
        self._c("settings.set", key=key, value=value)
        _settings_changed(self._target)

    def erase(self, key):
        self._c("settings.erase", key=key)
        _settings_changed(self._target)

    def setdefault(self, key, value):
        if not self.has(key):
            self.set(key, value)
            return value
        return self.get(key)

    def to_dict(self):
        return self._c("settings.to_dict") or {}

    def add_on_change(self, tag, callback):
        """Call ``callback()`` whenever any value of these settings changes;
        ``tag`` names the callback for ``clear_on_change``. Changes are
        detected host-side: on our own ``set`` / ``erase`` and on the
        editor's ``settings_changed`` event."""
        entry = _settings_listeners.get(_target_key(self._target))
        if entry is None:
            try:
                snapshot = self.to_dict()
            except RuntimeError:
                snapshot = {}
            entry = _settings_listeners[_target_key(self._target)] = {
                "target": self._target, "snapshot": snapshot, "tags": {}}
        entry["tags"].setdefault(tag, []).append(callback)

    def clear_on_change(self, tag):
        entry = _settings_listeners.get(_target_key(self._target))
        if entry is not None:
            entry["tags"].pop(tag, None)

    def __repr__(self):
        return "Settings(%r)" % (self._target,)


def _settings_changed(target):
    """Run the ``add_on_change`` callbacks of ``target`` if its values
    changed; ``target`` None checks every target (a settings file changed on
    disk)."""
    if target is None:
        entries = list(_settings_listeners.values())
    else:
        entry = _settings_listeners.get(_target_key(target))
        entries = [entry] if entry else []
    for entry in entries:
        try:
            current = Settings(entry["target"]).to_dict()
        except RuntimeError:
            continue
        if not current and "view" in entry["target"]:
            # The view was closed: an open one always has settings.
            _settings_listeners.pop(_target_key(entry["target"]), None)
            continue
        if current == entry["snapshot"]:
            continue
        entry["snapshot"] = current
        for callbacks in list(entry["tags"].values()):
            for cb in list(callbacks):
                try:
                    cb()
                except Exception:
                    _hl_ipc.log_exception("on_change callback failed:")


# ---------------------------------------------------------------------------
# Quick panel items, completions, input items
# ---------------------------------------------------------------------------

class QuickPanelItem(object):
    def __init__(self, trigger, details="", annotation="", kind=KIND_AMBIGUOUS):
        self.trigger = trigger
        self.details = details
        self.annotation = annotation
        self.kind = kind

    def to_json(self):
        details = self.details
        if isinstance(details, (list, tuple)):
            details = list(details)
        return {"trigger": self.trigger, "details": details,
                "annotation": self.annotation, "kind": list(self.kind)}


class ListInputItem(object):
    def __init__(self, text, value=None, details="", annotation="", kind=KIND_AMBIGUOUS):
        self.text = text
        self.value = text if value is None else value
        self.details = details
        self.annotation = annotation
        self.kind = kind


class Html(object):
    """A string of minihtml. Only the plain text is used for now: the
    editor strips the tags when displaying it (e.g. a `preview()` result)."""

    def __init__(self, text):
        self.text = text

    def __str__(self):
        return self.text

    def __repr__(self):
        return "Html(%r)" % (self.text,)


class CompletionItem(object):
    def __init__(self, trigger, annotation="", completion="", completion_format=0,
                 kind=KIND_AMBIGUOUS, details="", flags=0):
        self.trigger = trigger
        self.annotation = annotation
        self.completion = completion
        self.completion_format = completion_format
        self.kind = kind
        self.details = details
        self.flags = flags

    def __eq__(self, other):
        return (isinstance(other, CompletionItem)
                and self.trigger == other.trigger
                and self.annotation == other.annotation
                and self.completion == other.completion
                and self.completion_format == other.completion_format
                and tuple(self.kind) == tuple(other.kind)
                and self.details == other.details
                and self.flags == other.flags)

    def __repr__(self):
        return "CompletionItem(%r)" % (self.trigger,)

    @classmethod
    def snippet_completion(cls, trigger, snippet, annotation="", kind=KIND_SNIPPET,
                           details="", flags=0):
        return cls(trigger, annotation, snippet, COMPLETION_FORMAT_SNIPPET, kind,
                   details, flags)

    @classmethod
    def command_completion(cls, trigger, command, args=None, annotation="",
                           kind=KIND_AMBIGUOUS, details="", flags=0):
        return cls(trigger, annotation, "%s %s" % (command, json.dumps(args or {})),
                   COMPLETION_FORMAT_COMMAND, kind, details, flags)


class CompletionList(object):
    """Completions an ``on_query_completions`` listener may fill later.

    Constructed without ``completions`` the list is pending: the editor shows
    what the other listeners offered and merges these in when
    ``set_completions`` is called (from any thread)."""

    def __init__(self, completions=None, flags=0):
        self.completions = None if completions is None else list(completions)
        self.flags = flags
        self._on_set = None

    def set_completions(self, completions, flags=0):
        self.completions = list(completions)
        self.flags = flags
        cb, self._on_set = self._on_set, None
        if cb is not None:
            cb(self)

def _quick_item(item):
    if isinstance(item, QuickPanelItem):
        return item.to_json()
    if isinstance(item, (list, tuple)):
        return [str(s) for s in item]
    return str(item)


# ---------------------------------------------------------------------------
# Phantoms
# ---------------------------------------------------------------------------

class Phantom(object):
    """A block of HTML anchored to a region. `id` is assigned by the editor
    when the phantom is added (`View.add_phantom` / `PhantomSet.update`)."""

    def __init__(self, region, content, layout, on_navigate=None):
        self.region = region
        self.content = content
        self.layout = layout
        self.on_navigate = on_navigate
        self.id = None

    def __eq__(self, other):
        return (isinstance(other, Phantom) and self.region == other.region
                and self.content == other.content and self.layout == other.layout)

    def __hash__(self):
        return hash((self.region, self.content, self.layout))

    def to_tuple(self):
        return (self.region.a, self.region.b)


class PhantomSet(object):
    """A keyed set of phantoms on a view. `update` diffs the new list against
    the current one by (region, content, layout) and only adds/erases what
    changed, so unchanged phantoms keep their id (and position)."""

    def __init__(self, view, key=""):
        self.view = view
        self.key = key
        self.phantoms = []

    def update(self, phantoms):
        new = list(phantoms)
        old = self.phantoms
        used = set()
        kept = []
        for p in new:
            match = None
            for i, q in enumerate(old):
                if i in used:
                    continue
                if (q.region == p.region and q.content == p.content
                        and q.layout == p.layout):
                    match = i
                    break
            if match is not None:
                used.add(match)
                q = old[match]
                q.region = p.region
                q.content = p.content
                q.layout = p.layout
                q.on_navigate = p.on_navigate
                kept.append(q)
            else:
                p.id = self.view.add_phantom(self.key, p.region, p.content,
                                             p.layout, p.on_navigate)
                kept.append(p)
        for i, q in enumerate(old):
            if i not in used and q.id is not None:
                self.view.erase_phantom_by_id(q.id)
        self.phantoms = kept


# ---------------------------------------------------------------------------
# View
# ---------------------------------------------------------------------------

_FMT_REF = re.compile(r"\$(?:(\d+)|\{(\d+)\})")


def _compile(pattern, flags):
    if flags & LITERAL:
        pattern = re.escape(pattern)
    rflags = re.MULTILINE
    if flags & IGNORECASE:
        rflags |= re.IGNORECASE
    return re.compile(pattern, rflags)


class View(object):
    """A text buffer view. All state lives in the editor."""

    def __init__(self, view_id):
        self.view_id = view_id

    def _c(self, method, **params):
        return _hl_ipc.call(method, view_id=self.view_id, **params)

    def __eq__(self, other):
        return isinstance(other, View) and other.view_id == self.view_id

    def __ne__(self, other):
        return not self.__eq__(other)

    def __hash__(self):
        return hash(("view", self.view_id))

    def __repr__(self):
        return "View(%d)" % self.view_id

    # -- identity ---------------------------------------------------------

    def id(self):
        return self.view_id

    def buffer(self):
        return Buffer(self.buffer_id())

    def buffer_id(self):
        return self._c("view.buffer_id")

    def is_valid(self):
        return bool(self._c("view.is_valid"))

    def window(self):
        wid = self._c("view.window")
        return Window(wid) if wid else None

    def is_primary(self):
        return bool(self._c("view.is_primary"))

    def clones(self):
        """The other views of this view's buffer (see ``clone_file``)."""
        return [View(i) for i in self._c("view.clones") or []]

    def sheet(self):
        """The Sheet for this view, if displayed in one (text sheets are
        identified by the view handle)."""
        sid = self._c("view.sheet")
        return TextSheet(sid) if sid else None

    def element(self):
        return self._c("view.element")

    # -- file state -------------------------------------------------------

    def file_name(self):
        return self._c("view.file_name")

    def name(self):
        return self._c("view.name") or ""

    def set_name(self, name):
        self._c("view.set_name", name=name)

    def is_dirty(self):
        return bool(self._c("view.is_dirty"))

    def is_read_only(self):
        return bool(self._c("view.is_read_only"))

    def set_read_only(self, value):
        self._c("view.set_read_only", flag=bool(value))

    def is_scratch(self):
        return bool(self._c("view.is_scratch"))

    def set_scratch(self, value):
        self._c("view.set_scratch", flag=bool(value))

    def is_loading(self):
        return bool(self._c("view.is_loading"))

    def encoding(self):
        return self._c("view.encoding")

    def set_encoding(self, encoding):
        self._c("view.set_encoding", encoding=encoding)

    def line_endings(self):
        return self._c("view.line_endings")

    def set_line_endings(self, line_endings):
        self._c("view.set_line_endings", line_endings=line_endings)

    def change_count(self):
        change = _text_change
        if change is not None and change[:2] == (threading.get_ident(), self.view_id):
            return change[2]
        return self._c("view.change_count")

    def symbols(self):
        """The symbols Goto Symbol lists for this view: ``[(Region, name)]``."""
        return [(Region(a, b), name) for (a, b), name in self._c("view.symbols") or []]

    def indexed_symbols(self):
        """The definitions the project index would take from this view:
        ``[(Region, name)]``."""
        return [(Region(a, b), name)
                for (a, b), name in self._c("view.indexed_symbols") or []]

    def indexed_references(self):
        """The references the project index would take from this view:
        ``[(Region, name)]``."""
        return [(Region(a, b), name)
                for (a, b), name in self._c("view.indexed_references") or []]

    def symbol_regions(self):
        """Definitions and references in this view, by position."""
        out = []
        for d in self._c("view.symbol_regions") or []:
            kind = d.get("kind")
            out.append(SymbolRegion(d["name"], Region(*d["region"]), d.get("syntax", ""),
                                    d.get("type", 0), tuple(kind) if kind else None))
        return out

    def change_id(self):
        """Identifies the current state of the buffer, for
        :meth:`transform_region_from`."""
        return (self._c("view.change_count"), 0, 0)

    def transform_region_from(self, region, change_id):
        """``region`` as recorded at ``change_id``, moved through the edits
        made since."""
        a, b = self._c("view.transform_region_from", region=[region.a, region.b],
                       change_count=int(change_id[0]))
        return Region(a, b)

    def clear_undo_stack(self):
        """Forget the undo and redo history; the text and its dirty state stay."""
        self._c("view.clear_undo_stack")

    def overwrite_status(self):
        """True while typing overwrites the next character."""
        return bool(self._c("view.overwrite_status"))

    def set_overwrite_status(self, value):
        self._c("view.set_overwrite_status", flag=bool(value))

    def size(self):
        return self._c("view.size")

    def close(self):
        return bool(self._c("view.close"))

    def retarget(self, new_fname):
        """Change the file path the buffer will save to."""
        self._c("view.retarget", new_fname=new_fname)

    def settings(self):
        return Settings({"view": self.view_id})

    def meta_info(self, key, pt):
        """The syntax-specific preference ``key`` (a ``.tmPreferences``
        setting such as ``"shellVariables"`` or ``"increaseIndentPattern"``)
        at point ``pt``; ``None`` if it is not set."""
        return self._c("view.meta_info", key=key, point=pt)

    # -- text -------------------------------------------------------------

    def substr(self, x):
        """Text of a region, or the single character at a point."""
        if isinstance(x, Region):
            return self._c("view.substr", region=[x.begin(), x.end()])
        if x < 0:
            return "\0"
        return self._c("view.substr", region=[x, x + 1])

    def insert(self, edit, point, text):
        """Insert ``text`` at ``point``; returns the number of characters."""
        return self._c("view.insert", edit_token=edit.edit_token, point=point, text=text)

    def erase(self, edit, region):
        self._c("view.erase", edit_token=edit.edit_token, region=[region.begin(), region.end()])

    def replace(self, edit, region, text):
        self._c("view.replace", edit_token=edit.edit_token,
                region=[region.begin(), region.end()], text=text)

    def run_command(self, cmd, args=None):
        import sublime_plugin
        ps = _pre_save_edit
        if ps is not None and ps[0] == self.view_id and ps[1] is not None:
            if cmd in sublime_plugin._commands["text"]:
                # A plugin text command while on_pre_save runs: run it here
                # with the pre-save edit token (synchronously, like Sublime).
                sublime_plugin.run_pre_save_text_command(self.view_id, cmd, args, ps[1])
                return
        if sublime_plugin.run_own_command(cmd, args, self.view_id >> 32, self.view_id):
            return
        self._c("view.run_command", name=cmd, args=args)

    def sel(self):
        return Selection(self.view_id)

    def has_non_empty_selection_region(self):
        return any(not r.empty() for r in self.sel())

    # -- geometry / navigation -------------------------------------------

    def line(self, x):
        return _region_of(self._c("view.line", region=_rg(x)))

    def full_line(self, x):
        return _region_of(self._c("view.full_line", region=_rg(x)))

    def lines(self, region):
        return _regions_of(self._c("view.lines", region=_rg(region)))

    def split_by_newlines(self, region):
        return _regions_of(self._c("view.split_by_newlines", region=_rg(region)))

    def word(self, x):
        return _region_of(self._c("view.word", region=_rg(x)))

    def classify(self, point):
        return self._c("view.classify", point=point)

    def find_by_class(self, point, forward, classes, separators="", sub_word_boundaries=None):
        """Next point (in the given direction) whose class matches ``classes``."""
        return self._c("view.find_by_class", point=point, forward=bool(forward),
                       classes=classes, separators=separators,
                       sub_word_boundaries=sub_word_boundaries)

    def expand_by_class(self, x, classes, separators="", sub_word_boundaries=None):
        """Grow a point/region outward until both ends land on a point whose
        class matches ``classes`` (characters in ``separators`` are skipped)."""
        return _region_of(self._c("view.expand_by_class", region=_rg(x), classes=classes,
                                  separators=separators,
                                  sub_word_boundaries=sub_word_boundaries))

    def find(self, pattern, start_pt, flags=0):
        """First match at or after ``start_pt``; ``Region(-1, -1)`` if none."""
        return _region_of(self._c("view.find", pattern=pattern, start_point=start_pt, flags=flags))

    def find_all(self, pattern, flags=0, fmt=None, extractions=None):
        """All matches. If ``fmt`` is given (``$1`` style references) the
        expansion of each match is appended to ``extractions``."""
        regions = _regions_of(self._c("view.find_all", pattern=pattern, flags=flags))
        if fmt is None or extractions is None:
            return regions
        text = self.substr(Region(0, self.size()))
        rx = _compile(pattern, flags)
        template = _FMT_REF.sub(lambda m: "\\g<%s>" % (m.group(1) or m.group(2)), fmt)
        for r in regions:
            m = rx.match(text, r.begin())
            if m is None or m.end() != r.end():
                m = rx.fullmatch(text, r.begin(), r.end())
            if m is None:
                extractions.append(text[r.begin():r.end()])
                continue
            try:
                extractions.append(m.expand(template))
            except (re.error, IndexError):
                extractions.append(text[r.begin():r.end()])
        return regions

    def rowcol(self, point):
        row, col = self._c("view.rowcol", point=point)
        return (row, col)

    def rowcol_utf16(self, point):
        """``(row, col)`` with the column in UTF-16 code units."""
        row, col = self.rowcol(point)
        start = self.text_point(row, 0)
        return (row, _utf16_len(self.substr(Region(start, start + col))))

    def rowcol_utf8(self, point):
        """``(row, col)`` with the column in UTF-8 bytes."""
        row, col = self.rowcol(point)
        start = self.text_point(row, 0)
        return (row, len(self.substr(Region(start, start + col)).encode("utf-8")))

    def text_point_utf16(self, row, col, clamp_column=False):
        """The point at ``row`` and UTF-16 column ``col``."""
        return self._text_point_units(row, col, clamp_column, _utf16_len)

    def text_point_utf8(self, row, col, clamp_column=False):
        """The point at ``row`` and UTF-8 byte column ``col``."""
        return self._text_point_units(row, col, clamp_column,
                                      lambda t: len(t.encode("utf-8")))

    def _text_point_units(self, row, col, clamp_column, units):
        start = self.text_point(row, 0)
        text = self.substr(self.line(start))
        used = 0
        for i, ch in enumerate(text):
            if used >= col:
                return start + i
            used += units(ch)
        if clamp_column or used >= col:
            return start + len(text)
        return start + len(text) + (col - used)

    def text_point(self, row, col, clamp_column=False):
        pt = self._c("view.text_point", row=row, col=col)
        if clamp_column:
            line = self.line(pt)
            pt = min(pt, line.end())
        return pt

    # -- scopes / syntax ---------------------------------------------------

    def scope_name(self, point):
        return self._c("view.scope_name", point=point)

    def match_selector(self, point, selector):
        return bool(self._c("view.match_selector", point=point, selector=selector))

    def score_selector(self, point, selector):
        return self._c("view.score_selector", point=point, selector=selector)

    def extract_scope(self, point):
        """Region around ``point`` with the same scope (searched within the
        line only)."""
        return _region_of(self._c("view.extract_scope", point=point))

    def context_backtrace(self, point):
        """The scope stack at ``point``, outermost scope first."""
        return list(self._c("view.context_backtrace", point=point) or [])

    def find_by_selector(self, selector):
        """All regions in the file whose scope matches ``selector`` (adjacent
        matched tokens are merged by the editor)."""
        return _regions_of(self._c("view.find_by_selector", selector=selector))

    def syntax(self):
        d = self._c("view.syntax")
        if not d:
            return None
        return Syntax(d.get("path", ""), d.get("name", ""), d.get("hidden", False),
                      d.get("scope", ""))

    def assign_syntax(self, syntax):
        """Sets the syntax of the view: a Syntax, a resource path
        (``Packages/Rust/Rust.sublime-syntax``) or a scope (``scope:...``)."""
        if isinstance(syntax, Syntax):
            syntax = syntax.path
        self._c("view.assign_syntax", syntax=syntax)

    def set_syntax_file(self, path):
        """Sets the syntax from a syntax definition file's path."""
        self._c("view.assign_syntax", syntax=path)

    # -- status / regions ---------------------------------------------------

    def set_status(self, key, value):
        self._c("view.set_status", key=key, value=value)

    def erase_status(self, key):
        self._c("view.erase_status", key=key)

    def get_status(self, key):
        return self._c("view.get_status", key=key) or ""

    def add_regions(self, key, regions, scope="", icon="", flags=0, annotations=None,
                    annotation_color="", on_navigate=None, on_close=None):
        """Adds the regions under `key`, drawn per `flags`/`scope`/`icon`.
        `annotations` is one minihtml string per region, drawn right-aligned
        at the end of the region's last line with a left border in
        `annotation_color`; `on_navigate(href)` fires on a link click in an
        annotation and `on_close()` when the set is replaced or erased."""
        params = {
            "key": key,
            "regions": [_rg(r) for r in regions],
            "scope": scope,
            "icon": icon,
            "flags": flags,
            "annotations": list(annotations) if annotations else [],
            "annotation_color": annotation_color,
        }
        group = []
        if on_navigate is not None:
            params["navigate_token"] = _new_token(on_navigate, group, False)
        if on_close is not None:
            params["close_token"] = _new_token(on_close, group, True)
        self._c("view.add_regions", **params)

    def get_regions(self, key):
        return _regions_of(self._c("view.get_regions", key=key))

    def erase_regions(self, key):
        self._c("view.erase_regions", key=key)

    # -- viewport -------------------------------------------------------------

    def show(self, location, show_surrounds=True, keep_to_left=True, animate=True):
        self._c("view.show", region=_rg(location), show_surrounds=bool(show_surrounds),
                keep_to_left=bool(keep_to_left), animate=bool(animate))

    def show_at_center(self, location, animate=True):
        self._c("view.show_at_center", region=_rg(location), animate=bool(animate))

    def visible_region(self):
        return _region_of(self._c("view.visible_region"))

    def viewport_position(self):
        x, y = self._c("view.viewport_position")
        return (x, y)

    def set_viewport_position(self, xy, animate=True):
        self._c("view.set_viewport_position", xy=list(xy), animate=bool(animate))

    def viewport_extent(self):
        w, h = self._c("view.viewport_extent")
        return (w, h)

    def layout_extent(self):
        w, h = self._c("view.layout_extent")
        return (w, h)

    def line_height(self):
        return self._c("view.line_height")

    def em_width(self):
        return self._c("view.em_width")

    def text_to_layout(self, point):
        x, y = self._c("view.text_to_layout", point=point)
        return (x, y)

    def layout_to_text(self, xy):
        return self._c("view.layout_to_text", xy=list(xy))

    def text_to_window(self, point):
        x, y = self._c("view.text_to_window", point=point)
        return (x, y)

    def window_to_text(self, xy):
        return self._c("view.window_to_text", xy=list(xy))

    # -- folding / indentation --------------------------------------------------

    def fold(self, x):
        regions = list(x) if isinstance(x, (list, tuple)) and x and isinstance(x[0], Region) \
            else [x]
        return bool(self._c("view.fold", regions=[_rg(r) for r in regions]))

    def unfold(self, x):
        regions = list(x) if isinstance(x, (list, tuple)) and x and isinstance(x[0], Region) \
            else [x]
        return _regions_of(self._c("view.unfold", regions=[_rg(r) for r in regions]))

    def folded_regions(self):
        return _regions_of(self._c("view.folded_regions"))

    def is_folded(self, region):
        return bool(self._c("view.is_folded", region=_rg(region)))

    def indentation_level(self, point):
        return self._c("view.indentation_level", point=point)

    def indented_region(self, point):
        return _region_of(self._c("view.indented_region", point=point))

    # -- phantoms ---------------------------------------------------------------

    def add_phantom(self, key, region, content, layout, on_navigate=None):
        """Adds a phantom under `key` and returns its id. The phantom is
        drawn per `layout` (`LAYOUT_INLINE`/`BELOW`/`BLOCK`); link clicks
        fire `on_navigate(href)`."""
        params = {
            "key": key,
            "region": _rg(region),
            "content": content,
            "layout": layout,
        }
        if on_navigate is not None:
            params["navigate_token"] = _new_token(on_navigate, [], False)
        return self._c("view.add_phantom", **params)

    def erase_phantoms(self, key):
        """Erases every phantom registered under `key`."""
        self._c("view.erase_phantoms", key=key)

    def erase_phantom_by_id(self, phantom_id):
        """Erases the phantom with the given id."""
        self._c("view.erase_phantom_by_id", id=phantom_id)

    def query_phantom(self, phantom_id):
        """The region of the phantom `phantom_id`, mapped to the current
        text (`Region(-1, -1)` when there is no such phantom)."""
        return _region_of(self._c("view.query_phantom", id=phantom_id))

    def query_phantoms(self, ids):
        """The regions of the phantoms `ids`, in order (each `Region(-1,
        -1)` when not found)."""
        return _regions_of(self._c("view.query_phantoms", ids=list(ids)))

    # -- stubs ----------------------------------------------------------------

    def command_history(self, index, modifying_only=False):
        return ("", None, 0)

    def show_popup(self, content, flags=0, location=-1, max_width=320, max_height=240,
                   on_navigate=None, on_hide=None):
        """Show a popup of minihtml `content` at `location` (a point, or -1
        for the caret). `on_navigate(href)` runs when a link is clicked;
        `on_hide()` runs when the popup is hidden."""
        group = []
        params = {
            "content": content,
            "flags": flags,
            "location": location,
            "max_width": max_width,
            "max_height": max_height,
        }
        if on_navigate is not None:
            params["navigate_token"] = _new_token(on_navigate, group, False)
        if on_hide is not None:
            params["hide_token"] = _new_token(on_hide, group, True)
        self._c("view.show_popup", **params)

    def update_popup(self, content):
        """Replace the content of the visible popup."""
        self._c("view.update_popup", content=content)

    def hide_popup(self):
        """Hide the popup (fires `on_hide`)."""
        self._c("view.hide_popup")

    def is_popup_visible(self):
        return bool(self._c("view.is_popup_visible"))

    def is_auto_complete_visible(self):
        return bool(self._c("view.is_auto_complete_visible"))

    def style(self):
        """The color scheme's global colors for this view: ``{"background":
        "#rrggbb", "foreground", "caret"?, "selection"?, ...}``."""
        return dict(self._c("view.style") or {})

    def export_to_html(self, regions=None, minihtml=False, enclosing_tags=False,
                       font_size=True, font_family=True):
        """The text as HTML with the color scheme's styling (``regions``:
        a Region or a list of them, default the whole view). With
        ``enclosing_tags`` the result is wrapped in a ``<div>`` that carries
        the view's colors, font size and font family. The markup suits
        minihtml and browsers alike (``minihtml`` is accepted for
        compatibility)."""
        if regions is None:
            regions = []
        elif isinstance(regions, Region):
            regions = [regions]
        return self._c("view.export_html", regions=[_rg(r) for r in regions],
                       enclosing_tags=bool(enclosing_tags), font_size=bool(font_size),
                       font_family=bool(font_family), minihtml=bool(minihtml))

    def style_for_scope(self, scope):
        """The color scheme's style for ``scope``: ``{"foreground": "#rrggbb",
        "background"?, "bold"?, "italic"?}``."""
        return dict(self._c("view.style_for_scope", scope=scope) or {})


# ---------------------------------------------------------------------------
# Window
# ---------------------------------------------------------------------------

def _view_or_none(vid):
    return View(vid) if vid else None


class Window(object):
    """A top-level editor window."""

    def __init__(self, window_id):
        self.window_id = window_id

    def _c(self, method, **params):
        return _hl_ipc.call(method, window_id=self.window_id, **params)

    def __eq__(self, other):
        return isinstance(other, Window) and other.window_id == self.window_id

    def __ne__(self, other):
        return not self.__eq__(other)

    def __hash__(self):
        return hash(("window", self.window_id))

    def __repr__(self):
        return "Window(%d)" % self.window_id

    def id(self):
        return self.window_id

    def is_valid(self):
        return self.window_id in (_hl_ipc.call("app.windows") or [])

    def settings(self):
        return Settings({"window": self.window_id})

    def active_view(self):
        return _view_or_none(self._c("window.active_view"))

    def views(self, *, include_transient=False):
        """The window's views. The transient (preview) view is left out unless
        ``include_transient``, as in Sublime 4."""
        return [View(v) for v in self._c("window.views",
                                         include_transient=bool(include_transient)) or []]

    def num_groups(self):
        return self._c("window.num_groups")

    def active_group(self):
        return self._c("window.active_group")

    def active_view_in_group(self, group):
        return _view_or_none(self._c("window.active_view_in_group", group=group))

    def views_in_group(self, group):
        return [View(v) for v in self._c("window.views_in_group", group=group) or []]

    def get_view_index(self, view):
        group, index = self._c("window.get_view_index", view_id=view.id())
        return (group, index)

    def set_view_index(self, view, group, index):
        self._c("window.set_view_index", view_id=view.id(), group=group, index=index)

    def set_sheet_index(self, sheet, group, index):
        self._c("window.set_sheet_index", sheet_id=sheet.id(), group=group, index=index)

    def focus_view(self, view):
        self._c("window.focus_view", view_id=view.id())

    def focus_group(self, group):
        self._c("window.focus_group", group=group)

    def new_file(self, flags=0, syntax=""):
        params = {}
        if syntax:
            params["syntax"] = syntax
        return View(self._c("window.new_file", **params))

    def open_file(self, fname, flags=0, group=-1):
        """Open ``fname`` (or select its tab). Text files give a
        :class:`View`; image files open in an :class:`ImageSheet`."""
        vid = self._c("window.open_file", path=fname, flags=flags)
        if vid and str(fname).lower().endswith(_IMAGE_EXTENSIONS) \
                and _hl_ipc.call("sheet.kind", sheet_id=vid) == "image":
            return ImageSheet(vid)
        return View(vid)

    def find_open_file(self, fname, group=-1):
        return _view_or_none(self._c("window.find_open_file", path=fname))

    def run_command(self, cmd, args=None):
        import sublime_plugin
        if sublime_plugin.run_own_command(cmd, args, self.window_id):
            return
        self._c("window.run_command", name=cmd, args=args)

    def folders(self):
        return list(self._c("window.folders") or [])

    def project_file_name(self):
        return self._c("window.project_file_name")

    def project_data(self):
        return self._c("window.project_data")

    def set_project_data(self, data):
        self._c("window.set_project_data", data=data)

    def extract_variables(self):
        return dict(self._c("window.extract_variables") or {})

    def status_message(self, msg):
        self._c("window.status_message", message=str(msg))

    def show_quick_panel(self, items, on_select, flags=0, selected_index=-1,
                         on_highlight=None, placeholder=None):
        """Show a quick panel. ``on_select(index)`` runs on the main thread
        with ``-1`` when cancelled."""
        self._quick_panel(items, on_select, flags, selected_index, on_highlight,
                          placeholder, None)

    def _quick_panel(self, items, on_select, flags, selected_index, on_highlight,
                     placeholder, place):
        """``show_quick_panel``; ``place`` (Hyperlime only, see
        ``hyperlime.show_menu``) is where it opens: None (the top centre),
        ``"pointer"`` or ``"input"``."""
        group = []
        select_token = _new_token(lambda *a: on_select(*a) if on_select else None, group, True)
        params = {
            "items": [_quick_item(i) for i in items],
            "flags": flags,
            "selected_index": selected_index,
            "placeholder": placeholder,
            "token": select_token,
        }
        if place:
            params["place"] = place
        if on_highlight is not None:
            params["highlight_token"] = _new_token(on_highlight, group, False)
        self._c("window.show_quick_panel", **params)

    def show_input_panel(self, caption, initial_text, on_done, on_change, on_cancel):
        """Show an input panel; returns the input view. The input field is a
        widget, not a Document, so there is no input view yet and this
        returns None (handle 0)."""
        group = []
        params = {
            "caption": caption,
            "initial_text": initial_text,
            "done_token": _new_token(lambda *a: on_done(*a) if on_done else None, group, True),
            "cancel_token": _new_token(lambda *a: on_cancel(*a) if on_cancel else None, group, True),
        }
        if on_change is not None:
            params["change_token"] = _new_token(on_change, group, False)
        return _view_or_none(self._c("window.show_input_panel", **params))

    def create_output_panel(self, name, unlisted=False):
        """Create (or get) an output panel: a hidden scratch view shown in
        the bottom panel area by ``show_panel {"panel": "output.NAME"}``.
        The panel is a real editor view (selection, copy, find, syntax,
        ``result_*`` navigation); ``view.element`` is ``"output.NAME"``."""
        return View(self._c("window.create_output_panel", name=name, unlisted=bool(unlisted)))

    def get_output_panel(self, name):
        return self.create_output_panel(name)

    def find_output_panel(self, name):
        return _view_or_none(self._c("window.find_output_panel", name=name))

    def destroy_output_panel(self, name):
        self._c("window.destroy_output_panel", name=name)

    def active_panel(self):
        """The name of the visible panel (``"output.exec"``, ``"find"``, ...),
        or None."""
        return self._c("window.active_panel")

    def panels(self):
        """The names of the window's listed panels (``"output.NAME"``, ...)."""
        return list(self._c("window.panels") or [])

    # -- stubs --------------------------------------------------------------

    def get_layout(self):
        """Deprecated alias of :meth:`layout`."""
        return self.layout()

    def layout(self):
        """The group layout: ``{"cols", "rows", "cells"}``."""
        return self._c("window.layout")

    def set_layout(self, layout):
        """Set the group layout (same shape as :meth:`layout`)."""
        self._c("window.set_layout", layout=layout)

    def sheets(self):
        """All open sheets of the window, in order."""
        return self._sheets(self._c("window.sheets") or [])

    def _sheets(self, ids):
        html = set(self._c("window.html_sheets") or []) if ids else ()
        image = set(self._c("window.image_sheets") or []) if ids else ()
        return [HtmlSheet(i) if i in html else ImageSheet(i) if i in image
                else TextSheet(i) for i in ids]

    def sheets_in_group(self, group):
        """All sheets of ``group``."""
        return self._sheets(self._c("window.sheets_in_group", group=group) or [])

    def active_sheet_in_group(self, group):
        sid = self._c("window.active_sheet_in_group", group=group)
        return self._sheets([sid])[0] if sid else None

    def get_sheet_index(self, sheet):
        group, index = self._c("window.get_view_index", view_id=sheet.id())
        return (group, index)

    def new_html_sheet(self, name, contents, flags=0, group=-1):
        """Open a tab rendering the minihtml ``contents``."""
        sid = self._c("window.new_html_sheet", name=name, contents=contents,
                      flags=flags, group=group)
        return HtmlSheet(sid)

    def select_sheets(self, sheets):
        """Change the selected sheets of the entire window."""
        self._c("window.select_sheets", sheet_ids=[s.id() for s in sheets])

    def active_sheet(self):
        sid = self._c("window.active_sheet_in_group", group=self.active_group())
        return self._sheets([sid])[0] if sid else None

    def selected_sheets_in_group(self, group):
        """The selected sheets of ``group``, in tab order (several after a
        primary+click on tabs or ``select_sheets``)."""
        return self._sheets(self._c("window.selected_sheets_in_group", group=group) or [])

    def promote_sheet(self, sheet):
        """Make ``sheet`` permanent if it is a transient (preview) sheet."""
        if sheet is not None:
            self._c("window.promote_sheet", sheet_id=sheet.id())

    def selected_sheets(self):
        """The selected sheets of every group."""
        out = []
        for group in range(self.num_groups()):
            out.extend(self.selected_sheets_in_group(group))
        return out

    def focus_sheet(self, sheet):
        """Switch to ``sheet``'s tab (and its group)."""
        if sheet is not None:
            self._c("window.focus_view", view_id=sheet.id())

    def _ui_state(self):
        return self._c("window.ui_state") or {}

    def _set_visible(self, part, flag):
        self._c("window.set_ui_visible", part=part, flag=bool(flag))

    def is_sidebar_visible(self):
        return bool(self._ui_state().get("sidebar", False))

    def set_sidebar_visible(self, flag, animate=True):
        self._set_visible("sidebar", flag)

    def is_minimap_visible(self):
        return bool(self._ui_state().get("minimap", False))

    def set_minimap_visible(self, flag):
        self._set_visible("minimap", flag)

    def is_status_bar_visible(self):
        return bool(self._ui_state().get("status_bar", True))

    def set_status_bar_visible(self, flag):
        self._set_visible("status_bar", flag)

    def get_tabs_visible(self):
        return bool(self._ui_state().get("tabs", True))

    def set_tabs_visible(self, flag):
        self._set_visible("tabs", flag)

    def is_menu_visible(self):
        return bool(self._ui_state().get("menu", True))

    def set_menu_visible(self, flag):
        """Recorded and reported by :meth:`is_menu_visible`; the native menu bar
        itself stays."""
        self._set_visible("menu", flag)

    def hwnd(self):
        """The native window handle; 0 off Windows (and not available here)."""
        return 0

    def workspace_file_name(self):
        """The ``.sublime-workspace`` path next to the project file, or None."""
        return self._c("window.workspace_file_name")

    def template_settings(self):
        """Settings kept per window, apart from :meth:`settings`."""
        return Settings({"window": self.window_id, "template": True})

    def transient_sheet_in_group(self, group):
        """The group's preview sheet, or None."""
        sid = self._c("window.transient_in_group", group=group)
        return self._sheets([sid])[0] if sid else None

    def transient_view_in_group(self, group):
        """The group's preview view (a text sheet), or None."""
        return _view_or_none(self._c("window.transient_in_group", group=group,
                                     views_only=True))

    def lookup_symbol_in_index(self, symbol):
        """Definitions of ``symbol`` in the project index."""
        return [_symbol_location_of(d) for d in
                self._c("window.lookup_symbol_in_index", symbol=symbol) or []]

    def lookup_symbol_in_open_files(self, symbol):
        """Definitions of ``symbol`` in the open files."""
        return [_symbol_location_of(d) for d in
                self._c("window.lookup_symbol_in_open_files", symbol=symbol) or []]

    def lookup_references_in_index(self, symbol):
        """References to ``symbol`` in the project index."""
        return [_symbol_location_of(d) for d in
                self._c("window.lookup_references_in_index", symbol=symbol) or []]

    def lookup_references_in_open_files(self, symbol):
        """References to ``symbol`` in the open files."""
        return [_symbol_location_of(d) for d in
                self._c("window.lookup_references_in_open_files", symbol=symbol) or []]

    def symbol_locations(self, sym, source=SYMBOL_SOURCE_ANY, type=SYMBOL_TYPE_ANY,
                         kind_id=KIND_ID_AMBIGUOUS, kind_letter=""):
        """Definitions and/or references of ``sym`` (``source``: index, open
        files or both; ``type``: definitions, references or both), optionally
        only those of one kind."""
        locs = [_symbol_location_of(d) for d in
                self._c("window.symbol_locations", symbol=sym, source=int(source),
                        type=int(type)) or []]
        if kind_id != KIND_ID_AMBIGUOUS or kind_letter:
            locs = [l for l in locs if l.kind and
                    (kind_id == KIND_ID_AMBIGUOUS or l.kind[0] == kind_id) and
                    (not kind_letter or l.kind[1] == kind_letter)]
        return locs

    def bring_to_front(self):
        pass
