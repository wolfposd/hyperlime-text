"""Hyperlime's built-in ``Default.exec``.

Build systems run their command through ``exec`` (the default ``target``).
Packages subclass :class:`ExecCommand` to change how a build starts or what
happens with its output, and import :class:`ProcessListener` and
:class:`AsyncProcess` to run processes of their own.

The editor starts builds without a ``target`` itself (``hl-build``); a build
system with a ``target`` of another name runs that window command with the
build system's keys as arguments, which is how a subclass gets its turn. The
contract here is the documented one: ``ExecCommand.run`` takes the build
system's keys, writes to the ``exec`` output panel (so ``next_result`` and
double clicks work on it) and can be stopped with ``{"kill": true}``.
"""

import codecs
import os
import signal
import subprocess
import sys
import threading
import time

import sublime
import sublime_plugin

__all__ = ["ProcessListener", "AsyncProcess", "ExecCommand"]

PLAIN_TEXT = "Packages/Text/Plain text.tmLanguage"


class ProcessListener(object):
    """Receives the output of an :class:`AsyncProcess`."""

    def on_data(self, proc, data):
        """``data`` is bytes; stdout and stderr arrive interleaved. Runs on
        a thread of the process, not the main thread."""

    def on_finished(self, proc):
        """The process ended and all its output was delivered."""


class AsyncProcess(object):
    """Runs a command and reports its output to ``listener``.

    Give either ``cmd`` (a list: the program and its arguments) or
    ``shell_cmd`` (a string run by the shell). ``env`` is added to the
    environment (its values may use ``$VAR``), ``path`` is put in front of
    ``PATH``. stderr is merged into stdout so the output keeps its order.
    """

    def __init__(self, cmd, shell_cmd, env, listener, path="", shell=False, cwd=None,
                 start=True):
        if not shell_cmd and not cmd:
            raise ValueError("shell_cmd or cmd is required")
        if shell_cmd and not isinstance(shell_cmd, str):
            raise ValueError("shell_cmd must be a string")

        self.listener = listener
        self.command = shell_cmd or cmd
        self.cwd = cwd or os.getcwd()
        self.killed = False
        self.start_time = time.time()

        proc_env = os.environ.copy()
        proc_env.update(env or {})
        for key, value in list(proc_env.items()):
            proc_env[key] = os.path.expandvars(value)
        if path:
            proc_env["PATH"] = os.path.expandvars(path) + os.pathsep + proc_env.get("PATH", "")

        windows = sys.platform == "win32"
        kwargs = {}
        if windows:
            startupinfo = subprocess.STARTUPINFO()
            startupinfo.dwFlags |= subprocess.STARTF_USESHOWWINDOW
            kwargs["startupinfo"] = startupinfo
        else:
            # Its own process group, so kill() reaches what the command starts.
            kwargs["start_new_session"] = True

        if shell_cmd:
            if windows:
                args, shell = shell_cmd, True
            else:
                args = [os.environ.get("SHELL") or "/bin/sh", "-c", shell_cmd]
                shell = False
        else:
            args = cmd
            if shell and not windows:
                args = cmd if isinstance(cmd, str) else subprocess.list2cmdline(cmd)

        self.proc = subprocess.Popen(
            args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, env=proc_env, shell=shell, cwd=cwd or None, **kwargs)
        self._reader = threading.Thread(target=self._read, name="exec-reader")
        self._reader.daemon = True
        if start:
            self.start()

    def start(self):
        """Starts reading the output. With ``start=False`` the caller does this
        once it has stored the process, so no output arrives before it can
        tell this run from an old one."""
        if self._reader.ident is None:
            self._reader.start()

    def kill(self):
        """Stops the process and what it started."""
        if self.killed:
            return
        self.killed = True
        try:
            if sys.platform == "win32":
                subprocess.call(["taskkill", "/T", "/F", "/PID", str(self.proc.pid)],
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            else:
                os.killpg(self.proc.pid, signal.SIGTERM)
        except (OSError, ProcessLookupError):
            pass
        try:
            self.proc.kill()
        except OSError:
            pass

    def poll(self):
        """True while the process runs."""
        return self.proc.poll() is None

    def exit_code(self):
        """The exit code, or None while it runs."""
        return self.proc.poll()

    def _read(self):
        out = self.proc.stdout
        try:
            while True:
                data = os.read(out.fileno(), 2 ** 16)
                if not data:
                    break
                self.listener.on_data(self, data)
        except (OSError, ValueError):
            pass
        finally:
            try:
                out.close()
            except OSError:
                pass
            self.proc.wait()
            self.listener.on_finished(self)


class ExecCommand(sublime_plugin.WindowCommand, ProcessListener):
    """The command build systems run. Output goes to the ``exec`` panel."""

    def __init__(self, window):
        super(ExecCommand, self).__init__(window)
        self.proc = None
        self.output_view = None
        self.encoding = "utf-8"
        self.quiet = False
        self._decoder = None
        self._lock = threading.Lock()

    def run(self, cmd=None, shell_cmd=None, file_regex="", line_regex="", working_dir="",
            encoding="utf-8", env=None, quiet=False, kill=False, update_phantoms_only=False,
            hide_phantoms_only=False, word_wrap=True, syntax=PLAIN_TEXT, **kwargs):
        if update_phantoms_only or hide_phantoms_only:
            # The editor draws the inline error phantoms itself, for any output
            # in the ``exec`` panel (``show_errors_inline``); these only show
            # or hide them.
            self.window.run_command("hide_build_errors" if hide_phantoms_only
                                    else "show_build_errors")
            return

        if kill:
            if self.proc:
                self.proc.kill()
                self.proc = None
                self.append_string(None, "[Cancelled]")
            return

        # A build still running is replaced by this one.
        if self.proc:
            self.proc.kill()
            self.proc = None

        self.output_view = self.window.create_output_panel("exec")
        self.output_view.run_command("select_all")
        self.output_view.run_command("left_delete")

        settings = self.output_view.settings()
        settings.set("result_file_regex", file_regex)
        settings.set("result_line_regex", line_regex)
        settings.set("result_base_dir", working_dir)
        settings.set("word_wrap", word_wrap)
        settings.set("line_numbers", False)
        settings.set("gutter", False)
        settings.set("scroll_past_end", False)
        if syntax and syntax != PLAIN_TEXT:
            self.output_view.assign_syntax(syntax)

        self.encoding = encoding
        self.quiet = quiet
        self._decoder = codecs.getincrementaldecoder(encoding)(errors="replace")

        variables = self.window.extract_variables()
        env = sublime.expand_variables(dict(env or {}), variables)
        working_dir = sublime.expand_variables(working_dir, variables) if working_dir else ""
        if working_dir and not os.path.isdir(working_dir):
            self.append_string(None, "[Error: the working directory %s does not exist]\n"
                               % working_dir)
            working_dir = ""

        self.start_time = time.time()
        try:
            self.proc = AsyncProcess(cmd, shell_cmd, env, self, path=kwargs.get("path", ""),
                                     shell=kwargs.get("shell", False), cwd=working_dir or None,
                                     start=False)
            # Read only now: output that came before self.proc was set would
            # look like an old run's and be dropped.
            self.proc.start()
        except Exception as exc:  # the command could not even start
            self.proc = None
            self.append_string(None, "[Error: %s]\n" % exc)
            self.append_string(None, "[cmd: %s]\n[dir: %s]" % (cmd or shell_cmd, working_dir))
            sublime.status_message("Build failed to start")
            if not self.quiet:
                self.window.run_command("show_panel", {"panel": "output.exec"})
            return

        if not self.quiet:
            self.window.run_command("show_panel", {"panel": "output.exec"})
        sublime.status_message("Building")

    def is_enabled(self, kill=False, **kwargs):
        if kill:
            return bool(self.proc) and self.proc.poll()  # running
        return True

    # -- ProcessListener --------------------------------------------------

    def on_data(self, proc, data):
        try:
            text = self._decoder.decode(data)
        except Exception:
            text = "[Decode error - output not %s]\n" % self.encoding
            proc = None
        text = text.replace("\r\n", "\n").replace("\r", "\n")
        if text:
            sublime.set_timeout(lambda: self.append_string(proc, text), 0)

    def on_finished(self, proc):
        sublime.set_timeout(lambda: self.finish(proc), 0)

    # -- output ------------------------------------------------------------

    def append_string(self, proc, text):
        """Adds ``text`` to the panel, unless ``proc`` is an old run."""
        if proc is not None and proc is not self.proc:
            return
        if self.output_view is None:
            return
        self.output_view.run_command("append", {"characters": text, "force": True,
                                                "scroll_to_end": True})

    def finish(self, proc):
        if proc is not self.proc:
            return
        elapsed = time.time() - proc.start_time
        code = proc.exit_code()
        if code == 0 or code is None:
            self.append_string(proc, "\n[Finished in %.1fs]" % elapsed)
        else:
            self.append_string(proc, "\n[Finished in %.1fs with exit code %d]\n" % (elapsed, code))
            self.append_string(proc, "[cmd: %s]\n[dir: %s]" % (proc.command, proc.cwd))
        if not proc.killed:
            sublime.status_message("Build finished" if code in (0, None) else "Build failed")
        self.proc = None
