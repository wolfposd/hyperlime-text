"""Hyperlime Agents: the Anthropic client against a local HTTP server.

The server runs in a thread on 127.0.0.1 and replays scripted responses; no
test reaches the real API.
"""

import http.server
import json
import os
import socket
import threading
import time
import unittest
from unittest import mock

from tests.support import agents
from tests.test_agents_anthropic import CANNED, sse

api = agents("backends.anthropic_api")
base = agents("backends.base")


class Script(object):
    """Scripted responses, one per request. Each is a dict with ``status``,
    ``headers`` and ``body`` (bytes); ``hang`` sends the body and then keeps
    the connection open until the test ends."""

    def __init__(self, *responses):
        self.responses = list(responses)
        self.requests = []
        self.release = threading.Event()


def make_handler(script):
    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.0"

        def log_message(self, *args):
            pass

        def do_GET(self):
            self.do_POST()

        def do_POST(self):
            length = int(self.headers.get("Content-Length") or 0)
            raw = self.rfile.read(length)
            script.requests.append({
                "method": self.command,
                "path": self.path,
                "headers": {k.lower(): v for k, v in self.headers.items()},
                "body": json.loads(raw.decode("utf-8")) if raw else None,
            })
            spec = script.responses.pop(0) if script.responses else {
                "status": 500,
                "body": b'{"type":"error","error":{"type":"api_error","message":"no script"}}'}
            status = spec.get("status", 200)
            self.send_response(status)
            self.send_header("Content-Type", "text/event-stream"
                             if status == 200 and self.command == "POST"
                             else "application/json")
            for k, v in spec.get("headers", {}).items():
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(spec.get("body", b""))
            self.wfile.flush()
            if spec.get("hang"):
                script.release.wait(10)
    return Handler


class _QuickServer(http.server.ThreadingHTTPServer):
    def server_bind(self):
        # HTTPServer.server_bind resolves the host name with getfqdn(), which
        # can take tens of seconds without a reverse DNS entry for 127.0.0.1.
        socketserver_bind(self)
        self.server_name = "127.0.0.1"
        self.server_port = self.server_address[1]


def socketserver_bind(server):
    import socketserver
    socketserver.TCPServer.server_bind(server)


class LocalServer(object):
    def __init__(self, script):
        self.script = script
        self.httpd = _QuickServer(("127.0.0.1", 0), make_handler(script))
        self.httpd.daemon_threads = True
        self.url = "http://127.0.0.1:%d" % self.httpd.server_address[1]
        self.thread = threading.Thread(target=self.httpd.serve_forever, kwargs={"poll_interval": 0.02},
                                       daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.script.release.set()
        self.httpd.shutdown()
        self.httpd.server_close()


def config(url, **extra):
    cfg = {"base_url": url, "api_key": "sk-test-123", "model": "claude-test",
           "max_tokens": 1000, "effort": "low", "thinking": True}
    cfg.update(extra)
    return cfg


def ok(body=CANNED):
    return {"status": 200, "body": body, "headers": {}}


def error(status, type_, message, headers=None):
    body = json.dumps({"type": "error", "error": {"type": type_, "message": message}})
    return {"status": status, "body": body.encode("utf-8"), "headers": headers or {}}


def run_prompt(session, text, timeout=10):
    events = []
    finished = threading.Event()

    def on_event(event):
        events.append(event)
        if isinstance(event, (base.Done, base.Error)):
            finished.set()
    session.prompt(text, on_event)
    if not finished.wait(timeout):
        raise AssertionError("turn did not finish: %r" % (events,))
    return events


class AnthropicHttpTests(unittest.TestCase):
    def setUp(self):
        # Keep the real environment out of key and URL resolution.
        self._env = mock.patch.dict(os.environ, {}, clear=False)
        self._env.start()
        for name in ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"):
            os.environ.pop(name, None)

    def tearDown(self):
        self._env.stop()

    def serve(self, *responses):
        script = Script(*responses)
        return script, LocalServer(script)

    def test_streams_text_and_thinking_and_keeps_history(self):
        second_answer = sse(
            ("message_start", {"message": {"usage": {}}}),
            ("content_block_start", {"index": 0, "content_block": {"type": "text"}}),
            ("content_block_delta", {"index": 0, "delta": {"type": "text_delta", "text": "Second"}}),
            ("content_block_stop", {"index": 0}),
            ("message_delta", {"delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
            ("message_stop", {}))
        script, server = self.serve(ok(), ok(second_answer))
        with server:
            session = api.AnthropicApiBackend(config(server.url)).start_session({"system": "File: a.py"})
            events = run_prompt(session, "Hi there")
            self.assertEqual(events[:2], [base.Thinking("Let me think"), base.Thinking(" about it.")])
            self.assertEqual(events[2:4], [base.TextDelta("Hello"), base.TextDelta(", world")])
            self.assertEqual(events[-1].__class__, base.Done)
            self.assertEqual(events[-1].stop_reason, "end_turn")
            self.assertEqual(events[-1].usage["output_tokens"], 42)

            req = script.requests[0]
            self.assertEqual(req["path"], "/v1/messages")
            self.assertEqual(req["headers"]["x-api-key"], "sk-test-123")
            self.assertEqual(req["headers"]["anthropic-version"], "2026-10-21")
            self.assertEqual(req["headers"]["content-type"], "application/json")
            self.assertNotIn("authorization", req["headers"])
            body = req["body"]
            self.assertEqual(body["model"], "claude-test")
            self.assertEqual(body["max_tokens"], 1000)
            self.assertTrue(body["stream"])
            self.assertEqual(body["thinking"], {"type": "adaptive", "display": "summarized"})
            self.assertEqual(body["output_config"], {"effort": "low"})
            for key in ("temperature", "top_p", "top_k"):
                self.assertNotIn(key, body)
            self.assertIn("File: a.py", body["system"])
            self.assertEqual(body["messages"], [{"role": "user", "content": "Hi there"}])

            run_prompt(session, "And again")
            second = script.requests[1]["body"]["messages"]
            self.assertEqual(second[0], {"role": "user", "content": "Hi there"})
            self.assertEqual(second[1]["role"], "assistant")
            self.assertEqual(second[1]["content"][0],
                             {"type": "thinking", "thinking": "Let me think about it.",
                              "signature": "SIG=="})
            self.assertEqual(second[1]["content"][1], {"type": "text", "text": "Hello, world"})
            self.assertEqual(second[2], {"role": "user", "content": "And again"})

    def test_429_with_retry_after_then_success(self):
        script, server = self.serve(error(429, "rate_limit_error", "slow down",
                                          {"retry-after": "0"}), ok())
        with server:
            events = run_prompt(api.AnthropicApiBackend(config(server.url)).start_session(), "x")
        self.assertEqual(len(script.requests), 2)
        self.assertIsInstance(events[-1], base.Done)
        self.assertFalse([e for e in events if isinstance(e, base.Error)])

    def test_529_retries_twice_then_reports_overloaded(self):
        script, server = self.serve(*[error(529, "overloaded_error", "busy", {"retry-after": "0"})
                                      for _ in range(3)])
        with server:
            session = api.AnthropicApiBackend(config(server.url)).start_session()
            events = run_prompt(session, "x")
        self.assertEqual(len(script.requests), 3)
        self.assertIsInstance(events[-1], base.Error)
        self.assertEqual(events[-1].kind, "overloaded_error")
        self.assertEqual(session.history, [])

    def test_5xx_is_retried(self):
        script, server = self.serve(error(503, "api_error", "x", {"retry-after": "0"}), ok())
        with server:
            events = run_prompt(api.AnthropicApiBackend(config(server.url)).start_session(), "x")
        self.assertEqual(len(script.requests), 2)
        self.assertIsInstance(events[-1], base.Done)

    def test_401_is_not_retried(self):
        script, server = self.serve(error(401, "authentication_error", "invalid x-api-key"), ok())
        with server:
            session = api.AnthropicApiBackend(config(server.url)).start_session()
            events = run_prompt(session, "x")
        self.assertEqual(len(script.requests), 1)
        self.assertEqual(events[-1].kind, "authentication_error")
        self.assertIn("rejected", events[-1].message)
        self.assertNotIn("sk-test-123", events[-1].message)
        self.assertEqual(session.history, [])

    def test_spend_limit_is_named_and_not_retried(self):
        body = json.dumps({"type": "error", "error": {
            "type": "rate_limit_error", "message": "over",
            "details": {"error_code": "enforced_spend_limit_reached"}}}).encode("utf-8")
        script, server = self.serve({"status": 429, "body": body, "headers": {"retry-after": "0"}})
        with server:
            events = run_prompt(api.AnthropicApiBackend(config(server.url)).start_session(), "x")
        self.assertEqual(len(script.requests), 1)
        self.assertIn("monthly spend limit reached", events[-1].message.lower())

    def test_error_event_mid_stream_is_not_retried(self):
        broken = sse(
            ("message_start", {"message": {"usage": {}}}),
            ("content_block_start", {"index": 0, "content_block": {"type": "text"}}),
            ("content_block_delta", {"index": 0, "delta": {"type": "text_delta", "text": "half"}}),
            ("error", {"type": "error", "error": {"type": "overloaded_error",
                                                  "message": "Overloaded"}}))
        script, server = self.serve(ok(broken), ok())
        with server:
            session = api.AnthropicApiBackend(config(server.url)).start_session()
            events = run_prompt(session, "x")
        self.assertEqual(len(script.requests), 1)
        self.assertEqual(events[0], base.TextDelta("half"))
        self.assertEqual(events[-1], base.Error("Overloaded", "overloaded_error"))
        self.assertEqual(len(events), 2)
        self.assertEqual(session.history, [])

    def test_refusal_is_reported_with_its_stop_reason(self):
        refusal = sse(
            ("message_start", {"message": {"usage": {}}}),
            ("message_delta", {"delta": {"stop_reason": "refusal"}}),
            ("message_stop", {}))
        script, server = self.serve(ok(refusal))
        with server:
            session = api.AnthropicApiBackend(config(server.url)).start_session()
            events = run_prompt(session, "x")
        self.assertEqual(events[-1].stop_reason, "refusal")
        self.assertEqual(session.history, [])  # no text: nothing to keep

    def test_stream_cut_off_before_message_stop(self):
        cut = sse(
            ("message_start", {"message": {"usage": {}}}),
            ("content_block_start", {"index": 0, "content_block": {"type": "text"}}),
            ("content_block_delta", {"index": 0, "delta": {"type": "text_delta", "text": "x"}}))
        script, server = self.serve(ok(cut))
        with server:
            events = run_prompt(api.AnthropicApiBackend(config(server.url)).start_session(), "x")
        self.assertEqual(events[-1].kind, "stream_incomplete")

    def test_cancel_closes_the_stream_and_reports_cancelled(self):
        first = sse(
            ("message_start", {"message": {"usage": {}}}),
            ("content_block_start", {"index": 0, "content_block": {"type": "text"}}),
            ("content_block_delta", {"index": 0, "delta": {"type": "text_delta", "text": "partial"}}))
        script, server = self.serve({"status": 200, "body": first, "headers": {}, "hang": True})
        with server:
            session = api.AnthropicApiBackend(config(server.url)).start_session()
            got_text = threading.Event()
            finished = threading.Event()
            events = []

            def on_event(event):
                events.append(event)
                if isinstance(event, base.TextDelta):
                    got_text.set()
                if isinstance(event, (base.Done, base.Error)):
                    finished.set()
            session.prompt("x", on_event)
            self.assertTrue(got_text.wait(5))
            started = time.time()
            session.cancel()
            self.assertTrue(finished.wait(5), "cancel did not end the turn")
            self.assertLess(time.time() - started, 4)
            self.assertEqual(events[-1], base.Done("cancelled", None))
            self.assertEqual(session.history, [])
            self.assertFalse(session.busy)

    def test_cancel_during_retry_wait(self):
        script, server = self.serve(error(429, "rate_limit_error", "slow",
                                          {"retry-after": "30"}))
        with server:
            session = api.AnthropicApiBackend(config(server.url)).start_session()
            finished = threading.Event()
            events = []

            def on_event(event):
                events.append(event)
                if isinstance(event, (base.Done, base.Error)):
                    finished.set()
            session.prompt("x", on_event)
            deadline = time.time() + 5
            while not script.requests and time.time() < deadline:
                time.sleep(0.01)
            session.cancel()
            self.assertTrue(finished.wait(5), "cancel did not interrupt the retry wait")
            self.assertEqual(events[-1], base.Done("cancelled", None))
        self.assertEqual(len(script.requests), 1)

    def test_second_prompt_while_busy_is_refused(self):
        script, server = self.serve({"status": 200, "body": b"", "headers": {}, "hang": True})
        with server:
            session = api.AnthropicApiBackend(config(server.url)).start_session()
            session.prompt("x", lambda e: None)
            with self.assertRaises(base.SessionBusy):
                session.prompt("y", lambda e: None)
            session.cancel()

    def test_bearer_token_is_sent_as_authorization(self):
        script, server = self.serve(ok())
        cfg = {"base_url": server.url, "model": "m"}
        with server, mock.patch.dict(os.environ, {"ANTHROPIC_AUTH_TOKEN": "tok-9"}):
            run_prompt(api.AnthropicApiBackend(cfg, keychain=lambda: None).start_session(), "x")
        self.assertEqual(script.requests[0]["headers"]["authorization"], "Bearer tok-9")
        self.assertNotIn("x-api-key", script.requests[0]["headers"])

    def test_base_url_from_environment(self):
        script, server = self.serve(ok())
        cfg = {"model": "m"}
        with server, mock.patch.dict(os.environ, {"ANTHROPIC_BASE_URL": server.url,
                                                  "ANTHROPIC_API_KEY": "k"}):
            run_prompt(api.AnthropicApiBackend(cfg, keychain=lambda: None).start_session(), "x")
        self.assertEqual(len(script.requests), 1)

    def test_missing_key_explains_how_to_set_one(self):
        script, server = self.serve(ok())
        with server:
            backend = api.AnthropicApiBackend({"base_url": server.url}, keychain=lambda: None)
            events = run_prompt(backend.start_session(), "x")
        self.assertEqual(script.requests, [])
        self.assertEqual(events[-1].kind, "no_api_key")
        self.assertIn("ANTHROPIC_API_KEY", events[-1].message)
        self.assertIn("security add-generic-password", events[-1].message)

    def test_unreachable_host_reports_network_error(self):
        probe = socket.socket()
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
        probe.close()
        events = run_prompt(api.AnthropicApiBackend(
            config("http://127.0.0.1:%d" % port)).start_session(), "x")
        self.assertEqual(events[-1].kind, "network")
        self.assertIsInstance(events[-1], base.Error)



def models_page(models, has_more=False):
    data = [{"type": "model", "id": i, "display_name": n, "created_at": "2026-01-01T00:00:00Z"}
            for i, n in models]
    return {"status": 200, "headers": {}, "body": json.dumps({
        "data": data, "has_more": has_more,
        "first_id": data[0]["id"] if data else None,
        "last_id": data[-1]["id"] if data else None}).encode("utf-8")}


class ModelListTests(unittest.TestCase):
    def creds(self, key="sk-test-123"):
        return api.Credentials("x-api-key", key, "setting")

    def test_fetches_every_page_with_the_key_and_version(self):
        script = Script(models_page([("claude-b", "B"), ("claude-a", "A")], has_more=True),
                        models_page([("claude-old", "")]))
        with LocalServer(script) as server:
            models = api.fetch_models({"base_url": server.url + "/"}, self.creds())
        self.assertEqual(models, [("claude-b", "B"), ("claude-a", "A"),
                                  ("claude-old", "claude-old")])
        first, second = script.requests
        self.assertEqual((first["method"], first["path"]), ("GET", "/v1/models?limit=1000"))
        self.assertEqual(second["path"], "/v1/models?limit=1000&after_id=claude-a")
        self.assertEqual(first["headers"]["x-api-key"], "sk-test-123")
        self.assertEqual(first["headers"]["anthropic-version"], api.ANTHROPIC_VERSION)

    def test_errors_say_why_without_the_key(self):
        rejected = {"status": 401, "headers": {}, "body": json.dumps({
            "type": "error", "error": {"type": "authentication_error",
                                       "message": "invalid x-api-key"}}).encode("utf-8")}
        for response, words in ((rejected, "rejected"),
                                (models_page([]), "listed no models"),
                                ({"status": 200, "headers": {}, "body": b"<html>"}, "not JSON")):
            with LocalServer(Script(response)) as server:
                with self.assertRaises(RuntimeError) as cm:
                    api.fetch_models({"base_url": server.url}, self.creds("sk-secret-9"))
            self.assertIn(words, str(cm.exception))
            self.assertNotIn("sk-secret-9", str(cm.exception))

    def test_the_list_is_kept_per_api_and_key_for_a_while(self):
        now = [1000.0]
        calls = []

        def fetch(config, creds):
            calls.append(creds.value)
            return [("claude-" + creds.value, "M")]
        models = api.ModelList(fetch, clock=lambda: now[0])
        config = {"base_url": "http://x"}
        self.assertIsNone(models.cached(config, self.creds("k1")))
        done = threading.Event()
        errors = []
        models.load(config, self.creds("k1"), lambda e: (errors.append(e), done.set()))
        self.assertTrue(done.wait(5))
        self.assertEqual(errors, [None])
        self.assertEqual(models.cached(config, self.creds("k1")), [("claude-k1", "M")])
        self.assertIsNone(models.cached(config, self.creds("k2")))  # another key
        self.assertIsNone(models.cached({"base_url": "http://y"}, self.creds("k1")))
        self.assertIsNone(models.cached(config, None))
        now[0] += api.MODELS_TTL + 1
        self.assertIsNone(models.cached(config, self.creds("k1")))  # too old
        self.assertEqual(calls, ["k1"])

    def test_a_failed_fetch_reports_and_keeps_nothing(self):
        def fetch(config, creds):
            raise RuntimeError("offline")
        models = api.ModelList(fetch)
        done = threading.Event()
        errors = []
        models.load({}, self.creds(), lambda e: (errors.append(e), done.set()))
        self.assertTrue(done.wait(5))
        self.assertEqual(errors, ["offline"])
        self.assertIsNone(models.cached({}, self.creds()))

if __name__ == "__main__":
    unittest.main()
