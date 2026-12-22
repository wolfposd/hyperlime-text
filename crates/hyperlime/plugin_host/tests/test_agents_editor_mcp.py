"""Hyperlime Agents: the MCP server for the editor, through the fake editor.

``handle()`` runs on the test thread while the host's main thread answers the
editor calls, as it does for the HTTP handler threads. HTTP is checked with
``http.client`` (to control the Host header) on a real loopback port.
"""

import http.client
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

import sublime

from tests.support import AGENTS_DIR, HostTestCase, agents

editor_mcp = agents("editor_mcp")

EXPECTED_TOOLS = {"editor_state", "read_buffer", "get_selection", "list_symbols",
                  "open_file", "list_open_files"}
READ_ONLY = {"editor_state", "read_buffer", "get_selection", "list_symbols",
             "list_open_files"}

PY_SYNTAX = {"path": "Packages/Python/Python.sublime-syntax", "name": "Python",
             "scope": "source.python", "hidden": False}


def rpc(method, params=None, msg_id=1):
    message = {"jsonrpc": "2.0", "id": msg_id, "method": method}
    if params is not None:
        message["params"] = params
    return message


class ServerTestCase(HostTestCase):
    """A fake editor window with two files, one unsaved, and an untitled view."""

    def setUp(self):
        super().setUp()
        self.wid = sorted(self.editor.windows)[0]
        self.win = sublime.Window(self.wid)
        self.dirty = set()
        # The fake has no is_dirty; the dispatcher finds the method on the editor.
        self.editor.api_view_is_dirty = (
            lambda view_id: view_id in self.dirty)
        self.editor.windows[self.wid]["folders"] = ["/work/app"]
        self.main = self.file_view("/work/app/main.py", "def f():\n    return 1\n")
        self.editor.views[self.main]["syntax"] = dict(PY_SYNTAX)
        self.editor.views[self.main]["sel"] = [[4, 5]]
        self.dirty.add(self.main)
        self.untitled = self.editor.add_view("scratch", window=self.wid)
        self.editor.windows[self.wid]["active"] = self.main
        self.server = editor_mcp.EditorMcpServer(self.win)

    def tearDown(self):
        self.server.stop()
        editor_mcp.stop_all()
        super().tearDown()

    def file_view(self, path, text):
        vid = self.editor.add_view(text, window=self.wid)
        self.editor.views[vid]["path"] = path
        return vid

    def call(self, name, arguments=None):
        """The ``result`` of a ``tools/call``."""
        reply = self.server.handle(rpc("tools/call", {"name": name,
                                                      "arguments": arguments or {}}))
        self.assertIn("result", reply, reply)
        return reply["result"]

    def text_of(self, result):
        self.assertEqual(result["content"][0]["type"], "text")
        return result["content"][0]["text"]

    def json_of(self, name, arguments=None):
        result = self.call(name, arguments)
        self.assertFalse(result["isError"], self.text_of(result))
        return json.loads(self.text_of(result))


class HandleTests(ServerTestCase):
    def test_initialize_negotiates_the_protocol_version(self):
        for asked, got in [("2025-03-26", "2025-03-26"), ("2024-11-05", "2024-11-05"),
                           ("1999-01-01", "2025-06-18"), (None, "2025-06-18")]:
            params = {"capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}
            if asked is not None:
                params["protocolVersion"] = asked
            reply = self.server.handle(rpc("initialize", params))
            result = reply["result"]
            self.assertEqual(result["protocolVersion"], got)
            self.assertEqual(result["capabilities"], {"tools": {"listChanged": False}})
            self.assertEqual(result["serverInfo"]["name"], "hyperlime")
            self.assertIn("Hyperlime", result["instructions"])

    def test_notifications_get_no_response(self):
        self.assertIsNone(self.server.handle({"jsonrpc": "2.0",
                                              "method": "notifications/initialized"}))
        self.assertIsNone(self.server.handle({"jsonrpc": "2.0",
                                              "method": "notifications/cancelled",
                                              "params": {"requestId": 3}}))

    def test_ping(self):
        self.assertEqual(self.server.handle(rpc("ping"))["result"], {})

    def test_tools_list_shape(self):
        tools = self.server.handle(rpc("tools/list"))["result"]["tools"]
        self.assertEqual({t["name"] for t in tools}, EXPECTED_TOOLS)
        for tool in tools:
            self.assertTrue(tool["description"])
            self.assertEqual(tool["inputSchema"]["type"], "object")
            self.assertNotIn("run", tool)
            self.assertEqual(tool["annotations"]["readOnlyHint"], tool["name"] in READ_ONLY)
        by_name = {t["name"]: t for t in tools}
        self.assertEqual(by_name["read_buffer"]["inputSchema"]["required"], ["path"])
        self.assertEqual(by_name["open_file"]["inputSchema"]["required"], ["path"])

    def test_unknown_method_and_bad_params(self):
        reply = self.server.handle(rpc("resources/list"))
        self.assertEqual(reply["error"]["code"], -32601)
        reply = self.server.handle(rpc("tools/call", [1, 2]))
        self.assertEqual(reply["error"]["code"], -32602)
        reply = self.server.handle(rpc("tools/call", {"name": "no_such_tool"}))
        self.assertEqual(reply["error"]["code"], -32602)
        reply = self.server.handle(rpc("tools/call", {"name": "editor_state",
                                                      "arguments": "x"}))
        self.assertEqual(reply["error"]["code"], -32602)
        reply = self.server.handle(rpc("tools/call", {"arguments": {}}))
        self.assertEqual(reply["error"]["code"], -32602)
        reply = self.server.handle(rpc("tools/call", {"name": "read_buffer",
                                                      "arguments": {"path": "/x", "start_line": "2"}}))
        self.assertEqual(reply["error"]["code"], -32602)

    def test_message_without_jsonrpc_is_invalid(self):
        reply = self.server.handle({"id": 4, "method": "ping"})
        self.assertEqual(reply["error"]["code"], -32600)
        self.assertIsNone(reply["id"])

    def test_batch(self):
        replies = self.server.handle([rpc("ping", msg_id=1),
                                      {"jsonrpc": "2.0", "method": "notifications/initialized"}])
        self.assertEqual(replies, [{"jsonrpc": "2.0", "id": 1, "result": {}}])
        self.assertIsNone(self.server.handle([{"jsonrpc": "2.0",
                                               "method": "notifications/initialized"}]))

    # -- editor_state and selections --------------------------------------

    def test_editor_state(self):
        state = self.json_of("editor_state")
        self.assertEqual(state["folders"], ["/work/app"])
        self.assertEqual(state["active_file"], {"path": "/work/app/main.py", "name": "main.py",
                                                "dirty": True, "syntax": "Python"})
        self.assertEqual(state["selections"], [{"start_line": 1, "start_column": 5,
                                                "end_line": 1, "end_column": 6, "text": "f"}])
        self.assertEqual(state["open_files"], [
            {"path": "/work/app/main.py", "name": "main.py", "dirty": True},
            {"path": None, "name": "untitled 1", "dirty": False}])

    def test_selection_text_is_capped_at_20_kb(self):
        big = self.file_view("/work/app/big.txt", "x" * 30000)
        self.editor.windows[self.wid]["active"] = big
        self.editor.views[big]["sel"] = [[0, 30000]]
        selection = self.json_of("get_selection")["selections"][0]
        self.assertEqual(len(selection["text"].encode("utf-8")), 20 * 1024)
        self.assertTrue(selection["text_truncated"])
        self.assertEqual(selection["end_column"], 30001)

    def test_get_selection_for_untitled_view(self):
        self.editor.windows[self.wid]["active"] = self.untitled
        result = self.json_of("get_selection")
        self.assertIsNone(result["path"])
        self.assertEqual(result["selections"], [{"start_line": 1, "start_column": 1,
                                                 "end_line": 1, "end_column": 1, "text": ""}])

    def test_list_open_files(self):
        self.assertEqual(self.json_of("list_open_files"),
                         {"open_files": self.json_of("editor_state")["open_files"]})

    # -- read_buffer ----------------------------------------------------------

    def test_read_buffer_whole_file_and_ranges(self):
        self.file_view("/work/app/lines.txt", "a\nb\nc\nd\n")
        self.assertEqual(self.text_of(self.call("read_buffer", {"path": "/work/app/lines.txt"})),
                         "a\nb\nc\nd\n")
        self.assertEqual(self.text_of(self.call("read_buffer", {
            "path": "/work/app/lines.txt", "start_line": 2, "end_line": 3})), "b\nc")
        self.assertEqual(self.text_of(self.call("read_buffer", {
            "path": "/work/app/lines.txt", "start_line": 3})), "c\nd\n")
        self.assertEqual(self.text_of(self.call("read_buffer", {
            "path": "/work/app/lines.txt", "start_line": 4, "end_line": 4})), "d")

    def test_read_buffer_sees_unsaved_text(self):
        self.editor.views[self.main]["text"] = "def g():\n    pass\n"
        self.assertEqual(self.text_of(self.call("read_buffer", {
            "path": "/work/app/main.py", "start_line": 1, "end_line": 1})), "def g():")

    def test_read_buffer_errors(self):
        result = self.call("read_buffer", {"path": "relative/main.py"})
        self.assertTrue(result["isError"])
        self.assertIn("absolute", self.text_of(result))
        result = self.call("read_buffer", {"path": "/work/app/not_open.py"})
        self.assertTrue(result["isError"])
        self.assertIn("not open", self.text_of(result))
        self.assertIn("disk", self.text_of(result))
        result = self.call("read_buffer", {"path": "/work/app/main.py", "start_line": 9})
        self.assertTrue(result["isError"])
        result = self.call("read_buffer", {"path": "/work/app/main.py",
                                           "start_line": 2, "end_line": 1})
        self.assertTrue(result["isError"])
        reply = self.server.handle(rpc("tools/call", {"name": "read_buffer",
                                                      "arguments": {"path": "/work/app/main.py",
                                                                    "start_line": 0}}))
        self.assertEqual(reply["error"]["code"], -32602)

    def test_read_buffer_is_capped_at_1_mb(self):
        self.file_view("/work/app/huge.txt", "y" * (1024 * 1024 + 5000))
        text = self.text_of(self.call("read_buffer", {"path": "/work/app/huge.txt"}))
        self.assertIn("truncated at 1 MB", text)
        self.assertLess(len(text.encode("utf-8")), 1024 * 1024 + 200)

    # -- list_symbols ---------------------------------------------------------

    def set_symbols(self, vid, text):
        """Symbols at the offsets of ``text`` (line 1 starts at 0): Greeter on
        line 1, greet on line 5, a reference to print, and an untyped kind."""
        self.editor.views[vid]["text"] = text
        self.editor.views[vid]["symbols"] = {"symbol_regions": [
            {"name": "greet", "region": [text.index("greet"), text.index("greet") + 5],
             "type": 1, "syntax": "Python", "kind": [1, "f", "Function"]},
            {"name": "Greeter", "region": [6, 13], "type": 1, "syntax": "Python",
             "kind": [1, "c", "Class"]},
            {"name": "print", "region": [text.index("print"), text.index("print") + 5],
             "type": 2, "syntax": "Python", "kind": [1, "f", "Function"]},
            {"name": "Unknown", "region": [text.index("return"), text.index("return") + 6],
             "type": 1, "syntax": "Python"},
        ]}

    def test_list_symbols_default_is_the_active_file(self):
        text = "class Greeter:\n  pass\n\n\ndef greet():\n  return print(0)\n"
        self.set_symbols(self.main, text)
        result = self.json_of("list_symbols")
        self.assertEqual(result["path"], "/work/app/main.py")
        self.assertEqual(result["symbols"], [
            {"name": "Greeter", "kind": "Class", "line": 1},
            {"name": "greet", "kind": "Function", "line": 5},
            {"name": "Unknown", "kind": None, "line": 6}])

    def test_list_symbols_of_a_path_and_not_open_file(self):
        other = self.file_view("/work/app/other.py", "x = 1\n")
        self.set_symbols(other, "class Greeter:\n  pass\n\n\ndef greet():\n  return print(0)\n")
        result = self.json_of("list_symbols", {"path": "/work/app/other.py"})
        self.assertEqual(result["path"], "/work/app/other.py")
        self.assertEqual([s["name"] for s in result["symbols"]], ["Greeter", "greet", "Unknown"])
        missing = self.call("list_symbols", {"path": "/work/app/missing.py"})
        self.assertTrue(missing["isError"])
        relative = self.call("list_symbols", {"path": "main.py"})
        self.assertTrue(relative["isError"])

    # -- open_file ------------------------------------------------------------

    def test_open_file_at_a_position(self):
        folder = tempfile.mkdtemp(prefix="hl-mcp-")
        self.addCleanup(shutil.rmtree, folder, True)
        path = os.path.join(folder, "notes.md")
        with open(path, "w") as fh:
            fh.write("# notes\n")
        result = self.json_of("open_file", {"path": path, "line": 3, "column": 4})
        self.assertEqual(result, {"path": path, "line": 3, "column": 4})
        opened = [v for v in self.editor.views.values() if v.get("path") == path + ":3:4"]
        self.assertEqual(len(opened), 1)
        self.json_of("open_file", {"path": path})
        self.assertEqual(len([v for v in self.editor.views.values()
                              if v.get("path") == path]), 1)

    def test_open_file_errors(self):
        self.assertTrue(self.call("open_file", {"path": "rel.py"})["isError"])
        self.assertTrue(self.call("open_file", {"path": "/work/app/absent.py"})["isError"])
        folder = tempfile.mkdtemp(prefix="hl-mcp-")
        self.addCleanup(shutil.rmtree, folder, True)
        path = os.path.join(folder, "a.txt")
        open(path, "w").close()
        reply = self.server.handle(rpc("tools/call", {"name": "open_file",
                                                      "arguments": {"path": path, "line": 0}}))
        self.assertEqual(reply["error"]["code"], -32602)


class HttpTests(ServerTestCase):
    def setUp(self):
        super().setUp()
        self.server.start()
        self.port = int(self.server.url.split(":")[2].split("/")[0])

    def request(self, body=None, token=None, method="POST", path="/mcp", headers=None):
        """(status, headers, body bytes) of one request."""
        heads = {"Host": "127.0.0.1:%d" % self.port}
        if token is None:
            token = self.server.token
        if token:
            heads["Authorization"] = "Bearer " + token
        if body is not None:
            heads["Content-Type"] = "application/json"
            body = json.dumps(body).encode("utf-8") if not isinstance(body, bytes) else body
        heads.update(headers or {})
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.request(method, path, body=body, headers=heads)
            resp = conn.getresponse()
            return resp.status, dict(resp.getheaders()), resp.read()
        finally:
            conn.close()

    def test_url_and_token(self):
        self.assertTrue(self.server.url.startswith("http://127.0.0.1:"))
        self.assertTrue(self.server.url.endswith("/mcp"))
        self.assertGreaterEqual(len(self.server.token), 32)
        self.assertTrue(self.server.running)

    def test_missing_or_wrong_token_is_401(self):
        status, _, _ = self.request(rpc("ping"), token="")
        self.assertEqual(status, 401)
        status, _, _ = self.request(rpc("ping"), token="not-the-token")
        self.assertEqual(status, 401)

    def test_bad_host_or_origin_is_403(self):
        status, _, _ = self.request(rpc("ping"), headers={"Host": "evil.example:%d" % self.port})
        self.assertEqual(status, 403)
        status, _, _ = self.request(rpc("ping"), headers={"Origin": "http://evil.example"})
        self.assertEqual(status, 403)
        status, _, _ = self.request(rpc("ping"), headers={"Origin": "null"})
        self.assertEqual(status, 403)

    def test_loopback_origin_is_accepted(self):
        status, _, body = self.request(rpc("ping"), headers={"Origin": "http://localhost:3000"})
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["result"], {})

    def test_get_is_405(self):
        status, headers, _ = self.request(method="GET")
        self.assertEqual(status, 405)
        self.assertEqual(headers.get("Allow"), "POST")

    def test_notification_is_202_with_no_body(self):
        status, _, body = self.request({"jsonrpc": "2.0", "method": "notifications/initialized"})
        self.assertEqual(status, 202)
        self.assertEqual(body, b"")

    def test_tools_call_round_trip(self):
        status, headers, body = self.request(rpc("tools/call", {"name": "editor_state",
                                                                "arguments": {}}))
        self.assertEqual(status, 200)
        self.assertEqual(headers["Content-Type"], "application/json")
        self.assertNotIn("Mcp-Session-Id", headers)
        reply = json.loads(body)
        self.assertFalse(reply["result"]["isError"])
        state = json.loads(reply["result"]["content"][0]["text"])
        self.assertEqual(state["active_file"]["path"], "/work/app/main.py")

    def test_initialize_over_http(self):
        status, _, body = self.request(rpc("initialize", {"protocolVersion": "2024-11-05"}))
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["result"]["protocolVersion"], "2024-11-05")

    def test_batch_over_http(self):
        status, _, body = self.request([
            rpc("ping", msg_id=1),
            {"jsonrpc": "2.0", "method": "notifications/initialized"}])
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body), [{"jsonrpc": "2.0", "id": 1, "result": {}}])

    def test_parse_error_and_unknown_path(self):
        status, _, body = self.request(b"{not json")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["error"]["code"], -32700)
        status, _, _ = self.request(rpc("ping"), path="/other")
        self.assertEqual(status, 404)

    def test_oversized_body_is_413(self):
        status, _, _ = self.request(b"{}", headers={"Content-Length": str(4 * 1024 * 1024 + 1)})
        self.assertEqual(status, 413)

    def test_stop_then_start_again(self):
        self.server.stop()
        self.assertFalse(self.server.running)
        self.assertIsNone(self.server.url)
        self.server.start()
        self.assertTrue(self.server.running)
        self.port = int(self.server.url.split(":")[2].split("/")[0])
        self.assertEqual(self.request(rpc("ping"))[0], 200)


class BridgeTests(ServerTestCase):
    def setUp(self):
        super().setUp()
        self.server.start()

    def run_bridge(self, lines, token=None, timeout=30):
        env = dict(os.environ)
        env.pop("HYPERLIME_MCP_TOKEN", None)
        if token is not None:
            env["HYPERLIME_MCP_TOKEN"] = token
        data = "".join(json.dumps(m) + "\n" for m in lines).encode("utf-8")
        proc = subprocess.run([sys.executable, editor_mcp.bridge_path(), self.server.url],
                              input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              env=env, timeout=timeout)
        replies = [json.loads(line) for line in proc.stdout.decode("utf-8").splitlines()]
        return proc.returncode, replies, proc.stderr.decode("utf-8")

    def test_initialize_and_tools_list(self):
        code, replies, _ = self.run_bridge([
            rpc("initialize", {"protocolVersion": "2025-06-18"}, msg_id=1),
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            rpc("tools/list", msg_id=2)], token=self.server.token)
        self.assertEqual(code, 0)
        by_id = {r["id"]: r for r in replies}
        self.assertEqual(sorted(by_id), [1, 2])
        self.assertEqual(by_id[1]["result"]["serverInfo"]["name"], "hyperlime")
        names = {t["name"] for t in by_id[2]["result"]["tools"]}
        self.assertEqual(names, EXPECTED_TOOLS)

    def test_tool_call_runs_on_the_editor_main_thread(self):
        code, replies, _ = self.run_bridge([
            rpc("tools/call", {"name": "list_open_files", "arguments": {}}, msg_id=5)],
            token=self.server.token)
        self.assertEqual(code, 0)
        text = replies[0]["result"]["content"][0]["text"]
        self.assertIn("/work/app/main.py", text)

    def test_wrong_token_gives_a_json_rpc_error_for_requests(self):
        code, replies, err = self.run_bridge([rpc("ping", msg_id=7)], token="wrong")
        self.assertEqual(code, 0)
        self.assertEqual(replies[0]["id"], 7)
        self.assertEqual(replies[0]["error"]["code"], -32603)
        self.assertIn("401", replies[0]["error"]["message"])
        self.assertIn("401", err)

    def test_missing_token_or_url_is_a_usage_error(self):
        code, replies, err = self.run_bridge([], token=None)
        self.assertEqual(code, 2)
        self.assertIn("HYPERLIME_MCP_TOKEN", err)


class AcpWiringTests(ServerTestCase):
    def tearDown(self):
        editor_mcp.stop_all()
        super().tearDown()

    def test_http_capable_agent_gets_the_url_and_bearer_header(self):
        servers = editor_mcp.acp_mcp_servers(
            self.win, {"mcpCapabilities": {"http": True, "sse": False}})
        server = editor_mcp.servers_for(self.win)
        self.assertEqual(servers, [{
            "type": "http", "name": "hyperlime", "url": server.url,
            "headers": [{"name": "Authorization", "value": "Bearer " + server.token}]}])
        self.assertTrue(server.url.endswith("/mcp"))

    def test_other_agents_get_the_stdio_bridge(self):
        for caps in ({}, None, {"mcpCapabilities": {"http": False}}, {"loadSession": True}):
            servers = editor_mcp.acp_mcp_servers(self.win, caps)
            server = editor_mcp.servers_for(self.win)
            self.assertEqual(len(servers), 1)
            entry = servers[0]
            self.assertEqual(entry["name"], "hyperlime")
            self.assertNotIn("type", entry)
            self.assertEqual(entry["command"], sys.executable)
            self.assertEqual(entry["args"], [editor_mcp.bridge_path(), server.url])
            self.assertEqual(entry["env"], [{"name": "HYPERLIME_MCP_TOKEN",
                                             "value": server.token}])

    def test_bridge_is_a_file_of_the_package(self):
        path = editor_mcp.bridge_path()
        self.assertEqual(os.path.basename(path), "mcp_bridge.py")
        self.assertEqual(os.path.dirname(path), AGENTS_DIR)
        self.assertTrue(os.path.isfile(path))

    def test_servers_are_shared_per_window_until_stopped(self):
        first = editor_mcp.servers_for(self.win)
        self.assertIs(editor_mcp.servers_for(self.win), first)
        self.assertTrue(first.running)
        editor_mcp.plugin_unloaded()
        self.assertFalse(first.running)
        second = editor_mcp.servers_for(self.win)
        self.assertIsNot(second, first)
        self.assertTrue(second.running)


if __name__ == "__main__":
    unittest.main()
