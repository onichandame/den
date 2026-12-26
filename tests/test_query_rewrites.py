"""Offline checks for caller-side query comparisons."""

from pathlib import Path
import subprocess
import tempfile
import unittest

import query_rewrites as qr


class RewriteTests(unittest.TestCase):
    def test_snapshot_includes_saved_edits_and_drafts(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            (root / ".gitattributes").write_text("*.md den-knowledge\n")
            (root / ".gitignore").write_text("ignored.md\n")
            for name in ["saved.md", "deleted.md", "draft.md", "ignored.md", "notes.txt"]:
                (root / name).write_bytes(b"old")
            subprocess.run(["git", "add", "saved.md", "deleted.md"], cwd=root, check=True)
            (root / "saved.md").write_bytes(b"new")
            (root / "deleted.md").unlink()
            self.assertEqual(qr.documents(root), {"draft.md": b"old", "saved.md": b"new"})

    def test_reference_requires_one_complete_span_in_the_named_file(self):
        corpus = {"a": "序\none\r\ntwo".encode(), "b": b"one two"}
        ref = qr.resolve(corpus, "a:one two")
        self.assertEqual(ref, ("a", 4, 12))
        row = qr.score(corpus, {"fact": [ref]}, {"b": (0, 7), "a": (4, 11)})
        self.assertIsNone(row["first"])
        self.assertEqual(row["missing"], ["fact"])
        for quote in ["a:zero", "a:o", "c:one"]:
            with self.assertRaises(ValueError):
                qr.resolve(corpus, quote)

    def test_retry_can_complete_partial_evidence_and_replacement_can_lose_it(self):
        corpus = {"a": b"install\nrestart\n", "b": b"install"}
        items = {"setup": [("a", 0, 7), ("b", 0, 7)], "activation": [("a", 8, 15)]}
        partial = qr.score(corpus, items, {"a": (0, 8), "b": (0, 7)})
        self.assertEqual(partial["passages"][0]["lines"], [1, 1])
        self.assertEqual(partial["missing"], ["activation"])
        other = qr.score(corpus, items, {"a": (8, 16)})
        complete = qr.score(corpus, items, {"a": (0, 16)})
        counts = qr.compare({
            "split": {"original": partial, "retry": other},
            "repeat": {"original": partial, "retry": partial},
            "loss": {"original": complete, "retry": other},
        }, "retry")
        self.assertEqual(counts["hit"], 3)
        self.assertEqual(counts["complete"], 0)
        self.assertEqual(counts["recovered_by_retry"], ["split"])
        self.assertEqual(counts["lost_if_replaced"], ["loss"])


if __name__ == "__main__":
    unittest.main()
