"""Backends of Hyperlime Agents. See ``base`` for the interface.

``anthropic_api`` talks to the Anthropic API with a key; every entry of the
``acp_agents`` setting is an ACP agent (``acp``) that uses its own login.
"""

from . import base  # noqa: F401  (re-exported event classes)

API_TITLE = "Claude"
BACKEND_NAMES = ("anthropic_api", "claude_code", "codex", "gemini", "vibe")


def create_backend(name, config=None, agents=None):
    """The backend called ``name``, configured from ``config``.

    ``agents`` maps the ACP agent keys to their settings (default: the
    ``acp_agents`` entry of ``config``). Raises ValueError for an unknown name.
    """
    if name == "anthropic_api":
        from .anthropic_api import AnthropicApiBackend
        return AnthropicApiBackend(config)
    if agents is None:
        agents = (config.get("acp_agents") if config is not None else None) or {}
    agent = agents.get(name)
    if isinstance(agent, dict):
        from .acp import AcpBackend
        return AcpBackend(name, agent, config)
    known = list(BACKEND_NAMES) + sorted(key for key in agents if key not in BACKEND_NAMES)
    raise ValueError("unknown agent backend %r (known: %s)" % (name, ", ".join(known)))


def backend_choices(agents):
    """``(name, title)`` for every backend a new chat can use, in menu order."""
    choices = [("anthropic_api", API_TITLE)]
    for key in sorted(agents):
        agent = agents[key]
        title = agent.get("title") if isinstance(agent, dict) else None
        choices.append((key, title or key))
    return choices
