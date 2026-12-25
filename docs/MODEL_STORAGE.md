# Persistent Model Storage

Model version means a full 40-character Hugging Face model repository commit
SHA, not the version of the Rust download library. The initial supported model
is `hotchpotch/bekko-embedding-v1-a8m`. Additional models require an explicit
artifact and encoding contract before use.

## Offline releases

Every native package includes a `den-assets-*` directory beside the
executable. Its name includes the source revision prefix, quantization,
weight digest prefix and native runtime package. Keep both together when
copying or extracting den.
Reinstalling the same model and runtime reuses the directory. Updates
download the complete archive, even when only the CLI changed.

On startup den resolves this directory from the executable path and
checks the model, tokenizer and runtime against SHA-256 digests embedded
in the binary. The default model loads directly from there, with no
copy into user data. `--runtime` overrides the library. Missing or damaged
bundled files require reinstalling the complete archive.
`den model list` includes the bundled revision once.

Search and daemon startup never fetch missing assets. A project pin
takes precedence over the default. For another revision, prepare the
user store with `den model fetch --project-dir .` while online. For a
source build without a bundle, `den model fetch` prepares both the default
model and ONNX Runtime. A release with a matching pin verifies its
bundle instead.

The release uses a derived Bekko ONNX model. The
[converter](../scripts/bekko_quantize.py) verifies the upstream bytes,
packs the token table as signed INT4 with a scale per 32 weights, and
replaces its lookup with `GatherBlockQuantized`. The tokenizer and
transformer layers are unchanged. The release tool verifies the resulting
92,210,514-byte model against the SHA-256 in [bundle.rs](../src/models/bundle.rs).
The original HF snapshot stays intact. Standalone source builds and
other project revisions use the original files in the persistent store.

The project pin identifies the upstream commit. The index fingerprint
also includes the SHA-256 of the actual ONNX weights. After stopping the old
worker, the next search re-embeds the worktree if the digest changed or is
absent in the old index. Switching between the source build and a packaged
build can therefore trigger another rebuild. The installer leaves older
asset directories in place so the older binary can still use them.

To stage a native build for an offline machine, use a new output directory
and Python 3.12 on the build host. Install the packaging dependencies first.
The staging step can run offline with a prepared user store. Python and
the source weights are excluded from the release.

```sh
python -m pip install --only-binary=:all: -r scripts/quantization-requirements.txt
cargo build --locked --release --bin den
cargo run --locked --release --example release_bundle -- target/release/den target/package
```

On Windows use `target/release/den.exe`. Copy the entire output directory.
The staging tool includes the [Bekko](https://huggingface.co/hotchpotch/bekko-embedding-v1-a8m)
and [ONNX Runtime](https://github.com/microsoft/onnxruntime/tree/v1.22.0)
licenses and the runtime's third-party notices. When updating pins, verify
the upstream files and update the digests in [bundle.rs](../src/models/bundle.rs).
Keep generated packages and weights outside Git.
See the [model comparison](EMBEDDING_CANDIDATES.md) for retrieval and size tradeoffs.
Use the [release size benchmark](RELEASE_SIZE.md) to compare a new archive
with the published v0.3.2 package for the same platform.

## Use

```sh
cargo run -- model fetch --project-dir . --json
cargo run -- model list --json
```

With no project pin or explicit revision, fetch uses the built-in pinned commit.
After all files are verified, it writes `.den/model.json`:

```json
{
  "model": "hotchpotch/bekko-embedding-v1-a8m",
  "revision": "c721113d59a1d91b447450324f51c4b3332c924a"
}
```

Subsequent fetches reuse this commit. To deliberately change it for development,
pass `--revision <full-commit-sha>`. Omitting `--project-dir` prepares assets
without writing a project reference. The Bekko example defaults its project
directory to `.`.

## User store locations and integrity

On Linux the default root is `$XDG_DATA_HOME/den`, falling back to
`~/.local/share/den`. `--data-dir <path>` overrides this store. Other
platforms use their standard application data directory through `dirs`.

Model assets, manifests and locks live below this root's `models/` directory.
The HF client's blob/snapshot layout deduplicates identical blobs across
revisions. Although the library calls its storage API `Cache`, den treats it as
persistent application data: no automatic expiration or cleanup is scheduled.
The project stores logical model references and rebuildable index state only;
it stores no absolute model paths. ONNX Runtime is retained under the same
data root's `runtime/` directory when installed by den. Without a bundle, the worker
uses the unique runtime found there; `--runtime` remains an explicit override
when several runtimes are installed or when using a development build.

Each model revision has a filesystem lock. Downloads use temporary partial
files and must pass expected length and HF LFS SHA-256 checks before den
publishes the complete manifest and project reference. Existing files are
checked again before use; corruption fails explicitly. Incomplete fetches do
not replace the project pin. A process crash may leave resumable partial files.

## HF Client Validation

The implementation uses the published synchronous `hf-hub` 0.4.3 client.
Dependency pinning is separate from the model commit pin above. Its HTTP
download path supports range resume, blob locking and local snapshot lookup.
Den adds complete-file verification, a revision-level lock and project pins.
The API endpoint is explicit and public downloads use no HF token or HF
environment configuration. Standard transport proxy behavior is retained.

Executable tests cover exact-SHA request paths, resuming a partial download,
concurrent preparation, portable references and same-length file corruption.
The ignored live test resolves the actual HF commit and downloads the small
pooling configuration file. A full model fetch passed remote SHA-256
verification for 164,462,521 bytes of weights and tokenizer data. ONNX
inference then passed against this project's documents using the recorded
commit. These checks establish the download and retention path.

```sh
cargo test --all-targets --features bekko
cargo test --test hf_hub_capabilities -- --ignored --nocapture
```
