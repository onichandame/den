"""Small offline fixtures for release_size.py. Run with python3 tests/test_release_size.py."""

import io
import random
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

from release_size import CHUNK, measure


class ReleaseSizeTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.files = {
            "den": b"cli",
            "den-assets-example/model.onnx": random.Random(17).randbytes(CHUNK * 2),
            "den-assets-example/tokenizer.json": b"text" * CHUNK,
            "den-assets-example/libonnxruntime.so.1": b"runtime",
            "den-assets-example/Bekko-LICENSE.txt": b"notice",
            "extra": b"other",
        }

    def tar(self):
        path = self.root / "den-test-linux-aarch64.tar.gz"
        with tarfile.open(path, "w:gz") as archive:
            for name, data in self.files.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                archive.addfile(entry, io.BytesIO(data))
        return path

    def test_totals_and_compressed_attribution(self):
        windows = self.root / "den-test-windows-x86_64.zip"
        with zipfile.ZipFile(windows, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, data in self.files.items():
                name = "den.exe" if name == "den" else name.replace(
                    "libonnxruntime.so.1", "onnxruntime.dll"
                )
                archive.writestr(name, data)
        for path in (windows, self.tar()):
            with self.subTest(path=path):
                _, row = measure(path)
                self.assertEqual(row["download_bytes"], path.stat().st_size)
                self.assertEqual(sum(row["packed"].values()), row["download_bytes"])
                self.assertEqual(row["unpacked_bytes"], sum(map(len, self.files.values())))
                self.assertEqual(row["unpacked"]["other"], 5)
                self.assertGreater(row["packed"]["model"], CHUNK)
                self.assertLess(row["packed"]["tokenizer"], CHUNK // 10)

    def test_incomplete_bundle_cannot_claim_a_size_saving(self):
        del self.files["den-assets-example/model.onnx"]
        with self.assertRaisesRegex(ValueError, "missing or empty model"):
            measure(self.tar())

    def test_standalone_release_requires_a_nonempty_executable(self):
        self.files = {"den": b"single executable"}
        self.assertEqual(measure(self.tar())[1]["unpacked"], {"cli": 17})
        self.files = {"den": b""}
        with self.assertRaisesRegex(ValueError, "missing or empty cli"):
            measure(self.tar())

    def test_truncated_gzip(self):
        path = self.tar()
        with path.open("r+b") as stream:
            stream.truncate(path.stat().st_size - 4)
        with self.assertRaisesRegex(ValueError, "truncated gzip"):
            measure(path)


if __name__ == "__main__":
    unittest.main()
