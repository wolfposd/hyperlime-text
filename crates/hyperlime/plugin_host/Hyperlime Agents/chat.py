"""Chat panels: a ChatController per right-panel chat tab.

The controller owns the transcript and the turn in flight. The backend's
worker thread reports events; they are handed to the editor's main thread
with ``sublime.set_timeout``, where the transcript changes and the page is
re-rendered. Streamed text is re-rendered at most every
``RENDER_INTERVAL_MS``; finished entries cache their HTML.
"""

import os
import re
import webbrowser

import hyperlime
import sublime

from . import markdown
from .backends.base import Done, Error, TextDelta

RENDER_INTERVAL_MS = 100
CONTEXT_CAP_BYTES = 200 * 1024
PANEL_PREFIX = "agents.chat."
PANEL_TITLE = "Claude"
STOP_COMMAND = "agents_stop"

_CONTEXT_RE = re.compile(r"(?<![\w@])@(selection|file)\b")
_chats = {}          # panel id -> ChatController
_input_views = set()  # ids of chat input views (never an editor view)
_numbers = [0]
_clock = [0]


# ---------------------------------------------------------------------------
# Transcript entries and rendering (no editor calls: unit-tested directly)
# ---------------------------------------------------------------------------

class Entry(object):
    """One item of the transcript: a user message, an assistant answer, or a
    notice (``kind`` "error", "refusal" or "info")."""

    def __init__(self, role, text="", notes=(), kind=None):
        self.role = role
        self.text = text
        self.notes = list(notes)
        self.kind = kind
        self.done = False
        self._cache = None

    def html(self):
        if self._cache is not None:
            return self._cache
        page = _render_entry(self)
        if self.done:
            self._cache = page
        return page


def _render_entry(entry):
    if entry.role == "user":
        parts = ["<p><b>You</b></p>",
                 "<p>%s</p>" % "<br>".join(markdown.esc(line)
                                            for line in entry.text.split("\n"))]
        parts += ["<p><i>%s</i></p>" % markdown.esc(note) for note in entry.notes]
        return "".join(parts)
    if entry.role == "assistant":
        if not entry.text.strip():
            return "<p><i>thinking&hellip;</i></p>" if not entry.done else ""
        return "<p><b>Claude</b></p>" + markdown.to_minihtml(entry.text)
    # notice
    if entry.kind == "error":
        label = "Error"
        if entry.notes:
            label += " (%s)" % entry.notes[0]
    elif entry.kind == "refusal":
        label = "Declined"
    else:
        label = None
    text = markdown.esc(entry.text)
    return "<p>%s</p>" % ("<b>%s</b>: %s" % (label, text) if label else "<i>%s</i>" % text)


def build_page(entries, stop_href=None):
    """The minihtml page for ``entries``. ``stop_href`` adds a Stop link at the
    bottom (while a turn runs)."""
    parts = [entry.html() for entry in entries]
    if stop_href:
        parts.append('<p><a href="%s">Stop</a></p>' % markdown.esc(stop_href))
    return "".join(parts)


def stop_href(panel_id):
    """The ``subl:`` link that stops the chat ``panel_id``."""
    return 'subl:%s {"panel":"%s"}' % (STOP_COMMAND, panel_id)


def done_notice(event):
    """A notice for how a turn ended, or None when there is nothing to say."""
    reason = event.stop_reason
    if reason == "refusal":
        return Entry("notice", "The model declined to answer this request.", kind="refusal")
    if reason == "max_tokens":
        return Entry("notice", "The answer stopped at the max_tokens limit. Raise "
                     "max_tokens in the Hyperlime Agents settings for longer answers.",
                     kind="info")
    if reason == "cancelled":
        return Entry("notice", "Stopped.", kind="info")
    return None


# ---------------------------------------------------------------------------
# @selection / @file
# ---------------------------------------------------------------------------

def expand_context(text, view):
    """Replaces ``@selection`` and ``@file`` in ``text`` with the text of
    ``view``'s selection or of the whole buffer, in a ``<selection>`` or
    ``<file>`` element naming the file. Each is capped at 200 KB (cut, and
    marked so). Returns ``(text to send, notes)``; a note says what was
    attached."""
    notes = []

    def repl(m):
        kind = m.group(1)
        if view is None:
            notes.append("no editor view: @%s left out" % kind)
            return "(no editor view)"
        name = os.path.basename(view.file_name() or view.name() or "") or "untitled"
        if kind == "selection":
            parts = [view.substr(r) for r in view.sel() if not r.empty()]
            if not parts:
                notes.append("no selection in %s" % name)
                return "(no selection)"
            body = "\n".join(parts)
        else:
            body = view.substr(sublime.Region(0, view.size()))
        body, truncated = _cap(body)
        label = "%s from %s" % (kind, name)
        notes.append("%s (%s)%s" % (label, _size(body),
                                    ", truncated to 200 KB" if truncated else ""))
        attr = name.replace('"', "'")
        return '\n<%s source="%s">\n%s\n</%s>\n' % (kind, attr, body, kind)

    return _CONTEXT_RE.sub(repl, text), notes


def _cap(body):
    raw = body.encode("utf-8")
    if len(raw) <= CONTEXT_CAP_BYTES:
        return body, False
    return raw[:CONTEXT_CAP_BYTES].decode("utf-8", "ignore") + "\n[truncated]", True


def _size(body):
    n = len(body.encode("utf-8"))
    return "%d B" % n if n < 1024 else "%.1f KB" % (n / 1024.0)


# ---------------------------------------------------------------------------
# The controller
# ---------------------------------------------------------------------------

class ChatController(object):
    """One chat panel: its transcript, its session and the turn in flight."""

    def __init__(self, window, backend, panel_id, title):
        self.window = window
        self.backend = backend
        self.id = panel_id
        self.entries = []
        self.last_used = 0
        self._session = None
        self._current = None   # the assistant entry being streamed
        self._gen = 0          # bumped by clear(): older events are dropped
        self._render_pending = False
        self._closed = False
        self._last_source_id = None
        self.panel = hyperlime.SidePanel.create(
            window, panel_id, title, hyperlime.CHAT,
            on_submit=self._on_submit, on_navigate=self._on_navigate,
            on_close=self._on_close)
        self._input_id = self.panel.input_view().id()
        _input_views.add(self._input_id)
        self.render()

    @property
    def busy(self):
        return self._current is not None

    # -- commands -------------------------------------------------------------

    def stop(self):
        if self.busy and self._session is not None:
            self._session.cancel()

    def clear(self):
        self.stop()
        self._gen += 1
        self._session = None
        self._current = None
        self.entries = []
        self.render()

    def render(self):
        if self._closed:
            return
        href = stop_href(self.id) if self.busy else None
        self.panel.set_html(build_page(self.entries, href))

    # -- panel callbacks (main thread) ------------------------------------------

    def _on_submit(self, text):
        text = (text or "").strip()
        if not text:
            return
        if self.busy:
            sublime.status_message("Hyperlime Agents: still answering; press Stop first")
            return
        expanded, notes = expand_context(text, self._source_view())
        for note in notes:
            if note.startswith("no "):
                sublime.status_message("Hyperlime Agents: " + note)
        if self._session is None:
            self._session = self.backend.start_session({})
        user = Entry("user", text, notes)
        user.done = True
        current = Entry("assistant")
        self.entries.append(user)
        self.entries.append(current)
        self._current = current
        self._touch()
        gen, session = self._gen, self._session

        def on_event(event):  # worker thread
            sublime.set_timeout(lambda: self._on_event(gen, event), 0)

        try:
            session.prompt(expanded, on_event)
        except Exception as exc:  # e.g. SessionBusy after a race; show it, keep going
            self._finish(current, Error(str(exc), "busy"))
            return
        self.render()

    def _on_event(self, gen, event):
        if gen != self._gen or self._current is None:
            return
        current = self._current
        if isinstance(event, TextDelta):
            current.text += event.text
            self._schedule_render()
        elif isinstance(event, Done):
            self._finish(current, None, done_notice(event))
        elif isinstance(event, Error):
            self._finish(current, event)
        # Thinking: the "thinking..." line already shows while no text has come.

    def _finish(self, current, error=None, notice=None):
        current.done = True
        self._current = None
        if not current.text.strip() and current in self.entries:
            self.entries.remove(current)
        if error is not None:
            self.entries.append(Entry("notice", error.message, notes=[error.kind],
                                      kind="error"))
        if notice is not None:
            self.entries.append(notice)
        self.render()

    def _schedule_render(self):
        if self._render_pending:
            return
        self._render_pending = True

        def flush():
            self._render_pending = False
            self.render()
        sublime.set_timeout(flush, RENDER_INTERVAL_MS)

    def _on_navigate(self, href):
        if href.lower().startswith(("http://", "https://", "mailto:")):
            webbrowser.open(href)

    def _on_close(self):
        self._closed = True
        self.stop()
        if _chats.get(self.id) is self:
            del _chats[self.id]
        _input_views.discard(self._input_id)

    # -- helpers ----------------------------------------------------------------

    def _touch(self):
        _clock[0] += 1
        self.last_used = _clock[0]

    def _source_view(self):
        """The editor view that @selection and @file refer to: the active view,
        unless the focus is in a chat input; then the last one used."""
        active = self.window.active_view()
        if active is not None and active.id() not in _input_views:
            self._last_source_id = active.id()
            return active
        if self._last_source_id is not None:
            for view in self.window.views():
                if view.id() == self._last_source_id:
                    return view
        return None


# ---------------------------------------------------------------------------
# Registry
# ---------------------------------------------------------------------------

def open_chat(window, backend):
    """A new chat panel in ``window``; returns its controller."""
    existing = chats_for(window)
    title = PANEL_TITLE if not existing else "%s %d" % (PANEL_TITLE, len(existing) + 1)
    while True:
        _numbers[0] += 1
        panel_id = "%s%d" % (PANEL_PREFIX, _numbers[0])
        if hyperlime.SidePanel.find(window, panel_id) is None:
            break
    controller = ChatController(window, backend, panel_id, title)
    controller._touch()
    _chats[panel_id] = controller
    return controller


def find_chat(panel_id):
    return _chats.get(panel_id)


def chats_for(window):
    wid = window.id()
    return [c for c in _chats.values() if c.window.id() == wid]


def resolve(window, panel_id=None):
    """The chat named ``panel_id``, or else the window's most recently used
    chat. None when there is none."""
    if panel_id:
        controller = _chats.get(str(panel_id))
        return controller if controller is not None and controller.window.id() == window.id() \
            else None
    chats = chats_for(window)
    return max(chats, key=lambda c: c.last_used) if chats else None
