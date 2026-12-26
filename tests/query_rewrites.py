"""Compare caller-written queries on a disposable copy of den's saved documents."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

import retrieval_quality as qa

FIXTURE = qa.FIXTURES / "query_rewrites.json"
MODES = ("original", "english", "title", "expanded")
FLAGS = ["--json", "-n", "5", "--max-passages", "1"]


def documents(root):
    names = subprocess.check_output([
        "git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
        "--", ":(attr:den-knowledge)",
    ], cwd=root)
    corpus = {}
    for raw in names.rstrip(b"\0").split(b"\0"):
        name = os.fsdecode(raw)
        path = root / name
        if path.is_symlink():
            raise ValueError(f"rewrite fixture expects regular documents: {name}")
        if path.is_file():  # A staged path can be absent from the worktree.
            corpus[name] = path.read_bytes()
    return corpus


def resolve(corpus, reference):
    """Find the one labeled source span even after edits move it to new lines."""
    name, quote = reference.split(":", 1)
    pattern = rb"\s+".join(map(re.escape, quote.encode().split()))
    matches = list(re.finditer(pattern, corpus.get(name, b""))) if pattern else []
    if len(matches) != 1:
        raise ValueError(f"expected one match, got {len(matches)} for {reference}")
    return (name, *matches[0].span())


def score(corpus, items, hits):
    passages = []
    covered = set()
    first = None
    alternatives = list(items.values())
    for rank, (name, (start, end)) in enumerate(hits.items(), 1):
        _, found = qa.grade((name, start, end), alternatives, [])
        facts = [fact for i, fact in enumerate(items) if i in found]
        if facts and first is None:
            first = rank
        covered.update(facts)
        data = corpus[name]
        lines = [data.count(b"\n", 0, pos) + 1 for pos in (start, end - 1)]
        passages.append(dict(path=name, lines=lines, bytes=[start, end], facts=facts))
    return dict(first=first, passages=passages, missing=sorted(items.keys() - covered))


def compare(results, mode):
    rows = [r[mode] for r in results.values()]
    # Simulate a caller that recognizes incomplete evidence perfectly.
    retry = {k: r for k, r in results.items() if r["original"]["missing"]}
    recovered = [k for k, r in retry.items()
                 if set(r["original"]["missing"]).isdisjoint(r[mode]["missing"])]
    lost = [k for k, r in results.items() if k not in retry and r[mode]["missing"]]
    return dict(first=sum(r["first"] == 1 for r in rows),
                hit=sum(r["first"] is not None for r in rows),
                complete=sum(not r["missing"] for r in rows),
                recovered_by_retry=recovered, lost_if_replaced=lost)


def evaluate(den):
    corpus = documents(qa.ROOT)
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    queries, labels = {}, {}
    for case in cases:
        key = case["id"]
        if key in labels or not case["evidence"] or not all(case["evidence"].values()):
            raise ValueError(f"duplicate id or missing evidence for {key}")
        labels[key] = {fact: [resolve(corpus, ref) for ref in refs]
                       for fact, refs in case["evidence"].items()}
        for mode in MODES:
            queries[key, mode] = (case["english"] + " " + case["terms"]
                                  if mode == "expanded" else case[mode])

    hits, meta = qa.search(den, corpus, queries, (qa.ROOT / ".gitattributes").read_bytes(), FLAGS)
    results = {}
    for key, items in labels.items():
        results[key] = {
            mode: dict(query=queries[key, mode], **score(corpus, items, hits[key, mode]))
            for mode in MODES
        }

    print(f"{len(results)} intents, {len(corpus)} files")
    summary = {}
    for mode in MODES:
        counts = compare(results, mode)
        print(f"{mode:10} Hit@1 {counts['first']:2}  Hit@5 {counts['hit']:2}  "
              f"Complete@5 {counts['complete']:2}")
        summary[mode] = counts

    for key, row in results.items():
        if any(r["missing"] for r in row.values()):
            print(key, " ".join(f"{m}={','.join(r['missing']) or 'ok'}" for m, r in row.items()))
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=qa.ROOT, text=True).strip()
    return dict(head=head, bundle=qa.identity(den), fixture=qa.digest(FIXTURE), search=meta,
                documents={p: hashlib.sha256(data).hexdigest() for p, data in corpus.items()},
                summary=summary, results=results)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("den", type=Path)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    report = evaluate(args.den.resolve())
    if args.report:
        args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
