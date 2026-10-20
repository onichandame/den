# Persistent Model Storage

Model version means a full 40-character Hugging Face model repository commit
SHA, not the version of the Rust download library. The initial supported model
is `hotchpotch/bekko-embedding-v1-a8m`. Additional models require an explicit
artifact and encoding contract before use.

## Use

```sh
cargo run -- model fetch --project-dir . --json
cargo run -- model fetch --project-dir . --offline
cargo run -- model list --json
```

With no project pin or explicit revision, fetch resolves the current remote
commit once. After all files are verified, it writes `.den/model.json`:

```json
{
  "model": "hotchpotch/bekko-embedding-v1-a8m",
  "revision": "c721113d59a1d91b447450324f51c4b3332c924a"
}
```

Subsequent fetches reuse this commit. To deliberately change it, pass
`--revision <full-commit-sha>`. There is no implicit update to `main`. Omitting
`--project-dir` prepares assets without writing a project reference. The Bekko
example defaults its project directory to `.`. `--offline` never resolves
`main` and requires a project pin or explicit SHA plus complete installed files.

## Locations And Integrity

On Linux the default root is `$XDG_DATA_HOME/den`, falling back to
`~/.local/share/den`. `--data-dir <path>` overrides the complete root. Other
platforms use their standard application data directory through `dirs`.

Model assets, manifests and locks live below this root's `models/` directory.
The HF client's blob/snapshot layout deduplicates identical blobs across
revisions. Although the library calls its storage API `Cache`, den treats it as
persistent application data: no automatic expiration or cleanup is scheduled.
The project stores logical model references and rebuildable index state only;
it stores no absolute model paths. ONNX Runtime is retained under the same
data root's `runtime/` directory when installed by den. Indexing automatically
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
offline lookup, concurrent preparation, portable references and same-length
file corruption. The ignored live test resolves the actual HF commit and
downloads the small pooling configuration file. On 2026-10-20 a full model
fetch passed remote SHA-256 verification for 164,462,521 bytes of weights and
tokenizer data. Offline ONNX inference then passed against this project's
documents using the recorded commit. These checks establish the download and
retention path, not the still-placeholder search/index backend.

```sh
cargo test --all-targets --features bekko
cargo test --test hf_hub_capabilities -- --ignored --nocapture
```
