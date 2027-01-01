"""Network-free installer tests. Run with python -I -B tests/test_setup.py."""
import hashlib
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

spec = importlib.util.spec_from_file_location("setup_flash", Path(__file__).resolve().parents[1] / "setup/setup_flash.py")
app = importlib.util.module_from_spec(spec)
spec.loader.exec_module(app)


class Response(io.BytesIO):
    def __init__(self, data, status=200, start=0):
        super().__init__(data)
        self.status = status
        self.headers = {"Content-Range": f"bytes {start}-5/6"}

    def open(self, request, timeout):
        self.request = request
        return self


class SetupTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        p = patch.object(app, "BASE", self.root)
        p.start()
        self.addCleanup(p.stop)
        self.dst = self.root / "sample"
        self.part = self.root / "sample.sonatina-part"
        self.item = dict(file="sample", size=6, sha256=hashlib.sha256(b"abcdef").hexdigest())

    def fetch(self, response):
        app.fetch(self.dst, self.item, "https://example.org/sample", response)

    def test_resume(self):
        self.part.write_bytes(b"abc")
        r = Response(b"def", 206, 3)
        self.fetch(r)
        self.assertEqual(r.request.get_header("Range"), "bytes=3-")
        self.assertEqual(self.dst.read_bytes(), b"abcdef")
        self.assertFalse(self.part.exists())

    def test_server_ignores_range(self):
        self.part.write_bytes(b"ab")
        self.fetch(Response(b"abcdef"))
        self.assertTrue(app.valid(self.dst, self.item))

    def test_already_verified_needs_no_network(self):
        self.dst.write_bytes(b"abcdef")
        self.fetch(object())

    def test_existing_user_file_survives(self):
        self.dst.write_bytes(b"abcdeg")
        with self.assertRaises(ValueError):
            self.fetch(object())
        self.assertEqual(self.dst.read_bytes(), b"abcdeg")

    def test_corruption_never_published(self):
        class Damaged:
            def open(self, request, timeout):
                return Response(b"abcdeg")
        with patch.object(app.time, "sleep"), self.assertRaises(OSError):
            self.fetch(Damaged())
        self.assertFalse(self.dst.exists())
        self.assertFalse(self.part.exists())

    def test_range_mismatch(self):
        self.part.write_bytes(b"abc")
        with self.assertRaises(OSError):
            app.receive("https://example.org/sample", self.part, 6, Response(b"xyz", 206, 2))
        self.assertEqual(self.part.read_bytes(), b"abc")

    def test_unsafe_wheel(self):
        with zipfile.ZipFile(self.dst, "w") as z:
            z.writestr("../outside", b"no")
        with self.assertRaises(ValueError):
            app.unpack(self.dst, self.root / "package")
        self.assertFalse((self.root / "outside").exists())

    def test_private_paths_and_http_refused(self):
        with self.assertRaises(ValueError):
            app.trusted_path(self.root.parent / "other")
        with self.assertRaises(ValueError):
            app.fetch(self.dst, self.item, "http://example.org/sample")

    def test_lock(self):
        files = app.LOCK["model"]
        self.assertEqual(sum(f["size"] for f in files), 8592787247)
        self.assertEqual(len({f["file"] for f in files}), 14)
        for f in files + app.LOCK["wheels"] + list(app.LOCK["torch"].values()):
            self.assertRegex(f["sha256"], "^[0-9a-f]{64}$")
            app.trusted_path(self.root / f["file"])
            if "url" in f:
                self.assertTrue(f["url"].startswith("https://"))


if __name__ == "__main__":
    unittest.main()
