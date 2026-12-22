"""The host's ``Default.exec``: ExecCommand, AsyncProcess, ProcessListener."""

import os
import sys
import threading
import time

from tests.support import HostTestCase, sublime, sublime_plugin


class ExecTests(HostTestCase):
    def setUp(self):
        super().setUp()
        self.load()
        import Default.exec as mod
        self.mod = mod
        self.window = sublime.active_window()

    def panel_text(self):
        vid = self.editor.output_panels.get("exec")
        return self.editor.views[vid]["text"] if vid else ""

    def wait_for(self, text, timeout=10):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if text in self.panel_text():
                return
            time.sleep(0.02)
        self.fail("%r never appeared in %r" % (text, self.panel_text()))

    def run_exec(self, **kwargs):
        cmd = self.mod.ExecCommand(self.window)
        cmd.run(**kwargs)
        return cmd

    def test_it_is_a_registered_window_command(self):
        self.assertIn("exec", [c.name() for c in sublime_plugin.window_command_classes])

    def test_runs_a_shell_command_and_shows_its_output(self):
        self.run_exec(shell_cmd="echo hello; echo oops 1>&2", working_dir=self.packages,
                      file_regex="^(.+):(\\d+)", line_regex="x")
        self.wait_for("[Finished in")
        text = self.panel_text()
        self.assertIn("hello", text)
        self.assertIn("oops", text)
        self.assertNotIn("exit code", text)
        panel = self.editor.views[self.editor.output_panels["exec"]]
        self.assertEqual(panel["settings"]["result_file_regex"], "^(.+):(\\d+)")
        self.assertEqual(panel["settings"]["result_line_regex"], "x")
        self.assertEqual(panel["settings"]["result_base_dir"], self.packages)
        self.assertIn(("show_panel", {"panel": "output.exec"}), self.editor.window_commands)

    def test_a_failing_command_reports_its_exit_code(self):
        self.run_exec(shell_cmd="echo bad; exit 3")
        self.wait_for("exit code 3")
        self.assertIn("[cmd: echo bad; exit 3]", self.panel_text())

    def test_cmd_list_runs_without_a_shell_and_uses_the_working_dir(self):
        self.run_exec(cmd=[sys.executable, "-c", "import os; print(os.getcwd())"],
                      working_dir=self.packages)
        self.wait_for("[Finished in")
        self.assertIn(os.path.realpath(self.packages), os.path.realpath(
            self.panel_text().split("\n")[0]))

    def test_env_values_may_use_variables_and_path_is_prepended(self):
        self.run_exec(shell_cmd="echo $A_B:$PATH", env={"A_B": "x${packages}x"},
                      path="/opt/hl-test-bin")
        self.wait_for("[Finished in")
        line = self.panel_text().split("\n")[0]
        self.assertTrue(line.startswith("x"), line)
        self.assertIn(":/opt/hl-test-bin:", line)

    def test_quiet_does_not_show_the_panel(self):
        self.run_exec(shell_cmd="true", quiet=True)
        self.wait_for("[Finished in")
        self.assertNotIn(("show_panel", {"panel": "output.exec"}), self.editor.window_commands)

    def test_kill_stops_a_running_command(self):
        cmd = self.run_exec(shell_cmd="sleep 30")
        self.assertTrue(cmd.is_enabled(kill=True))
        started = time.monotonic()
        cmd.run(kill=True)
        self.assertLess(time.monotonic() - started, 5)
        self.assertIn("[Cancelled]", self.panel_text())
        self.assertFalse(cmd.is_enabled(kill=True))

    def test_a_new_run_replaces_the_output_and_the_old_process(self):
        cmd = self.run_exec(shell_cmd="echo first; sleep 30")
        self.wait_for("first")
        cmd.run(shell_cmd="echo second")
        self.wait_for("[Finished in")
        self.assertNotIn("first", self.panel_text())
        self.assertIn("second", self.panel_text())

    def test_a_process_made_without_start_reports_nothing_until_started(self):
        got = []

        class Listener(object):
            def on_data(self, proc, data):
                got.append(data)

            def on_finished(self, proc):
                got.append(None)

        proc = self.mod.AsyncProcess(None, "echo early", None, Listener(), start=False)
        time.sleep(0.3)
        self.assertEqual(got, [])
        proc.start()
        proc.start()  # a second start is ignored
        deadline = time.monotonic() + 10
        while None not in got and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertIn(b"early", b"".join(d for d in got if d))
        self.assertEqual(got[-1], None)

    def test_a_missing_program_is_reported_in_the_panel(self):
        self.run_exec(cmd=["/nonexistent/program-hl"])
        self.assertIn("[Error:", self.panel_text())

    def test_a_missing_working_dir_is_reported_and_the_command_still_runs(self):
        self.run_exec(shell_cmd="echo ran", working_dir="/nonexistent/dir-hl")
        self.wait_for("ran")
        self.assertIn("does not exist", self.panel_text())

    def test_decoding_follows_the_encoding_argument(self):
        self.run_exec(cmd=[sys.executable, "-c",
                           "import sys; sys.stdout.buffer.write('caf\\xe9'.encode('latin-1'))"],
                      encoding="latin-1")
        self.wait_for("[Finished in")
        self.assertIn("café", self.panel_text())

    def test_a_subclass_can_hook_the_output(self):
        seen = []

        class Mine(self.mod.ExecCommand):
            def on_finished(self, proc):
                seen.append(proc.exit_code())
                super().on_finished(proc)

        cmd = Mine(self.window)
        cmd.run(shell_cmd="exit 2")
        self.wait_for("exit code 2")
        self.assertEqual(seen, [2])

    def test_async_process_needs_a_command_and_reports_to_its_listener(self):
        with self.assertRaises(ValueError):
            self.mod.AsyncProcess(None, None, {}, self.mod.ProcessListener())

        got, done = [], threading.Event()

        class L(self.mod.ProcessListener):
            def on_data(self, proc, data):
                got.append(data)

            def on_finished(self, proc):
                done.set()

        p = self.mod.AsyncProcess(None, "echo hi", {}, L())
        self.assertTrue(done.wait(10))
        self.assertEqual(b"".join(got).strip(), b"hi")
        self.assertEqual(p.exit_code(), 0)
        self.assertFalse(p.poll())
