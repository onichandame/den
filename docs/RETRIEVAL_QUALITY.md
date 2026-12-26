# Retrieval quality baseline for v0.3.2

Run this alongside the [release size benchmark](RELEASE_SIZE.md) when
changing weights, inference, tokenization or packaging. Compare each
track to the same track on the reference build. Scores measure retrieval
of labeled evidence. They do not measure generated answer accuracy.

## Reproduce

Use Python 3.11+, Git and a complete native release directory. The
[runner](../tests/retrieval_quality.py) creates disposable Git repositories
and calls the unpacked executable with a fresh worktree and, for legacy builds, an empty data directory. It never
adds a query or answer key to those repositories. The project track reads
the pinned Git objects and needs the v0.3.2 commit in local history.

```sh
mkdir -p target/quality
den_path=target/size-v0.3.2/native/den
python3 -B tests/test_retrieval_quality.py
python3 tests/retrieval_quality.py "$den_path" --bm25 --report target/quality/project.json
```

For the public track, download the original
[BEIR SciFact ZIP](https://github.com/beir-cellar/beir#beir-datasets)
once. The script checks the ZIP SHA-256 and reads it in place.
The downloaded corpus and generated reports stay under ignored `target/`.

```sh
curl -fL https://public.ukp.informatik.tu-darmstadt.de/thakur/BEIR/datasets/scifact.zip -o target/quality/scifact.zip
python3 tests/retrieval_quality.py "$den_path" --scifact target/quality/scifact.zip --bm25 --report target/quality/public.json
```

Use the same two commands with a candidate executable and distinct report
paths. Each report includes artifact digests, pipeline settings, ranked
results, per-query metrics, deltas, and IDs of lost and gained top-five
hits. Inspect individual changes even when averages are stable. A changed
chunk boundary hash on the product tracks means that ranking differences
may also reflect segmentation. Keep the same query set, judgments and
source bytes for each pair. For new evidence labels, review results pooled
across all systems and rescore all reference and candidate runs together.

## Measurements

The reference is the [published Linux ARM64 release](https://github.com/onichandame/den/releases/tag/v0.3.2)
on an Apple M1 running Linux. Two offline runs produced identical ordered
candidate IDs for every query and identical project excerpt offsets.
The primary metric follows [MTEB retrieval](https://arxiv.org/pdf/2210.07316),
with a separate number for each track.

| Track | Queries | nDCG@10 | MRR@10 | Hit@1 | Hit@5 | Recall@10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| SciFact, den | 300 | 0.7058 | 0.6732 | 179/300 | 229/300 | 0.8362 |
| SciFact, SQLite BM25 | 300 | 0.6683 | 0.6348 | 163/300 | 227/300 | 0.7956 |
| Project fixed passages, den | 25 | 0.5307 | 0.6213 | 13/25 | 20/25 | — |
| Project fixed passages, SQLite BM25 | 25 | 0.3630 | 0.4707 | 11/25 | 12/25 | — |
| Project files with returned evidence, den | 25 | 0.5274 | 0.5933 | 13/25 | 19/25 | — |

The optional lexical control uses SQLite FTS5 BM25 with its default
unicode61 tokenizer, no stemming, OR across query words and filename
tie-breaking. It searches the same SciFact documents or fixed project
passages. It has no translation or Chinese segmentation. This is a
local control, with different preprocessing from published BM25 runs.

### Public document retrieval

Use the [BEIR](https://arxiv.org/abs/2104.08663) SciFact test split
with all 5,183 English documents, 300 judged queries and the original
binary relevance judgments. Each document is one text file containing
its title, a space and the abstract, trimmed at the ends. den indexed
9,546 chunks. Document order is the CLI's file order. The evaluator
scores against document IDs. The
[frozen top ten](../tests/fixtures/retrieval_scifact_v0.3.2.json) contain
IDs only. Independent scoring of both runs with
[NIST trec_eval v9.0.8](https://github.com/usnistgov/trec_eval/tree/v9.0.8)
on the top ten matched nDCG, reciprocal rank and recall to four decimal
places. These are den system results on one dataset, not overall BEIR
or MTEB model scores.

### Project evidence retrieval

The [judgment set](../tests/fixtures/retrieval_queries.json) has 25
queries across 20 intents, including paired translations. The corpus
comes from `b679f1f3996a55479fed086389fec7661498528c`. Use all eight
selected documents listed in the [span fixture](../tests/fixtures/retrieval_spans.json).
The evaluation design document is excluded because it contains example
queries. Historical instructions about staged indexing remain distractors.

- [Fixed passages](../tests/fixtures/retrieval_chunks_v0.3.2.json) isolate
  embedding retrieval. The 119 half-open byte ranges come from v0.3.2
  SQLite chunks joined to files, ordered by path and start byte. Each
  original chunk is a separate numbered text file, starting at 000.
  Use a 510-token budget and zero overlap to avoid splitting again.
  The harness checks chunk count and returned spans.
- [File results](../tests/fixtures/retrieval_files_v0.3.2.json) measure
  the production path on the original Markdown and Git attributes.
  Both this and SciFact use 240 tokens and 32 overlap. All den runs
  request `--json -n 10 --max-passages 1`. At most eight project files
  can rank. Getting the right filename with an unrelated excerpt earns
  no credit. The ideal grade for a file uses its best labeled evidence.

Following the passage-level approach in [MIRACL](https://arxiv.org/abs/2210.09984),
inspect language slices as well as aggregates. The local Chinese queries
target English evidence. No MIRACL dataset score is claimed.

| Slice | Queries | Passage nDCG@10 | Passage Hit@5 | File nDCG@10 | File Hit@5 |
| --- | ---: | ---: | ---: | ---: | ---: |
| English | 10 | 0.5426 | 7/10 | 0.6003 | 9/10 |
| Chinese | 9 | 0.5386 | 9/9 | 0.4622 | 7/9 |
| Mixed | 6 | 0.4989 | 4/6 | 0.5036 | 3/6 |
| Exact constraints | 6 | 0.4405 | 4/6 | 0.5040 | 4/6 |
| Multiple evidence items | 3 | 0.4090 | 2/3 | 0.4588 | 2/3 |

The last two slices overlap the language rows. The queries `offline/en`,
`checksum/mixed` and `preview/mixed` miss the top five on both tracks.
For `memory/zh`, the table about tokenizer sharing ranks fourth among
passages. The file result instead shows a different performance experiment
from the same document. Review these cases before attributing a miss to
model compression.

## Scoring and limitations

- nDCG@10 uses gain `2^grade - 1`, discount `1/log2(rank + 1)` and
  the ideal ordering of the labeled candidates. Grade 2 is direct
  evidence, 1 is useful context and 0 is unjudged or irrelevant.
  SciFact uses only direct and zero grades, equivalent after normalization
  to binary gain.
- Hit@k and MRR@10 require direct evidence. A miss has reciprocal rank
  zero. SciFact Recall@10 divides retrieved positives by all positives
  for that query. Results are arithmetic means over queries.
- Project evidence references are inclusive source lines. A result must
  contain the full labeled text. Inner lists give alternative citations
  for the same item. Coverage@5 counts each required item at most once,
  even across overlapping results. It was 0.8000 on passages and 0.7600
  on files. For the three multi-item questions it was 0.6667 on each.
- These local labels were prepared and reviewed by the agent using the
  pinned sources and retrieved candidates. They are exploratory and may
  miss valid alternatives. Translations share intent IDs. The sample is
  small, has no independent holdout and does not cover Chinese source
  documents. Do not infer general multilingual parity or impose a
  release threshold from these numbers.
