"""Hyperlime Agents: the settings of a chat (options) and the settings bar.

Pure parts are tested directly; the ACP sessions run the fake agent
(``fake_acp_agent.py``); the chat tests drive the controller through the fake
editor, as ``test_agents_chat`` does.
"""

import copy
import os
import shutil
import tempfile
import threading
import time
import unittest
from unittest import mock

import sublime
import sublime_plugin

from tests.support import AGENTS_DIR, HostTestCase, agents
from tests.test_agents_acp import fake_command
from tests.test_agents_http import LocalServer, Script, ok, run_prompt as http_run_prompt

acp = agents("backends.acp")
base = agents("backends.base")
anthropic = agents("backends.anthropic_api")
chat = agents("chat")
commands = agents("agents")
settings = agents("settings")

Done, Error = base.Done, base.Error
READY, STARTING, FAILED = base.READY, base.STARTING, base.FAILED
STATE_FILE = settings.STATE_FILE


# What the fake model list says: the four models the tests expect.
LISTED = [("claude-opus-5-5", "Opus 5.5"), ("claude-sonnet-5-5", "Sonnet 5.5"),
          ("claude-haiku-5-5", "Haiku 5.5"), ("claude-fable-5-2", "Fable 5.2")]


class ListedModels(object):
    """A ``ModelList`` that already has ``models`` (no network)."""

    def __init__(self, models=LISTED):
        self.models = list(models)

    def cached(self, config, creds):
        return self.models

    def load(self, config, creds, done):
        raise AssertionError("a cached list is not fetched again")


def wait_until(predicate, timeout=10.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if predicate():
            return True
        time.sleep(0.01)
    return predicate()


def option(session, option_id):
    return next(o for o in session.options if o["id"] == option_id)


def values(session):
    return dict((o["id"], o["value"]) for o in session.options)


def value_of(session, option_id):
    """The current value of an option, or None while it is not known."""
    return values(session).get(option_id)


class Listen(object):
    """A session listener that keeps what it hears, in order."""

    def __init__(self):
        self.events = []
        self._lock = threading.Lock()

    def __call__(self, kind, payload):
        with self._lock:
            self.events.append((kind, payload))

    def kinds(self):
        with self._lock:
            return [kind for kind, _ in self.events]

    def payloads(self, kind):
        with self._lock:
            return [payload for k, payload in self.events if k == kind]


class Turn(object):
    """Collects the events of one prompt."""

    def __init__(self):
        self.events = []
        self.finished = threading.Event()

    def __call__(self, event):
        self.events.append(event)
        if isinstance(event, (Done, Error)):
            self.finished.set()

    def texts(self):
        return "".join(e.text for e in self.events if isinstance(e, base.TextDelta))


def set_now(session, option_id, value):
    """Calls ``set_option`` and returns its ``done`` argument (for sessions that
    answer at once, like the API one)."""
    box = []
    session.set_option(option_id, value, box.append)
    return box[0] if box else "not answered"


# ---------------------------------------------------------------------------
# Pure parts
# ---------------------------------------------------------------------------

class NormalizationTests(unittest.TestCase):
    def test_select_options_become_options_and_other_kinds_are_ignored(self):
        raw = [
            {"id": "model", "name": "Model", "category": "model", "type": "select",
             "currentValue": "sonnet", "options": [
                 {"value": "default", "name": "Default (recommended)", "description": "Opus 5.5"},
                 {"value": "sonnet", "name": "Sonnet 5.5"}]},
            {"id": "notes", "type": "text", "currentValue": "x"},
            {"id": "", "type": "select", "currentValue": "x", "options": []},
            {"type": "select", "currentValue": "x", "options": []},
            "junk",
        ]
        [model] = acp.config_options(raw)
        self.assertEqual(model, {
            "id": "model", "name": "Model", "category": "model", "value": "sonnet",
            "choices": [
                {"value": "default", "name": "Default (recommended)", "description": "Opus 5.5"},
                {"value": "sonnet", "name": "Sonnet 5.5", "description": ""}]})

    def test_grouped_choices_are_flattened_and_bad_choices_dropped(self):
        raw = [{"id": "effort", "name": "Effort", "type": "select", "currentValue": "low",
                "options": [{"group": "G", "options": [{"value": "low", "name": "Low"}]},
                            {"value": "high", "name": "High"},
                            {"name": "no value"}, {"value": 3}]}]
        [effort] = acp.config_options(raw)
        self.assertEqual([c["value"] for c in effort["choices"]], ["low", "high"])

    def test_legacy_modes_and_models_become_mode_and_model(self):
        mode = acp.mode_option({"currentModeId": "auto", "availableModes": [
            {"id": "default", "name": "Manual", "description": "Ask first"}, {"name": "x"}]})
        self.assertEqual((mode["id"], mode["name"], mode["value"]), ("mode", "Mode", "auto"))
        self.assertEqual(mode["choices"], [{"value": "default", "name": "Manual",
                                            "description": "Ask first"}])
        model = acp.model_option({"currentModelId": "sonnet", "availableModels": [
            {"modelId": "opus", "name": "Opus 5.5"}]})
        self.assertEqual((model["id"], model["value"]), ("model", "sonnet"))
        self.assertEqual(model["choices"][0]["value"], "opus")
        self.assertIsNone(acp.mode_option(None))
        self.assertIsNone(acp.model_option("nope"))

    def test_choice_name_values_and_apply_skips(self):
        option = base.make_option("effort", "Effort", "thought_level", "high",
                                  [base.make_choice("high", "High"), base.make_choice("low")])
        self.assertEqual(base.choice_name(option), "High")
        self.assertEqual(base.choice_name(dict(option, value="zzz")), "zzz")
        self.assertEqual(base.choice_name(dict(option, value="")), "Not set")
        self.assertEqual(base.choice_values(option), ["high", "low"])


class StubSession(object):
    """Options that depend on each other: the effort choices follow the model."""

    def __init__(self):
        self.calls = []
        self.model = "sonnet"
        self.effort = "low"

    @property
    def options(self):
        efforts = ["low", "xhigh"] if self.model == "opus" else ["low"]
        return [base.make_option("model", "Model", "model", self.model, [
                    base.make_choice("sonnet"), base.make_choice("opus")]),
                base.make_option("effort", "Effort", "thought_level", self.effort,
                                 [base.make_choice(e) for e in efforts])]

    def set_option(self, option_id, value, done=None):
        self.calls.append((option_id, value))
        if option_id == "model":
            self.model = value
        else:
            self.effort = value
        if done is not None:
            done(None)


class ApplyOptionsTests(unittest.TestCase):
    def test_values_are_set_in_turn_and_the_rest_is_skipped(self):
        stub = StubSession()
        done = []
        base.apply_options(stub, {"effort": "xhigh", "model": "opus", "mode": "plan"},
                           on_done=lambda: done.append(True))
        # the model first: the effort choices then include xhigh
        self.assertEqual(stub.calls, [("model", "opus"), ("effort", "xhigh")])
        self.assertEqual(done, [True])

    def test_a_value_without_such_a_choice_or_already_set_is_skipped(self):
        stub = StubSession()
        base.apply_options(stub, {"model": "sonnet", "effort": "max"})
        self.assertEqual(stub.calls, [])


class SettingsBarTests(unittest.TestCase):
    def test_each_option_is_a_link_with_its_value_name_escaped(self):
        options = [
            base.make_option("model", "<Model>", "model", "m1",
                             [base.make_choice("m1", "<Opus & co>")]),
            base.make_option("effort", "Effort", "thought_level", "x", [base.make_choice("x")])]
        bar = chat.option_bar("agents.chat.1", options)
        self.assertEqual(bar.count('class="opt"'), 2)
        self.assertIn("&lt;Model&gt;: &lt;Opus &amp; co&gt; \u25be", bar)
        self.assertIn('href="subl:agents_chat_option {&quot;near_pointer&quot;:true,'
                      '&quot;option&quot;:&quot;model&quot;,'
                      '&quot;panel&quot;:&quot;agents.chat.1&quot;}"', bar)
        self.assertNotIn("<Model>", bar)

    def test_a_change_in_flight_shows_no_link(self):
        options = [base.make_option("model", "Model", "model", "m", [base.make_choice("m")]),
                   base.make_option("effort", "Effort", "t", "e", [base.make_choice("e")])]
        bar = chat.option_bar("p", options, pending=("model",))
        self.assertIn('<span class="opt opt-busy">Model: \u2026</span>', bar)
        self.assertNotIn("agents_chat_option {&quot;option&quot;:&quot;model", bar)
        self.assertIn("agents_chat_option", bar)  # effort still has its link

    def test_starting_state_and_nothing_to_show(self):
        self.assertEqual(chat.option_bar("p", [], starting="Claude Code"),
                         '<div class="bar"><span class="starting">Starting Claude Code'
                         '\u2026</span></div>')
        self.assertEqual(chat.option_bar("p", [], starting="<x>"),
                         '<div class="bar"><span class="starting">Starting &lt;x&gt;'
                         '\u2026</span></div>')
        self.assertIsNone(chat.option_bar("p", []))

    def test_the_bar_comes_above_the_header(self):
        page = chat.build_page([], None, "Working in ~/p", '<div class="bar">B</div>')
        self.assertLess(page.index('<div class="bar">B</div>'), page.index("Working in"))
        self.assertEqual(chat.build_page([], None, None), chat.STYLE)


class ApiOptionTests(unittest.TestCase):
    def test_local_options_follow_the_settings(self):
        options = anthropic.local_options({"model": "claude-sonnet-5-5", "effort": "high"})
        model, effort = options
        self.assertEqual((model["id"], model["value"], model["category"]),
                         ("model", "claude-sonnet-5-5", "model"))
        self.assertEqual([c["name"] for c in model["choices"]],
                         ["Opus 5.5", "Sonnet 5.5", "Haiku 5.5", "Fable 5.2"])
        self.assertEqual(model["choices"][0]["description"], "claude-opus-5-5")
        self.assertEqual((effort["id"], effort["value"]), ("effort", "high"))
        self.assertEqual([c["value"] for c in effort["choices"]],
                         ["low", "medium", "high", "xhigh", "max"])
        self.assertEqual(effort["choices"][1]["name"], "Medium")

    def test_a_model_not_in_the_list_is_offered_as_it_is(self):
        model = anthropic.local_options({"model": "claude-x-1"})[0]
        self.assertEqual(model["choices"][0], {"value": "claude-x-1", "name": "claude-x-1",
                                               "description": "From the settings"})

    def test_listed_models_replace_the_built_in_ones_and_name_them(self):
        listed = [("claude-test-9", "Test 9"), ("claude-opus-5-5", "Opus 5.5")]
        model = anthropic.local_options({"model": "claude-test-9"}, listed=listed)[0]
        self.assertEqual([(c["value"], c["name"]) for c in model["choices"]],
                         [("claude-test-9", "Test 9"), ("claude-opus-5-5", "Opus 5.5")])
        # A non-empty api_models setting still wins, with the listed names.
        model = anthropic.local_options({"api_models": ["claude-test-9"],
                                         "model": "claude-test-9"}, listed=listed)[0]
        self.assertEqual([(c["value"], c["name"]) for c in model["choices"]],
                         [("claude-test-9", "Test 9")])

    def test_api_models_setting_replaces_the_list(self):
        model = anthropic.local_options({"api_models": ["claude-haiku-5-5"]})[0]
        self.assertEqual([c["value"] for c in model["choices"]],
                         ["claude-opus-5-5", "claude-haiku-5-5"])

    def test_empty_effort_setting_is_shown_as_not_set(self):
        effort = anthropic.local_options({"effort": ""})[1]
        self.assertEqual((effort["value"], effort["choices"][0]["name"]), ("", "Not set"))

    def test_overrides_win_over_the_settings_in_the_request_body(self):
        config = anthropic._Overlay({"model": "a", "effort": "low", "max_tokens": 5},
                                    {"model": "b"})
        body = anthropic.build_request_body([], "sys", config)
        self.assertEqual(body["model"], "b")
        self.assertEqual(body["output_config"], {"effort": "low"})
        self.assertEqual(body["max_tokens"], 5)


class ApiSessionTests(unittest.TestCase):
    def config(self, url, **extra):
        cfg = {"base_url": url, "api_key": "sk-test-1", "model": "claude-opus-5-5",
               "effort": "medium", "max_tokens": 1000}
        cfg.update(extra)
        return cfg

    def test_the_chats_model_and_effort_change_the_request(self):
        with LocalServer(Script(ok())) as server:
            backend = anthropic.AnthropicApiBackend(self.config(server.url))
            session = backend.start_session({})
            self.assertIsNone(set_now(session, "model", "claude-haiku-5-5"))
            self.assertIsNone(set_now(session, "effort", "high"))
            events = http_run_prompt(session, "hi")
            body = server.script.requests[0]["body"]
        self.assertIsInstance(events[-1], Done)
        self.assertEqual(body["model"], "claude-haiku-5-5")
        self.assertEqual(body["output_config"], {"effort": "high"})
        self.assertEqual(option(session, "model")["value"], "claude-haiku-5-5")
        self.assertEqual(backend.config["model"], "claude-opus-5-5")  # the settings stay

    def test_a_refused_change_keeps_the_options(self):
        backend = anthropic.AnthropicApiBackend({"api_key": "k"})
        session = backend.start_session({})
        error = set_now(session, "model", "gpt-9")
        self.assertIsInstance(error, Error)
        self.assertIn("no choice gpt-9", error.message)
        self.assertEqual(option(session, "model")["value"], "claude-opus-5-5")
        self.assertIsInstance(set_now(session, "style", "x"), Error)

    def test_start_is_ready_at_once_and_changes_are_reported(self):
        session = anthropic.AnthropicApiBackend({"api_key": "k"}).start_session({})
        listen = Listen()
        session.add_listener(listen)
        session.start()
        self.assertEqual(session.state, READY)
        self.assertEqual(listen.kinds(), ["ready"])
        set_now(session, "effort", "max")
        [payload] = listen.payloads("options")
        self.assertEqual(payload[1]["value"], "max")


# ---------------------------------------------------------------------------
# The ACP session, with the fake agent
# ---------------------------------------------------------------------------

class AcpOptionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-opt-"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def session(self, scenario, **config):
        cfg = {"title": "Fake", "command": fake_command(scenario)}
        cfg.update(config)
        session = acp.AcpBackend("fake", cfg).start_session({"cwd": self.tmp})
        self.addCleanup(session.close)
        return session

    def started(self, session):
        """Starts the session and waits for ``ready`` or ``failed``."""
        listen = Listen()
        session.add_listener(listen)
        session.start()
        self.assertTrue(wait_until(lambda: "ready" in listen.kinds() or
                                   "failed" in listen.kinds()))
        return listen

    def change(self, session, option_id, value):
        """``set_option`` and its ``done`` argument (waits for it)."""
        finished = threading.Event()
        box = {}

        def done(error):
            box["error"] = error
            finished.set()
        session.set_option(option_id, value, done)
        self.assertTrue(finished.wait(10), "no answer to set_option")
        return box["error"]

    def test_the_options_of_a_started_agent(self):
        session = self.session("config")
        listen = self.started(session)
        self.assertEqual(session.state, READY)
        # Not "the last event": the agent's commands can arrive right after it.
        self.assertIn("ready", listen.kinds())
        self.assertNotIn("failed", listen.kinds())
        self.assertEqual([o["id"] for o in session.options],
                         ["model", "effort", "ultracode", "mode"])
        self.assertEqual(values(session), {"model": "sonnet", "effort": "default",
                                           "ultracode": "off", "mode": "auto"})
        model = option(session, "model")
        self.assertEqual((model["name"], model["category"]), ("Model", "model"))
        self.assertEqual(model["choices"][1],
                         {"value": "opus", "name": "Opus 5.5", "description": "Most capable"})
        self.assertEqual(option(session, "mode")["choices"][4]["name"], "Bypass permissions")

    def test_set_option_round_trip_takes_the_agents_new_choices(self):
        session = self.session("config")
        listen = self.started(session)
        self.assertIsNone(self.change(session, "model", "opus"))
        self.assertEqual(option(session, "model")["value"], "opus")
        self.assertIn("xhigh", [c["value"] for c in option(session, "effort")["choices"]])
        self.assertIsNone(self.change(session, "effort", "xhigh"))
        self.assertEqual(option(session, "effort")["value"], "xhigh")
        self.assertIsNone(self.change(session, "model", "sonnet"))
        # the agent resets the effort it cannot keep
        self.assertEqual(option(session, "effort")["value"], "default")
        self.assertNotIn("xhigh", [c["value"] for c in option(session, "effort")["choices"]])
        self.assertEqual(listen.payloads("options")[-1][0]["value"], "sonnet")

    def test_a_refused_change_is_an_error_and_keeps_the_value(self):
        session = self.session("config")
        self.started(session)
        error = self.change(session, "model", "gpt-9")
        self.assertIsInstance(error, Error)
        self.assertEqual(error.kind, "protocol")
        self.assertIn("Could not change Model", error.message)
        self.assertEqual(option(session, "model")["value"], "sonnet")

    def test_a_change_before_the_start_is_an_error(self):
        session = self.session("config")
        error = self.change(session, "model", "opus")
        self.assertIsInstance(error, Error)
        self.assertIn("not running yet", error.message)

    def test_a_change_with_no_turn_running_is_taken_from_the_agents_notice(self):
        session = acp.AcpBackend("fake", {"command": ["x"]}).start_session({})
        session._adopt({"configOptions": [
            {"id": "ultracode", "type": "select", "currentValue": "off",
             "options": [{"value": "on", "name": "On"}, {"value": "off", "name": "Off"}]},
            {"id": "mode", "type": "select", "currentValue": "auto",
             "options": [{"value": "plan", "name": "Plan"}, {"value": "auto", "name": "Auto"}]}]})
        listen = Listen()
        session.add_listener(listen)
        session._on_notification("session/update", {"sessionId": "s", "update": {
            "sessionUpdate": "config_option_update", "configOptions": [
                {"id": "ultracode", "type": "select", "currentValue": "on",
                 "options": [{"value": "on", "name": "On"}, {"value": "off", "name": "Off"}]},
                {"id": "mode", "type": "select", "currentValue": "auto",
                 "options": [{"value": "plan", "name": "Plan"}, {"value": "auto", "name": "Auto"}]}
            ]}})
        self.assertEqual(values(session)["ultracode"], "on")
        self.assertEqual(listen.kinds(), ["options"])
        session._on_notification("session/update", {"sessionId": "s", "update": {
            "sessionUpdate": "current_mode_update", "currentModeId": "plan"}})
        self.assertEqual(values(session)["mode"], "plan")
        self.assertEqual(listen.kinds(), ["options", "options"])

    def test_a_legacy_mode_notice_updates_the_legacy_mode(self):
        session = acp.AcpBackend("fake", {"command": ["x"]}).start_session({})
        session._adopt({"modes": {"currentModeId": "auto", "availableModes": [
            {"id": "auto", "name": "Auto"}, {"id": "plan", "name": "Plan"}]}})
        session._on_notification("session/update", {"update": {
            "sessionUpdate": "current_mode_update", "currentModeId": "plan"}})
        self.assertEqual(values(session), {"mode": "plan"})

    def test_a_mode_change_sent_during_a_turn_updates_the_option(self):
        session = self.session("config")
        self.started(session)
        turn = Turn()
        session.prompt("notify", turn)
        self.assertTrue(turn.finished.wait(10))
        self.assertEqual(turn.texts(), "notified")
        self.assertEqual(option(session, "mode")["value"], "plan")

    def test_legacy_agents_get_mode_and_model_as_options(self):
        session = self.session("legacy")
        self.started(session)
        self.assertEqual([o["id"] for o in session.options], ["mode", "model"])
        self.assertEqual(values(session), {"mode": "auto", "model": "sonnet"})
        self.assertIsNone(self.change(session, "model", "haiku"))
        self.assertEqual(option(session, "model")["value"], "haiku")
        self.assertIsNone(self.change(session, "mode", "plan"))
        self.assertEqual(option(session, "mode")["value"], "plan")
        self.assertIsInstance(self.change(session, "effort", "high"), Error)

    def test_a_failed_start_is_reported_and_leaves_no_options(self):
        session = self.session("auth")
        listen = self.started(session)
        self.assertEqual(session.state, FAILED)
        [error] = listen.payloads("failed")
        self.assertEqual(error.kind, "auth")
        self.assertIn("not signed in", error.message)
        self.assertEqual(session.options, [])

    def test_the_next_prompt_retries_a_failed_start(self):
        marker = os.path.join(self.tmp, "marker")
        session = self.session("flaky", env={"HL_FAKE_MARKER": marker})
        listen = self.started(session)
        self.assertEqual(session.state, FAILED)
        self.assertIn("Warming up", listen.payloads("failed")[0].message)
        turn = Turn()
        session.prompt("hi", turn)
        self.assertTrue(turn.finished.wait(10))
        self.assertEqual(turn.texts(), "Hello world")
        self.assertEqual(session.state, READY)
        self.assertTrue(wait_until(lambda: "ready" in listen.kinds()))


# ---------------------------------------------------------------------------
# The chat: the bar, the eager start, remembered options, the menus
# ---------------------------------------------------------------------------

class HoldingSession(base.AgentSession):
    """A session whose start never finishes (for the Starting state)."""

    def start(self):
        self._set_state(STARTING)

    def run_turn(self, text, turn):
        turn.finish(Done("end_turn", {}))


class HoldingBackend(base.AgentBackend):
    name = "hold"
    title = "Fake"

    def start_session(self, context=None):
        return HoldingSession(self, context)


class ChatSettingsTests(HostTestCase):
    def setUp(self):
        super().setUp()
        sublime_plugin._BUILTIN_PACKAGES["Hyperlime Agents"] = AGENTS_DIR
        self.load()
        self.wid = sorted(self.editor.windows)[0]
        self.win = sublime.Window(self.wid)
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="hl-chatopt-"))
        self.editor.windows[self.wid]["folders"] = [self.tmp]

    def tearDown(self):
        for controller in list(chat._chats.values()):
            controller._close_session()
        chat._chats.clear()
        chat._input_views.clear()
        shutil.rmtree(self.tmp, ignore_errors=True)
        super().tearDown()

    def panel(self, controller):
        return self.editor.side_panels[(self.wid, controller.id)]

    def html(self, controller):
        page = self.panel(controller)["html"]
        return page[len(chat.STYLE):]

    def submit(self, controller, text):
        self.editor.fire(self.panel(controller)["submit_token"], text)

    def acp(self, scenario, **config):
        cfg = {"title": "Fake", "command": fake_command(scenario)}
        cfg.update(config)
        return acp.AcpBackend("fake", cfg)

    def api(self, models=None, **config):
        cfg = {"api_key": "sk-test", "model": "claude-opus-5-5", "effort": "medium"}
        cfg.update(config)
        return anthropic.AnthropicApiBackend(cfg, models=models or ListedModels())

    def remember(self, value):
        sublime.load_settings(STATE_FILE).set("last_options", value)

    def remembered(self):
        return sublime.load_settings(STATE_FILE).get("last_options")

    def test_the_bar_shows_a_button_per_option_with_its_value_name(self):
        c = chat.open_chat(self.win, self.api())
        html = self.html(c)
        self.assertIn('<div class="bar">', html)
        self.assertIn("Model: Opus 5.5 \u25be", html)
        self.assertIn("Effort: Medium \u25be", html)
        self.assertIn('href="subl:agents_chat_option {&quot;near_pointer&quot;:true,'
                      '&quot;option&quot;:&quot;effort&quot;,'
                      '&quot;panel&quot;:&quot;%s&quot;}"' % c.id, html)
        self.assertNotIn("claude-opus-5-5 \u25be", html)  # ids are not shown

    def test_an_agent_starting_shows_starting_and_then_its_options(self):
        c = chat.open_chat(self.win, self.acp("config"), self.tmp)
        self.assertIn("Starting Fake\u2026", self.html(c))
        self.assertTrue(wait_until(lambda: "Model: Sonnet 5.5" in self.html(c)))
        self.assertNotIn("Starting", self.html(c))
        self.assertLess(self.html(c).index('class="bar"'), self.html(c).index("Working in"))

    def test_the_starting_state_of_a_session_that_is_held(self):
        c = chat.open_chat(self.win, HoldingBackend(), self.tmp)
        self.assertIn("Starting Fake\u2026", self.html(c))
        # the spinner turns and the seconds count without any event
        first = self.html(c)
        self.assertIn('class="spin"', first)
        self.assertTrue(wait_until(lambda: self.html(c) != first))
        c._opened -= 70
        self.assertTrue(wait_until(lambda: "Starting Fake\u2026 1m 10s" in self.html(c)))
        session = c._session
        session._set_state(READY)
        session._notify("ready")
        self.assertTrue(wait_until(lambda: "Starting" not in self.html(c)))

    def test_a_failed_start_shows_the_error_and_the_next_message_retries(self):
        marker = os.path.join(self.tmp, "marker")
        c = chat.open_chat(self.win, self.acp("flaky", env={"HL_FAKE_MARKER": marker}),
                           self.tmp)
        self.assertTrue(wait_until(lambda: "Fake: Warming up" in self.html(c)))
        self.assertNotIn('class="bar"', self.html(c))
        self.submit(c, "hi")
        self.assertTrue(wait_until(lambda: "Hello world" in self.html(c)))
        self.assertIn("Fake: Warming up", self.html(c))  # the earlier error stays
        self.assertTrue(wait_until(lambda: c._session.state == READY))

    def test_remembered_options_are_applied_when_the_agent_starts(self):
        self.remember({"fake": {"model": "opus", "effort": "xhigh"}})
        c = chat.open_chat(self.win, self.acp("config"), self.tmp)
        self.assertTrue(wait_until(lambda: value_of(c._session, "effort") == "xhigh"))
        self.assertEqual(value_of(c._session, "model"), "opus")
        self.assertIn("Model: Opus 5.5 \u25be", self.html(c))

    def test_an_explicit_option_setting_wins_and_unoffered_values_are_skipped(self):
        self.remember({"fake": {"model": "opus", "effort": "xhigh"}})
        c = chat.open_chat(self.win, self.acp("config", options={"model": "sonnet"}), self.tmp)
        self.assertTrue(wait_until(lambda: value_of(c._session, "model") == "sonnet"))
        time.sleep(0.2)  # xhigh is not offered by sonnet: it is skipped, not sent
        self.assertEqual(value_of(c._session, "effort"), "default")

    def test_the_settings_of_an_agent_come_from_the_explicit_setting_and_the_memory(self):
        self.remember({"fake": {"model": "opus", "effort": "xhigh"}})
        backend = self.acp("config", options={"model": "sonnet"})
        self.assertEqual(settings.desired_options(backend),
                         {"model": "sonnet", "effort": "xhigh"})

    def test_a_chosen_value_is_remembered_for_the_next_chat(self):
        c = chat.open_chat(self.win, self.api())
        with mock.patch.object(self.win, "show_quick_panel") as panel:
            c.choose_option("effort")
        items, on_select = panel.call_args[0][:2]
        self.assertEqual([i[0] for i in items],
                         ["Low", "Medium", "High", "Extra high", "Max"])
        self.assertEqual(panel.call_args[1]["selected_index"], 1)
        self.assertEqual(panel.call_args[1]["placeholder"], "Effort")
        on_select(2)
        self.assertTrue(wait_until(lambda: "Effort: High \u25be" in self.html(c)))
        self.assertEqual(self.remembered(), {"anthropic_api": {"effort": "high"}})
        again = chat.open_chat(self.win, self.api())
        self.assertTrue(wait_until(lambda: "Effort: High \u25be" in self.html(again)))

    def test_choosing_the_current_value_changes_nothing(self):
        c = chat.open_chat(self.win, self.api())
        with mock.patch.object(self.win, "show_quick_panel") as panel:
            c.choose_option("model")
        on_select = panel.call_args[0][1]
        with mock.patch.object(c, "set_option") as set_option:
            on_select(0)  # opus, the current value
        set_option.assert_not_called()

    def test_the_settings_menu_lists_the_settings_then_the_choices(self):
        c = chat.open_chat(self.win, self.api())
        with mock.patch.object(self.win, "show_quick_panel") as panel:
            commands.AgentsChatSettingsCommand(self.win).run()
        items, on_select = panel.call_args[0][:2]
        self.assertEqual(items, ["Model \u2014 Opus 5.5", "Effort \u2014 Medium"])
        with mock.patch.object(self.win, "show_quick_panel") as second:
            on_select(0)
        self.assertEqual([i[0] for i in second.call_args[0][0]],
                         ["Opus 5.5", "Sonnet 5.5", "Haiku 5.5", "Fable 5.2"])
        second.call_args[0][1](1)
        self.assertTrue(wait_until(lambda: "Model: Sonnet 5.5 \u25be" in self.html(c)))

    def test_the_settings_menu_needs_a_chat(self):
        with mock.patch.object(self.win, "show_quick_panel") as panel, \
                mock.patch.object(commands.sublime, "status_message") as status:
            commands.AgentsChatSettingsCommand(self.win).run()
        panel.assert_not_called()
        status.assert_called_once()

    def test_the_option_command_opens_the_choices_of_that_chat(self):
        c = chat.open_chat(self.win, self.api())
        with mock.patch.object(self.win, "show_quick_panel") as panel:
            commands.AgentsChatOptionCommand(self.win).run(panel=c.id, option="model")
        self.assertEqual(panel.call_args[0][0][0][0], "Opus 5.5")

    def test_a_click_on_a_button_opens_its_choices_near_the_pointer(self):
        c = chat.open_chat(self.win, self.api())
        self.editor.quick_panels.clear()
        commands.AgentsChatOptionCommand(self.win).run(panel=c.id, option="effort",
                                                       near_pointer=True)
        shown = self.editor.quick_panels[-1]
        self.assertEqual(shown["place"], "pointer")
        self.assertEqual(shown["placeholder"], "Effort")
        # From the keyboard (Chat Settings) it stays a plain quick panel.
        commands.AgentsChatOptionCommand(self.win).run(panel=c.id, option="effort")
        self.assertNotIn("place", self.editor.quick_panels[-1])

    def test_the_model_choices_are_fetched_before_the_first_picker(self):
        fetched = threading.Event()
        calls = []

        def fetch(config, creds):
            calls.append(creds.value)
            fetched.wait(5)
            return [("claude-test-9", "Test 9"), ("claude-opus-5-5", "Opus 5.5")]
        c = chat.open_chat(self.win, self.api(models=anthropic.ModelList(fetch)))
        self.assertIn("Model: Opus 5.5 \u25be", self.html(c))
        with mock.patch.object(self.win, "show_quick_panel") as panel:
            c.choose_option("model")
            time.sleep(0.1)
            panel.assert_not_called()  # it waits for the list
            fetched.set()
            self.assertTrue(wait_until(lambda: panel.called))
        self.assertEqual([i[0] for i in panel.call_args[0][0]], ["Test 9", "Opus 5.5"])
        self.assertEqual(calls, ["sk-test"])
        # The list is kept: the next picker shows at once, without a fetch.
        with mock.patch.object(self.win, "show_quick_panel") as again:
            c.choose_option("model")
        self.assertEqual(again.call_args[0][0][0][0], "Test 9")
        self.assertEqual(calls, ["sk-test"])

    def test_a_failed_model_fetch_still_shows_the_known_models(self):
        def fetch(config, creds):
            raise RuntimeError("Could not reach the Anthropic API: offline")
        c = chat.open_chat(self.win, self.api(models=anthropic.ModelList(fetch)))
        with mock.patch.object(self.win, "show_quick_panel") as panel:
            c.choose_option("model")
            self.assertTrue(wait_until(lambda: panel.called))
        self.assertEqual([i[0] for i in panel.call_args[0][0]],
                         ["Opus 5.5", "Sonnet 5.5", "Haiku 5.5", "Fable 5.2"])

    def test_the_commands_and_the_palette_entry_exist(self):
        names = [cmd.name() for cmd in sublime_plugin.window_command_classes]
        self.assertIn("agents_chat_option", names)
        self.assertIn("agents_chat_settings", names)
        with open(os.path.join(AGENTS_DIR, "Default.sublime-commands")) as fh:
            self.assertIn("Agents: Chat Settings\u2026", fh.read())


if __name__ == "__main__":
    unittest.main()
