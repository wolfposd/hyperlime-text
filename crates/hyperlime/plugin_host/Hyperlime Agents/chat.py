"""Chat panels: a ChatController per right-panel chat tab.

The controller owns the transcript and the turn in flight. The backend's
worker thread reports events; they are handed to the editor's main thread
with ``sublime.set_timeout``, where the transcript changes and the page is
re-rendered. Streamed text is re-rendered at most every
``RENDER_INTERVAL_MS``; finished entries cache their HTML.

A turn's transcript is a sequence of entries in the order they happened:
assistant text, tool calls, a plan, permission requests. Text after one of
the others starts a new assistant entry.
"""

import difflib
import itertools
import json
import os
import re
import threading
import time
import webbrowser

import hyperlime
import sublime

from . import completion, editor_mcp, markdown, settings
from .backends.acp import DiskFiles
from .backends.base import (READY, STARTING, Done, Error, Plan, PermissionRequest, TextDelta,
                            Thinking, ToolCall, ToolCallUpdate, apply_options, choice_name)
from .settings import desired_options, remember_option

RENDER_INTERVAL_MS = 100
WORKING_INTERVAL_MS = 250       # how often the spinner turns (and its seconds count on)
SPINNER = "\u25d0\u25d3\u25d1\u25d2"
CONTEXT_CAP_BYTES = 200 * 1024
PANEL_PREFIX = "agents.chat."
PANEL_TITLE = "Claude"          # for a backend without a title
STOP_COMMAND = "agents_stop"
OPEN_COMMAND = "agents_open_location"
PERMISSION_COMMAND = "agents_permission"
OPTION_COMMAND = "agents_chat_option"
REPLACE_COMMAND = "agents_replace_buffer"
EDITOR_TIMEOUT = 30.0           # seconds the agent's file access waits for the editor
TITLE_CHARS = 200
FILES_CACHE_SECONDS = 30.0      # how long the @ file list is reused

# @selection / @file, not the start of a path such as @file.rs or @file/x
_CONTEXT_RE = re.compile(r"(?<![\w@])@(selection|file)(?![\w/\\-]|\.\w)")
_chats = {}          # panel id -> ChatController
_input_views = set()  # ids of chat input views (never an editor view)
_numbers = [0]
_clock = [0]

TOOL_ICONS = {"edit": "\u270e", "delete": "\u2715", "move": "\u2192", "execute": "$"}
CLOSED, OPEN = "\u25b8", "\u25be"  # the chevron of something that folds
TOOL_STATUS_WORDS = {"pending": "pending", "in_progress": "running",
                     "completed": "done", "failed": "failed"}
PLAN_MARKS = {"completed": "\u2611", "in_progress": "\u25d0"}
PLAN_MARK_DEFAULT = "\u2610"


# ---------------------------------------------------------------------------
# Transcript entries and rendering (no editor calls: unit-tested directly)
# ---------------------------------------------------------------------------

class Entry(object):
    """One item of the transcript. ``role`` is "user", "assistant", "tool",
    "thinking", "plan", "permission" or "notice" (``kind`` "error", "refusal"
    or "info"). ``data`` holds what the other roles render. ``turn`` is the
    ``Turn`` it came in (None: always shown as it is)."""

    def __init__(self, role, text="", notes=(), kind=None, data=None, turn=None):
        self.role = role
        self.text = text
        self.notes = list(notes)
        self.kind = kind
        self.data = dict(data or {})
        self.turn = turn
        self.done = False
        self._cache = {}

    def html(self, step=False):
        """``step``: as one of the steps before the answer (text only)."""
        page = self._cache.get(step)
        if page is None:
            page = _render_step_text(self) if step and self.role == "assistant" \
                else _render_entry(self)
            if self.done:
                self._cache[step] = page
        return page

    def changed(self):
        """Call after changing ``data``: the cached HTML is stale."""
        self._cache = {}


class Turn(object):
    """One question's work: what came before the answer folds into one line."""

    def __init__(self, turn_id, panel_id):
        self.id = turn_id
        self.panel = panel_id
        self.seconds = None  # how long it took; None while it runs
        self.open = False    # whether all its steps are shown


# The page's stylesheet. Colours come from the colour scheme's minihtml
# variables, so the chat follows light and dark schemes.
STYLE = """<style>
html {
  --muted: color(var(--foreground) alpha(0.55));
  --soft: color(var(--foreground) alpha(0.06));
  --line: color(var(--foreground) alpha(0.14));
}
body { padding: 2px 12px 16px 12px; line-height: 1.4; }
.role { font-size: 0.8em; font-weight: bold; color: var(--muted); margin: 16px 0 4px 0; }
.role-ai { color: var(--accent); }
.bubble { background-color: var(--soft); border-radius: 8px; padding: 7px 10px; }
.bubble p { margin: 0; }
.note { font-size: 0.85em; color: var(--muted); margin: 4px 0 0 0; }
.answer p { margin: 0.45em 0; }
h1 { font-size: 1.3em; margin: 0.8em 0 0.4em 0; }
h2 { font-size: 1.15em; margin: 0.8em 0 0.4em 0; }
h3, h4, h5, h6 { font-size: 1.0em; margin: 0.7em 0 0.3em 0; }
code { background-color: var(--soft); font-size: 0.9em; }
pre { background-color: var(--soft); border: 1px solid var(--line); border-radius: 6px;
      padding: 8px 10px; margin: 0.6em 0; white-space: pre-wrap; }
pre code { background-color: transparent; font-size: 0.88em; }
blockquote { border-left: 3px solid var(--line); padding: 0 0 0 10px; color: var(--muted);
             margin: 0.5em 0; }
.hr { border-top: 1px solid var(--line); margin: 10px 0; }
.thinking { color: var(--muted); font-style: italic; margin: 6px 0; }
.tool { font-size: 0.9em; color: var(--muted); margin: 0; }
.fold { color: var(--muted); text-decoration: none; }
.chevron { font-size: 1.6em; line-height: 1; color: var(--foreground); }
.worked { font-size: 0.9em; margin: 14px 0 4px 0; }
.steps { border-left: 2px solid var(--line); padding: 0 0 0 8px; margin: 4px 0; }
.step-text { font-size: 0.9em; color: var(--muted); margin: 3px 0; }
.step-text p { margin: 3px 0; }
.detail { padding: 2px 0 4px 12px; }
.links { margin: 2px 0 0 0; }
.tool-icon { color: var(--foreground); }
.st-pending { color: var(--orangish); }
.st-running { color: var(--bluish); }
.st-done { color: var(--greenish); }
.st-failed { color: var(--redish); }
.card { border: 1px solid var(--line); border-radius: 8px; padding: 8px 10px; margin: 10px 0; }
.card-title { font-size: 0.8em; font-weight: bold; color: var(--muted); margin: 0 0 4px 0; }
.plan-done { color: var(--muted); }
.ask { border-left: 3px solid var(--orangish); }
.error { border-left: 3px solid var(--redish); }
.info { color: var(--muted); font-style: italic; margin: 8px 0; }
.buttons { margin: 8px 0 0 0; }
.actions { margin-top: 6px; }
.btn { display: inline-block; padding: 2px 10px; border: 1px solid var(--line);
       border-radius: 5px; margin: 0 6px 0 0; text-decoration: none; color: var(--foreground); }
.btn-primary { background-color: var(--accent); border-color: var(--accent);
               color: var(--background); }
.stop { margin: 10px 0 0 0; }
.working { font-size: 0.85em; color: var(--muted); }
.out { font-family: monospace; font-size: 0.9em; color: var(--foreground);
       background-color: var(--soft); border-radius: 4px; padding: 4px 0; margin: 4px 0 0 0; }
.out div { white-space: pre-wrap; padding: 0 8px; }
.o-err { color: var(--redish); }
.d-add { background-color: color(var(--greenish) alpha(0.16)); }
.d-del { background-color: color(var(--redish) alpha(0.16)); }
.d-hunk { color: var(--muted); }
.more { font-size: 0.9em; margin: 2px 0 0 0; }
.header { font-size: 0.8em; color: var(--muted); margin: 8px 0 0 0; }
.bar { margin: 0 0 8px 0; }
.opt { font-size: 0.85em; display: inline-block; padding: 1px 8px; border: 1px solid var(--line);
       border-radius: 8px; margin-right: 6px; color: var(--foreground); text-decoration: none; }
.opt-busy { color: var(--muted); }
.starting { color: var(--foreground); }
.spin { color: var(--accent); }
</style>"""


def _render_entry(entry):
    if entry.role == "user":
        body = "<br>".join(markdown.esc(line) for line in entry.text.split("\n"))
        notes = "".join('<div class="note">%s</div>' % markdown.esc(note)
                        for note in entry.notes)
        return ('<div class="role">You</div><div class="bubble"><p>%s</p>%s</div>'
                % (body, notes))
    if entry.role == "assistant":
        if not entry.text.strip():
            return '<div class="thinking">thinking\u2026</div>' if not entry.done else ""
        label = entry.data.get("label") or PANEL_TITLE
        return ('<div class="role role-ai">%s</div><div class="answer">%s</div>'
                % (markdown.esc(label), markdown.to_minihtml(entry.text)))
    if entry.role == "tool":
        return _render_tool(entry.data)
    if entry.role == "thinking":
        return _render_thinking(entry)
    if entry.role == "plan":
        return _render_plan(entry.data)
    if entry.role == "permission":
        return _render_permission(entry.data)
    # notice
    text = markdown.esc(entry.text).replace("\n", "<br>")
    if entry.kind in ("error", "refusal"):
        label = "Error" if entry.kind == "error" else "Declined"
        if entry.kind == "error" and entry.notes:
            label += " (%s)" % markdown.esc(entry.notes[0])
        if entry.kind == "error" and entry.notes and entry.notes[0] == "no_node" \
                and "Install Node.js" in entry.text:
            text += ('<div class="actions"><a class="btn" href="subl:install_node">'
                     'Install Node.js</a></div>')
        return ('<div class="card error"><div class="card-title">%s</div>%s</div>'
                % (label, text))
    return '<div class="info">%s</div>' % text


TOOL_TEXT_LINES = 12     # output lines shown before "Show all"
TOOL_DIFF_LINES = 40     # diff lines shown before "Show all"
TOOL_MAX_LINES = 2000    # never more than this, even when shown in full
TOOL_ROW_CHARS = 90      # the title in a tool call's one line
LIVE_STEPS = 6           # steps shown while the agent works; older ones fold
TOGGLE_COMMAND = "agents_toggle_tool"
TOGGLE_TURN_COMMAND = "agents_toggle_turn"
_FENCE_RE = re.compile(r"^\s*(`{3,}|~{3,})[^\n]*\n(.*?)\n?\1\s*$", re.S)


def unfence(text):
    """``text`` without one fence around all of it (agents send command
    output as a fenced block)."""
    m = _FENCE_RE.match(text)
    return m.group(2) if m else text


def diff_lines(old, new):
    """``(kind, text)`` rows of a compact diff from ``old`` (None: a new file)
    to ``new``; kind is "add", "del", "ctx" or "hunk" (text: the new line
    number)."""
    if old is None:
        return [("add", line) for line in new.splitlines()]
    rows = []
    for line in difflib.unified_diff(old.splitlines(), new.splitlines(), n=2, lineterm=""):
        if line.startswith(("---", "+++")):
            continue
        if line.startswith("@@"):
            m = re.match(r"@@ -\d+(?:,\d+)? \+(\d+)", line)
            rows.append(("hunk", m.group(1) if m else ""))
        elif line.startswith("+"):
            rows.append(("add", line[1:]))
        elif line.startswith("-"):
            rows.append(("del", line[1:]))
        else:
            rows.append(("ctx", line[1:]))
    return rows


def _rows_html(rows, limit, tail, toggle):
    """``rows`` of ``(css class, text)`` in an output box, cut to ``limit``
    rows (the last ones when ``tail``) with a "Show all" link (``toggle``)."""
    hidden = 0
    if limit is not None and len(rows) > limit:
        hidden = len(rows) - limit
        rows = rows[-limit:] if tail else rows[:limit]
    elif len(rows) > TOOL_MAX_LINES:
        rows = rows[:TOOL_MAX_LINES]
    body = "".join('<div class="%s">%s</div>' % (cls, markdown.esc(text) or "&nbsp;")
                   for cls, text in rows)
    more = ""
    if hidden and toggle:
        more = '<div class="more"><a href="%s">Show all (%d more line%s)</a></div>' % (
            markdown.esc(toggle), hidden, "" if hidden == 1 else "s")
    elif toggle:
        more = '<div class="more"><a href="%s">Show less</a></div>' % markdown.esc(toggle)
    return '<div class="out">%s</div>%s' % (body, more)


def _render_tool_content(data):
    """The output and diffs of a tool call."""
    kind, failed = data.get("kind"), data.get("status") == "failed"
    expanded = data.get("expanded", False)
    toggle = None
    if data.get("panel") and data.get("id"):
        toggle = _command_href(TOGGLE_COMMAND, {"panel": data["panel"], "tool": data["id"],
                                                "output": True})
    parts = []
    for item in data.get("content") or []:
        if item.get("type") == "diff":
            rows = []
            for row_kind, text in diff_lines(item.get("old"), item.get("new") or ""):
                if row_kind == "hunk":
                    rows.append(("d-hunk", "\u22ef line %s" % text))
                else:
                    mark = {"add": "+", "del": "-", "ctx": " "}[row_kind]
                    rows.append(("d-" + row_kind, mark + " " + text))
            if not rows:
                continue
            limit = None if expanded else TOOL_DIFF_LINES
            parts.append(_rows_html(rows, limit, False,
                                    toggle if len(rows) > TOOL_DIFF_LINES else None))
        elif item.get("type") == "text":
            text = unfence(item.get("text") or "").rstrip("\n")
            if not text.strip():
                continue
            rows = [("o-err" if failed else "o-line", line) for line in text.split("\n")]
            limit = None if expanded else TOOL_TEXT_LINES
            # a command's end matters most, a file's or page's start
            parts.append(_rows_html(rows, limit, kind == "execute" or failed,
                                    toggle if len(rows) > TOOL_TEXT_LINES else None))
    return "".join(parts)


def _chevron(is_open):
    return '<span class="chevron">%s</span>' % (OPEN if is_open else CLOSED)


def _step_row(data, label, extra=""):
    """A step's one line: a chevron and ``label`` (HTML), a link that opens it."""
    text = "%s %s" % (_chevron(data.get("open")), label)
    if data.get("panel") and data.get("id"):
        href = _command_href(TOGGLE_COMMAND, {"panel": data["panel"], "tool": data["id"]})
        text = '<a class="fold" href="%s">%s</a>' % (markdown.esc(href), text)
    return text + extra


def tool_input(data):
    """What a tool call was asked to do, as lines: the command, or its
    arguments (long ones cut). Empty for edits, whose diff says it."""
    given = data.get("input")
    if not isinstance(given, dict) or any(i.get("type") == "diff"
                                          for i in data.get("content") or []):
        return []
    command = given.get("command")
    if isinstance(command, list):
        command = " ".join(str(c) for c in command)
    if isinstance(command, str) and command.strip():
        lines = command.strip().split("\n")
        return ["$ " + lines[0]] + ["  " + line for line in lines[1:]]
    return ["%s: %s" % (key, _shorten(value if isinstance(value, str) else json.dumps(value)))
            for key, value in given.items() if value not in (None, "", [], {})]


def _render_tool(data):
    """One line; when open, also the command and its result."""
    title = data.get("title") or "Tool call"
    row = " ".join(title.split())
    if len(row) > 2 and row[0] == row[-1] == "`" and "`" not in row[1:-1]:
        row = row[1:-1]
    icon = TOOL_ICONS.get(data.get("kind"))
    label = markdown.esc(_shorten(row, TOOL_ROW_CHARS))
    if icon:
        label = '<span class="tool-icon">%s</span> %s' % (icon, label)
    extra = ""
    kinds = [kind for item in data.get("content") or [] if item.get("type") == "diff"
             for kind, _ in diff_lines(item.get("old"), item.get("new") or "")]
    if kinds:
        extra += (' <span class="st-done">+%d</span> <span class="st-failed">-%d</span>'
                  % (kinds.count("add"), kinds.count("del")))
    status = TOOL_STATUS_WORDS.get(data.get("status"), "pending")
    if status != "done":
        extra += ' <span class="st-%s">%s</span>' % (status, status)
    parts = ['<div class="tool">', _step_row(data, label, extra)]
    if data.get("open"):
        parts.append('<div class="detail">')
        links = ['<a href="%s">%s</a>' % (markdown.esc(href), markdown.esc(text))
                 for text, href in data.get("locations", [])]
        if links:
            parts.append('<div class="links">%s</div>' % " ".join(links))
        asked = tool_input(data)
        if asked:
            parts.append(_rows_html([("o-line", line) for line in asked], None, False, None))
        result = _render_tool_content(data)
        if not result and status in ("done", "failed"):
            result = '<div class="note">No output</div>'
        parts.append(result + "</div>")
    parts.append("</div>")
    return "".join(parts)


def _render_thinking(entry):
    body = ""
    if entry.data.get("open"):
        body = '<div class="detail">%s</div>' % markdown.to_minihtml(entry.text)
    label = "Thinking" if entry.done else "Thinking\u2026"
    return '<div class="tool">%s%s</div>' % (_step_row(entry.data, label), body)


def _render_step_text(entry):
    if not entry.text.strip():
        return ""
    return '<div class="step-text">%s</div>' % markdown.to_minihtml(entry.text)


def _render_turn(turn, entries, asking):
    """A question's work and its answer. While it runs: its last steps, a
    line each, then the text being written. Afterwards: "Worked for 1m 10s",
    which opens to all steps, and the answer (the last text)."""
    running = turn.seconds is None
    texts = [e for e in entries if e.role == "assistant"
             and (e.text.strip() or (running and not e.done))]
    answer = texts[-1] if texts and not (running and texts[-1].done) else None
    # Never folded: what needs the user, and the plan while it is worked on.
    shown = [e for e in entries if e.role == "notice"
             or (e.role == "permission" and e.data.get("chosen") is None)
             or (running and e.role == "plan")]
    steps = [e for e in entries if e is not answer and e not in shown
             and (e.role != "assistant" or e.text.strip())]
    parts = []
    href = markdown.esc(_command_href(TOGGLE_TURN_COMMAND, {"panel": turn.panel,
                                                            "turn": turn.id}))
    chevron = _chevron(turn.open)
    fold = None
    visible = steps
    if not running:
        fold = "Worked for %s %s" % (duration(max(1, turn.seconds)), chevron)
        visible = steps if turn.open else []
    elif len(steps) > LIVE_STEPS + 1:  # not a line that hides one line
        older = len(steps) - LIVE_STEPS
        fold = "%d earlier steps %s" % (older, chevron)
        visible = steps if turn.open else steps[-LIVE_STEPS:]
    if fold and steps:
        parts.append('<div class="worked"><a class="fold" href="%s">%s</a></div>' % (href, fold))
    if visible:
        parts.append('<div class="steps">%s</div>' % "".join(e.html(step=True) for e in visible))
    parts += [e.html() for e in shown]
    if answer is not None:
        # No "thinking..." while the agent waits for a permission answer, or
        # right below a step that says so.
        thinking = steps and steps[-1].role == "thinking" and not steps[-1].done
        if answer.text.strip() or not (asking or thinking):
            parts.append(answer.html())
    return "".join(parts)


def _render_plan(data):
    rows = []
    for item in data.get("entries", []):
        status = item.get("status")
        mark = PLAN_MARKS.get(status, PLAN_MARK_DEFAULT)
        text = markdown.esc(item.get("content") or "")
        if status == "completed":
            text = '<span class="plan-done">%s</span>' % text
        rows.append("%s %s" % (mark, text))
    return '<div class="card"><div class="card-title">Plan</div>%s</div>' % "<br>".join(rows)


def _render_permission(data):
    title = markdown.esc(data.get("title") or "")
    if data.get("chosen") is not None:
        cls = "st-failed" if str(data.get("chosen_kind", "")).startswith("reject") else "st-done"
        return ('<div class="tool">Permission: %s &nbsp;<span class="%s">%s</span></div>'
                % (title, cls, markdown.esc(data["chosen"])))
    links = []
    for opt in data.get("options", []):
        cls = "btn btn-primary" if opt.get("kind") == "allow_once" else "btn"
        links.append('<a class="%s" href="%s">%s</a>' % (
            cls, markdown.esc(permission_href(data["panel"], data["request"], opt["id"])),
            markdown.esc(opt.get("name") or opt["id"])))
    return ('<div class="card ask"><div class="card-title">Allow?</div>%s'
            '<div class="buttons">%s</div></div>' % (title, "".join(links)))


def option_bar(panel_id, options, pending=(), starting=None, status=None, elapsed=None):
    """The settings bar: a button per option (its name and current value), or
    "Starting <starting>..." (or ``status``) while the agent starts, with a
    spinner and the ``elapsed`` seconds when given.
    ``pending`` are the ids of options being changed (shown without a link).
    None when there is nothing to show."""
    if starting is not None:
        text = status or "Starting %s\u2026" % starting
        text = markdown.esc(text)
        if elapsed is not None:
            text = "%s%s %s" % (spinner(elapsed), text, duration(elapsed))
        return '<div class="bar"><span class="starting">%s</span></div>' % text
    if not options:
        return None
    buttons = []
    for option in options:
        if option["id"] in pending:
            buttons.append('<span class="opt opt-busy">%s: \u2026</span>'
                           % markdown.esc(option["name"]))
            continue
        text = "%s: %s \u25be" % (option["name"], choice_name(option))
        href = _command_href(OPTION_COMMAND, {"panel": panel_id, "option": option["id"],
                                              "near_pointer": True})
        buttons.append('<a class="opt" href="%s">%s</a>'
                       % (markdown.esc(href), markdown.esc(text)))
    return '<div class="bar">%s</div>' % "".join(buttons)


def spinner(elapsed):
    """The spinner as it looks after ``elapsed`` seconds."""
    frame = int(max(0, elapsed) * 1000 / 250) % len(SPINNER)
    return '<span class="spin">%s</span> ' % SPINNER[frame]


def duration(seconds):
    """``seconds`` as "8s", "1m 10s" or "1h 2m"."""
    seconds = max(0, int(seconds))
    if seconds < 60:
        return "%ds" % seconds
    if seconds < 3600:
        return "%dm %ds" % divmod(seconds, 60)
    return "%dh %dm" % (seconds // 3600, seconds % 3600 // 60)


def build_page(entries, stop_href=None, header=None, bar=None, elapsed=None):
    """The minihtml page for ``entries``. ``bar`` (see ``option_bar``) comes
    first; ``stop_href`` adds a Stop button at the bottom (while a turn runs),
    with how long the turn has run (``elapsed`` seconds) next to it;
    ``header`` is a muted line at the top."""
    asking = any(e.role == "permission" and e.data.get("chosen") is None for e in entries)
    parts = [STYLE]
    if bar:
        parts.append(bar)
    if header:
        parts.append('<div class="header">%s</div>' % markdown.esc(header))
    for turn, group in itertools.groupby(entries, key=lambda e: e.turn):
        if turn is None:
            parts += [entry.html() for entry in group]
        else:
            parts.append(_render_turn(turn, list(group), asking))
    if stop_href:
        working = ""
        if elapsed is not None:
            text = ("Waiting for your answer (%s)" if asking else "Working for %s\u2026")
            working = ('<span class="working">%s%s</span>'
                       % ("" if asking else spinner(elapsed), text % duration(elapsed)))
        parts.append('<div class="stop"><a class="btn" href="%s">Stop</a>%s</div>'
                     % (markdown.esc(stop_href), working))
    return "".join(parts)


def _command_href(command, args):
    return "subl:%s %s" % (command, json.dumps(args, separators=(",", ":"), sort_keys=True))


def stop_href(panel_id):
    """The ``subl:`` link that stops the chat ``panel_id``."""
    return _command_href(STOP_COMMAND, {"panel": panel_id})


def permission_href(panel_id, request_id, option_id):
    """The ``subl:`` link that answers permission request ``request_id``."""
    return _command_href(PERMISSION_COMMAND, {"panel": panel_id, "request": request_id,
                                              "option": option_id})


def open_href(path, line=None):
    """The ``subl:`` link that opens ``path`` (at ``line`` when given)."""
    args = {"file": path}
    if line:
        args["line"] = line
    return _command_href(OPEN_COMMAND, args)


def done_notice(event):
    """A notice for how a turn ended, or None when there is nothing to say."""
    reason = event.stop_reason
    if reason == "refusal":
        return Entry("notice", "The model declined to answer this request.", kind="refusal")
    if reason == "max_tokens":
        return Entry("notice", "The answer stopped at the max_tokens limit. Raise "
                     "max_tokens in the Hyperlime Agents settings for longer answers.",
                     kind="info")
    if reason == "max_turn_requests":
        return Entry("notice", "The agent stopped after too many steps in one turn.",
                     kind="info")
    if reason == "cancelled":
        return Entry("notice", "Stopped.", kind="info")
    return None


def display_path(path, cwd):
    """``path`` relative to ``cwd`` when it is inside it, else ``path``."""
    if cwd:
        prefix = cwd.rstrip(os.sep) + os.sep
        if path.startswith(prefix):
            return path[len(prefix):]
    return path


def location_links(locations, cwd):
    """``(label, href)`` for each ``{"path", "line"}`` location."""
    links = []
    for loc in locations:
        path = loc.get("path")
        if not path:
            continue
        line = loc.get("line")
        label = display_path(path, cwd) + (":%d" % line if line else "")
        links.append((label, open_href(path, line)))
    return links


def _shorten(text, limit=TITLE_CHARS):
    text = " ".join((text or "").split())
    return text if len(text) <= limit else text[:limit - 1] + "\u2026"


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
# The agent's view of the editor (main thread work, called from the backend)
# ---------------------------------------------------------------------------

def run_on_main(fn, timeout=EDITOR_TIMEOUT):
    """Runs ``fn`` on the editor's main thread and returns its result. Called
    from a backend thread; raises what ``fn`` raised, or RuntimeError when the
    editor does not answer in ``timeout`` seconds."""
    done = threading.Event()
    box = {}

    def task():
        try:
            box["result"] = fn()
        except Exception as exc:
            box["error"] = exc
        finally:
            done.set()
    sublime.set_timeout(task, 0)
    if not done.wait(timeout):
        raise RuntimeError("the editor did not answer in time")
    if "error" in box:
        raise box["error"]
    return box.get("result")


def home_path(path):
    """``path`` with the home directory shown as ``~``."""
    home = os.path.expanduser("~")
    if path == home:
        return "~"
    if path.startswith(home + os.sep):
        return "~" + path[len(home):]
    return path


def working_dir(window):
    """The project directory the agent works in: the window's first folder,
    else the directory of the active file, else the home directory."""
    folders = window.folders()
    if folders and os.path.isdir(folders[0]):
        return folders[0]
    view = window.active_view()
    name = view.file_name() if view is not None else None
    if name and os.path.isdir(os.path.dirname(name)):
        return os.path.dirname(name)
    return os.path.expanduser("~")


def adapters_dir():
    """Where the agents' npm adapters are installed (see
    ``backends.npm_adapters``): the editor's cache, as they can be
    installed again at any time. None without a cache folder (in tests): a
    relative path would install into the current directory."""
    cache = sublime.cache_path()
    return os.path.join(cache, "Hyperlime Agents", "adapters") if cache else None


def installed_node():
    """What ``hyperlime.node_path()`` says (the Node.js "Install Node.js"
    downloaded), asked on the main thread; None when the editor does not
    answer. Called from a backend thread."""
    try:
        return run_on_main(hyperlime.node_path, timeout=5.0)
    except Exception:
        return None


class EditorFiles(object):
    """The agent's file access through the editor. A file open in a view is
    read from its buffer (unsaved edits included); a write replaces the whole
    buffer and saves it, so the change is undoable and the disk agrees. Other
    files are read and written on disk. Called from a backend thread."""

    def __init__(self, window):
        self.window = window

    def read_text(self, path):
        text = run_on_main(lambda: self._buffer_text(path))
        return DiskFiles().read_text(path) if text is None else text

    def write_text(self, path, content):
        if not run_on_main(lambda: self._replace_buffer(path, content)):
            DiskFiles().write_text(path, content)

    def _view(self, path):  # main thread
        target = _same_file_key(path)
        for view in self.window.views():
            name = view.file_name()
            if name and _same_file_key(name) == target:
                return view
        return None

    def _buffer_text(self, path):  # main thread
        view = self._view(path)
        if view is None:
            return None
        return view.substr(sublime.Region(0, view.size()))

    def _replace_buffer(self, path, content):  # main thread
        view = self._view(path)
        if view is None:
            return False
        view.run_command(REPLACE_COMMAND, {"text": content})
        view.run_command("save")
        return True


def _same_file_key(path):
    return os.path.normcase(os.path.realpath(path))


# ---------------------------------------------------------------------------
# The controller
# ---------------------------------------------------------------------------

class ChatController(object):
    """One chat panel: its transcript, its session and the turn in flight."""

    def __init__(self, window, backend, panel_id, title, cwd=None):
        self.window = window
        self.backend = backend
        self.id = panel_id
        self.label = backend.title or PANEL_TITLE
        self.entries = []
        self.last_used = 0
        self._session = None
        self._cwd = cwd        # the agent's working directory (None: chosen on first use)
        self._current = None   # the assistant entry being streamed (None when idle)
        self._started = 0.0    # when the turn in flight began (time.monotonic)
        self._turn = None      # the Turn of the last question
        self._turn_count = 0
        self._opened = 0.0     # when the session was started (time.monotonic)
        self._ticking = False  # a _tick is due
        self._tools = {}       # tool call id -> tool entry
        self._thinking = None  # the thinking entry being streamed
        self._step_count = 0   # numbers the thinking entries
        self._plan = None      # the plan entry of this turn
        self._permissions = {}  # request id -> (PermissionRequest, permission entry)
        self._gen = 0          # bumped by clear(): older events are dropped
        self._render_pending = False
        self._closed = False
        self._last_source_id = None
        self._pending_options = set()  # ids of options being changed
        self._files_cache = None       # (time, files under the folder) for @
        self.panel = hyperlime.SidePanel.create(
            window, panel_id, title, hyperlime.CHAT,
            on_submit=self._on_submit, on_navigate=self._on_navigate,
            on_close=self._on_close, on_trigger=self._on_trigger,
            triggers=completion.TRIGGERS)
        self._input_id = self.panel.input_view().id()
        _input_views.add(self._input_id)
        self._ensure_session()  # an agent starts now, so its settings are known
        self.render()

    @property
    def busy(self):
        return self._current is not None

    # -- commands -------------------------------------------------------------

    def stop(self):
        if self.busy and self._session is not None:
            self._session.cancel()
        self._cancel_permissions()

    def clear(self):
        self.stop()
        self._gen += 1
        self._close_session()
        self._current = None
        self.entries = []
        self._tools = {}
        self._thinking = None
        self._plan = None
        self._permissions = {}
        self._pending_options = set()
        self._ensure_session()
        self.render()

    def choose_option(self, option_id, near_pointer=False):
        """Shows the choices of option ``option_id`` in a quick panel; the
        chosen one is set. ``near_pointer``: as a dropdown at the click that
        asked for it (the settings bar's buttons). The session may first
        fetch the choices (the API's model list); the picker shows then."""
        session = self._session
        if session is not None:
            def refreshed(error):  # any thread
                if error:
                    print("Hyperlime Agents: could not list the choices of %s: %s"
                          % (option_id, error))
                sublime.set_timeout(lambda: self._show_choices(option_id, near_pointer), 0)
            if not session.refresh_choices(option_id, refreshed):
                sublime.status_message("Hyperlime Agents: listing the choices\u2026")
                return
        self._show_choices(option_id, near_pointer)

    def _show_choices(self, option_id, near_pointer):
        if self._closed:
            return
        option = self._option(option_id)
        if option is None:
            sublime.status_message("Hyperlime Agents: no such setting in this chat")
            return
        choices = option.get("choices", [])
        items = [[c["name"], c.get("description") or ""] for c in choices]
        selected = next((i for i, c in enumerate(choices) if c["value"] == option["value"]), 0)

        def picked(index):
            if index >= 0 and choices[index]["value"] != option["value"]:
                self.set_option(option_id, choices[index]["value"])
        if near_pointer:
            hyperlime.show_menu(self.window, items, picked, selected_index=selected,
                                placeholder=option["name"], at=hyperlime.POINTER)
        else:
            self.window.show_quick_panel(items, picked, selected_index=selected,
                                         placeholder=option["name"])

    def settings_menu(self):
        """A quick panel of the chat's options; the chosen one's choices follow."""
        options = self._session.options if self._session is not None else []
        if not options:
            sublime.status_message("Hyperlime Agents: this chat has no settings yet")
            return
        items = ["%s \u2014 %s" % (o["name"], choice_name(o)) for o in options]

        def picked(index):
            if index >= 0:
                self.choose_option(options[index]["id"])
        self.window.show_quick_panel(items, picked, placeholder="Chat settings")

    def set_option(self, option_id, value):
        """Sets option ``option_id`` to ``value`` in the agent (or locally)."""
        session = self._session
        if session is None or self._closed:
            return
        self._pending_options.add(option_id)
        self.render()

        def done(error):  # any thread
            sublime.set_timeout(lambda: self._option_done(option_id, value, error), 0)
        session.set_option(option_id, value, done)

    def answer_permission(self, request_id, option_id):
        """The user chose ``option_id`` for permission request ``request_id``."""
        pending = self._permissions.get(str(request_id))
        if pending is None:
            return
        request, entry = pending
        option = next((o for o in entry.data.get("options", []) if o["id"] == option_id), None)
        if option is None:
            return
        del self._permissions[str(request_id)]
        entry.data["chosen"] = option.get("name") or option_id
        entry.data["chosen_kind"] = option.get("kind") or ""
        entry.done = True
        entry.changed()
        request.respond(option_id)
        self.render()

    def render(self, follow=True):
        """``follow=False``: the page stays where it is, even at its end."""
        if self._closed:
            return
        href = stop_href(self.id) if self.busy else None
        header = None
        if self._cwd and getattr(self.backend, "name", None) == "acp":
            header = "Working in %s" % home_path(self._cwd)
        elapsed = time.monotonic() - self._started if self.busy else None
        self.panel.set_html(build_page(self.entries, href, header, self._bar_html(), elapsed),
                            follow=follow)
        if self._waiting() and not self._ticking:
            self._ticking = True
            sublime.set_timeout(self._tick, WORKING_INTERVAL_MS)

    def _waiting(self):
        """Whether the page shows a spinner: the agent starts or answers."""
        return self.busy or (self._session is not None and self._session.state == STARTING)

    def _tick(self):
        """Turns the spinner; ``render`` asks for the next tick."""
        self._ticking = False
        if self._waiting():
            self.render()

    def _bar_html(self):
        session = self._session
        if session is None:
            return None
        if session.state == STARTING:
            return option_bar(self.id, [], starting=self.backend.title or PANEL_TITLE,
                              status=session.status,
                              elapsed=time.monotonic() - self._opened)
        return option_bar(self.id, session.options, pending=self._pending_options)

    def _option(self, option_id):
        if self._session is None:
            return None
        return next((o for o in self._session.options if o["id"] == option_id), None)

    def _option_done(self, option_id, value, error):  # main thread
        self._pending_options.discard(option_id)
        if self._closed:
            return
        if error is None:
            remember_option(self.backend.key, option_id, value)
        else:
            self._add_block(Entry("notice", error.message, notes=[error.kind], kind="error"))
        self.render()

    def _ensure_session(self):
        """The session of this chat, made (and started) when there is none."""
        if self._session is None:
            if self._cwd is None:
                self._cwd = working_dir(self.window)
            context = {"cwd": self._cwd, "files": EditorFiles(self.window),
                       "node": installed_node, "adapters_dir": adapters_dir()}
            if settings.get("editor_mcp"):
                window = self.window
                context["mcp_servers"] = lambda caps: editor_mcp.acp_mcp_servers(window, caps)
            session = self.backend.start_session(context)
            session.add_listener(self._listener_for(session))
            self._session = session
            self._opened = time.monotonic()
            session.start()
        return self._session

    def _listener_for(self, session):
        def listener(kind, payload):  # backend thread
            sublime.set_timeout(lambda: self._on_session_event(session, kind, payload), 0)
        return listener

    def _on_session_event(self, session, kind, payload):  # main thread
        if self._closed or session is not self._session:
            return
        if kind == "ready":
            apply_options(session, desired_options(self.backend))
            self.render()
        elif kind == "failed":
            self._add_block(Entry("notice", payload.message, notes=[payload.kind],
                                  kind="error"))
            self.render()
        elif kind in ("options", "status"):
            self.render()

    # -- panel callbacks (main thread) ------------------------------------------

    def _on_submit(self, text):
        text = (text or "").strip()
        if not text:
            return
        if completion.local_command(text) == "clear":
            self.clear()
            return
        if self.busy:
            sublime.status_message("Hyperlime Agents: still answering; press Stop first")
            return
        expanded, notes = expand_context(text, self._source_view())
        expanded, attached = completion.attach_paths(expanded, self._cwd, self._read_attachment,
                                                       source=text)
        notes += attached
        for note in notes:
            if note.startswith("no ") or "left out" in note or "could not" in note:
                sublime.status_message("Hyperlime Agents: " + note)
        session = self._ensure_session()
        user = Entry("user", text, notes)
        user.done = True
        self._turn_count += 1
        self._turn = Turn(self._turn_count, self.id)
        current = self._new_assistant()
        self.entries.append(user)
        self.entries.append(current)
        self._current = current
        self._started = time.monotonic()
        self._plan = None
        self._touch()
        gen = self._gen

        def on_event(event):  # worker thread
            sublime.set_timeout(lambda: self._on_event(gen, event), 0)

        try:
            session.prompt(expanded, on_event)
        except Exception as exc:  # e.g. SessionBusy after a race; show it, keep going
            self._finish(current, Error(str(exc), "busy"))
            return
        self.render()

    # -- / and @ completion (main thread) -----------------------------------------

    def _on_trigger(self, character):
        """``/`` or ``@`` was typed into the input: its list opens when the
        character starts a completion there (see ``completion.trigger``)."""
        view = self.panel.input_view()
        text = view.substr(sublime.Region(0, view.size()))
        sel = view.sel()
        caret = sel[len(sel) - 1].b if len(sel) else len(text)
        kind = completion.trigger(text, caret, len(text) - 1)
        if kind == character:
            self.complete(kind, view)

    def complete(self, kind, view):
        """Shows the ``/`` commands or the ``@`` files; the pick is inserted
        at the input's caret (after the typed character)."""
        if self._closed:
            return
        if kind == "/":
            session = self._session
            commands = completion.command_list(session.commands if session else [])
            rows = completion.command_rows(commands)
            texts = [completion.command_text(c)[1:] for c in commands]
            placeholder = "Command"
        else:
            rows, names = completion.file_rows(self._open_paths(), self._cwd,
                                               self._project_files())
            texts = [completion.mention_text(n) for n in names]
            placeholder = "File to mention"

        def picked(index):
            if 0 <= index < len(texts):
                view.run_command("insert", {"characters": texts[index]})

        hyperlime.show_menu(self.window, rows, picked, placeholder=placeholder,
                            at=hyperlime.INPUT)

    def _open_paths(self):
        """The window's open files, the one @file means first."""
        paths = []
        source = self._source_view()
        if source is not None and source.file_name():
            paths.append(source.file_name())
        for v in self.window.views():
            name = v.file_name()
            if name and name not in paths:
                paths.append(name)
        return paths

    def _project_files(self):
        now = time.time()
        if self._files_cache is None or now - self._files_cache[0] > FILES_CACHE_SECONDS:
            self._files_cache = (now, completion.project_files(self._cwd))
        return self._files_cache[1]

    def _read_attachment(self, path):
        """An ``@path`` file's text: its buffer when open, else the disk
        (at most a little past the cap; UnicodeDecodeError when not text)."""
        text = EditorFiles(self.window)._buffer_text(path)
        if text is not None:
            return text
        with open(path, "rb") as f:
            data = f.read(completion.ATTACH_CAP_BYTES + 1)
        try:
            return data.decode("utf-8")
        except UnicodeDecodeError as exc:
            if len(data) > completion.ATTACH_CAP_BYTES and exc.start >= len(data) - 3:
                return data[:exc.start].decode("utf-8")  # cut inside a character
            raise

    def _on_event(self, gen, event):
        if gen != self._gen or self._current is None:
            return
        current = self._current
        if not isinstance(event, Thinking):
            self._end_thinking()
        if isinstance(event, TextDelta):
            current.text += event.text
            self._schedule_render()
        elif isinstance(event, Done):
            self._finish(current, None, done_notice(event))
        elif isinstance(event, Error):
            self._finish(current, event)
        elif isinstance(event, ToolCall):
            self._tool_started(event)
        elif isinstance(event, ToolCallUpdate):
            self._tool_changed(event)
        elif isinstance(event, Plan):
            self._plan_changed(event)
        elif isinstance(event, PermissionRequest):
            self._permission_asked(event)
        elif isinstance(event, Thinking):
            self._thought(event.text)

    def _finish(self, current, error=None, notice=None):
        current.done = True
        self._current = None
        self._end_thinking()
        if self._turn is not None:
            self._turn.seconds = time.monotonic() - self._started
        if not current.text.strip() and current in self.entries:
            self.entries.remove(current)
        if error is not None:
            self.entries.append(Entry("notice", error.message, notes=[error.kind],
                                      kind="error"))
        if notice is not None:
            self.entries.append(notice)
        self._cancel_permissions()
        self.render()

    def _thought(self, text):
        if self._thinking is None:
            if not text.strip():
                return
            self._thinking = Entry("thinking")
            self._step_count += 1
            step_id = "thinking-%d" % self._step_count
            self._thinking.data = {"id": step_id, "panel": self.id}
            self._tools[step_id] = self._thinking
            self._add_block(self._thinking)
        self._thinking.text += text
        self._schedule_render()

    def _end_thinking(self):
        if self._thinking is not None:
            self._thinking.done = True
            self._thinking = None

    def _tool_started(self, event):
        entry = Entry("tool", data={
            "id": event.id, "title": _shorten(event.title), "kind": event.kind,
            "status": event.status, "panel": self.id, "input": event.raw_input,
            "content": list(getattr(event, "content", []) or []),
            "locations": location_links(event.locations, self._cwd)})
        self._tools[event.id] = entry
        self._add_block(entry)
        self.render()

    def _tool_changed(self, event):
        entry = self._tools.get(event.id)
        if entry is None:
            return
        fields = event.fields
        if "title" in fields:
            entry.data["title"] = _shorten(fields["title"])
        if "kind" in fields:
            entry.data["kind"] = fields["kind"]
        if "status" in fields:
            entry.data["status"] = fields["status"]
        if "raw_input" in fields:
            entry.data["input"] = fields["raw_input"]
        if "locations" in fields:
            entry.data["locations"] = location_links(fields["locations"], self._cwd)
        if "content" in fields:
            entry.data["content"] = list(fields["content"])
        entry.done = entry.data.get("status") in ("completed", "failed")
        entry.changed()
        self.render()

    def toggle_tool(self, tool_id, output=False):
        """Opens or closes a step (a tool call or thinking); with ``output``,
        shows all of a tool call's output and diffs, or the short form again."""
        entry = self._tools.get(str(tool_id))
        if entry is None:
            return
        key = "expanded" if output else "open"
        entry.data[key] = not entry.data.get(key, False)
        entry.changed()
        self.render(follow=False)

    def toggle_turn(self, turn_id):
        """Shows or folds the steps before an answer."""
        turn = next((e.turn for e in self.entries
                     if e.turn is not None and e.turn.id == turn_id), None)
        if turn is not None:
            turn.open = not turn.open
            self.render(follow=False)

    def _plan_changed(self, event):
        if self._plan is None:
            self._plan = Entry("plan")
            self._add_block(self._plan)
        self._plan.data = {"entries": event.entries}
        self._plan.changed()
        self.render()

    def _permission_asked(self, event):
        entry = Entry("permission", data={
            "panel": self.id, "request": event.id, "title": _shorten(event.title),
            "options": [dict(o) for o in event.options], "chosen": None})
        self._permissions[str(event.id)] = (event, entry)
        self._add_block(entry)
        self.render()

    def _cancel_permissions(self):
        """Answers every open permission request as cancelled."""
        pending = list(self._permissions.values())
        self._permissions.clear()
        for request, entry in pending:
            entry.data["chosen"] = "Cancelled"
            entry.done = True
            entry.changed()
            request.respond(None)

    def _new_assistant(self):
        return Entry("assistant", data={"label": self.label}, turn=self._turn)

    def _add_block(self, entry):
        """Adds a non-text entry in order: before the answer still being
        streamed if that is empty, else after it (a new answer follows)."""
        current = self._current
        if current is not None:
            entry.turn = current.turn
        if current is None:
            self.entries.append(entry)
        elif not current.text.strip():
            self.entries.insert(self._index(current), entry)
        else:
            current.done = True
            self.entries.append(entry)
            fresh = self._new_assistant()
            self.entries.append(fresh)
            self._current = fresh

    def _index(self, entry):
        for i, item in enumerate(self.entries):
            if item is entry:
                return i
        return len(self.entries)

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
        self._close_session()
        if _chats.get(self.id) is self:
            del _chats[self.id]
        _input_views.discard(self._input_id)

    # -- helpers ----------------------------------------------------------------

    def _close_session(self):
        session, self._session = self._session, None
        if session is not None:
            session.close()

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

def open_chat(window, backend, cwd=None):
    """A new chat panel in ``window`` with ``backend``; returns its controller.
    ``cwd`` is the agent's working directory (default: see ``working_dir``).
    The chat's session starts at once (see ``ChatController``)."""
    existing = chats_for(window)
    base = backend.title or PANEL_TITLE
    title = base if not existing else "%s %d" % (base, len(existing) + 1)
    while True:
        _numbers[0] += 1
        panel_id = "%s%d" % (PANEL_PREFIX, _numbers[0])
        if hyperlime.SidePanel.find(window, panel_id) is None:
            break
    controller = ChatController(window, backend, panel_id, title, cwd)
    controller._touch()
    _chats[panel_id] = controller
    return controller


def chat_for_input(view_id):
    """The chat whose input view is ``view_id``, or None."""
    for controller in _chats.values():
        if controller._input_id == view_id:
            return controller
    return None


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
