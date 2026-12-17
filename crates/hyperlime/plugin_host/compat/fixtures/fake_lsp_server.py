"""A tiny Language Server for the compatibility suite's LSP scenario.

Speaks LSP over stdio: answers ``initialize``, and publishes one error
diagnostic over the first three characters of a document whenever it is
opened or changed. Everything else gets a null answer.
"""
import json, sys
def read():
    n = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line: return None
        line = line.strip()
        if not line: break
        k, _, v = line.partition(b":")
        if k.lower() == b"content-length": n = int(v)
    return json.loads(sys.stdin.buffer.read(n))
def send(o):
    b = json.dumps(o).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(b) + b); sys.stdout.buffer.flush()
while True:
    m = read()
    if m is None: break
    meth, mid = m.get("method"), m.get("id")
    if meth == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"capabilities":{"textDocumentSync":1,"hoverProvider":True},"serverInfo":{"name":"fake"}}})
    elif meth in ("textDocument/didOpen","textDocument/didChange"):
        td = m["params"]["textDocument"]
        send({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":td["uri"],"diagnostics":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":3}},"severity":1,"message":"fake error","source":"fake"}]}})
    elif meth == "shutdown":
        send({"jsonrpc":"2.0","id":mid,"result":None})
    elif meth == "exit":
        break
    elif mid is not None:
        send({"jsonrpc":"2.0","id":mid,"result":None})
