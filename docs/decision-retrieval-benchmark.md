# Project-local retrieval benchmark

Originally proposed on 2026-10-20.

The [v0.3.2 quality baseline](RETRIEVAL_QUALITY.md) implements the fixed
passage, product and public SciFact evaluations with a BM25 control.
Hybrid retrieval remains a future comparison.

## Caller-side query rewrites

Use the [skill's retry guidance](../skills/den/SKILL.md#retry-only-the-missing-part)
when searching. To isolate the effect of wording, run the same hand-written
queries against a disposable copy of the current worktree's selected documents.
This exercise is separate from the pinned release comparison.

```sh
cargo build --locked --release
python3 -B tests/test_query_rewrites.py
python3 -B tests/query_rewrites.py target/release/den --report target/rewrite-evaluation.json
```

The [runner](../tests/query_rewrites.py) tests each intent with its original
Chinese question, an English question, an English heading and the English
question plus project terms. Each call requests five files and one complete
passage per file. The report includes the exact queries, ranked paths, line
and byte ranges, matched facts, missing facts and corpus and binary hashes.
Compare runs only after checking which inputs changed.

In the [fixture](../tests/fixtures/query_rewrites.json), each named fact is
required. Any listed source excerpt can support that fact. Each reference
uses `path:quote` and must resolve uniquely, allowing whitespace changes.
Review stale references and newly surfaced alternatives before comparing
strategies. Keep questions and labels outside the indexed corpus.

- Hit@1 and Hit@5 count questions with at least one supported fact.
- Complete@5 counts questions with every required fact across the five
  returned passages. Opening a file later cannot improve these scores.
- `recovered_by_retry` lists questions completed by combining the original
  and one variant, up to ten passages. `lost_if_replaced` lists complete
  originals that the variant alone would leave incomplete.

The combined score assumes perfect detection of missing facts. These cases
were used to develop the rewrites. Test actual retry decisions separately
in [fresh agent sessions](CODEX.md#evaluating-skill-discovery).

## Context

Den needs to retrieve useful evidence from its own existing documents,
including Chinese questions about English documents. Public embedding
leaderboards are useful for shortlisting models but do not establish quality
on den's corpus. Compilation, successful inference, and embedding-vector
similarity are also insufficient to prove retrieval quality.

The [embedded Bekko encoder](MODEL_STORAGE.md) uses Candle. Keep the
benchmark independent of the model and runtime so the same evidence
can be evaluated across builds.

## Decision

Maintain a small, project-local retrieval benchmark based on available real
questions and the source passages needed to answer them. Grow it as genuine
questions and observed failures accumulate.

There is no required question count. Do not force the set to reach 40 intents,
80 queries, a language quota, or any other arbitrary size. Start with however
many valid questions are available. Report that count and the covered cases;
do not imply broad validation from a small set.

Use den's own documents as the first corpus. Ordinary Markdown without
frontmatter must participate. Benchmark annotations are separate evaluation
data, not required metadata on source documents and not an indexing filter.

## Questions and expected evidence

Prefer questions from actual user and agent work. Candidate questions already
supported by den's decisions include:

- Which version does search read after a staged document is edited again?
- What happens when a refresh fails during search?
- Does indexing an existing document require frontmatter?
- Can den configuration come from environment variables?
- Who decides whether a document is obsolete or contradictory?
- Why does den not provide an open or read command?

These are starting examples, not a fixed test count or a complete dataset.
Any future generated questions must be checked for relevance and answerability.
Do not pad the set with reworded questions that merely repeat source wording.

For each query, record its text, language, independent intent, and expected
source evidence. Evidence references should identify the source path and
passage or line span at the evaluated corpus revision. Allow multiple valid
passages and multiple required evidence items when appropriate.

Chinese and English versions of the same question share one intent. Do not
count translations or paraphrases as independent evidence that a model
generalizes.

Keep query text and answer annotations outside the indexed candidate corpus.
Do not index an answer key or a report containing the evaluation queries as
if it were source evidence. Record the explicit candidate file list used in
each run so this exclusion is inspectable.

## Relevance judgments

Pool the top results from all compared retrieval methods, deduplicate the
query-passage pairs, and judge them using the same rubric:

- 0: irrelevant or misleading for this question;
- 1: useful context, but does not directly supply the required evidence;
- 2: directly supplies required evidence.

An agent may assist with labeling; the user or reviewing agent checks ambiguous
cases. Reuse judgments for unchanged query-passage pairs. A new model may
surface valid evidence that the original labels missed: review that evidence
and rerun all compared methods against the expanded shared labels.

Judging retrieval relevance does not authorize den to mark source documents
obsolete, resolve contradictions, or delete documents. Document lifecycle
decisions remain with the user or agent.

## Comparison protocol

Run two separate comparisons:

1. Embedding comparison: keep corpus, chunk boundaries, queries, vector-search
   method, and result count fixed; vary only the embedding configuration.
   Initially use exact vector search to avoid approximate-index error.
2. Product comparison: compare a lexical baseline, embedding-only retrieval,
   and hybrid retrieval to determine what semantic search adds to den.

Each embedding configuration must use its own correct tokenizer, query/document
formatting, pooling, normalization, and dimensions. Do not impose another
model's prefixes on Bekko. Record those settings with the result.

Use the full eligible project corpus as the candidate set, not just a correct
passage plus a few easy distractors. Deduplicate repeated passages when
reporting evidence coverage so overlapping chunks do not inflate success.

Where queries exist, report same-language, cross-language, mixed-language, and
exact-constraint behavior separately. Missing coverage is reported as missing,
not addressed by manufacturing a quota of questions.

## Quality measurements

- Hit@5: fraction of queries with at least one grade-2 result in the first five.
- MRR@10: reciprocal rank of the first grade-2 result, or zero if absent in the
  first ten, averaged over queries.
- nDCG@10: ranking quality using the shared graded judgments; record the gain
  convention, for example `2^grade - 1`.
- Evidence coverage: for questions requiring several evidence items, fraction
  of required items retrieved within the declared result limit.

Hit@K is not Recall@K. Do not call a single successful hit full recall when
other required evidence was missed. Report the query count, independent intent
count, candidate corpus size, and important individual failures alongside
aggregate scores.

Use paired per-query comparisons. If uncertainty estimates are added, group
translations and paraphrases by intent rather than treating them as independent
samples. Small datasets support diagnostic findings, not strong claims about
tiny score differences.

Once enough independent questions exist, keep some untouched while choosing
models or retrieval settings. Before then, describe results as exploratory and
do not claim an independent holdout exists.

## Local deployment measurements

Measure on the same target machine and record the hardware and software setup:

- actual distribution bytes, including model, tokenizer, runtime, and CLI;
- cold-process time to first result;
- warm-query latency;
- incremental encoding latency for a small document edit;
- peak resident memory;
- token limits and truncation on long Chinese and mixed-language passages.

Separate model loading, tokenization, inference, and retrieval timing where
practical. Report how many runs contributed to timing statistics. Do not
silently mix cold and warm measurements.

Quantized models must rerun retrieval evaluation. High vector cosine agreement
with an unquantized model does not establish equivalent retrieval rankings.
Output-dimension reduction likewise requires reevaluation.

## Reproducibility and regression use

Keep benchmark questions, evidence judgments, and configuration versioned in
Git alongside the [runner](../tests/retrieval_quality.py). Record the source revision,
candidate paths, chunking rules, model revision/artifact identity, runtime
version, CLI settings, and relevance-judgment version for each run.

Verify path selection, draft discovery, search and preservation of staged
blobs with the [worker tests](DAEMON.md#verification). An embedding probe
alone cannot exercise these Git behaviors.

Use the benchmark for repeatable regression checks when the retrieval
pipeline changes. A full model benchmark is optional on ordinary commits.

## Reference implementations and reading

- Sentence Transformers retrieval evaluators:
  https://www.sbert.net/docs/package_reference/sentence_transformer/evaluation.html
- Qdrant project-local retrieval relevance evaluation:
  https://qdrant.tech/documentation/search-evaluation/retrieval-relevance/
- Chroma representative generative benchmarking:
  https://www.trychroma.com/research/generative-benchmarking
- MIRACL multilingual retrieval benchmark:
  https://arxiv.org/abs/2210.09984

These references inform the approach. They do not supply den-specific quality
guarantees or mandatory sample counts.
