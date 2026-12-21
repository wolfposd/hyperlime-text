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
}


def load():
    """The live settings object (has ``get``)."""
    return sublime.load_settings(SETTINGS_FILE)


def get(key):
    value = load().get(key, DEFAULTS.get(key))
    return DEFAULTS.get(key) if value is None else value
