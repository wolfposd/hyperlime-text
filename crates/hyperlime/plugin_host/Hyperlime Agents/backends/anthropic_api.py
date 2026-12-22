"""The direct Anthropic Messages API backend (key-based), standard library only.

It POSTs to ``<base>/v1/messages`` with ``stream: true`` and reads the server
sent events itself. Pieces, each usable on its own:

* :class:`SSEDecoder`: bytes in, ``(event, data)`` out.
* :class:`StreamAccumulator`: stream events in, backend events out; keeps the
  assistant's content blocks (thinking blocks with their signatures included)
  so the next turn can send them back.
* :func:`describe_http_error`: an HTTP error status and body in, a message,
  an error kind and whether to retry.
* :func:`resolve_credentials`: the API key, from settings, the environment
  or the macOS keychain. The key is never logged or put in a message.
* :func:`fetch_models`: the models the key can use (``GET /v1/models``).
* :func:`local_options`: the chat's Model and Effort, from the settings, the
  listed models and the chat's own choices (no network).
* :class:`AnthropicApiBackend` and :class:`AnthropicSession`.
"""

import hashlib
import json
import os
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import ssl

from .base import (AgentBackend, AgentSession, Done, Error, TextDelta, Thinking,
                   choice_values, make_choice, make_option)

ANTHROPIC_VERSION = "2026-10-21"
DEFAULT_BASE_URL = "https://api.anthropic.com"
KEYCHAIN_SERVICE = "Hyperlime Agents"
KEYCHAIN_ACCOUNT = "anthropic"
MAX_RETRIES = 2            # retries after the first attempt
MAX_RETRY_WAIT = 60.0      # seconds; caps a server's retry-after
SOCKET_TIMEOUT = 120.0     # seconds without any bytes before we give up
NO_KEY_HELP = (
    "No Anthropic API key is set. Set the ANTHROPIC_API_KEY environment variable "
    "and restart Hyperlime, or store the key in the macOS keychain with "
    "'Agents: Set Anthropic API Key' (or: security add-generic-password -s "
    "\"Hyperlime Agents\" -a anthropic -w <key>)."
)

# The models the chat's Model option offers when the API cannot list them
# (``GET /v1/models``) and the ``api_models`` setting does not name any.
API_MODELS = ("claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2")
MODEL_NAMES = {"claude-opus-5-5": "Opus 5.5", "claude-sonnet-5-5": "Sonnet 5.5",
               "claude-haiku-5-5": "Haiku 5.5", "claude-fable-5-2": "Fable 5.2"}
MODELS_TTL = 6 * 3600.0   # seconds a model list is used before it is asked again
MODELS_TIMEOUT = 10.0     # seconds to wait for a page of the model list
MODELS_MAX_PAGES = 20
EFFORTS = ("low", "medium", "high", "xhigh", "max")
EFFORT_NAMES = {"low": "Low", "medium": "Medium", "high": "High", "xhigh": "Extra high",
                "max": "Max"}

DEFAULTS = {
    "model": "claude-opus-5-5",
    "max_tokens": 64000,
    "effort": "medium",
    "thinking": True,
    "base_url": "",
    "api_key": "",
}


# ---------------------------------------------------------------------------
# Server-sent events
# ---------------------------------------------------------------------------

class SSEDecoder(object):
    """Turns SSE bytes into ``(event, data)`` pairs. Chunks may split lines
    anywhere; comments and events without data are skipped; an event still
    incomplete at the end of the stream is dropped, as the SSE spec says."""

    def __init__(self):
        self._buf = b""
        self._event = None
        self._data = []

    def feed(self, chunk):
        self._buf += chunk
        out = []
        while True:
            idx = self._buf.find(b"\n")
            if idx < 0:
                break
            line = self._buf[:idx]
            self._buf = self._buf[idx + 1:]
            if line.endswith(b"\r"):
                line = line[:-1]
            if not line:
                if self._data:
                    out.append((self._event or "message", "\n".join(self._data)))
                self._event = None
                self._data = []
                continue
            if line.startswith(b":"):
                continue
            field, _, value = line.partition(b":")
            if value.startswith(b" "):
                value = value[1:]
            text = value.decode("utf-8", "replace")
            if field == b"event":
                self._event = text
            elif field == b"data":
                self._data.append(text)
        return out


def iter_sse(read_chunk):
    """Yields ``(event, data)`` from ``read_chunk()`` (returns bytes, b"" at
    the end)."""
    decoder = SSEDecoder()
    while True:
        chunk = read_chunk()
        if not chunk:
            return
        for pair in decoder.feed(chunk):
            yield pair


# ---------------------------------------------------------------------------
# Stream accumulation
# ---------------------------------------------------------------------------

class StreamAccumulator(object):
    """Feed it the stream's events; it returns the backend events to report
    and keeps what the next turn needs.

    After ``feed`` returns an :class:`Error` the stream is over and nothing
    more is accepted. ``message_done`` is true once ``message_stop`` arrived.
    """

    def __init__(self):
        self._blocks = {}  # index -> content block (dict)
        self.stop_reason = None
        self.usage = {}
        self.message_done = False
        self.error = None

    def feed(self, event, data):
        if self.error is not None or self.message_done:
            return []
        try:
            payload = json.loads(data) if data else {}
        except ValueError:
            payload = {}
        if not isinstance(payload, dict):
            payload = {}
        handler = self._HANDLERS.get(event)
        if handler is None:  # ping, unknown events
            return []
        return handler(self, payload)

    # -- handlers -----------------------------------------------------------

    def _message_start(self, payload):
        message = payload.get("message") or {}
        self._merge_usage(message.get("usage"))
        return []

    def _content_block_start(self, payload):
        block = payload.get("content_block")
        if not isinstance(block, dict):
            return []
        block = dict(block)
        kind = block.get("type")
        if kind == "text":
            block.setdefault("text", "")
        elif kind == "thinking":
            block.setdefault("thinking", "")
            block.setdefault("signature", "")
        self._blocks[payload.get("index", len(self._blocks))] = block
        return []

    def _content_block_delta(self, payload):
        delta = payload.get("delta") or {}
        kind = delta.get("type")
        index = payload.get("index", 0)
        if kind == "text_delta":
            block = self._block(index, "text")
            text = delta.get("text") or ""
            block["text"] = block.get("text", "") + text
            return [TextDelta(text)] if text else []
        if kind == "thinking_delta":
            block = self._block(index, "thinking")
            text = delta.get("thinking") or ""
            block["thinking"] = block.get("thinking", "") + text
            return [Thinking(text)] if text else []
        if kind == "signature_delta":
            # Stored with the thinking block so it can be sent back; not reported.
            block = self._block(index, "thinking")
            block["signature"] = delta.get("signature") or ""
            return []
        return []  # input_json_delta, citations_delta, unknown

    def _content_block_stop(self, payload):
        return []

    def _message_delta(self, payload):
        delta = payload.get("delta") or {}
        if delta.get("stop_reason") is not None:
            self.stop_reason = delta.get("stop_reason")
        self._merge_usage(payload.get("usage"))
        return []

    def _message_stop(self, payload):
        self.message_done = True
        return []

    def _error(self, payload):
        err = payload.get("error") or {}
        self.error = Error(str(err.get("message") or "The API reported an error."),
                           str(err.get("type") or "api_error"))
        return [self.error]

    _HANDLERS = {
        "message_start": _message_start,
        "content_block_start": _content_block_start,
        "content_block_delta": _content_block_delta,
        "content_block_stop": _content_block_stop,
        "message_delta": _message_delta,
        "message_stop": _message_stop,
        "error": _error,
    }

    # -- helpers ------------------------------------------------------------

    def _block(self, index, kind):
        block = self._blocks.get(index)
        if block is None:
            block = {"type": kind, kind: ""}
            if kind == "thinking":
                block["signature"] = ""
            self._blocks[index] = block
        return block

    def _merge_usage(self, usage):
        if isinstance(usage, dict):
            self.usage.update(usage)

    def has_text(self):
        return any(b.get("type") == "text" and b.get("text") for b in self._blocks.values())

    def assistant_content(self):
        """The content blocks to send back in the next request, in order:
        text blocks that have text, thinking blocks (with their signature),
        redacted thinking blocks. Other kinds are dropped."""
        out = []
        for index in sorted(self._blocks, key=_sort_key):
            block = self._blocks[index]
            kind = block.get("type")
            if kind == "text" and block.get("text"):
                out.append({"type": "text", "text": block["text"]})
            elif kind == "thinking" and block.get("signature"):
                out.append({"type": "thinking", "thinking": block.get("thinking", ""),
                            "signature": block["signature"]})
            elif kind == "redacted_thinking" and block.get("data"):
                out.append({"type": "redacted_thinking", "data": block["data"]})
        return out


def _sort_key(index):
    return (0, index) if isinstance(index, int) else (1, str(index))


# ---------------------------------------------------------------------------
# HTTP errors
# ---------------------------------------------------------------------------

class Failure(object):
    """A failed request: what to tell the user, and whether to try again."""

    def __init__(self, kind, message, retryable=False, retry_after=None):
        self.kind = kind
        self.message = message
        self.retryable = retryable
        self.retry_after = retry_after

    def __repr__(self):
        return "Failure(%r, %r, retryable=%r)" % (self.kind, self.message, self.retryable)


def parse_retry_after(value):
    """Seconds from a ``retry-after`` header (HTTP-date values are ignored), or None."""
    if value is None:
        return None
    try:
        seconds = float(str(value).strip())
    except ValueError:
        return None
    if seconds != seconds or seconds < 0:  # NaN or negative
        return None
    return min(seconds, MAX_RETRY_WAIT)


def _error_body(body):
    if not body:
        return {}
    try:
        data = json.loads(body.decode("utf-8", "replace"))
    except ValueError:
        return {}
    err = data.get("error") if isinstance(data, dict) else None
    return err if isinstance(err, dict) else {}


def describe_http_error(status, body, headers=None):
    """A :class:`Failure` for an HTTP error response. ``body`` is the raw
    bytes, ``headers`` any mapping with ``get`` (for ``retry-after``)."""
    err = _error_body(body)
    api_type = err.get("type")
    api_msg = err.get("message")
    details = err.get("details") if isinstance(err.get("details"), dict) else {}
    error_code = details.get("error_code")
    retry_after = parse_retry_after(headers.get("retry-after") if headers else None)

    if status == 401:
        summary, kind, retry = ("The API key was rejected. Check the key in the "
                                "settings, the environment or the keychain."), \
            "authentication_error", False
    elif status == 403:
        summary, kind, retry = ("This key is not allowed to use this model or "
                                "feature."), "permission_error", False
    elif status == 402:
        summary, kind, retry = "Billing problem with the Anthropic account.", \
            "billing_error", False
    elif status == 429 and error_code == "enforced_spend_limit_reached":
        summary, kind, retry = ("Monthly spend limit reached. Raise the limit in the "
                                "Anthropic console to continue."), \
            "rate_limit_error", False
    elif status == 429:
        summary, kind, retry = "Rate limited by the Anthropic API.", \
            "rate_limit_error", True
    elif status == 529:
        summary, kind, retry = "The Anthropic API is overloaded right now.", \
            "overloaded_error", True
    elif status >= 500:
        summary, kind, retry = "The Anthropic API had a server error.", \
            str(api_type or "api_error"), True
    else:
        summary, kind, retry = "The request failed.", str(api_type or "http_error"), False

    message = "%s (HTTP %d%s)" % (summary, status, ", " + str(api_type) if api_type else "")
    if api_msg:
        message += ": " + str(api_msg)
    return Failure(kind, message, retryable=retry, retry_after=retry_after)


# ---------------------------------------------------------------------------
# Credentials
# ---------------------------------------------------------------------------

class Credentials(object):
    """How to authenticate: an ``x-api-key`` or a bearer token."""

    def __init__(self, header, value, source):
        self.header = header  # "x-api-key" or "Authorization"
        self.value = value
        self.source = source  # "setting", "environment", "keychain": for messages only

    def headers(self):
        if self.header == "Authorization":
            return {"Authorization": "Bearer " + self.value}
        return {"x-api-key": self.value}


def keychain_read():
    """The key stored by ``keychain_store`` on macOS, or None. Runs ``security``
    as a subprocess (no shell)."""
    if sys.platform != "darwin":
        return None
    try:
        proc = subprocess.run(
            ["security", "find-generic-password", "-s", KEYCHAIN_SERVICE,
             "-a", KEYCHAIN_ACCOUNT, "-w"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    if proc.returncode != 0:
        return None
    key = proc.stdout.decode("utf-8", "replace").strip()
    return key or None


def keychain_store(key):
    """Stores ``key`` in the macOS keychain (replacing an earlier one). Raises
    RuntimeError with the reason when that fails."""
    if sys.platform != "darwin":
        raise RuntimeError("the keychain is only used on macOS")
    try:
        proc = subprocess.run(
            ["security", "add-generic-password", "-U", "-s", KEYCHAIN_SERVICE,
             "-a", KEYCHAIN_ACCOUNT, "-w", key],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=30)
    except (OSError, subprocess.SubprocessError) as exc:
        raise RuntimeError("could not run security: %s" % (exc,))
    if proc.returncode != 0:
        raise RuntimeError("security failed: %s" % (
            proc.stderr.decode("utf-8", "replace").strip() or proc.returncode,))


def resolve_credentials(config, environ=None, keychain=None):
    """The credentials to use, or None. Order: the ``api_key`` setting (not
    recommended), ``ANTHROPIC_API_KEY``, ``ANTHROPIC_AUTH_TOKEN`` (sent as a
    bearer token), then the keychain (``keychain`` is a callable returning the
    key or None; it defaults to :func:`keychain_read`)."""
    env = os.environ if environ is None else environ
    setting = str(config.get("api_key", "") or "").strip() if config is not None else ""
    if setting:
        return Credentials("x-api-key", setting, "setting")
    key = (env.get("ANTHROPIC_API_KEY") or "").strip()
    if key:
        return Credentials("x-api-key", key, "environment")
    token = (env.get("ANTHROPIC_AUTH_TOKEN") or "").strip()
    if token:
        return Credentials("Authorization", token, "environment")
    key = (keychain or keychain_read)()
    if key:
        return Credentials("x-api-key", key, "keychain")
    return None


# ---------------------------------------------------------------------------
# Options
# ---------------------------------------------------------------------------

class _Overlay(object):
    """A config whose ``overrides`` win over the settings (for one chat)."""

    def __init__(self, base, overrides):
        self._base = base
        self._overrides = overrides

    def get(self, key, default=None):
        if key in self._overrides:
            return self._overrides[key]
        return self._base.get(key, default)


def local_options(config, overrides=None, listed=None):
    """The chat's options: Model and Effort. The models are the ``api_models``
    setting's when it names any, else ``listed`` (``[(id, name)]`` from
    :func:`fetch_models`), else :data:`API_MODELS`; the current model is
    always among them. ``overrides`` are the chat's own values for ``model``
    and ``effort``; the settings give the rest."""
    overrides = overrides or {}
    names = dict(MODEL_NAMES)
    names.update(listed or ())
    models = config.get("api_models")
    if not isinstance(models, (list, tuple)) or not models \
            or not all(isinstance(m, str) and m for m in models):
        models = [m for m, _ in listed] if listed else API_MODELS
    model = overrides["model"] if "model" in overrides else _opt(config, "model")
    model_choices = [make_choice(m, names.get(m, m), m) for m in models]
    if model not in models:
        model_choices.insert(0, make_choice(model, names.get(model, model),
                                            "From the settings"))
    effort = overrides["effort"] if "effort" in overrides \
        else str(_opt(config, "effort") or "")
    effort_choices = [make_choice(e, EFFORT_NAMES[e]) for e in EFFORTS]
    if effort not in EFFORTS:
        effort_choices.insert(0, make_choice(effort, EFFORT_NAMES.get(effort) or "Not set",
                                             "From the settings" if effort else ""))
    return [make_option("model", "Model", "model", model, model_choices),
            make_option("effort", "Effort", "thought_level", effort, effort_choices)]


# ---------------------------------------------------------------------------
# Request
# ---------------------------------------------------------------------------

def build_request_body(messages, system, config):
    """The JSON body for ``POST /v1/messages``. Sampling parameters are never
    sent (the newer models reject them)."""
    body = {
        "model": str(_opt(config, "model")),
        "max_tokens": int(_opt(config, "max_tokens")),
        "stream": True,
        "messages": messages,
        "system": system,
    }
    if _truthy(_opt(config, "thinking")):
        body["thinking"] = {"type": "adaptive", "display": "summarized"}
    effort = str(_opt(config, "effort") or "").strip()
    if effort:
        body["output_config"] = {"effort": effort}
    return body


def _opt(config, key):
    value = config.get(key, DEFAULTS[key])
    return DEFAULTS[key] if value is None else value


def _truthy(value):
    if isinstance(value, str):
        return value.strip().lower() not in ("", "false", "0", "no", "off")
    return bool(value)


def base_url(config, environ=None):
    """The API's base URL: the ``base_url`` setting, ``ANTHROPIC_BASE_URL`` or
    the public API; no trailing slash."""
    env = os.environ if environ is None else environ
    base = str(config.get("base_url", "") or "").strip() or \
        (env.get("ANTHROPIC_BASE_URL") or "").strip() or DEFAULT_BASE_URL
    return base.rstrip("/")


def endpoint(config, environ=None):
    return base_url(config, environ) + "/v1/messages"


# ---------------------------------------------------------------------------
# Models
# ---------------------------------------------------------------------------

def fetch_models(config, creds, environ=None, timeout=MODELS_TIMEOUT, ssl_context=None):
    """The models ``creds`` can use, newest first, as ``[(id, display name)]``:
    ``GET /v1/models``, every page. Raises RuntimeError with a message (never
    the key) when the list cannot be had."""
    first = base_url(config, environ) + "/v1/models?limit=1000"
    headers = {"anthropic-version": ANTHROPIC_VERSION, "accept": "application/json"}
    headers.update(creds.headers())
    out = []
    after = None
    for _ in range(MODELS_MAX_PAGES):
        url = first if after is None else first + "&after_id=" + urllib.parse.quote(after)
        req = urllib.request.Request(url, headers=headers, method="GET")
        try:
            with urllib.request.urlopen(req, timeout=timeout, context=ssl_context) as resp:
                page = json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            try:
                body = exc.read()
            except Exception:
                body = b""
            failure = describe_http_error(exc.code, body, exc.headers)
            exc.close()
            raise RuntimeError(failure.message)
        except (urllib.error.URLError, OSError) as exc:
            raise RuntimeError("Could not reach the Anthropic API: %s"
                               % (getattr(exc, "reason", exc),))
        except ValueError:
            raise RuntimeError("The Anthropic API sent a model list that is not JSON.")
        if not isinstance(page, dict):
            raise RuntimeError("The Anthropic API sent a model list of the wrong shape.")
        for model in page.get("data") or ():
            if isinstance(model, dict) and isinstance(model.get("id"), str) and model["id"]:
                name = model.get("display_name")
                out.append((model["id"], name if isinstance(name, str) and name
                            else model["id"]))
        after = page.get("last_id")
        if not page.get("has_more") or not isinstance(after, str) or not after:
            break
    if not out:
        raise RuntimeError("The Anthropic API listed no models.")
    return out


class ModelList(object):
    """The model lists already fetched, one per API and key (the key's hash,
    not the key, is kept), each used for :data:`MODELS_TTL` seconds."""

    def __init__(self, fetch=fetch_models, clock=time.monotonic):
        self._fetch = fetch
        self._clock = clock
        self._lock = threading.Lock()
        self._lists = {}     # key -> (fetched at, [(id, name)])
        self._waiting = {}   # key -> [done, ...] while a fetch runs

    @staticmethod
    def _key(config, creds):
        digest = hashlib.sha256(creds.value.encode("utf-8")).hexdigest()[:16]
        return (base_url(config), creds.header, digest)

    def cached(self, config, creds):
        """The fresh list for this API and key, or None."""
        if creds is None:
            return None
        with self._lock:
            entry = self._lists.get(self._key(config, creds))
        if entry is None or self._clock() - entry[0] > MODELS_TTL:
            return None
        return entry[1]

    def load(self, config, creds, done):
        """Fetches the list on a worker thread; ``done(error)`` is called
        there once, with None or a message. Calls for the same API and key
        while a fetch runs share it."""
        key = self._key(config, creds)
        with self._lock:
            if key in self._waiting:
                self._waiting[key].append(done)
                return
            self._waiting[key] = [done]

        def run():
            error = None
            try:
                models = self._fetch(config, creds)
                with self._lock:
                    self._lists[key] = (self._clock(), list(models))
            except Exception as exc:  # RuntimeError, or a bug: the old list stays
                error = str(exc) or exc.__class__.__name__
            with self._lock:
                waiting = self._waiting.pop(key, [])
            for fn in waiting:
                fn(error)

        thread = threading.Thread(target=run, name="anthropic-models")
        thread.daemon = True
        thread.start()


_model_list = ModelList()


def _reader(resp):
    """A ``read_chunk`` for :func:`iter_sse`: returns what has arrived (read1
    hands back data as soon as any is available, instead of waiting for 8 KiB)."""
    read1 = getattr(resp, "read1", None)
    if read1 is not None:
        return lambda: read1(8192)
    return lambda: resp.read(8192)


def _force_close(resp):
    """Closes a response another thread may be blocked reading. Shutting the
    socket down wakes the reader; the attribute path is CPython's, so every
    step is optional."""
    try:
        sock = resp.fp.raw._sock
        sock.shutdown(2)  # SHUT_RDWR
    except Exception:
        pass
    try:
        resp.close()
    except Exception:
        pass


# ---------------------------------------------------------------------------
# Backend and session
# ---------------------------------------------------------------------------

class AnthropicApiBackend(AgentBackend):
    name = "anthropic_api"
    title = "Claude"
    defaults = DEFAULTS

    def __init__(self, config=None, keychain=None, models=None):
        AgentBackend.__init__(self, config)
        self._keychain = keychain  # for tests; None uses the real keychain
        self.models = models or _model_list  # a ModelList; tests give their own

    def start_session(self, context=None):
        return AnthropicSession(self, context)

    def credentials(self, environ=None):
        return resolve_credentials(self.config, environ=environ, keychain=self._keychain)


class AnthropicSession(AgentSession):
    def __init__(self, backend, context=None):
        AgentSession.__init__(self, backend, context)
        self._response = None
        self._response_lock = threading.Lock()
        self._ssl = ssl.create_default_context()
        self._overrides = {}  # this chat's Model and Effort, once changed
        # The listed models ([(id, name)]); looked up in the cache once (the
        # key may come from the keychain, a subprocess), then on refreshes.
        self._listed = None
        self._listed_looked = False

    @property
    def options(self):
        with self._opt_lock:
            overrides = dict(self._overrides)
        backend = self.backend
        with self._opt_lock:
            looked, self._listed_looked = self._listed_looked, True
        if not looked:
            listed = backend.models.cached(backend.config, backend.credentials())
            with self._opt_lock:
                self._listed = listed
        with self._opt_lock:
            listed = self._listed
        return local_options(backend.config, overrides, listed)

    def refresh_choices(self, option_id, done):
        """The Model choices come from ``GET /v1/models``, fetched when they
        are first shown and again after :data:`MODELS_TTL`."""
        backend = self.backend
        if option_id != "model":
            return True
        creds = backend.credentials()
        if creds is None:
            return True
        listed = backend.models.cached(backend.config, creds)
        if listed is not None:
            with self._opt_lock:
                self._listed, self._listed_looked = listed, True
            return True

        def loaded(error):
            if error is None:
                with self._opt_lock:
                    self._listed = backend.models.cached(backend.config, creds)
                    self._listed_looked = True
                self._notify("options", self.options)
            done(error)
        backend.models.load(backend.config, creds, loaded)
        return False

    def set_option(self, option_id, value, done=None):
        error = None
        try:
            option = next((o for o in self.options if o["id"] == option_id), None)
            if option is None:
                raise ValueError("This chat has no setting %s." % option_id)
            if value not in choice_values(option):
                raise ValueError("%s has no choice %s." % (option["name"], value))
            with self._opt_lock:
                self._overrides[option_id] = value
        except ValueError as exc:
            error = Error("Could not change the setting: %s" % (exc,), "config")
        if error is None:
            self._notify("options", self.options)
        if done is not None:
            done(error)

    def _on_cancel(self):
        self._cancel.set()  # wakes a retry wait
        with self._response_lock:
            resp = self._response
        if resp is not None:
            _force_close(resp)

    def run_turn(self, text, turn):
        backend = self.backend
        creds = backend.credentials()
        if creds is None:
            turn.finish(Error(NO_KEY_HELP, "no_api_key"))
            return
        user_msg = {"role": "user", "content": text}
        messages = self.history + [user_msg]
        with self._opt_lock:
            overrides = dict(self._overrides)
        body = build_request_body(messages, self.system_prompt(),
                                  _Overlay(backend.config, overrides))
        data = json.dumps(body).encode("utf-8")

        resp = self._connect(data, creds, endpoint(backend.config), turn)
        if resp is None:
            return
        acc = StreamAccumulator()
        error = None
        try:
            with self._response_lock:
                self._response = resp
            if turn.cancelled:
                turn.finish(Done("cancelled"))
                return
            for event_name, data_text in iter_sse(_reader(resp)):
                if turn.cancelled:
                    break
                for ev in acc.feed(event_name, data_text):
                    if isinstance(ev, Error):
                        error = ev
                    else:
                        turn.emit(ev)
                if error is not None or acc.message_done:
                    break
        except Exception as exc:
            if not turn.cancelled:
                turn.finish(Error("The connection to the API broke: %s" % (exc,), "network"))
                return
        finally:
            with self._response_lock:
                self._response = None
            _force_close(resp)

        if turn.cancelled:
            turn.finish(Done("cancelled"))
            return
        if error is not None:
            turn.finish(error)  # not retried: the answer had started
            return
        if not acc.message_done:
            turn.finish(Error("The answer was cut off before it finished. Try again.",
                              "stream_incomplete"))
            return
        # Only a completed answer with text becomes history.
        if acc.has_text():
            self.history.append(user_msg)
            self.history.append({"role": "assistant", "content": acc.assistant_content()})
        turn.finish(Done(acc.stop_reason, dict(acc.usage)))

    def _connect(self, data, creds, url, turn):
        """Opens the streaming response, retrying 429/529/5xx with backoff.
        Returns the response, or None after finishing the turn."""
        headers = {
            "content-type": "application/json",
            "accept": "text/event-stream",
            "anthropic-version": ANTHROPIC_VERSION,
        }
        headers.update(creds.headers())
        attempt = 0
        while True:
            if turn.cancelled:
                turn.finish(Done("cancelled"))
                return None
            req = urllib.request.Request(url, data=data, headers=headers, method="POST")
            try:
                return urllib.request.urlopen(req, timeout=SOCKET_TIMEOUT, context=self._ssl)
            except urllib.error.HTTPError as exc:
                try:
                    body = exc.read()
                except Exception:
                    body = b""
                failure = describe_http_error(exc.code, body, exc.headers)
                exc.close()
            except (urllib.error.URLError, OSError, ValueError) as exc:
                reason = getattr(exc, "reason", exc)
                turn.finish(Error("Could not reach the Anthropic API: %s" % (reason,), "network"))
                return None
            if not failure.retryable or attempt >= MAX_RETRIES:
                turn.finish(Error(failure.message, failure.kind))
                return None
            delay = failure.retry_after
            if delay is None:
                delay = min(2.0 ** attempt, MAX_RETRY_WAIT)
            if self._cancel.wait(delay):
                turn.finish(Done("cancelled"))
                return None
            attempt += 1
