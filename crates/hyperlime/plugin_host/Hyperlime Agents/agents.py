"""Hyperlime Agents: an LLM chat in the right panel.

Commands (palette entries are in ``Default.sublime-commands``):

* ``agents_new_chat {"backend": name, "cwd": folder}``: a new chat tab
  (default: the ``backend`` setting). A coding agent (ACP) works in a folder:
  the window's only folder, else a picker of its folders, else a menu asking
  where to start (the current file's folder, home, a folder browser in a
  quick panel, a folder dialog, a typed path). ``cwd`` skips the question.
* ``agents_new_chat_with``: pick the backend from a menu first.
* ``agents_stop {"panel": id}``: stop the answer in flight (also the Stop link).
* ``agents_clear_chat {"panel": id}``: empty the transcript and forget the history.
* ``agents_permission {"panel", "request", "option"}``: answer a permission
  request (the links in the transcript).
* ``agents_open_location {"file", "line"}``: open a file from a tool call link.
* ``agents_toggle_tool {"panel", "tool"}``: show all of a tool call's output
  and diffs, or the short form again (the "Show all" link).
* ``agents_chat_option {"panel", "option"}``: the choices of one of a chat's
  settings (the buttons of the settings bar), in a quick panel.
* ``agents_chat_settings``: the chat's settings in a quick panel, then the
  chosen one's choices.
* ``agents_replace_buffer {"text"}``: text command used for agent file writes.
* ``agents_set_api_key``: store the Anthropic API key in the macOS keychain.

Backends live in ``backends/``: ``anthropic_api`` (a key) and ``acp`` (the
ACP agents of the ``acp_agents`` setting, which use their own logins). This
module only wires them to the editor.
"""

import os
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


def open_new_chat(window, name=None, cwd=None):
    """A new chat in ``window`` with the backend ``name`` (default setting).

    A coding agent (ACP) works in a folder: with ``cwd`` unset, a window with
    one folder uses it, several folders give a picker and no folder asks where
    to start. The chat opens once a folder is chosen (not at all when the
    choice is cancelled); returns its controller when it opened at once."""
    try:
        backend = _backend(name)
    except ValueError as exc:
        sublime.error_message("Hyperlime Agents: %s" % (exc,))
        return None
    if getattr(backend, "name", None) != "acp":
        return _open(window, backend, None)
    if cwd:
        cwd = os.path.abspath(os.path.expanduser(cwd))
        if not os.path.isdir(cwd):
            sublime.error_message("Hyperlime Agents: no such folder: %s" % cwd)
            return None
        return _open(window, backend, cwd)
    result = []

    def chosen(folder):
        result.append(_open(window, backend, folder))
    choose_working_dir(window, backend.title, chosen)
    return result[0] if result else None


def _open(window, backend, cwd):
    controller = chat.open_chat(window, backend, cwd)
    controller.panel.show(focus=True)
    return controller


def choose_working_dir(window, title, on_done):
    """Calls ``on_done(folder)`` with the folder an agent should start in;
    never calls it when the user cancels.

    One project folder: that folder. Several: a quick panel of them. None:
    a quick panel offering the active file's folder, the home folder, a
    folder browser, a folder dialog and a typed path."""
    folders = [f for f in window.folders() if os.path.isdir(f)]
    if len(folders) == 1:
        on_done(folders[0])
        return
    if folders:
        items = [[os.path.basename(f.rstrip(os.sep)) or f, chat.home_path(f)]
                 for f in folders]

        def picked(index):
            if index >= 0:
                on_done(folders[index])
        window.show_quick_panel(items, picked,
                                placeholder="Folder for %s to work in" % title)
        return
    _ask_where(window, title, on_done)


def _ask_where(window, title, on_done):
    """The no-folder case: where should the agent start?"""
    view = window.active_view()
    name = view.file_name() if view is not None else None
    file_dir = os.path.dirname(name) if name and os.path.isdir(os.path.dirname(name)) else None
    home = os.path.expanduser("~")
    start = file_dir or home
    options = []  # (item, action)
    if file_dir:
        options.append(([u"Folder of the current file", chat.home_path(file_dir)],
                        lambda: on_done(file_dir)))
    options.append(([u"Home folder", "~"], lambda: on_done(home)))

    options.append(([u"Browse folders\u2026", "Type to filter, Enter to open a folder"],
                    lambda: browse_folders(window, start, on_done)))

    def dialog():
        sublime.select_folder_dialog(lambda folder: folder and on_done(folder),
                                     directory=start)
    options.append(([u"Choose a folder\u2026", "Open a folder dialog"], dialog))
    options.append(([u"Enter a path\u2026", "Type the folder's path"],
                    lambda: _ask_path(window, start, on_done)))

    def picked(index):
        if index >= 0:
            options[index][1]()
    window.show_quick_panel([item for item, _ in options], picked,
                            placeholder="No folder is open: where should %s start?" % title)


def subfolders(folder):
    """The names of the folders in ``folder``, hidden ones last. Raises
    ``OSError`` when it cannot be read."""
    names = []
    with os.scandir(folder) as entries:
        for entry in entries:
            try:
                if entry.is_dir():
                    names.append(entry.name)
            except OSError:
                pass  # e.g. a link that cannot be followed
    return sorted(names, key=lambda n: (n.startswith("."), n.lower(), n))


def browse_folders(window, folder, on_done, select=""):
    """Walks the folders in a quick panel, starting in ``folder``: the first
    row takes the shown folder, the others open the parent or a subfolder.
    Typing filters the names. ``select`` starts on that subfolder, or the
    first one whose name begins with it."""
    folder = os.path.abspath(folder)
    try:
        names = subfolders(folder)
    except OSError as exc:
        names = []
        sublime.status_message("Hyperlime Agents: cannot list %s: %s"
                               % (folder, exc.strerror or exc))
    parent = os.path.dirname(folder)
    # (caption, the folder it opens, the subfolder to select there)
    rows = [("Start in %s" % chat.home_path(folder), None, "")]
    if parent != folder:
        rows.append(("..", parent, os.path.basename(folder)))
    first = len(rows)
    rows.extend((name + os.sep, os.path.join(folder, name), "") for name in names)

    selected = 0
    if select:
        want = select.lower()
        matches = [i for i, name in enumerate(names) if name.lower().startswith(want)]
        if select in names:
            selected = first + names.index(select)
        elif matches:
            selected = first + matches[0]

    def picked(index):
        if index < 0:
            return
        _, target, back = rows[index]
        if target is None:
            on_done(folder)
        else:
            browse_folders(window, target, on_done, back)
    window.show_quick_panel([row[0] for row in rows], picked, selected_index=selected,
                            placeholder="Folder in %s" % chat.home_path(folder))


def _ask_path(window, initial, on_done):
    def done(text):
        folder = os.path.abspath(os.path.expanduser((text or "").strip()))
        if os.path.isdir(folder):
            on_done(folder)
            return
        # Not there, or typed in part: go on from the last folder that exists.
        sublime.status_message("Hyperlime Agents: no such folder: %s" % folder)
        rest = ""
        while not os.path.isdir(folder) and os.path.dirname(folder) != folder:
            folder, rest = os.path.split(folder)
        browse_folders(window, folder, on_done, rest)
    window.show_input_panel("Agent folder:", chat.home_path(initial) if initial else "",
                            done, None, None)


class AgentsNewChatCommand(sublime_plugin.WindowCommand):
    def run(self, backend=None, cwd=None):
        open_new_chat(self.window, backend, cwd)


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


class AgentsToggleToolCommand(sublime_plugin.WindowCommand):
    """Shows all of a tool call's output, or the short form (transcript link)."""

    def run(self, panel=None, tool=None):
        controller = chat.resolve(self.window, panel)
        if controller is not None:
            controller.toggle_tool(tool)


class AgentsOpenLocationCommand(sublime_plugin.WindowCommand):
    def run(self, file, line=None):
        if line:
            # The window's encoded-position flag reads "path:line" as a position.
            self.window.open_file("%s:%d" % (file, int(line)), sublime.ENCODED_POSITION)
        else:
            self.window.open_file(file)


class AgentsChatOptionCommand(sublime_plugin.WindowCommand):
    def run(self, panel=None, option=None, near_pointer=False):
        controller = chat.resolve(self.window, panel)
        if controller is None:
            sublime.status_message("Hyperlime Agents: no chat for that setting")
            return
        controller.choose_option(option, near_pointer=bool(near_pointer))


class AgentsChatSettingsCommand(sublime_plugin.WindowCommand):
    def run(self):
        controller = chat.resolve(self.window)
        if controller is None:
            sublime.status_message("Hyperlime Agents: open a chat first")
            return
        controller.settings_menu()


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
