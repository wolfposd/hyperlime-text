"""Hyperlime's built-in ``Default.paste_from_history``: the clipboard
history class packages import (Terminus does). Written from how packages use
it, not from Sublime's file; a loose ``Packages/Default/paste_from_history.py``
overrides it.
"""


class ClipboardHistory(object):
    """The most recent clipboard texts, newest first, without duplicates."""

    def __init__(self, limit=15):
        self.limit = limit
        self.items = []

    def push_text(self, text):
        """Remember ``text`` (empty strings are ignored); a repeat moves to the front."""
        if not text:
            return
        if text in self.items:
            self.items.remove(text)
        self.items.insert(0, text)
        del self.items[self.limit:]

    def get(self):
        """``(preview, text)`` pairs, newest first; the preview is the first
        line, shortened, for menus."""
        return [(self._preview(t), t) for t in self.items]

    @staticmethod
    def _preview(text):
        line = text.strip().splitlines()[0] if text.strip() else ""
        return line if len(line) <= 48 else line[:47] + "\u2026"

    def empty(self):
        return not self.items

    def clear(self):
        del self.items[:]

    def __len__(self):
        return len(self.items)
