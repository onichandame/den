//! Prepare the fixed CPU model on the build host. No model downloader,
//! protobuf reader or quantization tooling is linked into the executable.
#[path = "src/models/manifest.rs"]
mod manifest;
use manifest::*;
use prost::Message;
use sha2::{Digest, Sha256};
use std::{env, fs, path::Path, process::Command};

const SOURCE_SHA256: &str = "96d8cc6199e96357b21b2fb12f6d7ffd2d4abc7b182fe94b5468fbd6dc819af7";

// Only decode fields used by this exact, digest-checked ONNX export.
#[derive(Message)]
struct Model {
    #[prost(message, required, tag = "7")]
    graph: Graph,
}
#[derive(Message)]
struct Graph {
    #[prost(message, repeated, tag = "1")]
    nodes: Vec<Node>,
    #[prost(message, repeated, tag = "5")]
    initializers: Vec<Tensor>,
}
#[derive(Message)]
struct Node {
    #[prost(string, repeated, tag = "2")]
    outputs: Vec<String>,
    #[prost(message, repeated, tag = "5")]
    attributes: Vec<Attribute>,
}
#[derive(Message)]
struct Attribute {
    #[prost(message, optional, tag = "5")]
    tensor: Option<Tensor>,
}
#[derive(Message)]
struct Tensor {
    #[prost(string, tag = "8")]
    name: String,
    #[prost(bytes = "vec", tag = "9")]
    data: Vec<u8>,
}

fn verify(bytes: &[u8], expected: &str, name: &str) {
    assert_eq!(
        format!("{:x}", Sha256::digest(bytes)),
        expected,
        "SHA-256 mismatch for {name}"
    );
}

fn source(out: &Path, file: &str, expected: &str) -> Vec<u8> {
    let name = file.rsplit('/').next().unwrap();
    let local = Path::new("target/den-model").join(name);
    let cached = out.join(name);
    let path = if local.exists() { &local } else { &cached };
    if !path.exists() {
        let url = format!("https://huggingface.co/{BEKKO}/resolve/{DEFAULT_REVISION}/{file}");
        let partial = out.join(format!("{name}.part"));
        let status = Command::new("curl")
            .args([
                "-q",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--retry",
                "3",
                "--proto",
                "=https",
                "--connect-timeout",
                "30",
                "--max-time",
                "600",
                "--output",
            ])
            .arg(&partial)
            .arg(&url)
            .status();
        assert!(
            status.is_ok_and(|s| s.success()),
            "cannot fetch {url} with curl. For an offline build place the verified file at {}",
            local.display()
        );
        let data = fs::read(&partial).unwrap();
        verify(&data, expected, file);
        fs::rename(partial, path).unwrap();
    }
    println!("cargo:rerun-if-changed={}", path.display());
    let data = fs::read(path).unwrap();
    verify(&data, expected, file);
    data
}

// Match scripts/bekko_quantize.py --block 32, including ties-to-even
// rounding and the original row scale. Low nibble comes first.
fn weights(graph: Graph) -> Vec<u8> {
    let tensor = |name: &str| {
        graph
            .initializers
            .iter()
            .find(|t| t.name == name)
            .unwrap()
            .data
            .as_slice()
    };
    let table = tensor("embeddings.tok_embeddings.weight");
    let scales = tensor("static_small_embeddings.rowwise_scale");
    assert_eq!(table.len(), 256_000 * 384);
    assert_eq!(scales.len(), 256_000 * 4);
    let mut packed = Vec::with_capacity(WEIGHTS_BYTES);
    let mut steps = Vec::with_capacity(table.len() / 8);
    for (row, scale) in table
        .as_chunks::<384>()
        .0
        .iter()
        .zip(scales.as_chunks::<4>().0)
    {
        let scale = f32::from_le_bytes(*scale);
        for group in row.as_chunks::<32>().0 {
            let peak = group
                .iter()
                .map(|&x| (x as i8).unsigned_abs())
                .max()
                .unwrap();
            let step = if peak == 0 {
                1.0
            } else {
                f32::from(peak) / 7.0
            };
            let code = |v: u8| (f32::from(v as i8) / step).round_ties_even() as i8 as u8 & 15;
            for pair in group.as_chunks::<2>().0 {
                packed.push(code(pair[0]) | (code(pair[1]) << 4));
            }
            steps.extend_from_slice(&(scale * step).to_le_bytes());
        }
    }
    packed.extend_from_slice(&steps);
    let rope = graph
        .nodes
        .iter()
        .find(|n| n.outputs.first().is_some_and(|s| s == "onnx::Expand_123"))
        .unwrap();
    packed.extend_from_slice(&rope.attributes[0].tensor.as_ref().unwrap().data);
    // Nine normalization vectors, then QKV, output, gated MLP and down
    // projections per layer. Keep this layout in sync with embedding/engine.rs.
    for t in &graph.initializers[1..graph.initializers.len() - 1] {
        packed.extend_from_slice(&t.data);
    }
    assert_eq!(packed.len(), WEIGHTS_BYTES);
    verify(&packed, WEIGHTS_SHA256, "packed Bekko");
    packed
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/models/manifest.rs");
    if env::var_os("CARGO_FEATURE_BEKKO").is_none() {
        return;
    }
    let out = std::path::PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // The debug profile only needs the same decoded bytes. Keep edit/test
    // cycles short by reserving high compression for distribution.
    let level = if env::var("PROFILE").unwrap() == "release" {
        18
    } else {
        3
    };
    let input = source(&out, "onnx/model.onnx", SOURCE_SHA256);
    let graph = Model::decode(input.as_slice()).unwrap().graph;
    drop(input);
    let bytes = weights(graph);
    fs::write(
        out.join("weights.zst"),
        zstd::bulk::compress(&bytes, level).unwrap(),
    )
    .unwrap();
    let tokenizer = source(&out, "tokenizer.json", TOKENIZER_SHA256);
    assert_eq!(tokenizer.len(), TOKENIZER_BYTES);
    fs::write(
        out.join("tokenizer.zst"),
        zstd::bulk::compress(&tokenizer, level).unwrap(),
    )
    .unwrap();
}
