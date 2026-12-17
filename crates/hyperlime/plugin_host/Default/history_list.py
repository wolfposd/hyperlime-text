"""Hyperlime's built-in ``Default.history_list``: the jump history that
"back" and "forward" (``jump_back`` / ``jump_forward``) walk. Written from how
packages use it, not from Sublime's file; a loose
``Packages/Default/history_list.py`` overrides it.

The history itself lives in the editor. This module is the Python handle to
it: ``get_jump_history(window_id).push_selection(view)`` records the view's
position as a place to return to, which is what packages that move the caret
themselves (go to definition, find usages) do first. The same is available
as the ``add_jump_record`` text command.
"""

import sublime


class JumpHistory(object):
    """The jump history of one window."""

    def __init__(self, window_id):
        self.window_id = window_id

    def _window(self):
        return sublime.Window(self.window_id)

    def push_selection(self, view, selection=None):
        """Remember ``selection`` (default: the view's current one) as a
        position ``jump_back`` returns to."""
        regions = view.sel() if selection is None else selection
        pairs = [(r.a, r.b) if isinstance(r, sublime.Region) else (r[0], r[1])
                 for r in regions]
        view.run_command("add_jump_record", {"selection": pairs})

    def jump_back(self):
        self._window().run_command("jump_back")

    def jump_forward(self):
        self._window().run_command("jump_forward")


_histories = {}


def get_jump_history(window_id):
    """The :class:`JumpHistory` of window ``window_id``."""
    hist = _histories.get(window_id)
    if hist is None:
        hist = _histories[window_id] = JumpHistory(window_id)
    return hist


def get_jump_history_for_view(view):
    """The :class:`JumpHistory` of the window showing ``view``."""
    window = view.window()
    return get_jump_history(window.id() if window else 0)
