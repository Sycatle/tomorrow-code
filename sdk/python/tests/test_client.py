"""The client against a fake `/api/v1`: paths, bodies, the bearer token, errors and the stream."""

import json
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

from tmrw_sdk import TmrwClient, TmrwError

SEEN = []


class Fake(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def answer(self):
        length = int(self.headers.get("content-length") or 0)
        body = json.loads(self.rfile.read(length)) if length else None
        SEEN.append((self.command, self.path, body, self.headers.get("authorization")))
        if self.path.startswith("/api/v1/missing"):
            self.send_response(404)
            self.end_headers()
            return
        if self.path.startswith("/api/v1/events"):
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.end_headers()
            self.wfile.write(b'id: 1\ndata: {"type":"a"}\n\nid: 2\ndata: {"type":\ndata: "b"}\n\n')
            return
        payload = json.dumps({"ok": True, "path": self.path}).encode()
        self.send_response(200)
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    do_GET = do_POST = do_PUT = do_DELETE = answer


class ClientTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = HTTPServer(("127.0.0.1", 0), Fake)
        threading.Thread(target=cls.server.serve_forever, daemon=True).start()
        cls.client = TmrwClient(f"http://127.0.0.1:{cls.server.server_port}", token="t0k")

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()

    def test_calls_carry_their_path_body_and_token(self):
        SEEN.clear()
        self.client.session.prompt("a/b", "salut")
        self.client.config.set("model", "opus")
        self.client.find.files("main rs")
        self.assertEqual(SEEN[0], ("POST", "/api/v1/sessions/a%2Fb/prompt", {"text": "salut"}, "Bearer t0k"))
        self.assertEqual(SEEN[1][:3], ("PUT", "/api/v1/config/model", "opus"))
        self.assertEqual(SEEN[2][1], "/api/v1/find/file?query=main+rs")

    def test_an_error_names_its_status_and_path(self):
        with self.assertRaises(TmrwError) as caught:
            self.client.get("/missing")
        self.assertEqual((caught.exception.status, caught.exception.path), (404, "/missing"))

    def test_the_stream_yields_each_event_with_its_id(self):
        events = list(self.client.event.subscribe(since=0))
        self.assertEqual([(e.id, e.data) for e in events], [("1", {"type": "a"}), ("2", {"type": "b"})])


if __name__ == "__main__":
    unittest.main()
