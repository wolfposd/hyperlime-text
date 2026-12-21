"""Backends of Hyperlime Agents. See ``base`` for the interface."""

from . import base  # noqa: F401  (re-exported event classes)

BACKEND_NAMES = ("anthropic_api",)


def create_backend(name, config=None):
    """The backend called ``name`` (see ``BACKEND_NAMES``), configured from
    ``config``. Raises ValueError for an unknown name."""
    if name == "anthropic_api":
        from .anthropic_api import AnthropicApiBackend
        return AnthropicApiBackend(config)
    raise ValueError("unknown agent backend %r (known: %s)" % (name, ", ".join(BACKEND_NAMES)))
