# Single-file encoder

The default Rust build embeds [Bekko A8M](https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m)
at revision `c721113d59a1d91b447450324f51c4b3332c924a`. Each release
archive contains only `den` or `den.exe`. Run `den --help` for the
[Bekko license](Bekko-LICENSE.txt). Git and normal OS libraries remain
required. There is no model download or file extraction at first search.

## Preparing a build

Run `cargo build --release --locked`. The [build script](../build.rs)
uses curl over HTTPS for missing inputs, stores them under Cargo's build
output and verifies SHA-256 before parsing. Separate Cargo targets or
profiles can have separate build directories. To share verified inputs
or build offline, place these files in the ignored `target/den-model/`
directory at the repository root first.

| Local file | Pinned upstream file | SHA-256 |
| --- | --- | --- |
| `model.onnx` | [onnx/model.onnx](https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m/resolve/c721113d59a1d91b447450324f51c4b3332c924a/onnx/model.onnx) | `96d8cc6199e96357b21b2fb12f6d7ffd2d4abc7b182fe94b5468fbd6dc819af7` |
| `tokenizer.json` | [tokenizer.json](https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m/resolve/c721113d59a1d91b447450324f51c4b3332c924a/tokenizer.json) | `8bd47075711f75a143d1b78e01a41cc65c1c591b00d3cfeffc23db07adce1392` |

With those inputs and Cargo dependencies available, build using
`cargo build --offline --release --locked`. Cargo's offline switch
alone does not constrain external programs run by build scripts.
A clean removes the target directory, including manually prepared inputs.
To recover from a digest mismatch, replace the affected source with the
verified file. Avoid committing downloaded or generated assets.

The build host reads the exact ONNX export, quantizes the token table in
groups of 32, and packs the scales, rotary frequencies, normalization
vectors and linear projections into a fixed layout. The 92,124,800 bytes
must match the [manifest](../src/models/manifest.rs) before Zstandard
compression. The build also compresses the original tokenizer. Debug
builds use faster compression settings. Both profiles produce the same
decoded assets. The worker verifies their lengths and digests in memory
before inference.

## Runtime encoding

The [worker](../src/worker/server.rs) embeds raw queries and document
chunks with the same [Candle CPU encoder](../src/embedding.rs). It adds
no query or document prefix. The 512-token limit includes special tokens.
Attention-mask mean pooling followed by L2 normalization produces 384
dimensions. The optional ONNX example has its own experimental settings.

## Upgrades

The CLI has no model management commands or runtime path flags. The
worker ignores `.den/model.json`, adjacent `den-assets-*` and old user
stores. They remain available for rollback. A worktree that relied on
another pin now uses the embedded model. Stop active workers before
replacing the executable on Windows.

Search and daemon start negotiate compatibility with any existing worker.
The [daemon](DAEMON.md) gracefully retires a responsive incompatible
worker. An old worker without a working status probe needs an explicit
`den daemon stop`. Rebuilding the index preserves the chunk settings.
The [index fingerprint](../src/index.rs) covers the model revision,
decoded weight and tokenizer digests, encoding contract, splitter and
chunk settings. A change to this fingerprint invalidates old vectors.
Changing compression or the CLI version alone leaves it intact.

## Changing the encoder

Update the source revision and digests, converter, and Candle implementation
together. Confirm the sequence length, prefixes, tokenizer, pooling and output
size. Changing the 384-dimensional output also requires a SQLite migration.
Update the encoding contract and license when needed. Compare full archives
using the [size benchmark](RELEASE_SIZE.md) and run both [retrieval
tracks](RETRIEVAL_QUALITY.md). The [ONNX example](BEKKO_EXPERIMENT.md)
remains available for developer comparisons only.
