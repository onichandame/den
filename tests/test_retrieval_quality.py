"""Offline scoring checks. No den executable or SciFact download required."""

import json
import math
import unittest

import retrieval_quality as qa


class QualityTests(unittest.TestCase):
    def test_context_can_improve_ndcg_but_is_not_a_hit(self):
        row = qa.metrics([1, 0, 2], [2, 1], {})
        self.assertAlmostEqual(row["nDCG@10"], (1 + 3 / 2) / (3 + 1 / math.log2(3)))
        self.assertEqual(row["MRR@10"], 1 / 3)
        self.assertEqual(row["Hit@1"], 0)
        self.assertEqual(qa.metrics([1], [2, 1], {})["Hit@5"], 0)

    def test_hit_and_recall_differ(self):
        row = qa.public_scores({"q": {"a": None}}, {"q": {"a": 2, "b": 2}})["q"]
        self.assertEqual(row["Hit@5"], 1)
        self.assertEqual(row["Recall@10"], 0.5)
        self.assertLess(row["nDCG@10"], 1)
        self.assertEqual(qa.metrics([0] * 10 + [2], [2], {})["MRR@10"], 0)

    def test_wrong_excerpt_and_repeated_alternatives(self):
        docs = {p: (p, 0, 100) for p in ("a", "b", "c")}
        items = [[("a", 5, 12), ("b", 8, 12)], [("c", 6, 10)]]
        hits = {"q": {"c": (6, 9), "b": (0, 12), "a": (5, 12)}}
        row = qa.project_scores(hits, docs, {"q": (items, [], False)})["q"]
        self.assertEqual(row["Coverage@5"], 0.5)
        self.assertEqual(row["MRR@10"], 0.5)

    def test_paired_changes_are_visible_even_with_equal_means(self):
        hit = qa.metrics([2], [2], {})
        miss = qa.metrics([], [2], {})
        delta = qa.compare({"a": hit, "b": miss}, {"a": miss, "b": hit}, ["a", "b"])
        self.assertEqual(delta["delta"]["Hit@5"], 0)
        self.assertEqual(delta["lost_hit5"], ["b"])
        self.assertEqual(delta["gained_hit5"], ["a"])

    def test_frozen_project_runs(self):
        docs, _, chunks, source, queries, labels = qa.project()
        self.assertEqual((len(docs), len(chunks), len(queries)), (8, 119, 25))
        full = {name: (name, 0, len(text)) for name, text in docs.items()}
        for tier, corpus, candidates, hit_count in [
            ("chunks", chunks, source, 20), ("files", docs, full, 19)
        ]:
            reference = json.loads((qa.FIXTURES / f"retrieval_{tier}_v0.3.2.json").read_text())
            for k, v in qa.project_identity().items():
                self.assertEqual(reference[k], v)
            rows = qa.decode_run(tier, reference["rankings"], corpus)
            self.assertEqual(rows.keys(), queries.keys())
            self.assertEqual(qa.encode_run(tier, rows), reference["rankings"])
            scores = qa.project_scores(rows, candidates, labels)
            self.assertEqual(sum(s["Hit@5"] for s in scores.values()), hit_count)


if __name__ == "__main__":
    unittest.main()
