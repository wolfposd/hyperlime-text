"""`/` and `@` completion in the chat input, and `@path` attachments.

Typing ``/`` into an empty input lists the slash commands: the chat's own
(``/clear``) and those the agent named (``available_commands_update``).
Typing ``@`` at the start or after a space lists ``@selection``, ``@file``,
the window's open files and the files under the chat's folder. The pick is
inserted; nothing is sent until Enter.

On send, each ``@path`` naming a file (relative to the chat's folder,
absolute or ``~/``) is attached after the message as a ``<file>`` element
with the file's text: the editor's buffer when it is open, unsaved edits
included. Nothing here calls the editor: the controller passes the
readers in.
"""

import os
import re
import time

TRIGGERS = "/@"             # the input characters that may open a list
LOCAL_COMMANDS = [
    {"name": "clear", "description": "Clear the chat and start a new session", "hint": ""},
]
ATTACH_CAP_BYTES = 200 * 1024
MAX_ATTACHMENTS = 20
WALK_LIMIT = 20000          # files listed for @
WALK_SECONDS = 1.0          # time spent listing them, at most
SKIP_DIRS = {"node_modules", "target", "__pycache__", "venv", "dist", "build",
             "Pods", "DerivedData"}
_PATH_RE = re.compile(r"(?<![\w@])@([^\s@<>\"'`]+)")
_TRAILING = ".,;:!?)]}"
KEYWORDS = ("selection", "file")


# ---------------------------------------------------------------------------
# Triggers
# ---------------------------------------------------------------------------

def trigger(text, caret, previous_size):
    """``"/"`` or ``"@"`` when the edit that left ``text`` (caret at
    ``caret``) typed that character where it starts a completion: ``/`` as
    the whole input, ``@`` at the start or after whitespace. Only a
    one-character insertion counts (``previous_size`` is the length before
    it): typing several carets' worth never opens a list."""
    if len(text) != previous_size + 1 or caret < 1 or caret > len(text):
        return None
    ch = text[caret - 1]
    if ch == "/" and text == "/":
        return "/"
    if ch == "@" and (caret == 1 or text[caret - 2].isspace()):
        return "@"
    return None


# ---------------------------------------------------------------------------
# Slash commands
# ---------------------------------------------------------------------------

def command_list(agent_commands):
    """The chat's own commands, then the agent's (one per name: the chat's
    win)."""
    seen = set()
    out = []
    for command in list(LOCAL_COMMANDS) + list(agent_commands or []):
        name = command.get("name")
        if name and name not in seen:
            seen.add(name)
            out.append(command)
    return out


def command_rows(commands):
    """Quick panel rows: ``["/name hint", "description"]``."""
    rows = []
    for c in commands:
        label = "/" + c["name"] + (" " + c["hint"] if c.get("hint") else "")
        rows.append([label, c.get("description") or ""])
    return rows


def command_text(command):
    """What picking ``command`` leaves in the input: ``/name `` (the space
    lets arguments follow)."""
    return "/%s " % command["name"]


def local_command(text):
    """The chat's own command ``text`` is (``"clear"``), or None."""
    stripped = text.strip()
    for c in LOCAL_COMMANDS:
        if stripped == "/" + c["name"]:
            return c["name"]
    return None


# ---------------------------------------------------------------------------
# Files
# ---------------------------------------------------------------------------

def project_files(root, limit=WALK_LIMIT, seconds=WALK_SECONDS, clock=time.monotonic):
    """The files under ``root`` as paths relative to it (``/`` separated),
    shallow ones first, skipping hidden and build folders; at most ``limit``
    files and about ``seconds`` of walking."""
    if not root or not os.path.isdir(root):
        return []
    deadline = clock() + seconds
    out = []
    level = [root]
    while level and len(out) < limit and clock() < deadline:
        next_level = []
        for folder in level:
            try:
                names = sorted(os.listdir(folder))
            except OSError:
                continue
            for name in names:
                if name.startswith("."):
                    continue
                path = os.path.join(folder, name)
                if os.path.isdir(path):
                    if name not in SKIP_DIRS and not os.path.islink(path):
                        next_level.append(path)
                elif len(out) < limit:
                    out.append(os.path.relpath(path, root).replace(os.sep, "/"))
            if clock() >= deadline:
                break
        level = next_level
    return out


def mention(path, cwd):
    """How ``path`` is written after ``@``: relative to ``cwd`` inside it,
    else with ``~`` for the home directory, else absolute."""
    if cwd:
        prefix = cwd.rstrip(os.sep) + os.sep
        if path.startswith(prefix):
            return path[len(prefix):].replace(os.sep, "/")
    home = os.path.expanduser("~")
    if path.startswith(home + os.sep):
        return "~" + path[len(home):]
    return path


def file_rows(open_paths, cwd, project):
    """``(rows, mentions)`` for the ``@`` list, one line a row:
    ``@selection``, ``@file``, the open files, then the project's other
    files."""
    rows = ["@selection \u2014 the selection in the editor",
            "@file \u2014 the whole file in the editor"]
    mentions = ["selection", "file"]
    seen = set()
    for path in open_paths:
        m = mention(path, cwd)
        if m not in seen:
            seen.add(m)
            rows.append("@%s \u2014 open" % m)
            mentions.append(m)
    for rel in project:
        if rel not in seen:
            seen.add(rel)
            rows.append("@" + rel)
            mentions.append(rel)
    return rows, mentions


def mention_text(name):
    """What picking ``name`` inserts after the typed ``@``."""
    return name + " "


# ---------------------------------------------------------------------------
# Attachments
# ---------------------------------------------------------------------------

def resolve(token, cwd):
    """The absolute path ``@token`` names, if it is a file; trailing
    punctuation is dropped when the token is no file with it. Returns
    ``(path, token)`` with the token that matched, or ``(None, None)``."""
    candidates = [token]
    stripped = token.rstrip(_TRAILING)
    if stripped and stripped != token:
        candidates.append(stripped)
    for cand in candidates:
        path = os.path.expanduser(cand)
        if not os.path.isabs(path):
            if not cwd:
                continue
            path = os.path.join(cwd, path)
        path = os.path.normpath(path)
        if os.path.isfile(path):
            return path, cand
    return None, None


def attach_paths(text, cwd, read, source=None):
    """Finds the ``@path`` mentions of files in ``source`` (default:
    ``text``; the typed message, not what @selection inlined) and appends each
    file once, as ``<file path="...">``, capped at 200 KB. ``read(path)``
    gives the file's text (the buffer when open) or raises OSError /
    UnicodeDecodeError. Returns ``(text to send, notes)``."""
    blocks = []
    notes = []
    seen = set()
    for m in _PATH_RE.finditer(text if source is None else source):
        token = m.group(1)
        if token.rstrip(_TRAILING) in KEYWORDS:
            continue
        path, name = resolve(token, cwd)
        if path is None or path in seen:
            continue
        seen.add(path)
        if len(seen) > MAX_ATTACHMENTS:
            notes.append("more than %d files: @%s left out" % (MAX_ATTACHMENTS, name))
            continue
        try:
            body = read(path)
        except UnicodeDecodeError:
            notes.append("@%s is not text: left out" % name)
            continue
        except OSError as exc:
            notes.append("@%s could not be read: %s" % (name, exc.strerror or exc))
            continue
        body, truncated = cap(body)
        notes.append("%s (%s)%s" % (name, size(body), ", truncated to 200 KB" if truncated else ""))
        blocks.append('<file path="%s">\n%s\n</file>' % (name.replace('"', "'"), body))
    if not blocks:
        return text, notes
    return text + "\n\n" + "\n\n".join(blocks), notes


def cap(body):
    raw = body.encode("utf-8")
    if len(raw) <= ATTACH_CAP_BYTES:
        return body, False
    return raw[:ATTACH_CAP_BYTES].decode("utf-8", "ignore") + "\n[truncated]", True


def size(body):
    n = len(body.encode("utf-8"))
    return "%d B" % n if n < 1024 else "%.1f KB" % (n / 1024.0)
