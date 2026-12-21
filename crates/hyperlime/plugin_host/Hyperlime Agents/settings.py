"""Settings of Hyperlime Agents, read from ``Hyperlime Agents.sublime-settings``.

Every key has a default here; the settings file documents them. Values are
read when a turn starts, so a change applies to the next message.
"""

import sublime

SETTINGS_FILE = "Hyperlime Agents.sublime-settings"

DEFAULTS = {
    "backend": "anthropic_api",
    "model": "claude-opus-5-5",
    "max_tokens": 64000,
    "effort": "medium",
    "thinking": True,
    "base_url": "",
    "system_prompt": "",
    "api_key": "",
    "acp_agents": {
        "claude_code": {
            "title": "Claude Code",
            "command": ["npx", "-y", "@agentclientprotocol/claude-agent-acp"],
            "login_hint": "Run `claude` in a terminal and log in with /login (a Claude Pro, "
                          "Max, Team or Enterprise subscription works).",
        },
        "codex": {
            "title": "Codex",
            "command": ["npx", "-y", "@agentclientprotocol/codex-acp"],
            "login_hint": "Run `codex login` in a terminal.",
        },
        "gemini": {
            "title": "Gemini",
            "command": ["npx", "-y", "@google/gemini-cli", "--acp"],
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
