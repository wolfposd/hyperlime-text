"""The backend interface of Hyperlime Agents.

A *backend* is a way of talking to a model. It creates *sessions*; a session
is one conversation. ``session.prompt(text, on_event)`` starts one turn on a
background thread and reports what happens through ``on_event`` (called on
that thread, never twice for a final event). ``session.cancel()`` stops the
turn in flight. Sessions keep their own history.

Events are small objects with an ``event_name``:

=====================  =================================================
``TextDelta(text)``    a piece of the answer
``Thinking(text)``     a piece of the model's (summarized) reasoning
``Done(stop_reason, usage)``  the turn ended; ``stop_reason`` is the
                       API's value, or ``"cancelled"`` when stopped
``Error(message, kind)``      the turn failed; no ``Done`` follows
``ToolCall(id, title, kind, status, locations, raw_input)``  the agent
                       started a tool call (ACP)
``ToolCallUpdate(id, fields)``  a tool call changed; ``fields`` holds only
                       the changed keys (``title``, ``kind``, ``status``,
                       ``locations``, ``raw_input``)
``Plan(entries)``      the agent's plan; each entry is a dict with
                       ``content``, ``priority`` and ``status``
``PermissionRequest(id, title, options, respond)``  the agent asks to run
                       a tool; ``options`` are dicts (``id``, ``name``,
                       ``kind``); ``respond(option_id)`` answers it, and
                       ``respond(None)`` answers "cancelled"
=====================  =================================================

``Done`` or ``Error`` is the last event of a turn. ``on_event`` runs on the
backend's thread: the chat controller marshals to the editor's main thread.
"""

import threading


DEFAULT_SYSTEM_PROMPT = (
    "You are an assistant inside Hyperlime, a text editor. The user works on "
    "code and text and may attach snippets of their files. Answer directly and "
    "concisely. Put code in fenced Markdown blocks with a language tag."
)


class Event(object):
    """Base of the events a session reports. ``event_name`` names the kind."""

    event_name = None

    def __eq__(self, other):
        return type(self) is type(other) and vars(self) == vars(other)

    def __ne__(self, other):
        return not self == other

    __hash__ = None

    def __repr__(self):
        fields = ", ".join("%s=%r" % item for item in sorted(vars(self).items()))
        return "%s(%s)" % (type(self).__name__, fields)


class TextDelta(Event):
    event_name = "text"

    def __init__(self, text):
        self.text = text


class Thinking(Event):
    event_name = "thinking"

    def __init__(self, text):
        self.text = text


class Done(Event):
    event_name = "done"

    def __init__(self, stop_reason=None, usage=None):
        self.stop_reason = stop_reason
        self.usage = usage


class Error(Event):
    event_name = "error"

    def __init__(self, message, kind="error"):
        self.message = message
        self.kind = kind


class ToolCall(Event):
    """A tool call started (ACP). ``kind`` is one of ``read``, ``edit``,
    ``delete``, ``move``, ``search``, ``execute``, ``think``, ``fetch`` or
    ``other``; ``status`` one of ``pending``, ``in_progress``, ``completed``,
    ``failed``. ``locations`` is a list of ``{"path", "line"}`` dicts.
    ``content`` is what the tool produced: ``{"type": "text", "text"}`` and
    ``{"type": "diff", "path", "old", "new"}`` items (``old`` is None for a
    new file)."""

    event_name = "tool_call"

    def __init__(self, id, title, kind="other", status="pending", locations=(),
                 raw_input=None, content=()):
        self.id = id
        self.title = title
        self.kind = kind
        self.status = status
        self.locations = list(locations)
        self.raw_input = raw_input
        self.content = list(content)


class ToolCallUpdate(Event):
    """A change to the tool call ``id``; ``fields`` has only the changed keys
    (``content``, when present, replaces the earlier content)."""

    event_name = "tool_call_update"

    def __init__(self, id, fields):
        self.id = id
        self.fields = dict(fields)


class Plan(Event):
    """The agent's plan, replacing any earlier one. Entries are dicts with
    ``content``, ``priority`` and ``status``."""

    event_name = "plan"

    def __init__(self, entries):
        self.entries = [dict(entry) for entry in entries]


class PermissionRequest(Event):
    """The agent asks permission for a tool call. Options are dicts with
    ``id``, ``name`` and ``kind``. ``respond(option_id)`` answers the agent
    (``None`` means cancelled); only the first call counts, and it is safe
    to call from any thread."""

    event_name = "permission_request"

    def __init__(self, id, title, options=(), respond=None):
        self.id = id
        self.title = title
        self.options = [dict(option) for option in options]
        self.respond = once(respond or (lambda option_id: None))


def once(fn):
    """``fn`` wrapped so that only its first call runs (thread-safe). The
    wrapper returns True when it ran."""
    lock = threading.Lock()
    done = [False]

    def wrapper(*args, **kwargs):
        with lock:
            if done[0]:
                return False
            done[0] = True
        fn(*args, **kwargs)
        return True
    return wrapper


class SessionBusy(RuntimeError):
    """``prompt`` was called while the previous turn is still running."""


class Turn(object):
    """What a session's worker thread reports to, for one prompt.

    ``emit`` passes on a streamed event. ``finish`` passes on the final event
    (``Done`` or ``Error``) and frees the session for the next prompt; it
    takes effect once.
    """

    def __init__(self, session, on_event):
        self._session = session
        self._on_event = on_event
        self._lock = threading.Lock()
        self._finished = False

    @property
    def cancelled(self):
        return self._session.cancel_requested

    @property
    def finished(self):
        return self._finished

    def emit(self, event):
        if not self._finished:
            self._on_event(event)

    def finish(self, event):
        with self._lock:
            if self._finished:
                return
            self._finished = True
        with self._session._lock:
            self._session._busy = False
        self._on_event(event)


class AgentSession(object):
    """One conversation with a backend.

    Subclasses implement ``run_turn(text, turn)``, which runs on a worker
    thread, reports through ``turn`` and must end with ``turn.finish``. It
    may read ``self.cancel_requested`` and should stop soon after it is set;
    ``cancel_hook`` (``_on_cancel``) runs at cancel time, on the caller's
    thread, and may close whatever the turn is blocked on.
    """

    def __init__(self, backend, context=None):
        self.backend = backend
        self.context = dict(context or {})
        self.history = []  # backend-specific messages of completed turns
        self._lock = threading.Lock()
        self._busy = False
        self._cancel = threading.Event()

    @property
    def busy(self):
        return self._busy

    @property
    def cancel_requested(self):
        return self._cancel.is_set()

    def prompt(self, text, on_event):
        """Start a turn with ``text``; returns at once. Raises ``SessionBusy``
        if a turn is still running."""
        with self._lock:
            if self._busy:
                raise SessionBusy("the agent is still answering")
            self._busy = True
            self._cancel.clear()
        turn = Turn(self, on_event)
        worker = threading.Thread(target=self._main, args=(text, turn),
                                  name="hl-agents-%s" % self.backend.name)
        worker.daemon = True
        worker.start()

    def cancel(self):
        """Ask the turn in flight to stop. It finishes with ``Done("cancelled")``.
        Does nothing when idle."""
        if not self._busy:
            return
        self._cancel.set()
        self._on_cancel()

    def _main(self, text, turn):
        try:
            self.run_turn(text, turn)
        except Exception as exc:  # the worker must always finish its turn
            turn.finish(Error("Unexpected error: %s" % (exc,), "internal"))
            return
        if not turn.finished:
            turn.finish(Error("The turn ended without a result.", "internal"))

    # -- for subclasses -------------------------------------------------------

    def run_turn(self, text, turn):
        raise NotImplementedError

    def _on_cancel(self):
        """Close what a running turn is blocked on (called from ``cancel``)."""

    def close(self):
        """Release what the session holds (a subprocess, say). Called when the
        chat closes or is cleared; the session is not used afterwards."""

    def system_prompt(self):
        """The base editor prompt, then the ``system_prompt`` setting, then the
        session's context ``system`` text."""
        parts = [DEFAULT_SYSTEM_PROMPT]
        extra = self.backend.option("system_prompt", "")
        if extra and str(extra).strip():
            parts.append(str(extra).strip())
        ctx = self.context.get("system")
        if ctx and str(ctx).strip():
            parts.append(str(ctx).strip())
        return "\n\n".join(parts)


class AgentBackend(object):
    """A way of talking to a model. ``title`` is the name shown on chat tabs.

    ``config`` is any mapping with ``get`` (the settings object, or a dict in
    tests); it is read when a turn starts, so settings changes apply to the
    next turn.
    """

    name = None
    title = None
    defaults = {}

    def __init__(self, config=None):
        self.config = config if config is not None else {}

    def option(self, key, default=None):
        if key in self.defaults:
            default = self.defaults[key]
        value = self.config.get(key, default)
        return default if value is None else value

    def start_session(self, context=None):
        raise NotImplementedError
