"""Hyperlime Agents: an LLM chat in the right panel.

Commands (palette entries are in ``Default.sublime-commands``):

* ``agents_new_chat {"backend": name}``: a new chat tab (default: the
  ``backend`` setting).
* ``agents_new_chat_with``: pick the backend from a menu first.
* ``agents_stop {"panel": id}``: stop the answer in flight (also the Stop link).
* ``agents_clear_chat {"panel": id}``: empty the transcript and forget the history.
* ``agents_permission {"panel", "request", "option"}``: answer a permission
  request (the links in the transcript).
* ``agents_open_location {"file", "line"}``: open a file from a tool call link.
* ``agents_replace_buffer {"text"}``: text command used for agent file writes.
* ``agents_set_api_key``: store the Anthropic API key in the macOS keychain.

Backends live in ``backends/``: ``anthropic_api`` (a key) and ``acp`` (the
ACP agents of the ``acp_agents`` setting, which use their own logins). This
module only wires them to the editor.
"""

import sys

import sublime
import sublime_plugin

from . import chat, settings
from .backends import backend_choices, create_backend
from .backends.anthropic_api import keychain_store

NO_KEY_ENV_HELP = (
    "Set the ANTHROPIC_API_KEY environment variable (or ANTHROPIC_AUTH_TOKEN for a "
    "bearer token) and restart Hyperlime. The keychain is used on macOS only."
)


def _backend(name=None):
    return create_backend(name or settings.get("backend"), settings.load(),
                          agents=settings.acp_agents())


def open_new_chat(window, name=None):
    """A new chat in ``window`` with the backend ``name`` (default setting)."""
    try:
        backend = _backend(name)
    except ValueError as exc:
        sublime.error_message("Hyperlime Agents: %s" % (exc,))
        return None
    controller = chat.open_chat(window, backend)
    controller.panel.show(focus=True)
    return controller


class AgentsNewChatCommand(sublime_plugin.WindowCommand):
    def run(self, backend=None):
        open_new_chat(self.window, backend)


class AgentsNewChatWithCommand(sublime_plugin.WindowCommand):
    def run(self):
        choices = backend_choices(settings.acp_agents())

        def on_select(index):
            if index >= 0:
                open_new_chat(self.window, choices[index][0])
        self.window.show_quick_panel([title for _, title in choices], on_select)


class AgentsPermissionCommand(sublime_plugin.WindowCommand):
    def run(self, panel=None, request=None, option=None):
        controller = chat.resolve(self.window, panel)
        if controller is None:
            sublime.status_message("Hyperlime Agents: no chat for that request")
            return
        controller.answer_permission(request, option)


class AgentsOpenLocationCommand(sublime_plugin.WindowCommand):
    def run(self, file, line=None):
        if line:
            # The window's encoded-position flag reads "path:line" as a position.
            self.window.open_file("%s:%d" % (file, int(line)), sublime.ENCODED_POSITION)
        else:
            self.window.open_file(file)


class AgentsReplaceBufferCommand(sublime_plugin.TextCommand):
    """Replaces the whole buffer; the agent's file writes use it (see ``chat``)."""

    def run(self, edit, text):
        self.view.replace(edit, sublime.Region(0, self.view.size()), text)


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
