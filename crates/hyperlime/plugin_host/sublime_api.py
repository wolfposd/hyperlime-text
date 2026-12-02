"""A small ``sublime_api`` module for packages that reach past ``sublime``.

Sublime Text's ``sublime`` module is built on a private native module of
this name; a few libraries (mdpopups, LSP) call it directly. Only the
functions such packages are known to use are provided, each forwarding to
the public API. Any other function raises an ``AttributeError`` that names
it, so a package fails at that call and not at load time.
"""

import sublime


def window_new_html_sheet(window_id, name, contents, flags=0, group=-1):
    """Open an HTML sheet in window ``window_id``; returns the sheet id."""
    return sublime.Window(window_id).new_html_sheet(name, contents, flags, group).id()


def html_sheet_set_contents(sheet_id, contents):
    sublime.HtmlSheet(sheet_id).set_contents(contents)


def ui_info():
    """The UI information dict (LSP and friends call this directly)."""
    return sublime.ui_info()


def __getattr__(name):
    if name.startswith("__"):
        raise AttributeError(name)
    raise AttributeError("sublime_api.%s is a private Sublime API that Hyperlime does not provide"
                         % name)
