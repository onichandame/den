"""Evaluate a complete den bundle on pinned project evidence or BEIR SciFact."""

import argparse
import csv
import hashlib
import io
import json
import math
import platform
import re
import sqlite3
import statistics
import subprocess
import tempfile
import zipfile
from collections import defaultdict
from contextlib import closing
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests/fixtures"
REVISION = "b679f1f3996a55479fed086389fec7661498528c"
SCIFACT = "536e14446a0ba56ed1398ab1055f39fe852686ecad24a6306c80c490fa8e0165"
FLAGS = ["--json", "-n", "10", "--max-passages", "1", "--chunk-tokens", "240", "--overlap", "32"]


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def scifact(path):
    if digest(path) != SCIFACT:
        raise ValueError("expected the original BEIR scifact.zip")
    with zipfile.ZipFile(path) as archive:
        def rows(name):
            with archive.open(f"scifact/{name}.jsonl") as stream:
                yield from map(json.loads, stream)

        corpus = {r["_id"] + ".txt": (r["title"] + " " + r["text"]).strip().encode()
                  for r in rows("corpus")}
        labels = defaultdict(dict)
        with archive.open("scifact/qrels/test.tsv") as stream:
            for row in csv.DictReader(io.TextIOWrapper(stream, encoding="utf-8"), delimiter="\t"):
                doc = row["corpus-id"] + ".txt"
                if doc not in corpus or row["score"] != "1":
                    raise ValueError("unexpected SciFact judgment")
                labels[row["query-id"]][doc] = 2
        queries = {r["_id"]: r["text"] for r in rows("queries") if r["_id"] in labels}
    if len(corpus) != 5183 or len(queries) != 300 or queries.keys() != labels.keys():
        raise ValueError("incomplete SciFact test split")
    return corpus, queries, labels


def search(den, corpus, queries, attributes, flags=FLAGS):
    """Use fresh worker state, with no access to previously fetched model files."""
    with tempfile.TemporaryDirectory(prefix="den-qa-") as tmp:
        root = Path(tmp)
        subprocess.run(["git", "init", "-q"], cwd=root, check=True)
        (root / ".gitattributes").write_bytes(attributes)
        for name, data in corpus.items():
            path = root / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_bytes(data)
        # Older archives support --data-dir. Never let a pre-existing store
        # supply their assets when comparing them with single-file builds.
        help_text = subprocess.check_output([den, "search", "--help"], text=True)
        store = ["--data-dir", ".den/empty"] if "--data-dir" in help_text else []
        rankings = {}
        try:
            for key, query in queries.items():
                raw = subprocess.check_output(
                    [den, "search", *flags, *store, "--", query],
                    cwd=root, timeout=600,
                )
                result = json.loads(raw)
                if result["stale_paths"] or result["candidate_limit_reached"] or result["query"] != query:
                    raise ValueError(f"incomplete search for {key}")
                hits = {}
                for hit in result["results"]:
                    name = hit["path"]
                    if name not in corpus or name in hits:
                        raise ValueError(f"invalid result for {key}: {name}")
                    passage, = hit["passages"]
                    start, end = passage["start_byte"], passage["end_byte"]
                    if not 0 <= start < end <= len(corpus[name]) or (
                        corpus[name][start:end] != passage["text"].encode()
                    ):
                        raise ValueError(f"invalid excerpt for {key}: {name}")
                    hits[name] = [start, end]
                rankings[key] = hits
        finally:
            stopped = subprocess.run([den, "daemon", "stop"], cwd=root, capture_output=True, timeout=30)
        stopped.check_returncode()
        with closing(sqlite3.connect(root / ".den/index.sqlite")) as db:
            paths = {r[0] for r in db.execute("SELECT path FROM files")}
            if paths != corpus.keys():
                raise ValueError("indexed corpus differs from fixture")
            config = json.loads(db.execute("SELECT config_json FROM index_config").fetchone()[0])
            chunks = list(db.execute(
                "SELECT f.path,c.start_byte,c.end_byte FROM chunks c JOIN files f ON f.id=c.file_id "
                "ORDER BY f.path,c.start_byte"
            ))
        return rankings, dict(config=config, flags=flags, files=len(paths), chunks=len(chunks),
                              boundaries=hashlib.sha256(json.dumps(chunks).encode()).hexdigest())


def project_identity():
    def fixture_hash(name):
        raw = (FIXTURES / name).read_text(encoding="utf-8")
        return hashlib.sha256(raw.encode()).hexdigest()

    return dict(revision=REVISION, judgments=fixture_hash("retrieval_queries.json"),
                spans=fixture_hash("retrieval_spans.json"))


def project():
    def blob(path):
        return subprocess.check_output(["git", "cat-file", "blob", f"{REVISION}:{path}"], cwd=ROOT)

    bounds = json.loads((FIXTURES / "retrieval_spans.json").read_text())
    corpus = {name: blob(name) for name in bounds}
    chunks, source = {}, {}
    for name, spans in bounds.items():
        for start, end in spans:
            key = f"{len(chunks):03d}.txt"
            chunks[key] = corpus[name][start:end]
            source[key] = (name, start, end)

    def resolve(location):
        name, lines = location.split(":")
        first, last = map(int, lines.split("-"))
        text = corpus[name].splitlines(keepends=True)
        if not 1 <= first <= last <= len(text):
            raise ValueError(f"invalid evidence location: {location}")
        start = sum(map(len, text[:first - 1]))
        end = start + len(b"".join(text[first - 1:last]).rstrip())
        if not any(a <= start < end <= b for a, b in bounds[name]):
            raise ValueError(f"evidence spans a chunk boundary: {location}")
        return name, start, end

    queries, labels = {}, {}
    for case in json.loads((FIXTURES / "retrieval_queries.json").read_text(encoding="utf-8")):
        items = [[resolve(ref) for ref in group] for group in case["evidence"]]
        context = [resolve(ref) for ref in case["context"]]
        for language, text in case["queries"].items():
            key = case["id"] + "/" + language
            if key in queries or not items or not all(items):
                raise ValueError(f"invalid case: {key}")
            queries[key] = text
            labels[key] = items, context, case.get("exact", False)
    return corpus, blob(".gitattributes"), chunks, source, queries, labels


def grade(span, items, context):
    path, start, end = span

    def contains(ref):
        name, a, b = ref
        return name == path and start <= a and b <= end

    covered = {i for i, refs in enumerate(items) if any(map(contains, refs))}
    return (2 if covered else int(any(map(contains, context)))), covered


def metrics(grades, ideal, coverage):
    def dcg(values):
        return sum((2**g - 1) / math.log2(i + 2) for i, g in enumerate(values[:10]))

    rank = next((i for i, g in enumerate(grades[:10], 1) if g == 2), None)
    return {
        "nDCG@10": dcg(grades) / dcg(sorted(ideal, reverse=True)),
        "MRR@10": 1 / rank if rank else 0,
        "Hit@1": int(rank == 1),
        "Hit@5": int(2 in grades[:5]),
        **coverage,
    }


def project_scores(rankings, candidates, labels):
    scores = {}
    for key, hits in rankings.items():
        items, context, _ = labels[key]
        ideal = [grade(span, items, context)[0] for span in candidates.values()]
        covered, grades = set(), []
        for name, (a, b) in hits.items():
            path, start, end = candidates[name]
            if not 0 <= a < b <= end - start:
                raise ValueError(f"out-of-range hit for {key}")
            value, found = grade((path, start + a, start + b), items, context)
            if len(grades) < 5:
                covered.update(found)
            grades.append(value)
        scores[key] = metrics(grades, ideal, {"Coverage@5": len(covered) / len(items)})
    return scores


def public_scores(rankings, labels):
    scores = {}
    for key, hits in rankings.items():
        relevant = labels[key]
        grades = [relevant.get(name, 0) for name in hits]
        scores[key] = metrics(grades, relevant.values(), {
            "Recall@10": grades[:10].count(2) / len(relevant),
        })
    return scores


def bm25(corpus, queries):
    # A local lexical control. FTS5 unicode61 tokenization, no stemming.
    with closing(sqlite3.connect(":memory:")) as db:
        db.execute("CREATE VIRTUAL TABLE docs USING fts5(name UNINDEXED, body)")
        db.executemany("INSERT INTO docs VALUES(?, ?)", ((k, v.decode()) for k, v in corpus.items()))
        rankings = {}
        for key, query in queries.items():
            terms = " OR ".join(f'"{word}"' for word in re.findall(r"[^\W_]+", query))
            rows = db.execute("SELECT name FROM docs WHERE docs MATCH ? ORDER BY rank,name LIMIT 10",
                              (terms,))
            rankings[key] = {name: (0, len(corpus[name])) for name, in rows}
        return rankings


def groups(queries, labels=None):
    yield "all", list(queries)
    if labels:
        for lang in ["en", "zh", "mixed"]:
            yield lang, [k for k in queries if k.endswith("/" + lang)]
        yield "exact", [k for k in queries if labels[k][2]]
        yield "multi", [k for k in queries if len(labels[k][0]) > 1]


def summary(scores, keys):
    return {metric: round(statistics.mean(scores[k][metric] for k in keys), 6)
            for metric in scores[keys[0]]}


def compare(scores, reference, keys):
    if set(scores) != set(reference):
        raise ValueError("query ids differ from reference")
    current = summary(scores, keys)
    base = summary(reference, keys)
    return {
        "queries": len(keys), "scores": current,
        "delta": {m: round(current[m] - base[m], 6) for m in current},
        "lost_hit5": [k for k in keys if reference[k]["Hit@5"] > scores[k]["Hit@5"]],
        "gained_hit5": [k for k in keys if reference[k]["Hit@5"] < scores[k]["Hit@5"]],
        "worse_ndcg": [k for k in keys if scores[k]["nDCG@10"] < reference[k]["nDCG@10"]],
        "better_ndcg": [k for k in keys if scores[k]["nDCG@10"] > reference[k]["nDCG@10"]],
    }


def identity(den):
    assets = [path for path in den.parent.glob("den-assets-*/*")
              if path.is_file() and path.suffix != ".txt"]
    return dict(version=subprocess.check_output([den, "--version"], text=True).strip(),
                system=platform.system(), arch=platform.machine(),
                sha256={str(p.relative_to(den.parent)): digest(p) for p in [den, *sorted(assets)]})


def encode_run(tier, hits):
    # Keep ordered candidate ids, plus source offsets where den chose excerpts.
    if tier == "files":
        return {k: [[name, a, b] for name, (a, b) in row.items()] for k, row in hits.items()}
    return {k: [name.removesuffix(".txt") for name in row] for k, row in hits.items()}


def decode_run(tier, rows, corpus):
    if tier == "files":
        return {k: {name: (a, b) for name, a, b in row} for k, row in rows.items()}
    return {k: {n + ".txt": (0, len(corpus[n + ".txt"])) for n in row} for k, row in rows.items()}


def evaluate(tier, den, corpus, queries, labels, attributes, candidates, lexical):
    reference = json.loads((FIXTURES / f"retrieval_{tier}_v0.3.2.json").read_text())
    flags = FLAGS if tier != "chunks" else FLAGS[:-4] + ["--chunk-tokens", "510", "--overlap", "0"]
    expected = dict(scifact_sha256=SCIFACT) if tier == "scifact" else project_identity()
    if any(reference[k] != value for k, value in expected.items()):
        raise ValueError("corpus or judgments changed, rerun both builds with matching fixtures")
    hits, meta = search(den, corpus, queries, attributes, flags)
    if tier == "chunks" and (meta["chunks"] != len(corpus) or any(
        span != [0, len(corpus[name])] for row in hits.values() for name, span in row.items()
    )):
        raise ValueError("fixed passages were split or changed by the candidate")
    if meta["flags"] != reference["meta"]["flags"]:
        raise ValueError("search settings differ from reference")

    def score(rows):
        if rows.keys() != queries.keys():
            raise ValueError("query set differs from reference")
        if tier == "scifact":
            return public_scores(rows, labels)
        return project_scores(rows, candidates, labels)

    scores = score(hits)
    base = score(decode_run(tier, reference["rankings"], corpus))
    control = score(bm25(corpus, queries)) if lexical and tier != "files" else None
    same = meta["boundaries"] == reference["meta"]["boundaries"]
    print(f"\n{tier}: {len(corpus)} files, {meta['chunks']} chunks, same boundaries: {same}")
    breakdown = {}
    for group, keys in groups(queries, None if tier == "scifact" else labels):
        row = compare(scores, base, keys)
        breakdown[group] = row
        values = "  ".join(f"{m} {v:.4f}" for m, v in row["scores"].items())
        print(f"{group:6} {len(keys):3}  {values}  ΔnDCG {row['delta']['nDCG@10']:+.4f}")
        if control is not None:
            row["bm25"] = summary(control, keys)
            print("  BM25     " + "  ".join(f"{m} {v:.4f}" for m, v in row["bm25"].items()))
    overall = breakdown["all"]
    print("nDCG down / up:", len(overall["worse_ndcg"]), "/", len(overall["better_ndcg"]))
    for event in ("lost_hit5", "gained_hit5"):
        if overall[event]:
            print(event, *overall[event])
    return dict(meta=meta, same_boundaries=same, groups=breakdown,
                per_query=scores, rankings=encode_run(tier, hits))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("den", type=Path, help="path to the unpacked den executable")
    parser.add_argument("--scifact", type=Path, help="run the public track instead, using BEIR scifact.zip")
    parser.add_argument("--bm25", action="store_true", help="add an SQLite FTS5 lexical control")
    parser.add_argument("--report", type=Path, help="write JSON with per-query scores and rankings")
    args = parser.parse_args()
    den = args.den.resolve()
    report = {"bundle": identity(den)}
    if args.scifact:
        corpus, queries, labels = scifact(args.scifact)
        report["scifact_sha256"] = SCIFACT
        report["scifact"] = evaluate("scifact", den, corpus, queries, labels,
                                      b"*.txt den-knowledge\n", None, args.bm25)
    else:
        docs, attrs, chunks, source, queries, labels = project()
        report.update(candidates=list(docs), **project_identity())
        print(f"{len(queries)} queries, {len(set(k.split('/')[0] for k in queries))} intents")
        full = {k: (k, 0, len(data)) for k, data in docs.items()}
        report["chunks"] = evaluate("chunks", den, chunks, queries, labels,
                                    b"*.txt den-knowledge\n", source, args.bm25)
        report["files"] = evaluate("files", den, docs, queries, labels, attrs, full, False)
    if args.report:
        args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
