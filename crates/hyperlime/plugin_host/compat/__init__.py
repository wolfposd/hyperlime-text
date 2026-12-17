"""Package compatibility suite: real third-party Sublime packages against the
Hyperlime plugin host, with a pass rate.

Run it (needs the network; nothing is written under the repository)::

    cd crates/hyperlime/plugin_host
    python3 -m compat --out /tmp/hl-compat          # all packages
    python3 -m compat --only LSP --only Terminus    # a subset
    python3 -m compat --keep                        # keep the unpacked data dir

It writes ``report.json`` and ``report.md`` to ``--out`` (default
``$TMPDIR/hl-compat-report``) and prints the Markdown. The command always exits 0: failing packages are reported, never
fatal. Downloads are cached in ``$TMPDIR/hl-compat-cache`` (``--cache``).

What it does (see ``manifest.json`` for the pinned sources):

1. downloads each package and the libraries Package Control would install
   for it (pinned by commit or SHA-256), and lays them out in a temporary data
   directory (``Packages``, ``Installed Packages``, ``Lib/python38``);
2. in a fresh interpreter per package (``compat.child``), loads it through
   the real host (:mod:`host`) against the fake editor and records load
   errors, commands, listeners and every host -> editor API call;
3. runs smoke actions: command queries, view/window events, completions,
   command hooks, a few package commands, unload;
4. runs the package's *scenarios* (``scenarios`` in the manifest, see
   ``compat/child.py``): a user-level task with the result checked in the
   fake editor, e.g. Emmet expands ``ul>li*2``, GitGutter marks the changed
   lines of a file in a real git repository, LSP starts a tiny language
   server (``fixtures/fake_lsp_server.py``) and draws its diagnostics,
   Terminus runs a command in a pty, A File Icon saves its setting;
5. compares the called API methods with what ``plugins/api.rs`` serves, so
   the report says which real-editor gaps each package hits.

A package passes when it loads without exceptions and no smoke action or
scenario raises, fails its expectations or logs a traceback. Packages are executed, never vendored.

CI: ``.github/workflows/compat.yml`` (Python 3.8, plus 3.14 for A File Icon).
"""
