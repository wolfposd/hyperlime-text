"""Hyperlime's implementation of the ``sublime_plugin`` module.

Public API (written from the Sublime Text API documentation): the command
base classes, event listeners and input handlers. Below them, the plugin
loader and the dispatch functions that ``host.py`` calls for editor requests.

Loading model: every directory under the packages path becomes a Python
package (a synthetic module with ``__path__`` set), and each top-level
``*.py`` file in it is imported as ``<Package>.<file>``. Relative imports
(``from .helpers import x``) therefore work. All command / listener classes
found in a module's namespace are registered, including imported ones.
"""

import collections.abc
import importlib
import inspect
import itertools
import os
import platform
import re
import sys
import threading
import traceback
import types
import zipfile

import _hl_ipc
import sublime

sys.dont_write_bytecode = True  # never litter the user's package directories

# ---------------------------------------------------------------------------
# Public base classes
# ---------------------------------------------------------------------------

_NAME_SPLIT = re.compile(r"(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])")


def _command_name(class_name):
    """``FooBarCommand`` -> ``foo_bar``."""
    if class_name.endswith("Command") and len(class_name) > len("Command"):
        class_name = class_name[:-len("Command")]
    return _NAME_SPLIT.sub("_", class_name).lower()


class Command(object):
    """Common behaviour of all commands."""

    @classmethod
    def name(cls):
        """The command name derived from the class name."""
        return _command_name(cls.__name__)

    def is_enabled(self):
        return True

    def is_visible(self):
        return True

    def is_checked(self):
        return False

    def description(self):
        return None

    def want_event(self):
        return False

    def input(self, args):
        return None

    def input_description(self):
        return ""


class ApplicationCommand(Command):
    """A command that is not bound to a window or view."""


class WindowCommand(Command):
    """A command instantiated per window; ``self.window`` is set."""

    def __init__(self, window):
        self.window = window


class TextCommand(Command):
    """A command instantiated per view; ``run(self, edit, ...)`` gets an
    :class:`sublime.Edit`; ``self.view`` is set."""

    def __init__(self, view):
        self.view = view


class EventListener(object):
    """Subclass and define ``on_*`` methods taking the view/window.

    The base class defines none of them on purpose: only methods a plugin
    implements are called (and only an implemented ``on_query_context``
    counts as a listener that may answer).
    """


class ViewEventListener(object):
    """Per-view listener: ``on_*`` methods without the view argument."""

    @classmethod
    def is_applicable(cls, settings):
        return True

    @classmethod
    def applies_to_primary_view_only(cls):
        return True

    def __init__(self, view):
        self.view = view


class TextChangeListener(object):
    """Listener for the text changes of a buffer. The host creates one per
    applicable buffer (``is_applicable``) and attaches it; ``on_text_changed``
    / ``on_text_changed_async`` get the editor's ``on_text_changed`` events."""

    @classmethod
    def is_applicable(cls, buffer):
        return True

    def attach(self, buffer):
        self.buffer = buffer

    def detach(self):
        self.buffer = None

    def is_attached(self):
        return getattr(self, "buffer", None) is not None


class CommandInputHandler(object):
    """Base of input handlers. Minimal: enough for packages to import."""

    def name(self):
        return _NAME_SPLIT.sub("_", type(self).__name__).lower().replace("_input_handler", "")

    def next_input(self, args):
        return None

    def placeholder(self):
        return ""

    def initial_text(self):
        return ""

    def initial_selection(self):
        return []

    def preview(self, arg):
        return ""

    def validate(self, arg):
        return True

    def cancel(self):
        pass

    def confirm(self, arg):
        pass

    def description(self, arg, text=None):
        return text if text is not None else str(arg)

    def want_event(self):
        return False


class TextInputHandler(CommandInputHandler):
    """Input handler asking for free text."""

    def type(self):
        return "text"


class ListInputHandler(CommandInputHandler):
    """Input handler asking to pick from a list."""

    def list_items(self):
        return []

    def type(self):
        return "list"


class BackInputHandler(CommandInputHandler):
    """Input handler that makes the palette go back to the previous
    argument when it is the `next_input` of another handler."""

    def type(self):
        return "back"


# ---------------------------------------------------------------------------
# Registry
# ---------------------------------------------------------------------------

_KINDS = ("text", "window", "application")
_KIND_BASES = (("text", TextCommand), ("window", WindowCommand),
               ("application", ApplicationCommand))

_commands = dict((k, {}) for k in _KINDS)   # kind -> name -> (cls, module)
_event_listeners = []                       # (module, cls, instance)
_view_listener_classes = []                 # (module, cls)
_view_listeners = {}                        # view id -> {cls: instance}
_text_change_classes = []                   # (module, TextChangeListener subclass)
_text_listeners = {}                        # buffer id -> {cls: attached instance}
_instances = {}                             # (cls, handle) -> command instance
_modules = {}                               # module name -> module (loaded plugins)

# Introspection lists some packages read.
text_command_classes = []
window_command_classes = []
application_command_classes = []
all_command_classes = [application_command_classes, window_command_classes,
                       text_command_classes]
all_callbacks = {}


def _refresh_lists():
    text_command_classes[:] = [c for c, _ in _commands["text"].values()]
    window_command_classes[:] = [c for c, _ in _commands["window"].values()]
    application_command_classes[:] = [c for c, _ in _commands["application"].values()]


def _register_module(modname, mod):
    """Register the command / listener classes in ``mod``'s namespace."""
    for obj in list(vars(mod).values()):
        if not inspect.isclass(obj) or obj.__module__ == __name__:
            continue
        try:
            if issubclass(obj, EventListener):
                if not any(c is obj for _, c, _ in _event_listeners):
                    _event_listeners.append((modname, obj, obj()))
            elif issubclass(obj, TextChangeListener):
                if obj is not TextChangeListener and \
                        not any(c is obj for _, c in _text_change_classes):
                    _text_change_classes.append((modname, obj))
            elif issubclass(obj, ViewEventListener):
                if not any(c is obj for _, c in _view_listener_classes):
                    _view_listener_classes.append((modname, obj))
            else:
                for kind, base in _KIND_BASES:
                    if issubclass(obj, base):
                        name = obj.name()
                        existing = _commands[kind].get(name)
                        if existing is None or existing[0] is not obj:
                            _commands[kind][name] = (obj, modname)
                        break
        except Exception:
            _hl_ipc.log_exception("Could not register %r from %s:" % (obj, modname))
    _refresh_lists()


def _unregister_module(modname):
    dead = set()
    for kind in _KINDS:
        for name, (cls, owner) in list(_commands[kind].items()):
            if owner == modname:
                dead.add(cls)
                del _commands[kind][name]
    _event_listeners[:] = [e for e in _event_listeners if e[0] != modname or dead.add(e[1])]
    _view_listener_classes[:] = [e for e in _view_listener_classes
                                 if e[0] != modname or dead.add(e[1])]
    gone = set(c for m, c in _text_change_classes if m == modname)
    _text_change_classes[:] = [e for e in _text_change_classes if e[0] != modname]
    for current in _text_listeners.values():
        for cls in [c for c in current if c in gone]:
            _detach(current.pop(cls))
    for key in [k for k in _instances if k[0] in dead]:
        del _instances[key]
    _refresh_lists()


def command_names():
    """``{"text": [...], "window": [...], "application": [...]}``, sorted."""
    return dict((k, sorted(_commands[k])) for k in _KINDS)


def listener_hooks():
    """Base names of the ``on_*`` handlers any event listener implements
    (``on_pre_save_async`` counts as ``on_pre_save``), sorted.

    The editor reads this to decide cheaply whether it has to ask us at
    all (command hooks, ``on_pre_save``).
    """
    out = set()
    # EventListener instances, and ViewEventListener classes (whose
    # instances are made per view, later): LSP's hover, completions and
    # context queries live in one.
    for obj in [inst for _, _, inst in _event_listeners] + [c for _, c in _view_listener_classes]:
        for attr in dir(obj):
            if attr.startswith("on_") and callable(getattr(obj, attr, None)):
                out.add(attr[:-6] if attr.endswith("_async") else attr)
    return sorted(out)


def _push_commands():
    try:
        _hl_ipc.notify("commands.changed", hooks=listener_hooks(), **command_names())
    except Exception:
        _hl_ipc.log_exception("Could not push commands.changed:")


# ---------------------------------------------------------------------------
# Loader
# ---------------------------------------------------------------------------

def _load_order(name):
    """Sort key: ``Default`` first, ``User`` last, by name in between. The name
    without ``.sublime-package``: ``LSP-jdtls`` imports ``LSP``, so it has to
    come after it, and ``-`` sorts before ``.``."""
    return (name == "User", name != "Default", name.lower())


def _ordered_packages(packages_dir):
    try:
        names = [n for n in os.listdir(packages_dir)
                 if not n.startswith(".") and os.path.isdir(os.path.join(packages_dir, n))]
    except OSError:
        return []
    names.sort(key=_load_order)
    return names


def _zipped_packages(installed_dir):
    """``[(name, zip path)]`` for every ``*.sublime-package`` in
    ``installed_dir``, sorted by name."""
    try:
        names = [n[:-len(".sublime-package")] for n in os.listdir(installed_dir)
                 if n.endswith(".sublime-package")
                 and os.path.isfile(os.path.join(installed_dir, n))]
    except OSError:
        return []
    return [(n, os.path.join(installed_dir, n + ".sublime-package"))
            for n in sorted(names, key=_load_order)]


# The host's own packages: ``Default`` (``Default.exec`` etc.) and ``Hyperlime
# Agents`` (the LLM chat, shipped with the editor). Their dirs are the last
# root of the package, so user overrides win.
_HOST_DIR = os.path.dirname(os.path.abspath(__file__))
_BUILTIN_DEFAULT = os.path.join(_HOST_DIR, "Default")
_BUILTIN_PACKAGES = {"Default": _BUILTIN_DEFAULT,
                     "Hyperlime Agents": os.path.join(_HOST_DIR, "Hyperlime Agents")}
# Files of it that are loaded as plugins (``exec`` is the command build
# systems run); the rest are only imported.
_BUILTIN_PLUGINS = ("exec.py",)


def _package_roots(pkg, packages_dir, zips):
    """Import roots of package ``pkg``: the loose ``Packages/pkg`` dir first
    (its files override the zip's), then the ``pkg.sublime-package`` zip,
    then (for ``Default``) the host's built-in modules."""
    roots = []
    pkg_dir = os.path.join(packages_dir, pkg)
    if os.path.isdir(pkg_dir):
        roots.append(pkg_dir)
    for name, zpath in zips:
        if name == pkg:
            roots.append(zpath)
    builtin = _BUILTIN_PACKAGES.get(pkg)
    if builtin is not None and os.path.isdir(builtin):
        roots.append(builtin)
    return roots


def _root_files(root):
    """Top-level plugin file names of one root (a dir or a zip)."""
    if os.path.isdir(root):
        try:
            files = sorted(os.listdir(root))
        except OSError:
            return []
        return [f for f in files
                if f.endswith(".py") and not f.startswith((".", "__"))
                and os.path.isfile(os.path.join(root, f))]
    try:
        with zipfile.ZipFile(root) as z:
            names = z.namelist()
    except (OSError, zipfile.BadZipFile):
        _hl_ipc.log("cannot read package archive %s" % root)
        return []
    return sorted(n for n in names
                  if n.endswith(".py") and "/" not in n
                  and not n.rsplit("/", 1)[-1].startswith((".", "__")))


def _plugin_files(roots):
    """Top-level plugin file names over all roots; earlier roots win."""
    out = []
    seen = set()
    for root in roots:
        for f in _root_files(root):
            # The other built-in modules only support imports; the ones in
            # _BUILTIN_PLUGINS define commands.
            if root == _BUILTIN_DEFAULT and f not in _BUILTIN_PLUGINS:
                continue
            if f not in seen:
                seen.add(f)
                out.append(f)
    return out


# Which packages this host runs, by the Python they ask for in their
# ``.python-version`` file ("3.8" or older, or no file: ``legacy``; 3.9 and
# newer: ``modern``). ``all`` runs everything (the editor has only one Python,
# or no newer one installed).
_role = "all"
# Packages that asked for a newer Python than the one running them (only
# when ``_role`` is ``all``); reported to the editor so it can say so.
_wants_newer = set()
_ROLES = ("all", "legacy", "modern")


def configure_host(index=0, role="all"):
    """Called by ``host.init``: this host's index (the high bits of the ids
    it hands out) and which packages it loads."""
    global _role, _input_seq
    _role = role if role in _ROLES else "all"
    _input_seq = itertools.count((int(index) << sublime.HOST_ID_SHIFT) + 1)
    sublime._set_host_index(index)


def _python_minor(version):
    """The minor number of a ``.python-version`` value (``"3.13"`` -> 13), or
    None when it is not a 3.x version."""
    m = re.match(r"\s*3\.(\d+)", version or "")
    return int(m.group(1)) if m else None


def _runs_here(pkg, roots):
    """Whether this host loads ``pkg`` (see ``_role``)."""
    version = _requested_python(roots)
    minor = _python_minor(version)
    newer = minor is not None and minor > 8
    if _role == "all":
        if newer:
            _wants_newer.add(pkg)
            _hl_ipc.log("package %s requests Python %s; running %s"
                        % (pkg, version, platform.python_version()))
        elif version:
            _hl_ipc.log("package %s requests Python %s; running %s"
                        % (pkg, version, platform.python_version()))
        return True
    here = newer if _role == "modern" else not newer
    if here and version:
        _hl_ipc.log("package %s requests Python %s; running %s"
                    % (pkg, version, platform.python_version()))
    return here


def _requested_python(roots):
    """The package's ``.python-version`` text, if any root has one."""
    for root in roots:
        version = None
        if os.path.isdir(root):
            f = os.path.join(root, ".python-version")
            if os.path.isfile(f):
                try:
                    with open(f, "r", encoding="utf-8") as fh:
                        version = fh.read().strip()
                except OSError:
                    version = None
        else:
            try:
                with zipfile.ZipFile(root) as z:
                    if ".python-version" in z.namelist():
                        version = z.read(".python-version").decode("utf-8", "replace").strip()
            except (OSError, zipfile.BadZipFile, KeyError):
                version = None
        if version:
            return version
    return None


def _ensure_package(pkg, roots, errors):
    """Make ``pkg`` importable as a package rooted at ``roots`` (dirs and/or
    ``.sublime-package`` zips, in override order)."""
    mod = sys.modules.get(pkg)
    if mod is not None and getattr(mod, "_hl_package", False):
        mod.__path__ = list(roots)
        return True
    if mod is not None:
        errors.append("%s: package name clashes with an already imported module" % pkg)
        return False
    mod = types.ModuleType(pkg)
    mod.__path__ = list(roots)
    mod.__package__ = pkg
    mod._hl_package = True
    sys.modules[pkg] = mod
    return True


def _import_plugin(modname, errors):
    _hl_ipc.log("reloading plugin %s" % modname)
    try:
        mod = importlib.import_module(modname)
    except Exception as exc:
        _hl_ipc.log("Error importing plugin %s:\n%s" % (modname, traceback.format_exc().rstrip()))
        errors.append("%s: %s" % (modname, "".join(
            traceback.format_exception_only(type(exc), exc)).strip()))
        sys.modules.pop(modname, None)
        return None
    _modules[modname] = mod
    _register_module(modname, mod)
    return mod


def _call_hook(mod, hook):
    fn = getattr(mod, hook, None)
    if callable(fn):
        try:
            fn()
        except Exception:
            _hl_ipc.log_exception("Error in %s.%s:" % (mod.__name__, hook))


def _unload_module(modname, call_hook=True):
    mod = _modules.pop(modname, None)
    if mod is not None and call_hook:
        _call_hook(mod, "plugin_unloaded")
    _unregister_module(modname)
    sys.modules.pop(modname, None)


def unload_all(call_hook=True):
    """Unload every plugin module (``plugin_unloaded`` is called first)."""
    for modname in list(_modules):
        _unload_module(modname, call_hook)
    _view_listeners.clear()
    _instances.clear()
    _input_handlers.clear()


def _finish_load(new_modules, errors):
    """Common tail of load_all / reload: push commands, run plugin_loaded."""
    _push_commands()
    before = command_names()
    for mod in new_modules:
        _call_hook(mod, "plugin_loaded")
    _refresh_view_listeners()
    if command_names() != before:  # plugin_loaded may have registered more
        _push_commands()
    if new_modules:
        names = set(m.__name__ for m in new_modules)
        # After this request returns, so the listeners get the full API.
        sublime.set_timeout(lambda: _greet_new_listeners(names), 0)
    # The host's own plugins (``Default.exec``) are not the user's packages.
    shown = [m.__name__ for m in new_modules if not _is_builtin(m)]
    return {"loaded": shown, "errors": errors,
            "hooks": listener_hooks(), "wants_newer": sorted(_wants_newer)}


def _is_builtin(mod):
    f = getattr(mod, "__file__", None) or ""
    return os.path.abspath(f).startswith(_BUILTIN_DEFAULT + os.sep)


def _greet_new_listeners(modnames):
    """Tell listeners of freshly loaded modules about the views that already
    exist: ``EventListener.on_init(views)``, then ``on_activated`` (and
    ``on_activated_async``) for each window's active view."""
    try:
        wins = sublime.windows()
        views = [v for w in wins for v in w.views()]
        actives = [v for v in (w.active_view() for w in wins) if v is not None]
    except Exception:
        _hl_ipc.log_exception("Could not list views for new listeners:")
        return
    sync, later = [], []
    new_event = [inst for mod, _, inst in _event_listeners if mod in modnames]
    for inst in new_event:
        if hasattr(inst, "on_init"):
            sync.append((inst.on_init, (views,)))
    new_classes = set(c for mod, c in _view_listener_classes if mod in modnames)
    for view in actives:
        for inst in new_event:
            for name, out in (("on_activated", sync), ("on_activated_async", later)):
                fn = getattr(inst, name, None)
                if fn is not None:
                    out.append((fn, (view,)))
        for cls, inst in _view_listeners.get(view.id(), {}).items():
            if cls in new_classes:
                for name, out in (("on_activated", sync), ("on_activated_async", later)):
                    fn = getattr(inst, name, None)
                    if fn is not None:
                        out.append((fn, ()))
    _run_targets(sync)
    if later:
        sublime.set_timeout_async(lambda: _run_targets(later), 0)


def _ignored_packages():
    try:
        value = sublime.load_settings("Preferences.sublime-settings").get("ignored_packages")
    except Exception:
        return set()
    return set(value) if isinstance(value, list) else set()


# Packages whose plugins are loaded (or that had no plugins but were
# considered), so reconcile_packages knows what changed.
_loaded_packages = set()


def _available_packages(packages_dir, zips):
    names = _ordered_packages(packages_dir)
    for name, _ in zips:
        if name not in names:
            names.append(name)
    # Unpacked and zipped packages may import each other.
    names.sort(key=_load_order)
    if "Default" not in names:
        # The host's own Default modules (``Default.exec`` ...) always exist.
        names.insert(0, "Default")
    agents = _BUILTIN_PACKAGES.get("Hyperlime Agents")
    if "Hyperlime Agents" not in names and agents and os.path.isdir(agents):
        names.append("Hyperlime Agents")
    return names


def _load_package(pkg, packages_dir, zips, errors):
    """Import ``pkg``'s top-level plugin files; returns the new modules."""
    roots = _package_roots(pkg, packages_dir, zips)
    if not roots:
        return []
    # Considered either way, so reconcile_packages does not retry it.
    _loaded_packages.add(pkg)
    if not _runs_here(pkg, roots):
        if pkg == "Default":
            # Its commands live on the other host; here it stays importable.
            _ensure_package(pkg, roots, errors)
        return []
    if not _ensure_package(pkg, roots, errors):
        _loaded_packages.discard(pkg)
        return []
    out = []
    for fname in _plugin_files(roots):
        mod = _import_plugin("%s.%s" % (pkg, fname[:-3]), errors)
        if mod is not None:
            out.append(mod)
    return out


def _unload_package(pkg):
    prefix = pkg + "."
    for name in [m for m in list(_modules) if m.startswith(prefix)]:
        _unload_module(name)
    for name in [m for m in list(sys.modules) if m.startswith(prefix)]:
        sys.modules.pop(name, None)
    if getattr(sys.modules.get(pkg), "_hl_package", False):
        sys.modules.pop(pkg, None)
    _loaded_packages.discard(pkg)
    _wants_newer.discard(pkg)


# ``Data/Lib/<dir>`` folders that hold libraries packages depend on (Package
# Control installs them there for our reported version, 4200: python38);
# all go on sys.path, newest first. A host that runs the newer packages looks
# in the folders of the newer Pythons instead, which hold libraries written
# for them.
LIBRARY_DIRS = ("python38", "python33")
MODERN_LIBRARY_DIRS = ("python315", "python314", "python313")


def add_library_paths(packages_dir):
    """Create ``Data/Lib/python3x`` next to ``packages_dir`` and put them on
    ``sys.path``."""
    if not packages_dir:
        return
    lib = os.path.join(os.path.dirname(packages_dir), "Lib")
    dirs = LIBRARY_DIRS + MODERN_LIBRARY_DIRS if _role == "all" else \
        MODERN_LIBRARY_DIRS if _role == "modern" else LIBRARY_DIRS
    for name in dirs:
        d = os.path.join(lib, name)
        try:
            os.makedirs(d, exist_ok=True)
        except OSError:
            continue
        if d not in sys.path:
            sys.path.append(d)


def load_all():
    """Import every package's top-level plugin files.

    Packages come from ``Packages/`` (loose dirs) and from
    ``Installed Packages/*.sublime-package`` zips; a loose ``Packages/NAME``
    dir overrides the files of ``Installed Packages/NAME.sublime-package``.
    Packages listed in the ``ignored_packages`` setting are skipped.
    """
    errors = []
    unload_all()
    _loaded_packages.clear()
    _wants_newer.clear()
    packages_dir = sublime.packages_path()
    if not packages_dir or not os.path.isdir(packages_dir):
        return {"loaded": [], "errors": ["packages path not found: %r" % packages_dir],
                "hooks": listener_hooks()}
    if packages_dir not in sys.path:
        sys.path.append(packages_dir)
    add_library_paths(packages_dir)
    importlib.invalidate_caches()
    zips = _zipped_packages(sublime.installed_packages_path())
    names = _available_packages(packages_dir, zips)
    ignored = _ignored_packages()
    if "Default" in ignored:  # no plugins, but packages still import its modules
        _ensure_package("Default", _package_roots("Default", packages_dir, zips), errors)
    _watch_preferences()
    loaded = []
    for pkg in names:
        if pkg not in ignored:
            loaded.extend(_load_package(pkg, packages_dir, zips, errors))
    return _finish_load(loaded, errors)


def reconcile_packages():
    """Load packages that appeared or left ``ignored_packages`` and unload
    ones that vanished or got ignored (Package Control ignores a package
    while it installs or removes it)."""
    packages_dir = sublime.packages_path()
    if not packages_dir or not os.path.isdir(packages_dir):
        return {"loaded": [], "errors": [], "hooks": listener_hooks()}
    importlib.invalidate_caches()
    zips = _zipped_packages(sublime.installed_packages_path())
    ignored = _ignored_packages()
    wanted = [p for p in _available_packages(packages_dir, zips) if p not in ignored]
    gone = [p for p in _loaded_packages if p not in wanted]
    new = [p for p in wanted if p not in _loaded_packages]
    if not gone and not new:
        return {"loaded": [], "errors": [], "hooks": listener_hooks()}
    if new:
        try:  # let the editor see the new packages' resources first
            _hl_ipc.call("app.packages_changed")
        except Exception:
            _hl_ipc.log_exception("app.packages_changed failed:")
    for pkg in gone:
        _unload_package(pkg)
    if gone:
        _push_commands()
    errors = []
    loaded = []
    for pkg in new:
        loaded.extend(_load_package(pkg, packages_dir, zips, errors))
    for e in errors:
        _hl_ipc.log("package load error: %s" % e)
    return _finish_load(loaded, errors)


def _watch_preferences():
    try:
        prefs = sublime.load_settings("Preferences.sublime-settings")
        prefs.clear_on_change("_hl_packages")
        prefs.add_on_change("_hl_packages", _on_preferences_changed)
    except Exception:
        _hl_ipc.log_exception("cannot watch Preferences:")


def _on_preferences_changed():
    # May fire on a plugin's worker thread; load on the main thread.
    sublime.set_timeout(reconcile_packages, 0)


def reload_path(path):
    """Reload after ``path`` (a ``.py`` under the packages path) changed.

    A top-level file reloads just that module; a file deeper in a package
    reloads the whole package.
    """
    errors = []
    packages_dir = os.path.realpath(sublime.packages_path())
    rel = os.path.relpath(os.path.realpath(path), packages_dir)
    parts = rel.split(os.sep)
    if rel.startswith("..") or os.path.isabs(rel) or len(parts) < 2 or not rel.endswith(".py"):
        return {"loaded": [], "errors": ["not a plugin file under the packages path: %s" % path],
                "hooks": listener_hooks()}
    pkg = parts[0]
    pkg_dir = os.path.join(sublime.packages_path(), pkg)
    if not _runs_here(pkg, _package_roots(
            pkg, sublime.packages_path(),
            _zipped_packages(sublime.installed_packages_path()))):
        # Another host runs this package.
        return {"loaded": [], "errors": [], "hooks": listener_hooks()}
    importlib.invalidate_caches()
    if packages_dir not in [os.path.realpath(p) for p in sys.path if p]:
        sys.path.append(sublime.packages_path())
    if len(parts) == 2:
        names = ["%s.%s" % (pkg, parts[1][:-3])]
        _unload_module(names[0])
    else:
        prefix = pkg + "."
        for name in [m for m in list(sys.modules) if m.startswith(prefix)]:
            _unload_module(name)
        names = ["%s.%s" % (pkg, f[:-3]) for f in _plugin_files([pkg_dir])]
    roots = _package_roots(pkg, sublime.packages_path(),
                           _zipped_packages(sublime.installed_packages_path()))
    if not _ensure_package(pkg, roots or [pkg_dir], errors):
        return {"loaded": [], "errors": errors, "hooks": listener_hooks()}
    loaded = []
    for name in names:
        fname = name.split(".", 1)[1] + ".py"
        if not os.path.isfile(os.path.join(pkg_dir, fname)):
            continue  # deleted: just unloaded
        mod = _import_plugin(name, errors)
        if mod is not None:
            loaded.append(mod)
    return _finish_load(loaded, errors)


# ---------------------------------------------------------------------------
# Commands: run / query
# ---------------------------------------------------------------------------

def _instance(kind, cls, window_id, view_id):
    if kind == "text":
        if not view_id:
            return None
        key = (cls, ("v", view_id))
        inst = _instances.get(key)
        if inst is None:
            inst = _instances[key] = cls(sublime.View(view_id))
        return inst
    if kind == "window":
        if not window_id:
            win = sublime.active_window()
            window_id = win.id() if win else 0
        if not window_id:
            return None
        key = (cls, ("w", window_id))
        inst = _instances.get(key)
        if inst is None:
            inst = _instances[key] = cls(sublime.Window(window_id))
        return inst
    key = (cls, "app")
    inst = _instances.get(key)
    if inst is None:
        inst = _instances[key] = cls()
    return inst


def run_command(kind, name, args, window_id=0, view_id=0, edit_token=None):
    """Run a plugin command. Returns ``{"ran": bool}``.

    A command whose ``is_enabled`` is false does not run (``"disabled":
    true``). An exception inside the command is logged; the command still
    counts as having run.
    """
    entry = _commands.get(kind, {}).get(name)
    if entry is None:
        return {"ran": False}
    inst = _instance(kind, entry[0], window_id, view_id)
    if inst is None:
        return {"ran": False}
    kwargs = dict(args) if isinstance(args, dict) else {}
    try:
        if inst.want_event():
            kwargs.setdefault("event", {})
        # Like Sublime, a command that says it is not enabled does not run
        # (and plugins such as GitGutter set themselves up in is_enabled).
        if not _call_filtered(inst.is_enabled, kwargs):
            return {"ran": False, "disabled": True}
    except Exception:
        _hl_ipc.log_exception("Error in %s.is_enabled:" % name)
        return {"ran": False, "disabled": True}
    try:
        if kind == "text":
            inst.run(sublime.Edit(edit_token), **kwargs)
        else:
            inst.run(**kwargs)
    except Exception:
        _hl_ipc.log_exception("Error running %s command %r:" % (kind, name))
    return {"ran": True}


def run_own_command(name, args, window_id=0, view_id=0, ask=True):
    """Run command ``name`` of this host for a plugin that called
    ``run_command``, and return once it is done, like Sublime.

    False if the editor has to run it: not a command of this host, the
    editor's own command of that name wins, or the caller is not on the main
    thread (the editor then runs the command a little later). ``ask`` says
    whether listeners may rewrite the command first.
    """
    if threading.get_ident() != _hl_ipc.dispatcher.main_ident:
        return False
    kind = next((k for k in ("text", "window", "application")
                 if name in _commands.get(k, {})), None)
    if kind is None:
        return False
    if kind == "text" and not view_id:
        view = sublime.Window(window_id).active_view() if window_id else None
        if view is None:
            return False
        view_id = view.id()
    try:
        begun = _hl_ipc.call("command.begin", kind=kind, name=name,
                             window_id=window_id, view_id=view_id)
    except RuntimeError:
        return False  # not while the editor only answers a query
    if not begun or not begun.get("run"):
        return False
    token = begun.get("edit_token")
    rewritten = None
    ran = False
    try:
        if not ask:
            pass
        elif kind == "text":
            rewritten = on_text_command(view_id, name, args)
        elif kind == "window" and window_id:
            rewritten = on_window_command(window_id, name, args)
        if rewritten is None:
            ran = run_command(kind, name, args, window_id, view_id, token)["ran"]
    finally:
        if token is not None:
            _hl_ipc.call("command.end", edit_token=token)
    if rewritten is not None:
        # Listeners are not asked again about their own answer.
        name, args = rewritten
        if name and not run_own_command(name, args, window_id, view_id, ask=False):
            if kind == "text":
                _hl_ipc.call("view.run_command", view_id=view_id, name=name, args=args)
            else:
                _hl_ipc.call("window.run_command", window_id=window_id, name=name,
                             args=args)
    elif ran and kind != "application":
        event = {"name": "on_post_%s_command" % kind, "window_id": window_id,
                 "view_id": view_id, "command": name, "args": args}
        _hl_ipc.dispatcher.post_main(lambda: dispatch_event(event))
    return True


def _call_filtered(fn, kwargs):
    """Call ``fn`` passing only the keyword arguments it accepts."""
    try:
        params = inspect.signature(fn).parameters
    except (TypeError, ValueError):
        return fn(**kwargs)
    if any(p.kind == inspect.Parameter.VAR_KEYWORD for p in params.values()):
        return fn(**kwargs)
    ok = dict((k, v) for k, v in kwargs.items() if k in params and params[k].kind in (
        inspect.Parameter.POSITIONAL_OR_KEYWORD, inspect.Parameter.KEYWORD_ONLY))
    return fn(**ok)


_QUERY_DEFAULTS = {"is_enabled": False, "is_visible": True, "is_checked": False,
                   "description": None, "input": None}


def query_command(kind, name, args, window_id, view_id, what):
    """``command.query``: is_enabled / is_visible / is_checked / description,
    plus ``input`` (see :func:`_query_input`).

    ``what`` may also be a list of those, answered as an object.
    """
    if isinstance(what, (list, tuple)):
        return dict((w, query_command(kind, name, args, window_id, view_id, w))
                    for w in what)
    entry = _commands.get(kind, {}).get(name)
    if entry is None or what not in _QUERY_DEFAULTS:
        return None
    if what == "input":
        return _query_input(entry, kind, name, args, window_id, view_id)
    try:
        inst = _instance(kind, entry[0], window_id, view_id)
        if inst is None:
            return None
        kwargs = dict(args) if isinstance(args, dict) else {}
        if inst.want_event():
            kwargs.setdefault("event", {})
        result = _call_filtered(getattr(inst, what), kwargs)
    except Exception:
        _hl_ipc.log_exception("Error in %s.%s:" % (name, what))
        return _QUERY_DEFAULTS[what]
    if what == "description":
        return None if result is None else str(result)
    return bool(result)


# ---------------------------------------------------------------------------
# Command input handlers (the command palette's `input()` chain)
# ---------------------------------------------------------------------------

# Live input handlers by id: id -> {"handler", "kind", "command", "args"}.
# The editor drives them with `input.call` requests; `args` accumulates the
# confirmed values under each handler's `name()` (as Sublime does before
# calling `next_input`).
_input_handlers = {}
_input_seq = itertools.count(1)

_TAG_RE = re.compile(r"<[^>]*>")
_ENTITIES = (("&lt;", "<"), ("&gt;", ">"), ("&quot;", '"'), ("&#39;", "'"),
             ("&nbsp;", " "), ("&amp;", "&"))


def _preview_text(res):
    """A `preview()` result as plain text (Html is stripped of its tags)."""
    if res is None:
        return ""
    if isinstance(res, sublime.Html):
        text = _TAG_RE.sub("", res.text)
        for ent, ch in _ENTITIES:
            text = text.replace(ent, ch)
        return text
    return str(res)


def _str_list(v):
    if isinstance(v, (list, tuple)):
        return [str(x) for x in v]
    return [str(v)] if v else []


def _input_item_json(item):
    """One `list_items()` entry as a JSON object with its `value`."""
    if isinstance(item, sublime.ListInputItem):
        return {"trigger": str(item.text), "details": _str_list(item.details),
                "annotation": str(item.annotation or ""), "kind": list(item.kind),
                "value": item.value}
    if isinstance(item, sublime.QuickPanelItem):
        return {"trigger": str(item.trigger), "details": _str_list(item.details),
                "annotation": str(item.annotation or ""), "kind": list(item.kind),
                "value": str(item.trigger)}
    if isinstance(item, tuple) and len(item) == 2:
        caption, value = item
        if isinstance(caption, (list, tuple)):
            parts = [str(c) for c in caption]
            trigger, details = (parts[0] if parts else ""), parts[1:]
        else:
            trigger, details = str(caption), []
        return {"trigger": trigger, "details": details, "annotation": "",
                "kind": None, "value": value}
    if isinstance(item, (list, tuple)):
        parts = [str(x) for x in item]
        return {"trigger": parts[0] if parts else "", "details": parts[1:],
                "annotation": "", "kind": None, "value": parts[0] if parts else ""}
    return {"trigger": str(item), "details": [], "annotation": "", "kind": None,
            "value": str(item)}


def _handler_descriptor(handler):
    """The JSON descriptor of a live input handler for the editor."""
    type_fn = getattr(handler, "type", None)
    sel = []
    for entry in (handler.initial_selection() or []):
        if isinstance(entry, (list, tuple)) and len(entry) == 2:
            sel.append([entry[0], entry[1]])
        else:
            sel.append([entry, entry])
    return {
        "name": str(handler.name()),
        "type": str(type_fn()) if callable(type_fn) else "text",
        "placeholder": str(handler.placeholder() or ""),
        "initial_text": str(handler.initial_text() or ""),
        "initial_selection": sel,
        "want_event": bool(handler.want_event()),
    }


def _register_input_handler(handler, kind, command, args):
    hid = next(_input_seq)
    _input_handlers[hid] = {
        "handler": handler,
        "kind": kind,
        "command": command,
        "args": dict(args) if isinstance(args, dict) else {},
    }
    desc = _handler_descriptor(handler)
    desc["id"] = hid
    return desc


def _query_input(entry, kind, name, args, window_id, view_id):
    """``command.query`` with ``what: "input"``: run the command's
    ``input(args)``; if it returns a handler, keep it alive under an id and
    answer its descriptor (plus the command's ``input_description()``), else
    None."""
    try:
        inst = _instance(kind, entry[0], window_id, view_id)
        if inst is None:
            return None
        handler = inst.input(dict(args) if isinstance(args, dict) else {})
        if not isinstance(handler, CommandInputHandler):
            return None
        desc = _register_input_handler(handler, kind, name, args)
        desc["command_description"] = str(inst.input_description() or "")
        return desc
    except Exception:
        _hl_ipc.log_exception("Error in %s.input:" % (name,))
        return None


def input_call(params):
    """``input.call``: call one method of a live input handler.

    ``params``: ``id`` (the handler id), ``method`` and optionally ``arg``.
    Methods: ``name``, ``type``, ``placeholder``, ``initial_text``,
    ``initial_selection``, ``want_event``, ``list_items``, ``description``,
    ``preview``, ``validate``, ``confirm``, ``next``, ``cancel`` (calls
    ``cancel()`` and forgets the handler) and ``drop`` (forgets it without
    calling ``cancel()``, for a chain that completed).
    """
    hid = params.get("id")
    method = params.get("method")
    step = _input_handlers.get(hid)
    if step is None:
        raise ValueError("unknown input handler id %r" % (hid,))
    handler = step["handler"]
    arg = params.get("arg")
    try:
        if method in ("name", "type", "placeholder", "initial_text",
                      "initial_selection", "want_event"):
            return _handler_descriptor(handler)[method]
        if method == "list_items":
            items = handler.list_items()
            selected = -1
            if (isinstance(items, tuple) and len(items) == 2
                    and isinstance(items[0], (list, tuple))):
                items, selected = items
                try:
                    selected = int(selected)
                except (TypeError, ValueError):
                    selected = -1
            return {"items": [_input_item_json(i) for i in (items or [])],
                    "selected_index": selected}
        if method == "description":
            res = handler.description(arg)
            return None if res is None else str(res)
        if method == "preview":
            return _preview_text(handler.preview(arg))
        if method == "validate":
            return bool(handler.validate(arg))
        if method == "confirm":
            # As in Sublime, the confirmed value joins the command args
            # (under the handler's name) before next_input sees them.
            step["args"][str(handler.name())] = arg
            handler.confirm(arg)
            return None
        if method == "next":
            res = handler.next_input(dict(step["args"]))
            if not isinstance(res, CommandInputHandler):
                return None
            return _register_input_handler(res, step["kind"], step["command"],
                                           step["args"])
        if method == "cancel":
            handler.cancel()
            _input_handlers.pop(hid, None)
            return None
        if method == "drop":
            _input_handlers.pop(hid, None)
            return None
    except Exception:
        _hl_ipc.log_exception("Error in input handler %r.%s:" % (handler, method))
        raise
    raise ValueError("unknown input method %r" % (method,))


# ---------------------------------------------------------------------------
# Events
# ---------------------------------------------------------------------------

_VIEW_EVENTS = ("on_new", "on_load", "on_pre_save", "on_post_save", "on_modified",
                "on_selection_modified", "on_activated", "on_deactivated", "on_close",
                "on_pre_close", "on_hover")
_WINDOW_EVENTS = ("on_new_window", "on_pre_close_window")


def _detach(inst):
    try:
        inst.detach()
    except Exception:
        _hl_ipc.log_exception("Could not detach %r:" % (inst,))


def _ensure_text_listeners(view):
    """Create and attach the TextChangeListener instances that apply to the
    buffer of ``view``."""
    if not _text_change_classes:
        return {}
    try:
        buf = view.buffer()
    except Exception:
        return {}
    current = _text_listeners.setdefault(buf.buffer_id, {})
    for _, cls in list(_text_change_classes):
        if cls in current:
            continue
        try:
            if not cls.is_applicable(buf):
                continue
            inst = cls()
            inst.attach(buf)
            current[cls] = inst
        except Exception:
            _hl_ipc.log_exception("Could not attach %r to %r:" % (cls, buf))
    return current


def _ensure_view_listeners(view):
    """Create the ViewEventListener instances that apply to ``view`` (and
    the buffer's TextChangeListeners)."""
    _ensure_text_listeners(view)
    if not _view_listener_classes:
        return {}
    current = _view_listeners.setdefault(view.id(), {})
    for _, cls in list(_view_listener_classes):
        if cls in current:
            continue
        try:
            if not cls.is_applicable(view.settings()):
                continue
            current[cls] = cls(view)
        except Exception:
            _hl_ipc.log_exception("Could not create %r for %r:" % (cls, view))
    return current


class _ViewEventListeners(collections.abc.Mapping):
    """``sublime_plugin.view_event_listeners``: view id -> list of the live
    ``ViewEventListener`` instances (read-only view of the host's table)."""

    def __getitem__(self, vid):
        return list(_view_listeners[vid].values())

    def __iter__(self):
        return iter(list(_view_listeners))

    def __len__(self):
        return len(_view_listeners)


view_event_listeners = _ViewEventListeners()


def check_view_event_listeners(view):
    """Create the view event listeners that apply to ``view`` now."""
    _ensure_view_listeners(view)


def unload_module(module):
    """Unload a plugin module: ``plugin_unloaded`` runs, its commands and
    listeners are unregistered."""
    _unload_module(module.__name__)
    _push_commands()


def reload_plugin(modulename):
    """Reload one plugin module (``Package.module``) and re-register it."""
    errors = []
    _unload_module(modulename)
    importlib.invalidate_caches()
    _import_plugin(modulename, errors)
    _refresh_view_listeners()
    _push_commands()
    if errors:
        raise ImportError(errors[0])


def _refresh_view_listeners():
    live = set(c for _, c in _view_listener_classes)
    for vid, current in list(_view_listeners.items()):
        for cls in [c for c in current if c not in live]:
            del current[cls]
    if not _view_listener_classes and not _text_change_classes:
        return
    try:
        for window in sublime.windows():
            for view in window.views():
                _ensure_view_listeners(view)
    except Exception:
        _hl_ipc.log_exception("Could not create view listeners:")


def _run_targets(targets):
    for fn, args in targets:
        try:
            fn(*args)
        except Exception:
            _hl_ipc.log_exception("Error in event handler %r:" % (fn,))


def _command_param(params):
    """The command name of ``on_post_*_command`` events.

    The protocol document says "+name,args" but ``name`` is already the event
    name, so the command name is read from ``command`` (preferred),
    ``command_name`` or ``cmd``.
    """
    for key in ("command", "command_name", "cmd"):
        if key in params:
            return params[key]
    return None


def dispatch_event(params):
    """Handle an ``event`` notification: sync handlers now, ``_async``
    variants on the async thread."""
    name = params.get("name")
    if name == "settings_changed":
        sublime._settings_changed(params.get("target"))
        return
    if name == "on_text_changed":
        _text_changed(params)
        return
    vid = params.get("view_id")
    wid = params.get("window_id")
    view_args = ()
    el_args = ()
    view = None
    if name in _VIEW_EVENTS or name == "on_post_text_command":
        if not vid:
            return
        view = sublime.View(vid)
        if name == "on_post_text_command":
            view_args = (_command_param(params), params.get("args"))
        elif name == "on_hover":
            view_args = (params.get("point", 0), params.get("hover_zone", 1))
        el_args = (view,) + view_args
    elif name in _WINDOW_EVENTS or name == "on_post_window_command":
        if not wid:
            return
        window = sublime.Window(wid)
        el_args = (window,)
        if name == "on_post_window_command":
            el_args += (_command_param(params), params.get("args"))
    elif name == "on_exit":
        pass
    else:
        _hl_ipc.log("unknown event %r" % (name,))
        return

    sync, asyn = [], []
    async_name = name + "_async"
    for _, _, inst in _event_listeners:
        for attr, bucket in ((name, sync), (async_name, asyn)):
            fn = getattr(inst, attr, None)
            if callable(fn):
                bucket.append((fn, el_args))
    if view is not None:
        for inst in list(_ensure_view_listeners(view).values()):
            for attr, bucket in ((name, sync), (async_name, asyn)):
                fn = getattr(inst, attr, None)
                if callable(fn):
                    bucket.append((fn, view_args))
    _run_targets(sync)
    if asyn:
        _hl_ipc.dispatcher.post_async(lambda: _run_targets(asyn))
    if name == "on_close" and vid:
        _view_listeners.pop(vid, None)
        for inst in _text_listeners.pop(vid, {}).values():
            _detach(inst)


def _position(p):
    return sublime.HistoricPosition(p.get("pt", 0), p.get("row", 0), p.get("col", 0),
                                    p.get("col_utf16", 0), p.get("col_utf8", 0))


def _text_changed(params):
    """``event`` ``on_text_changed``: ``changes`` of the buffer of
    ``view_id``, oldest first, each ``{a, b, str, len_utf16, len_utf8}`` with
    ``a`` / ``b`` positions ``{pt, row, col, col_utf16, col_utf8}`` in the
    text before that change."""
    vid = params.get("view_id")
    if not vid:
        return
    view = sublime.View(vid)
    current = _ensure_text_listeners(view)
    if not current or view.buffer().buffer_id != vid:
        return  # (a clone's change is reported for the primary view, too)
    changes = [sublime.TextChange(_position(c.get("a", {})), _position(c.get("b", {})),
                                  c.get("len_utf16", 0), c.get("len_utf8", 0), c.get("str", ""))
               for c in params.get("changes") or []]
    sync, asyn = [], []
    for inst in list(current.values()):
        for attr, bucket in (("on_text_changed", sync), ("on_text_changed_async", asyn)):
            fn = getattr(inst, attr, None)
            if callable(fn):
                bucket.append((fn, (changes,)))
    count = params.get("change_count")
    sublime._text_change = (
        None if count is None else (threading.get_ident(), vid, count))
    try:
        _run_targets(sync)
    finally:
        sublime._text_change = None
    if asyn:
        _hl_ipc.dispatcher.post_async(lambda: _run_targets(asyn))


def query_context(view_id, key, operator, operand, match_all):
    """Ask listeners for a context key. The first listener that returns a
    non-None value wins; None if nobody answered."""
    view = sublime.View(view_id)
    for _, _, inst in _event_listeners:
        fn = getattr(inst, "on_query_context", None)
        if callable(fn):
            try:
                res = fn(view, key, operator, operand, match_all)
            except Exception:
                _hl_ipc.log_exception("Error in on_query_context:")
                continue
            if res is not None:
                return bool(res)
    for inst in list(_ensure_view_listeners(view).values()):
        fn = getattr(inst, "on_query_context", None)
        if callable(fn):
            try:
                res = fn(key, operator, operand, match_all)
            except Exception:
                _hl_ipc.log_exception("Error in on_query_context:")
                continue
            if res is not None:
                return bool(res)
    return None


def _kind_json(kind):
    try:
        k = list(kind)
        return [int(k[0]), str(k[1]), str(k[2])]
    except Exception:
        return [sublime.KIND_ID_AMBIGUOUS, "", ""]


def _completion_json(item):
    """One completion as the editor's ``{trigger, annotation, completion,
    format, kind, details, flags}``, or None if it is not one.

    Accepts a ``CompletionItem``, a plain string (inserted as text) and the
    legacy ``[trigger, contents]`` pair (contents is a snippet; a tab in the
    trigger separates the annotation)."""
    if isinstance(item, sublime.CompletionItem):
        return {"trigger": str(item.trigger), "annotation": str(item.annotation or ""),
                "completion": str(item.completion or item.trigger),
                "format": int(item.completion_format or 0),
                "kind": _kind_json(item.kind), "details": str(item.details or ""),
                "flags": int(item.flags or 0)}
    if isinstance(item, str):
        trigger, contents, fmt = item, item, sublime.COMPLETION_FORMAT_TEXT
    elif isinstance(item, (list, tuple)) and len(item) == 2:
        trigger, contents = str(item[0]), str(item[1])
        fmt = sublime.COMPLETION_FORMAT_SNIPPET
    else:
        return None
    annotation = ""
    if "\t" in trigger:
        trigger, annotation = trigger.split("\t", 1)
    if isinstance(item, str):
        contents = trigger
    return {"trigger": trigger, "annotation": annotation, "completion": contents,
            "format": fmt, "kind": _kind_json(sublime.KIND_AMBIGUOUS), "details": "",
            "flags": 0}


def _completions_json(items):
    out = []
    for it in items or ():
        j = _completion_json(it)
        if j is not None:
            out.append(j)
    return out


def query_completions(view_id, prefix, locations, query_id):
    """Run ``on_query_completions`` on every listener of the view.

    Answers ``{"items": [...], "flags": int, "pending": int}``: the items and
    OR-ed flags of the lists that are ready, and how many ``CompletionList``s
    are still empty. Each of those sends ``completions.update``
    ``{"query_id", "items", "flags"}`` when its ``set_completions`` is called.
    None if no listener offered anything."""
    view = sublime.View(view_id)
    locations = list(locations or [])
    results = []
    for _, _, inst in _event_listeners:
        fn = getattr(inst, "on_query_completions", None)
        if callable(fn):
            results.append((fn, (view, prefix, locations)))
    for inst in list(_ensure_view_listeners(view).values()):
        fn = getattr(inst, "on_query_completions", None)
        if callable(fn):
            results.append((fn, (prefix, locations)))
    items, flags, pending, answered = [], 0, 0, False

    def on_set(clist):
        try:
            _hl_ipc.notify("completions.update", query_id=query_id,
                           items=_completions_json(clist.completions),
                           flags=int(clist.flags or 0))
        except Exception:
            _hl_ipc.log_exception("Could not send completions.update:")

    for fn, args in results:
        try:
            res = fn(*args)
        except Exception:
            _hl_ipc.log_exception("Error in on_query_completions:")
            continue
        if res is None:
            continue
        answered = True
        if isinstance(res, sublime.CompletionList):
            if res.completions is None:
                res._on_set = on_set
                pending += 1
                continue
            items.extend(_completions_json(res.completions))
            flags |= int(res.flags or 0)
        elif (isinstance(res, tuple) and len(res) == 2
              and isinstance(res[1], int) and not isinstance(res[1], bool)):
            items.extend(_completions_json(res[0]))
            flags |= res[1]
        elif isinstance(res, (list, tuple)):
            items.extend(_completions_json(res))
    if not answered:
        return None
    return {"items": items, "flags": flags, "pending": pending}


def _rewrite(res):
    if res is None:
        return None
    if isinstance(res, str):
        return [res, None]
    if isinstance(res, (tuple, list)) and len(res) == 2 and isinstance(res[0], str):
        return [res[0], res[1]]
    return None


def on_text_command(view_id, name, args):
    """Run ``on_text_command`` listeners; returns ``[name, args]`` or None."""
    view = sublime.View(view_id)
    for _, _, inst in _event_listeners:
        fn = getattr(inst, "on_text_command", None)
        if callable(fn):
            try:
                res = _rewrite(fn(view, name, args))
            except Exception:
                _hl_ipc.log_exception("Error in on_text_command:")
                continue
            if res is not None:
                return res
    return None


def on_window_command(window_id, name, args):
    """Run ``on_window_command`` listeners; returns ``[name, args]`` or None."""
    window = sublime.Window(window_id)
    for _, _, inst in _event_listeners:
        fn = getattr(inst, "on_window_command", None)
        if callable(fn):
            try:
                res = _rewrite(fn(window, name, args))
            except Exception:
                _hl_ipc.log_exception("Error in on_window_command:")
                continue
            if res is not None:
                return res
    return None


# While `event.on_pre_save` runs, the editor has an edit token open for the
# view (kept in `sublime._pre_save_edit`); plugin text commands run through
# `view.run_command` use it, so a formatter on save edits the buffer that
# gets written.


def pre_save(view_id, edit_token=None):
    """``event.on_pre_save`` request: run ``on_pre_save`` (and
    ``on_pre_save_async``, waited for) for the view before it is written."""
    if not view_id:
        return {}
    view = sublime.View(view_id)
    sync, asyn = [], []
    for _, _, inst in _event_listeners:
        for attr, bucket in (("on_pre_save", sync), ("on_pre_save_async", asyn)):
            fn = getattr(inst, attr, None)
            if callable(fn):
                bucket.append((fn, (view,)))
    for inst in list(_ensure_view_listeners(view).values()):
        for attr, bucket in (("on_pre_save", sync), ("on_pre_save_async", asyn)):
            fn = getattr(inst, attr, None)
            if callable(fn):
                bucket.append((fn, ()))
    sublime._pre_save_edit = (view_id, edit_token) if edit_token else None
    try:
        _run_targets(sync)
        if asyn:
            done = threading.Event()

            def run_async():
                try:
                    _run_targets(asyn)
                finally:
                    done.set()

            _hl_ipc.dispatcher.post_async(run_async)
            done.wait()
    finally:
        sublime._pre_save_edit = None
    return {}


def run_pre_save_text_command(view_id, name, args, edit_token):
    """Run a plugin text command with the ``on_pre_save`` edit token."""
    return run_command("text", name, args, 0, view_id, edit_token)
