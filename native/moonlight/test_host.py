"""Loopback-only Sunshine HTTP and mutual TLS tests with disposable identities."""

import argparse
import ctypes
import hashlib
import os
import ssl
import subprocess
import tempfile
import threading
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from test_decoder import records


class Blob(ctypes.Structure):
    _fields_ = [("size", ctypes.c_uint32), ("data", ctypes.c_void_p)]


def dpapi(data):
    source = ctypes.create_string_buffer(data)
    original = Blob(len(data), ctypes.addressof(source))
    protected = Blob()
    if not ctypes.windll.crypt32.CryptProtectData(
        ctypes.byref(original), None, None, None, None, 1, ctypes.byref(protected)
    ):
        raise ctypes.WinError()
    try:
        return ctypes.string_at(protected.data, protected.size)
    finally:
        ctypes.windll.kernel32.LocalFree(ctypes.c_void_p(protected.data))


def certificate(directory, name):
    key, cert = directory / (name + ".key"), directory / (name + ".crt")
    config = directory / "openssl.cnf"
    config.write_text("[req]\ndistinguished_name = dn\n[dn]\n", encoding="ascii")
    subprocess.run(
        ["openssl", "req", "-config", config, "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-subj", "/CN=" + name, "-keyout", key, "-out", cert],
        capture_output=True, check=True, timeout=15,
    )
    return cert, key


@contextmanager
def serve(handler, tls=None):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        if tls:
            server.socket = tls.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            thread.join()


def stream(helper, directory, port, pairing):
    with subprocess.Popen(
        [helper, "stream", "127.0.0.1", str(port), "1920", "1080", "60", "20000",
         "h264", "software", pairing], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, env={**os.environ, "LOCALAPPDATA": str(directory)},
    ) as process:
        try:
            process.wait(timeout=15)
        finally:
            if process.poll() is None:
                process.kill()
        return list(records(process.stdout.read()))


def check(helper, directory):
    server_cert, server_key = certificate(directory, "Sunshine-test")
    client_cert, client_key = certificate(directory, "MacBridge-test")
    other_cert, _ = certificate(directory, "Different-host")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(server_cert, server_key)
    context.load_verify_locations(cafile=str(client_cert))
    context.verify_mode = ssl.CERT_REQUIRED
    requests = []
    launch_checked = False

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            nonlocal launch_checked
            url = urlsplit(self.path)
            tls = isinstance(self.connection, ssl.SSLSocket)
            requests.append((tls, url.path))
            if url.path == "/serverinfo":
                body = (f"<appversion>7.1.431.-1</appversion><HttpsPort>{https}</HttpsPort>"
                        "<PairStatus>1</PairStatus><currentgame>0</currentgame>"
                        "<ServerCodecModeSupport>257</ServerCodecModeSupport>")
            elif url.path == "/applist" and tls:
                body = "<App><AppTitle>Desktop</AppTitle><ID>123</ID></App>"
            elif url.path == "/launch" and tls:
                query = parse_qs(url.query)
                launch_checked = (query.get("mode") == ["1920x1080x60"] and
                                  query.get("appid") == ["123"] and
                                  len(query.get("rikey", [""])[0]) == 32)
                body = ""
            elif url.path == "/pair" and not tls and "phrase=getservercert" in url.query:
                body = f"<paired>1</paired><plaincert>{server_cert.read_bytes().hex()}</plaincert>"
            elif url.path in ("/pair", "/unpair") and not tls:
                body = "<paired>0</paired>"
            else:
                self.send_error(404)
                return
            status = 503 if url.path == "/launch" else 200
            response = f'<root status_code="{status}">{body}</root>'.encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(response)))
            self.end_headers()
            self.wfile.write(response)

    with serve(Handler, context) as https, serve(Handler) as http:
        identity = directory / "macbridge" / "moonlight"
        messages = stream(helper, directory, http, "pair")
        assert [kind for kind, _ in messages] == [b"H", b"P", b"A"], [
            (kind, body if kind in (b"E", b"A") else b"") for kind, body in messages
        ]
        assert len(messages[1][1]) == 4 and messages[1][1].isdigit()
        assert not identity.exists()
        assert (False, "/unpair") in requests
        print("Rejected pairing sent cleanup and left no saved identity")
        identity.mkdir(parents=True)
        path = identity / (hashlib.sha256(f"127.0.0.1:{http}".encode()).hexdigest() + ".dpapi")
        for pin in (other_cert, server_cert):
            path.write_bytes(dpapi(b"\0".join(p.read_bytes() for p in (client_cert, client_key, pin))))
            requests.clear()
            messages = stream(helper, directory, http, "paired-only")
            if pin == other_cert:
                assert messages[-1][0] == b"A" and not any(tls for tls, _ in requests)
                print("Changed host certificate blocked before any authenticated request")
            else:
                assert messages[-1][0] == b"E" and b"503" in messages[-1][1], messages[-1]
                assert requests == [(False, "/serverinfo"), (True, "/serverinfo"),
                                    (True, "/applist"), (True, "/launch")]
                assert launch_checked
                print("Pinned mutual TLS, Desktop discovery and launch parameters verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("helper", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        check(args.helper.resolve(), Path(temp))
