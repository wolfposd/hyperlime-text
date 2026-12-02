"""Which host -> editor API methods the real editor serves.

The real editor answers ``app.*``, ``settings.*``, ``window.*`` and
``view.*`` requests in ``crates/hyperlime/src/plugins/api.rs``. Rather than
keep a second list by hand, this module extracts every ``"ns.method"`` string
literal from that file. That is an approximation (a literal in an error
message or a guard would count too), but the arms of the dispatch ``match``
are exactly such literals, so it errs on the side of "served".
"""

import os
import re

NAMESPACES = ("app", "settings", "window", "view")
LITERAL = re.compile(r'"((?:%s)\.[a-z_0-9]+)"' % "|".join(NAMESPACES))

DEFAULT_PATH = os.path.join(
    os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))),
    "src", "plugins", "api.rs")


def served_methods(path=DEFAULT_PATH):
    """Sorted list of the served method names, or None if the source is not
    available (e.g. the harness runs outside a checkout)."""
    try:
        with open(path, encoding="utf-8") as fh:
            text = fh.read()
    except OSError:
        return None
    return sorted(set(LITERAL.findall(text)))


def real_gaps(called, served):
    """Methods in ``called`` the real editor does not serve. ``None`` when the
    served list is unknown."""
    if served is None:
        return None
    s = set(served)
    return sorted(m for m in called if m not in s)


if __name__ == "__main__":
    for name in served_methods() or []:
        print(name)
