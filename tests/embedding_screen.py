"""Screen local ONNX candidates on den's fixed passages without a CLI adapter."""

import argparse
from pathlib import Path

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer

import retrieval_quality as quality

LIMITS = {
    "bekko": 8192, "static": 32768, "bge-zh": 512, "minilm-en": 256,
    "minilm-multi": 128, "e5": 512, "granite": 32768,
}


def screen(kind, model, tokenizer):
    tok = Tokenizer.from_file(str(tokenizer))
    tok.no_padding()
    tok.no_truncation()
    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    session = ort.InferenceSession(str(model), sess_options=options, providers=["CPUExecutionProvider"])
    truncated = 0

    def encode(text, query=False):
        nonlocal truncated
        if kind == "e5":
            text = ("query: " if query else "passage: ") + text
        if kind == "bge-zh" and query:
            text = "为这个句子生成表示以用于检索相关文章：" + text
        ids = tok.encode(text, add_special_tokens=kind != "static").ids
        if len(ids) > LIMITS[kind]:
            limit = LIMITS[kind]
            ids = ids[:limit] if kind == "static" else ids[:limit - 1] + ids[-1:]
            truncated += 1
        tokens = np.array([ids], dtype=np.int64)
        inputs = {
            "input_ids": tokens, "attention_mask": np.ones_like(tokens),
            "token_type_ids": np.zeros_like(tokens),
        }
        # Single unpadded inputs. Bekko Static pools inside its graph.
        feed = {i.name: inputs[i.name] for i in session.get_inputs()}
        state = session.run(None, feed)[0][0]
        if kind == "static":
            vector = state
        elif kind in ("bge-zh", "granite"):
            vector = state[0]
        else:
            vector = state.mean(axis=0)
        norm = np.linalg.norm(vector)
        if vector.ndim != 1 or not np.isfinite(norm) or norm == 0:
            raise ValueError(f"invalid embedding from {model}")
        return vector / norm

    _, _, chunks, source, queries, labels = quality.project()
    names = list(chunks)
    docs = np.stack([encode(text.decode()) for text in chunks.values()])
    rankings = {}
    for key, query in queries.items():
        order = np.argsort(-(docs @ encode(query, query=True)), kind="stable")[:10]
        rankings[key] = {names[i]: (0, len(chunks[names[i]])) for i in order}
    scores = quality.project_scores(rankings, source, labels)
    print(f"{model}  dimensions={docs.shape[1]}  truncated={truncated}")
    for group, keys in quality.groups(queries, labels):
        ndcg = quality.summary(scores, keys)["nDCG@10"]
        hits = sum(scores[key]["Hit@5"] for key in keys)
        print(f"{group:6}  nDCG@10 {ndcg:.4f}  Hit@5 {hits}/{len(keys)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=LIMITS)
    parser.add_argument("model", type=Path)
    parser.add_argument("tokenizer", type=Path)
    args = parser.parse_args()
    screen(args.kind, args.model, args.tokenizer)
