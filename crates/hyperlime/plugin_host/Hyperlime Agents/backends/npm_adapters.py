"""Pinned installs of the agents' npm adapters.

An ``acp_agents`` entry with ``npm`` (``{"package", "version", "bin"}``)
is installed once, at that version, into a folder of its own under the
editor's cache, and then run directly; ``npx -y`` would instead pick
whatever version npm last published on every start. The install

* runs npm with ``--ignore-scripts`` (no package code runs at install time),
  with the Node.js the agent will run on (see ``acp.choose_node``);
* goes into a staging folder that is moved into place only when it is
  complete, so an interrupted install is never used;
* removes the package's other versions once the new one is in place.

Layout: ``<root>/<package>/<version>/node_modules/.bin/<bin>``, with
``<root>`` the context's ``adapters_dir``.
"""

import json
import os
import re
import shutil
import subprocess
import threading
import time

INSTALL_TIMEOUT = 900.0    # seconds npm may take (the first install downloads)
MARKER = ".hyperlime-installed"
STALE_STAGE_SECONDS = 3600.0
_SAFE = re.compile(r"[^A-Za-z0-9._-]+")
_locks = {}
_locks_lock = threading.Lock()


class AdapterError(Exception):
    """The adapter could not be installed; ``message`` says why."""

    def __init__(self, message):
        Exception.__init__(self, message)
        self.message = message


def spec_of(entry):
    """The ``npm`` spec of an ``acp_agents`` entry as ``(package, version,
    bin)``, or None when the entry has none (or has its own ``command``,
    which wins). Raises AdapterError for a malformed spec."""
    if entry.get("command"):
        return None
    npm = entry.get("npm")
    if npm is None:
        return None
    if not isinstance(npm, dict):
        raise AdapterError("The agent's \"npm\" setting must be an object with "
                           "\"package\", \"version\" and \"bin\".")
    fields = [npm.get(k) for k in ("package", "version", "bin")]
    if not all(isinstance(f, str) and f.strip() for f in fields):
        raise AdapterError("The agent's \"npm\" setting needs \"package\", \"version\" "
                           "and \"bin\" (strings).")
    package, version, bin_name = (f.strip() for f in fields)
    if version.startswith("^") or version.startswith("~") or version == "latest":
        raise AdapterError("Pin the agent's npm \"version\" to an exact version "
                           "(not %r)." % version)
    return package, version, bin_name


def _safe(name):
    return _SAFE.sub("_", name).strip("._") or "_"


def package_dir(root, package):
    return os.path.join(root, _safe(package))


def version_dir(root, package, version):
    return os.path.join(package_dir(root, package), _safe(version))


def bin_path(folder, bin_name):
    """The program ``bin_name`` in an install folder."""
    name = bin_name + (".cmd" if os.name == "nt" else "")
    return os.path.join(folder, "node_modules", ".bin", name)


def installed(root, package, version, bin_name):
    """The adapter's program when that version is installed, else None."""
    folder = version_dir(root, package, version)
    program = bin_path(folder, bin_name)
    if os.path.isfile(os.path.join(folder, MARKER)) and os.path.exists(program):
        return program
    return None


def _lock_for(folder):
    with _locks_lock:
        return _locks.setdefault(folder, threading.Lock())


def ensure(root, package, version, bin_name, npm, env, on_progress=None):
    """The adapter's program, installed first when it is not there. ``npm``
    is the npm program to run and ``env`` its environment (with the Node.js
    the agent runs on first on PATH). ``on_progress(text)`` is told before a
    download starts. Raises AdapterError."""
    program = installed(root, package, version, bin_name)
    if program:
        return program
    folder = version_dir(root, package, version)
    with _lock_for(folder):
        program = installed(root, package, version, bin_name)  # another chat did it
        if program:
            return program
        if on_progress is not None:
            on_progress("Installing %s %s (first start)\u2026" % (package, version))
        _install(folder, package, version, bin_name, npm, env)
        _prune(package_dir(root, package), keep=os.path.basename(folder))
        return bin_path(folder, bin_name)


def _install(folder, package, version, bin_name, npm, env):
    stage = "%s.part-%d" % (folder, os.getpid())
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    try:
        # A package.json of its own, so npm installs here and not into a
        # project further up.
        with open(os.path.join(stage, "package.json"), "w") as fh:
            json.dump({"name": "hyperlime-agent-adapter", "private": True}, fh)
        args = [npm, "install", "--prefix", stage, "--ignore-scripts", "--no-audit",
                "--no-fund", "--omit=dev", "--loglevel=error", "%s@%s" % (package, version)]
        try:
            done = subprocess.run(args, cwd=stage, env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  timeout=INSTALL_TIMEOUT, check=False)
        except subprocess.TimeoutExpired:
            raise AdapterError("Installing %s %s took too long." % (package, version))
        except OSError as exc:
            raise AdapterError("Could not run npm: %s" % (exc,))
        if done.returncode != 0:
            tail = done.stderr.decode("utf-8", "replace").strip().splitlines()[-6:]
            raise AdapterError("Installing %s %s failed:\n%s"
                               % (package, version, "\n".join(tail) or "npm failed"))
        if not os.path.exists(bin_path(stage, bin_name)):
            raise AdapterError("%s %s has no program called %r." % (package, version, bin_name))
        open(os.path.join(stage, MARKER), "w").close()
        shutil.rmtree(folder, ignore_errors=True)
        os.rename(stage, folder)
    except BaseException:
        shutil.rmtree(stage, ignore_errors=True)
        raise


def _prune(folder, keep, now=None):
    """Removes the other versions in a package folder, and staging folders
    left behind more than an hour ago (a running install's are newer)."""
    now = time.time() if now is None else now
    try:
        names = os.listdir(folder)
    except OSError:
        return
    for name in names:
        if name == keep:
            continue
        path = os.path.join(folder, name)
        if ".part-" in name:
            try:
                if now - os.path.getmtime(path) < STALE_STAGE_SECONDS:
                    continue
            except OSError:
                continue
        shutil.rmtree(path, ignore_errors=True)
