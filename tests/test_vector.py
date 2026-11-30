from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.util import find_spec
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase, skipUnless

from evernook import Event, EvidenceRef, Ledger
from evernook.memory import Draft, Memory
from evernook.providers import ModelRouter, Provider
from evernook.service import Application
from evernook.vector import VectorSearch


class Embeddings(BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass

    def do_POST(self):
        items = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["input"]
        def vector(text):
            return [1, 0, 0] if "notebook" in text or "笔记本" in text else [0, 1, 0]
        encoded = json.dumps({"data": [{"index": i, "embedding": vector(t)} for i, t in enumerate(items)]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


@skipUnless(find_spec("usearch"), "install the ann extra")
class VectorTests(TestCase):
    def test_rebuilt_ann_is_used_and_rechecks_revocation(self):
        with TemporaryDirectory() as temp, ThreadingHTTPServer(("127.0.0.1", 0), Embeddings) as provider:
            thread = Thread(target=provider.serve_forever, daemon=True)
            thread.start()
            try:
                ledger = Ledger.create(Path(temp) / "memory")
                capture = ledger.pair("a", {"capture", "recall"})
                confirmer = ledger.pair("owner", {"confirm"})
                text = "笔记本"
                key = ledger.capture(capture, Event("s", "x", "user", text))
                memory = Memory(ledger)
                item = memory.propose(Draft("experience", "notes", text, (EvidenceRef(key, 0, len(text), text),)))
                consent = ledger.capture(capture, Event("s", "y", "user", "确认", proposal=item, approve=True))
                memory.decide(confirmer, item, consent)
                router = ModelRouter({"embedding": {"local": Provider(f"http://127.0.0.1:{provider.server_address[1]}/v1", "test")}})
                self.assertEqual(VectorSearch(ledger, router).rebuild(), 1)
                app = Application(Ledger(ledger.root), router)
                result = app.context(capture, "notebook")
                self.assertEqual(result["retrieval"], "hybrid")
                self.assertEqual(result["memories"][0]["id"], item)
                ledger.hide(key)
                self.assertEqual(app.context(capture, "notebook")["memories"], [])
                replacement = ledger.capture(capture, Event("s", "z", "user", "paper notebook"))
                another = memory.propose(Draft("experience", "new", "notebook",
                                              (EvidenceRef(replacement, 6, 14, "notebook"),)))
                second_consent = ledger.capture(capture, Event("s", "y2", "user", "确认第二条", proposal=another, approve=True))
                memory.decide(confirmer, another, second_consent)
                self.assertEqual(app.vectors.rebuild(), 1)
                self.assertEqual(len(list(ledger.root.glob("ann-*.usearch"))), 1)
                ledger.hide(replacement, purge=True)
                self.assertEqual(list(ledger.root.glob("ann-*.usearch")), [])
                self.assertEqual(app.context(capture, "notebook")["retrieval"], "lexical")
            finally:
                provider.shutdown()
                thread.join(5)
