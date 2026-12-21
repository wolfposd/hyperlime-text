"""Hyperlime Agents: an LLM chat in the right panel.

Commands (palette entries are in ``Default.sublime-commands``):

* ``agents_new_chat``: a new chat tab.
* ``agents_stop {"panel": id}``: stop the answer in flight (also the Stop link).
* ``agents_clear_chat {"panel": id}``: empty the transcript and forget the history.
* ``agents_set_api_key``: store the Anthropic API key in the macOS keychain.

Backends live in ``backends/``; this module only wires them to the editor.
"""

import sys

import sublime
import sublime_plugin

from . import chat, settings
from .backends import create_backend
from .backends.anthropic_api import keychain_store

NO_KEY_ENV_HELP = (
    "Set the ANTHROPIC_API_KEY environment variable (or ANTHROPIC_AUTH_TOKEN for a "
    "bearer token) and restart Hyperlime. The keychain is used on macOS only."
)


def _backend():
    return create_backend(settings.get("backend"), settings.load())


class AgentsNewChatCommand(sublime_plugin.WindowCommand):
    def run(self):
        try:
            backend = _backend()
        except ValueError as exc:
            sublime.error_message("Hyperlime Agents: %s" % (exc,))
            return
        controller = chat.open_chat(self.window, backend)
        controller.panel.show(focus=True)


class AgentsStopCommand(sublime_plugin.WindowCommand):
    def run(self, panel=None):
        controller = chat.resolve(self.window, panel)
        if controller is None:
            sublime.status_message("Hyperlime Agents: no chat to stop")
            return
        controller.stop()


class AgentsClearChatCommand(sublime_plugin.WindowCommand):
    def run(self, panel=None):
        controller = chat.resolve(self.window, panel)
        if controller is None:
            sublime.status_message("Hyperlime Agents: no chat to clear")
            return
        controller.clear()


class AgentsSetApiKeyCommand(sublime_plugin.WindowCommand):
    def run(self):
        if sys.platform != "darwin":
            sublime.message_dialog("Hyperlime Agents stores keys in the macOS keychain only. "
                                   + NO_KEY_ENV_HELP)
            return
        self.window.show_input_panel("Anthropic API key", "", self._save, None, None)

    def _save(self, key):
        key = (key or "").strip()
        if not key:
            return
        # ``security`` may show a keychain prompt, so it runs off the main thread.
        sublime.set_timeout_async(lambda: _store_key(key), 0)


def _store_key(key):  # worker thread
    try:
        keychain_store(key)
    except RuntimeError as exc:
        # Copied out: the name ``exc`` is gone when the handler ends.
        message = "Hyperlime Agents: could not save the key. %s" % (exc,)
        sublime.set_timeout(lambda: sublime.error_message(message), 0)
        return
    sublime.set_timeout(lambda: sublime.status_message(
        "Hyperlime Agents: API key saved to the keychain"), 0)
