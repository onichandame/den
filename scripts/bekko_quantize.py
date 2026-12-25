"""Convert the pinned Bekko token table for offline releases or size benchmarks."""

import argparse
import hashlib
from pathlib import Path

import numpy as np
import onnx
from onnx import TensorProto, helper, numpy_helper

SOURCE_SHA256 = "96d8cc6199e96357b21b2fb12f6d7ffd2d4abc7b182fe94b5468fbd6dc819af7"


def quantize_table(table, scales, block):
    # Each group is contained in one vocabulary row. Work in INT8 units
    # until after rounding, then fold the original row scale into each group.
    rows = numpy_helper.to_array(table).reshape(-1, block)
    low = rows.min(axis=1).astype(np.float32)
    high = rows.max(axis=1).astype(np.float32)
    step = np.maximum(abs(low), abs(high)) / 7
    step[step == 0] = 1
    codes = np.rint(rows / step[:, None]).astype(np.int8).view(np.uint8).ravel()
    # ONNX stores the first signed nibble in the low four bits.
    packed = (codes[::2] & 15) | (codes[1::2] << 4)
    steps = step.reshape(table.dims[0], -1) * numpy_helper.to_array(scales)
    return (
        helper.make_tensor("codes", TensorProto.INT4, table.dims, packed.tobytes(), raw=True),
        numpy_helper.from_array(steps, "scales"),
    )


def pack_int4(model, table, scales, block):
    graph = model.graph
    i = next(i for i, n in enumerate(graph.node) if n.input and n.input[0] == table.name)
    if [n.op_type for n in graph.node[i:i + 4]] != ["Gather", "Cast", "Gather", "Mul"]:
        raise ValueError("unexpected Bekko lookup graph")
    lookup = helper.make_node(
        "GatherBlockQuantized", ["codes", "input_ids", "scales"], [graph.node[i + 3].output[0]],
        domain="com.microsoft", gather_axis=0, quantize_axis=1, block_size=block,
    )
    del graph.node[i:i + 4]
    graph.node.insert(i, lookup)
    weights = quantize_table(table, scales, block)
    graph.initializer.remove(table)
    graph.initializer.remove(scales)
    graph.initializer.extend(weights)
    model.ir_version = 10
    model.opset_import[0].version = 21
    model.opset_import.append(helper.make_opsetid("com.microsoft", 1))


def convert(source, output, block, row_bits):
    with source.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != SOURCE_SHA256:
            raise ValueError("expected the pinned upstream Bekko model.onnx")
    model = onnx.load(source)
    tensors = {t.name: t for t in model.graph.initializer}
    table = tensors["embeddings.tok_embeddings.weight"]
    scales = tensors["static_small_embeddings.rowwise_scale"]
    if row_bits:
        # A compression control. Keep one byte per weight and the same ONNX ops.
        factor = np.float32(127 / ((1 << (row_bits - 1)) - 1))
        table.raw_data = np.rint(numpy_helper.to_array(table) / factor).astype(np.int8).tobytes()
        scales.raw_data = (numpy_helper.to_array(scales) * factor).tobytes()
    else:
        pack_int4(model, table, scales, block)
    onnx.checker.check_model(model)
    with output.open("xb") as stream:
        onnx.save(model, stream)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path, help="new .onnx file outside the installed bundle")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--block", type=int, choices=[32, 64, 128], default=32,
                      help="pack INT4 weights with one scale per block (default 32)")
    mode.add_argument("--row-bits", type=int, choices=[4, 5, 6],
                      help="reduce row precision while retaining INT8 storage")
    args = parser.parse_args()
    convert(args.source, args.output, args.block, args.row_bits)
