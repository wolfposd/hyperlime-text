"""Hyperlime Agents: the Anthropic backend's pure parts (no network)."""

import json
import subprocess
import unittest
from unittest import mock

from tests.support import agents

api = agents("backends.anthropic_api")
base = agents("backends.base")

Done, Error, TextDelta, Thinking = base.Done, base.Error, base.TextDelta, base.Thinking


def sse(*events):
    """Bytes of SSE frames for ``(event, payload)`` pairs."""
    out = []
    for name, payload in events:
        data = payload if isinstance(payload, str) else json.dumps(payload)
        out.append("event: %s\ndata: %s\n\n" % (name, data))
    return "".join(out).encode("utf-8")


CANNED = sse(
    ("message_start", {"type": "message_start",
                       "message": {"id": "m1", "usage": {"input_tokens": 12, "output_tokens": 1}}}),
    ("ping", {"type": "ping"}),
    ("content_block_start", {"type": "content_block_start", "index": 0,
                             "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
    ("content_block_delta", {"type": "content_block_delta", "index": 0,
                             "delta": {"type": "thinking_delta", "thinking": "Let me think"}}),
    ("content_block_delta", {"type": "content_block_delta", "index": 0,
                             "delta": {"type": "thinking_delta", "thinking": " about it."}}),
    ("content_block_delta", {"type": "content_block_delta", "index": 0,
                             "delta": {"type": "signature_delta", "signature": "SIG=="}}),
    ("content_block_stop", {"type": "content_block_stop", "index": 0}),
    ("content_block_start", {"type": "content_block_start", "index": 1,
                             "content_block": {"type": "text", "text": ""}}),
    ("content_block_delta", {"type": "content_block_delta", "index": 1,
                             "delta": {"type": "text_delta", "text": "Hello"}}),
    ("content_block_delta", {"type": "content_block_delta", "index": 1,
                             "delta": {"type": "text_delta", "text": ", world"}}),
    ("content_block_delta", {"type": "content_block_delta", "index": 1,
                             "delta": {"type": "brand_new_delta", "x": 1}}),
    ("content_block_stop", {"type": "content_block_stop", "index": 1}),
    ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                       "usage": {"output_tokens": 42}}),
    ("message_stop", {"type": "message_stop"}),
)


def run_stream(data, chunk=None):
    """Feeds ``data`` through SSEDecoder + StreamAccumulator; returns (events, acc)."""
    decoder = api.SSEDecoder()
    acc = api.StreamAccumulator()
    events = []
    step = chunk or len(data)
    for i in range(0, len(data), step):
        for name, payload in decoder.feed(data[i:i + step]):
            events.extend(acc.feed(name, payload))
    return events, acc


class SSEDecoderTests(unittest.TestCase):
    def test_frames_comments_and_crlf(self):
        dec = api.SSEDecoder()
        out = dec.feed(b": keep-alive\r\nevent: ping\r\ndata: {}\r\n\r\n"
                       b"data: plain\n\n"
                       b"event: no_data\n\n")
        self.assertEqual(out, [("ping", "{}"), ("message", "plain")])

    def test_multi_line_data_joins_with_newlines(self):
        self.assertEqual(api.SSEDecoder().feed(b"data: a\ndata: b\n\n"), [("message", "a\nb")])

    def test_chunks_may_split_anywhere(self):
        data = CANNED
        whole = api.SSEDecoder().feed(data)
        for step in (1, 2, 7):
            dec = api.SSEDecoder()
            got = []
            for i in range(0, len(data), step):
                got.extend(dec.feed(data[i:i + step]))
            self.assertEqual(got, whole, "chunk size %d" % step)

    def test_incomplete_trailing_event_is_dropped(self):
        dec = api.SSEDecoder()
        self.assertEqual(dec.feed(b"event: a\ndata: 1\n\nevent: b\ndata: 2"), [("a", "1")])

    def test_iter_sse_reads_until_empty(self):
        chunks = [b"event: x\n", b"data: 1\n\n", b""]
        self.assertEqual(list(api.iter_sse(lambda: chunks.pop(0))), [("x", "1")])


class StreamAccumulatorTests(unittest.TestCase):
    def test_canned_stream_reports_thinking_and_text(self):
        events, acc = run_stream(CANNED, chunk=5)
        self.assertEqual(events, [
            Thinking("Let me think"), Thinking(" about it."),
            TextDelta("Hello"), TextDelta(", world"),
        ])
        self.assertTrue(acc.message_done)
        self.assertEqual(acc.stop_reason, "end_turn")
        self.assertEqual(acc.usage, {"input_tokens": 12, "output_tokens": 42})
        self.assertTrue(acc.has_text())

    def test_content_keeps_thinking_signature_for_the_next_turn(self):
        _, acc = run_stream(CANNED)
        self.assertEqual(acc.assistant_content(), [
            {"type": "thinking", "thinking": "Let me think about it.", "signature": "SIG=="},
            {"type": "text", "text": "Hello, world"},
        ])

    def test_thinking_without_signature_is_not_sent_back(self):
        data = sse(("content_block_start", {"index": 0, "content_block": {"type": "thinking"}}),
                   ("content_block_delta", {"index": 0,
                                           "delta": {"type": "thinking_delta", "thinking": "x"}}),
                   ("content_block_start", {"index": 1, "content_block": {"type": "text"}}),
                   ("content_block_delta", {"index": 1,
                                           "delta": {"type": "text_delta", "text": "ok"}}),
                   ("message_stop", {}))
        _, acc = run_stream(data)
        self.assertEqual(acc.assistant_content(), [{"type": "text", "text": "ok"}])

    def test_mid_stream_error_event_is_reported_and_ends_the_stream(self):
        data = sse(("message_start", {"message": {"usage": {}}}),
                   ("content_block_start", {"index": 0, "content_block": {"type": "text"}}),
                   ("content_block_delta", {"index": 0,
                                           "delta": {"type": "text_delta", "text": "part"}}),
                   ("error", {"type": "error",
                              "error": {"type": "overloaded_error", "message": "Overloaded"}}),
                   ("content_block_delta", {"index": 0,
                                           "delta": {"type": "text_delta", "text": "late"}}),
                   ("message_stop", {}))
        events, acc = run_stream(data)
        self.assertEqual(events[:1], [TextDelta("part")])
        self.assertEqual(events[1], Error("Overloaded", "overloaded_error"))
        self.assertEqual(len(events), 2)
        self.assertFalse(acc.message_done)
        self.assertEqual(acc.feed("message_stop", "{}"), [])

    def test_unknown_and_malformed_events_are_ignored(self):
        acc = api.StreamAccumulator()
        self.assertEqual(acc.feed("something_new", '{"a": 1}'), [])
        self.assertEqual(acc.feed("ping", ""), [])
        self.assertEqual(acc.feed("content_block_delta", "not json"), [])
        self.assertEqual(acc.feed("content_block_delta", '{"index": 9, "delta": {}}'), [])

    def test_stop_reason_refusal_is_kept(self):
        data = sse(("message_delta", {"delta": {"stop_reason": "refusal"}}),
                   ("message_stop", {}))
        _, acc = run_stream(data)
        self.assertEqual(acc.stop_reason, "refusal")
        self.assertFalse(acc.has_text())


class HttpErrorTests(unittest.TestCase):
    def body(self, type_, message, details=None):
        err = {"type": type_, "message": message}
        if details is not None:
            err["details"] = details
        return json.dumps({"type": "error", "error": err}).encode("utf-8")

    def test_status_mapping(self):
        cases = [
            (401, "authentication_error", False),
            (403, "permission_error", False),
            (402, "billing_error", False),
            (429, "rate_limit_error", True),
            (529, "overloaded_error", True),
            (500, "api_error", True),
            (503, "api_error", True),
            (400, "invalid_request_error", False),
            (404, "not_found_error", False),
        ]
        for status, kind, retry in cases:
            with self.subTest(status=status):
                f = api.describe_http_error(status, self.body(kind, "msg"), {})
                self.assertEqual((f.kind, f.retryable), (kind, retry))
                self.assertIn("HTTP %d" % status, f.message)
                self.assertIn("msg", f.message)

    def test_monthly_spend_limit_is_named_and_not_retried(self):
        f = api.describe_http_error(429, self.body(
            "rate_limit_error", "limit",
            {"error_code": "enforced_spend_limit_reached"}), {})
        self.assertIn("monthly spend limit reached", f.message.lower())
        self.assertFalse(f.retryable)

    def test_retry_after_header(self):
        self.assertEqual(api.describe_http_error(429, b"", {"retry-after": "2"}).retry_after, 2.0)
        self.assertEqual(api.describe_http_error(429, b"", {"retry-after": "abc"}).retry_after,
                         None)
        self.assertEqual(api.describe_http_error(429, b"", {"retry-after": "-1"}).retry_after,
                         None)
        self.assertEqual(api.describe_http_error(429, b"", {"retry-after": "9999"}).retry_after,
                         api.MAX_RETRY_WAIT)

    def test_unparseable_body_still_gives_a_message(self):
        f = api.describe_http_error(500, b"<html>oops</html>", {})
        self.assertTrue(f.retryable)
        self.assertIn("HTTP 500", f.message)


class CredentialTests(unittest.TestCase):
    def setUp(self):
        self.no_keychain = mock.Mock(return_value=None)

    def test_order_setting_env_key_token_keychain(self):
        keychain = mock.Mock(return_value="kc-key")
        env = {"ANTHROPIC_API_KEY": "env-key", "ANTHROPIC_AUTH_TOKEN": "tok"}
        creds = api.resolve_credentials({"api_key": " set-key "}, environ=env, keychain=keychain)
        self.assertEqual((creds.header, creds.value, creds.source), ("x-api-key", "set-key", "setting"))
        creds = api.resolve_credentials({}, environ=env, keychain=keychain)
        self.assertEqual((creds.value, creds.source), ("env-key", "environment"))
        creds = api.resolve_credentials({}, environ={"ANTHROPIC_AUTH_TOKEN": "tok"}, keychain=keychain)
        self.assertEqual(creds.headers(), {"Authorization": "Bearer tok"})
        creds = api.resolve_credentials({}, environ={}, keychain=keychain)
        self.assertEqual((creds.headers(), creds.source), ({"x-api-key": "kc-key"}, "keychain"))
        keychain.assert_called_once_with()

    def test_keychain_is_not_consulted_when_env_has_a_key(self):
        keychain = mock.Mock(return_value="kc-key")
        api.resolve_credentials({}, environ={"ANTHROPIC_API_KEY": "e"}, keychain=keychain)
        keychain.assert_not_called()

    def test_empty_values_count_as_missing(self):
        env = {"ANTHROPIC_API_KEY": "  ", "ANTHROPIC_AUTH_TOKEN": ""}
        self.assertIsNone(api.resolve_credentials({"api_key": ""}, environ=env,
                                                  keychain=self.no_keychain))
        self.no_keychain.assert_called_once_with()

    def test_nothing_gives_none(self):
        self.assertIsNone(api.resolve_credentials({}, environ={}, keychain=self.no_keychain))

    def test_keychain_read_runs_security_without_a_shell(self):
        done = subprocess.CompletedProcess(args=[], returncode=0, stdout=b"sk-123\n", stderr=b"")
        with mock.patch.object(api.sys, "platform", "darwin"), \
                mock.patch("subprocess.run", return_value=done) as run:
            self.assertEqual(api.keychain_read(), "sk-123")
        argv = run.call_args[0][0]
        self.assertEqual(argv, ["security", "find-generic-password", "-s", "Hyperlime Agents",
                                "-a", "anthropic", "-w"])
        self.assertNotIn("shell", run.call_args[1])

    def test_keychain_read_missing_item_or_other_platform(self):
        failed = subprocess.CompletedProcess(args=[], returncode=44, stdout=b"", stderr=b"no")
        with mock.patch.object(api.sys, "platform", "darwin"), \
                mock.patch("subprocess.run", return_value=failed):
            self.assertIsNone(api.keychain_read())
        with mock.patch.object(api.sys, "platform", "linux"), \
                mock.patch("subprocess.run") as run:
            self.assertIsNone(api.keychain_read())
        run.assert_not_called()

    def test_keychain_store_arguments_and_failure(self):
        ok = subprocess.CompletedProcess(args=[], returncode=0, stdout=b"", stderr=b"")
        with mock.patch.object(api.sys, "platform", "darwin"), \
                mock.patch("subprocess.run", return_value=ok) as run:
            api.keychain_store("sk-new")
        argv = run.call_args[0][0]
        self.assertEqual(argv[:2], ["security", "add-generic-password"])
        self.assertIn("-U", argv)
        self.assertEqual(argv[argv.index("-w") + 1], "sk-new")
        bad = subprocess.CompletedProcess(args=[], returncode=1, stdout=b"", stderr=b"denied")
        with mock.patch.object(api.sys, "platform", "darwin"), \
                mock.patch("subprocess.run", return_value=bad):
            with self.assertRaises(RuntimeError) as cm:
                api.keychain_store("sk-new")
        self.assertIn("denied", str(cm.exception))


class RequestTests(unittest.TestCase):
    MSGS = [{"role": "user", "content": "hi"}]

    def test_body_defaults(self):
        body = api.build_request_body(self.MSGS, "sys", {})
        self.assertEqual(body, {
            "model": "claude-opus-5-5", "max_tokens": 64000, "stream": True,
            "messages": self.MSGS, "system": "sys",
            "thinking": {"type": "adaptive", "display": "summarized"},
            "output_config": {"effort": "medium"},
        })

    def test_no_sampling_parameters_ever(self):
        body = api.build_request_body(self.MSGS, "s", {"temperature": 0.2, "top_p": 1})
        for key in ("temperature", "top_p", "top_k"):
            self.assertNotIn(key, body)

    def test_thinking_off_and_effort_empty(self):
        body = api.build_request_body(self.MSGS, "s", {"thinking": False, "effort": ""})
        self.assertNotIn("thinking", body)
        self.assertNotIn("output_config", body)

    def test_settings_object_style_config(self):
        class Settings(object):
            def __init__(self, values):
                self.values = values

            def get(self, key, default=None):
                return self.values.get(key, default)

        body = api.build_request_body(self.MSGS, "s", Settings({"model": "m2", "max_tokens": "100",
                                                               "thinking": "false"}))
        self.assertEqual((body["model"], body["max_tokens"]), ("m2", 100))
        self.assertNotIn("thinking", body)

    def test_endpoint_precedence(self):
        self.assertEqual(api.endpoint({}, environ={}), "https://api.anthropic.com/v1/messages")
        self.assertEqual(api.endpoint({}, environ={"ANTHROPIC_BASE_URL": "http://e/"}),
                         "http://e/v1/messages")
        self.assertEqual(api.endpoint({"base_url": "http://s:1/x/"},
                                      environ={"ANTHROPIC_BASE_URL": "http://e"}),
                         "http://s:1/x/v1/messages")


class BackendTests(unittest.TestCase):
    def test_registry(self):
        agents_base = agents("backends")
        backend = agents_base.create_backend("anthropic_api", {"model": "m"})
        self.assertEqual(backend.name, "anthropic_api")
        self.assertEqual(backend.option("model"), "m")
        with self.assertRaises(ValueError):
            agents_base.create_backend("nope")

    def test_system_prompt_layers(self):
        backend = api.AnthropicApiBackend({"system_prompt": "Use tabs."})
        session = backend.start_session({"system": "File: a.py"})
        text = session.system_prompt()
        self.assertIn("Hyperlime", text)
        self.assertLess(text.index("Use tabs."), text.index("File: a.py"))
        self.assertFalse(session.busy)


if __name__ == "__main__":
    unittest.main()
