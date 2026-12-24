"""Hyperlime plugin host: IPC layer.

This module owns everything that touches the wire:

* :class:`Dispatcher` - the *main* thread loop, the *async* worker thread
  loop and the timer thread behind ``set_timeout`` / ``set_timeout_async``.
* :class:`Channel` - newline-delimited JSON framing over a pair of text
  streams, request ids, futures, and the reader thread.
* A tiny module-level facade (:func:`call`, :func:`notify`) that the rest of
  the host uses. The backend is injectable via :func:`set_backend`, so tests
  can swap in an in-memory fake editor that implements::

      backend.call(method: str, params: dict) -> result   # may raise
      backend.notify(method: str, params: dict) -> None

Re-entrancy: when the main thread calls into the editor it does not simply
block. It *pumps* the main queue until its response arrives, so the editor's
nested requests (e.g. ``view.insert`` while ``command.run`` is pending) are
served by the very thread that is waiting. Other threads (the async worker,
plugin threads) just block on their future; the main thread stays free.
"""

import collections
import heapq
import itertools
import json
import queue
import sys
import threading
import time
import traceback

_STOP = object()

# Editor requests that wait for the events sent before them, even when an
# event's handler is itself waiting for the editor: plugins must know the text
# they are asked to complete. The editor answers every request meanwhile.
_IN_ORDER = frozenset(["event.query_completions"])


def log(message):
    """Write a line to the console log (the host's stderr)."""
    try:
        sys.stderr.write(str(message) + "\n")
        sys.stderr.flush()
    except Exception:  # pragma: no cover - stderr closed
        pass


def log_exception(context=""):
    """Log the current exception's traceback, prefixed with ``context``."""
    if context:
        log(context)
    log(traceback.format_exc().rstrip())


class _Nested(object):
    """A main-queue task allowed to run while the main thread waits."""

    __slots__ = ("fn",)

    def __init__(self, fn):
        self.fn = fn


class Dispatcher(object):
    """Main loop, async worker loop and timer scheduler."""

    def __init__(self):
        self.main_q = queue.Queue()
        # Main-queue tasks that came up while the main thread waited for the
        # editor (timers, events): they run after that wait, in order.
        self._deferred = collections.deque()
        self.async_q = queue.Queue()
        self.main_ident = None
        self.async_ident = None
        self._timers = []
        self._timer_cv = threading.Condition()
        self._timer_thread = None
        self._seq = itertools.count()
        self._stopped = False

    # -- posting -----------------------------------------------------------

    def post_main(self, fn, nested=False):
        """Queue ``fn`` to run on the main thread. Only ``nested`` tasks (the
        editor's requests) may run while the main thread waits for an editor
        response; the rest wait until that call returned."""
        self.main_q.put(_Nested(fn) if nested else fn)

    def post_async(self, fn):
        """Queue ``fn`` to run on the async worker thread."""
        self.async_q.put(fn)

    # -- loops -------------------------------------------------------------

    @staticmethod
    def _run(fn):
        if isinstance(fn, _Nested):
            fn = fn.fn
        if fn is None:  # wake-up token
            return
        try:
            fn()
        except Exception:
            log_exception("Unhandled exception in host task:")

    def run_main_loop(self):
        """Serve the main queue on the calling thread until :meth:`stop`."""
        self.main_ident = threading.get_ident()
        while True:
            item = self._deferred.popleft() if self._deferred else self.main_q.get()
            if item is _STOP:
                break
            self._run(item)

    def pump_until(self, event):
        """Serve the editor's requests (nested) until ``event`` is set.

        Other tasks are deferred: a timer firing inside, say, a command query
        would otherwise see the query's restricted API and nest unexpectedly.
        """
        while not event.is_set():
            item = self.main_q.get()
            if item is _STOP:
                self.main_q.put(_STOP)  # let the outer loop see it too
                return
            if item is None or isinstance(item, _Nested):
                self._run(item)
            else:
                self._deferred.append(item)

    def run_async_loop(self):
        """Serve the async queue on the calling thread until :meth:`stop`."""
        self.async_ident = threading.get_ident()
        while True:
            item = self.async_q.get()
            if item is _STOP:
                break
            self._run(item)

    def start_async_thread(self):
        t = threading.Thread(target=self.run_async_loop, name="hl-async", daemon=True)
        t.start()
        return t

    def start_main_thread(self):
        """Run the main loop on a new thread (used by tests)."""
        t = threading.Thread(target=self.run_main_loop, name="hl-main", daemon=True)
        t.start()
        while self.main_ident is None:
            time.sleep(0.001)
        return t

    def stop(self):
        """Ask all loops to finish."""
        self.main_q.put(_STOP)
        self.async_q.put(_STOP)
        with self._timer_cv:
            self._stopped = True
            self._timer_cv.notify_all()

    # -- timers ------------------------------------------------------------

    def schedule(self, delay_ms, fn, use_async=False):
        """Run ``fn`` on the main (or async) thread after ``delay_ms``."""
        when = time.monotonic() + max(0, delay_ms or 0) / 1000.0
        with self._timer_cv:
            heapq.heappush(self._timers, (when, next(self._seq), fn, use_async))
            if self._timer_thread is None:
                self._timer_thread = threading.Thread(
                    target=self._timer_loop, name="hl-timers", daemon=True)
                self._timer_thread.start()
            self._timer_cv.notify()

    def _timer_loop(self):
        cv = self._timer_cv
        with cv:
            while not self._stopped:
                if not self._timers:
                    cv.wait()
                    continue
                when = self._timers[0][0]
                now = time.monotonic()
                if when > now:
                    cv.wait(when - now)
                    continue
                _, _, fn, use_async = heapq.heappop(self._timers)
                (self.async_q if use_async else self.main_q).put(fn)


class _Future(object):
    __slots__ = ("event", "result", "error", "main")

    def __init__(self, main):
        self.event = threading.Event()
        self.result = None
        self.error = None
        self.main = main


def _json_default(obj):
    to_tuple = getattr(obj, "to_tuple", None)
    if to_tuple is not None:
        return list(to_tuple())
    if isinstance(obj, (set, frozenset)):
        return sorted(obj)
    raise TypeError("not JSON serializable: %r" % (obj,))


def _error_to_exception(text):
    text = str(text)
    if text.startswith("invalid edit"):
        return ValueError(text)
    return RuntimeError(text)


class Channel(object):
    """JSON-lines transport: requests, responses, notifications."""

    def __init__(self, rfile, wfile, dispatcher, handler):
        """``handler`` provides ``handle_request(method, params)`` and
        ``handle_notification(method, params)`` plus an ``exit_requested``
        flag that is checked after each served request."""
        self._rfile = rfile
        self._wfile = wfile
        self.dispatcher = dispatcher
        self.handler = handler
        self._wlock = threading.Lock()
        self._plock = threading.Lock()
        self._pending = {}
        self._ids = itertools.count(1)
        self._closed = False
        self._serving = 0  # editor requests being answered on the main thread

    # -- sending -----------------------------------------------------------

    def send(self, message):
        line = json.dumps(message, separators=(",", ":"), default=_json_default)
        with self._wlock:
            self._wfile.write(line + "\n")
            self._wfile.flush()

    def notify(self, method, params=None):
        self.send({"method": method, "params": params or {}})

    def call(self, method, params=None):
        """Send a request and wait for its response.

        On the main thread this keeps serving incoming editor requests.
        """
        is_main = threading.get_ident() == self.dispatcher.main_ident
        if not (is_main and self._serving > 0):
            # Not part of answering an editor request (a timer, an event, a
            # plugin thread): the editor may postpone it while it waits in a
            # restricted query. See docs/plugin-protocol.md.
            params = dict(params or {})
            params["_hl_top"] = True
        fut = _Future(is_main)
        with self._plock:
            if self._closed:
                raise ConnectionError("editor connection closed")
            rid = next(self._ids)
            self._pending[rid] = fut
        self.send({"id": rid, "method": method, "params": params or {}})
        if is_main:
            self.dispatcher.pump_until(fut.event)
        else:
            fut.event.wait()
        if not fut.event.is_set():
            raise ConnectionError("editor connection closed")
        if fut.error is not None:
            raise _error_to_exception(fut.error)
        return fut.result

    # -- receiving ---------------------------------------------------------

    def start_reader(self):
        t = threading.Thread(target=self.read_loop, name="hl-reader", daemon=True)
        t.start()
        return t

    def read_loop(self):
        try:
            for line in self._rfile:
                line = line.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line)
                except ValueError:
                    log("hl: dropping malformed line: %r" % line[:200])
                    continue
                if isinstance(msg, dict):
                    self._on_message(msg)
        except Exception:
            log_exception("hl: reader failed:")
        finally:
            self._fail_all()
            self.dispatcher.stop()

    def _fail_all(self):
        with self._plock:
            self._closed = True
            pending = list(self._pending.values())
            self._pending.clear()
        for fut in pending:
            fut.event.set()
            if fut.main:
                self.dispatcher.post_main(None)

    def _on_message(self, msg):
        method = msg.get("method")
        if method is not None:
            params = msg.get("params")
            if not isinstance(params, dict):
                params = {}
            if "id" in msg:
                rid = msg["id"]
                self.dispatcher.post_main(lambda: self._serve(rid, method, params),
                                          nested=method not in _IN_ORDER)
            else:
                self.dispatcher.post_main(lambda: self._serve_notification(method, params))
        elif "id" in msg:
            with self._plock:
                fut = self._pending.pop(msg["id"], None)
            if fut is None:
                log("hl: response for unknown request id %r" % (msg["id"],))
                return
            if "error" in msg:
                fut.error = msg["error"]
            else:
                fut.result = msg.get("result")
            fut.event.set()
            if fut.main:
                self.dispatcher.post_main(None)

    def _serve(self, rid, method, params):
        self._serving += 1
        try:
            result = self.handler.handle_request(method, params)
            reply = {"id": rid, "result": result}
        except Exception as exc:
            log_exception("hl: request %s failed:" % method)
            reply = {"id": rid, "error": "%s: %s" % (type(exc).__name__, exc)}
        finally:
            self._serving -= 1
        try:
            self.send(reply)
        except Exception:
            log_exception("hl: could not send response:")
        if getattr(self.handler, "exit_requested", False):
            self.dispatcher.stop()

    def _serve_notification(self, method, params):
        try:
            self.handler.handle_notification(method, params)
        except Exception:
            log_exception("hl: notification %s failed:" % method)


# -- module-level facade ---------------------------------------------------

dispatcher = Dispatcher()
_backend = None


def set_backend(backend):
    """Install the object that answers ``call`` / ``notify`` (or None)."""
    global _backend
    _backend = backend


def get_backend():
    return _backend


def set_dispatcher(new_dispatcher):
    """Replace the module dispatcher (tests)."""
    global dispatcher
    dispatcher = new_dispatcher


def call(method, **params):
    """Call an editor API method and return its result.

    Raises ``RuntimeError`` (or ``ValueError`` for ``invalid edit``) on an
    error response.
    """
    if _backend is None:
        raise RuntimeError("no editor connection")
    return _backend.call(method, params)


def notify(method, **params):
    """Send a notification to the editor."""
    if _backend is None:
        raise RuntimeError("no editor connection")
    _backend.notify(method, params)
