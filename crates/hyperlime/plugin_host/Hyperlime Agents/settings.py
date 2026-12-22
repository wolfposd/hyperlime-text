"""Settings of Hyperlime Agents, read from ``Hyperlime Agents.sublime-settings``.

Every key has a default here; the settings file documents them. Values are
read when a turn starts, so a change applies to the next message.

The options a user chose in a chat (model, effort, mode, ...) are remembered
per backend in ``STATE_FILE``, a file of its own: it is not a setting the user
edits.
"""

import sublime

from .backends.anthropic_api import API_MODELS

SETTINGS_FILE = "Hyperlime Agents.sublime-settings"
STATE_FILE = "Hyperlime Agents State.sublime-settings"

DEFAULTS = {
    "backend": "anthropic_api",
    "model": "claude-opus-5-5",
    "api_models": list(API_MODELS),
    "max_tokens": 64000,
    "effort": "medium",
    "thinking": True,
    "base_url": "",
    "system_prompt": "",
    "api_key": "",
    "editor_mcp": True,
    "acp_agents": {
        "claude_code": {
            "title": "Claude Code",
            "npm": {"package": "@agentclientprotocol/claude-agent-acp", "version": "0.119.1",
                    "bin": "claude-agent-acp"},
            "login_hint": "Run `claude` in a terminal and log in with /login (a Claude Pro, "
                          "Max, Team or Enterprise subscription works).",
        },
        "codex": {
            "title": "Codex",
            "npm": {"package": "@agentclientprotocol/codex-acp", "version": "2.16.1",
                    "bin": "codex-acp"},
            "login_hint": "Run `codex login` in a terminal.",
        },
        "gemini": {
            "title": "Gemini",
            "npm": {"package": "@google/gemini-cli", "version": "0.74.1", "bin": "gemini"},
            "args": ["--acp"],
            "login_hint": "Run `gemini` in a terminal once and sign in.",
        },
        "vibe": {
            "title": "Mistral Vibe",
            "command": ["vibe-acp"],
            "login_hint": "Run `vibe-acp --setup` in a terminal.",
        },
    },
}


def load():
    """The live settings object (has ``get``)."""
    return sublime.load_settings(SETTINGS_FILE)


def get(key):
    value = load().get(key, DEFAULTS.get(key))
    return DEFAULTS.get(key) if value is None else value


def acp_agents():
    """The ACP agents: the defaults, with each agent's entry in the user's
    ``acp_agents`` setting merged over its default (or added)."""
    agents = dict((key, dict(entry)) for key, entry in DEFAULTS["acp_agents"].items())
    user = load().get("acp_agents")
    if isinstance(user, dict):
        for key, entry in user.items():
            if isinstance(entry, dict):
                agents.setdefault(key, {}).update(entry)
    return agents


# ---------------------------------------------------------------------------
# Remembered options
# ---------------------------------------------------------------------------

def remembered_options(key):
    """The option values last chosen in a chat of the backend ``key``:
    ``{option id: value}``."""
    last = sublime.load_settings(STATE_FILE).get("last_options")
    entry = last.get(key) if isinstance(last, dict) else None
    return dict(entry) if isinstance(entry, dict) else {}


def remember_option(key, option_id, value):
    """Remembers ``value`` for option ``option_id`` of the backend ``key``."""
    state = sublime.load_settings(STATE_FILE)
    last = state.get("last_options")
    last = dict(last) if isinstance(last, dict) else {}
    entry = dict(last.get(key) or {}) if isinstance(last.get(key), dict) else {}
    entry[option_id] = value
    last[key] = entry
    state.set("last_options", last)
    sublime.save_settings(STATE_FILE)


def desired_options(backend):
    """The option values a new chat with ``backend`` starts with: the remembered
    ones, then the backend's explicit ones (the ``options`` of its
    ``acp_agents`` entry), which win."""
    values = remembered_options(backend.key)
    values.update(backend.explicit_options())
    return values
