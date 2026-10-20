//! Evaluate local or on-demand Bekko assets against den's own documents.

use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};

use anyhow::{ensure, Context, Result};
use clap::Parser;
use den::embedding::Bekko;
use den::models::{select_reference, ModelStore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Parser)]
#[command(
    about = "Evaluate local Bekko ONNX embeddings against repository documents",
    long_about = "A prototype, not the den search backend. Missing model assets download on demand.\nModel versions are pinned in project .den/model.json; weights stay in user data storage."
)]
struct Args {
    /// Path to the ONNX Runtime shared library, not a directory.
    #[arg(long)]
    runtime: PathBuf,
    /// Path to Bekko a8m onnx/model.onnx (author-recommended artifact).
    #[arg(long, requires = "tokenizer")]
    model: Option<PathBuf>,
    /// Path to the tokenizer.json from the same model revision.
    #[arg(long, requires = "model")]
    tokenizer: Option<PathBuf>,
    /// Persistent den data root; defaults to the platform user data directory.
    #[arg(long, conflicts_with = "model")]
    data_dir: Option<PathBuf>,
    /// Project holding the portable model reference.
    #[arg(long, default_value = ".")]
    project_dir: PathBuf,
    /// Exact HF commit; otherwise use project pin, or resolve current main once.
    #[arg(long, conflicts_with = "model")]
    revision: Option<String>,
    /// Never download; requires locally prepared model files.
    #[arg(long)]
    offline: bool,
    /// Markdown document to split at level-two headings; repeat for multiple files.
    #[arg(long, required = true)]
    document: Vec<PathBuf>,
    /// JSON array of query/expected_heading test cases.
    #[arg(long)]
    cases: PathBuf,
    /// CPU intra-op threads; inter-op threads remain fixed at one.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    threads: u16,
    /// Maximum tokens including special tokens; truncation is reported.
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u16).range(2..=8192))]
    max_tokens: u16,
    /// Matryoshka dimensions, truncated before L2 normalization.
    #[arg(long, default_value = "384", value_parser = ["64", "128", "256", "384"])]
    dimensions: String,
    /// Repeated query passes for measuring warm inference latency.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..))]
    iterations: u16,
    /// Emit the full report as JSON.
    #[arg(long)]
    json: bool,
    /// Also save the JSON report to this file (parent directory must exist).
    #[arg(long)]
    report: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Case {
    query: String,
    expected_heading: String,
}

#[derive(Serialize)]
struct Chunk {
    path: PathBuf,
    heading: String,
    line: usize,
    text: String,
}

#[derive(Serialize)]
struct Hit {
    path: PathBuf,
    heading: String,
    line: usize,
    cosine: f32,
}

#[derive(Serialize)]
struct Outcome {
    query: String,
    expected_heading: String,
    rank: Option<usize>,
    top: Vec<Hit>,
}

#[derive(Serialize)]
struct Report {
    model_sha256: String,
    tokenizer_sha256: String,
    asset_bytes: u64,
    runtime_bytes: u64,
    runtime_build: String,
    dimensions: usize,
    threads: u16,
    max_tokens: u16,
    load_ms: f64,
    document_encode_ms: f64,
    first_query_ms: f64,
    repeated_query_mean_ms: f64,
    chunks: usize,
    truncated_inputs: usize,
    top1_correct: usize,
    recall_at_3: f64,
    mrr: f64,
    outcomes: Vec<Outcome>,
}

fn chunks(path: &Path, text: &str) -> Vec<Chunk> {
    let mut result = Vec::new();
    let mut heading = String::from("Preamble");
    let mut start = 1;
    let mut lines = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if let Some(next_heading) = line.strip_prefix("## ") {
            if !lines.is_empty() {
                result.push(Chunk {
                    path: path.to_path_buf(),
                    heading: heading.clone(),
                    line: start,
                    text: lines.join("\n"),
                });
            }
            heading = next_heading.to_owned();
            start = index + 1;
            lines.clear();
        }
        lines.push(line);
    }
    if !lines.is_empty() {
        result.push(Chunk {
            path: path.to_path_buf(),
            heading,
            line: start,
            text: lines.join("\n"),
        });
    }
    result
}

fn run(args: Args) -> Result<()> {
    let cases: Vec<Case> = serde_json::from_str(&fs::read_to_string(&args.cases)?)?;
    ensure!(!cases.is_empty(), "cases must not be empty");
    let mut corpus = Vec::new();
    for path in &args.document {
        corpus.extend(chunks(path, &fs::read_to_string(path)?));
    }
    ensure!(!corpus.is_empty(), "no document chunks");
    for case in &cases {
        ensure!(
            corpus
                .iter()
                .any(|chunk| chunk.heading == case.expected_heading),
            "expected heading absent: {}",
            case.expected_heading
        );
    }
    let (model, tokenizer) = match (&args.model, &args.tokenizer) {
        (Some(model), Some(tokenizer)) => (model.clone(), tokenizer.clone()),
        _ => {
            let store = ModelStore::new(args.data_dir.as_deref())?;
            let reference = select_reference(
                &store,
                Some(&args.project_dir),
                args.revision.as_deref(),
                args.offline,
            )?;
            let files = store.ensure(&reference, args.offline)?;
            files.reference.write(&args.project_dir)?;
            (files.model, files.tokenizer)
        }
    };
    let dimensions = args.dimensions.parse::<usize>()?;
    let asset_bytes = fs::metadata(&model)?.len() + fs::metadata(&tokenizer)?.len();
    let runtime_bytes = fs::metadata(&args.runtime)?.len();
    let start = Instant::now();
    let absolute_runtime = args
        .runtime
        .canonicalize()
        .context("locate runtime shared library")?;
    let runtime = absolute_runtime
        .to_str()
        .context("runtime path is not UTF-8")?;
    ort::init_from(runtime)
        .with_name("den-bekko-probe")
        .commit()?;
    let mut backend = Bekko::load(
        &model,
        &tokenizer,
        usize::from(args.threads),
        usize::from(args.max_tokens),
        dimensions,
    )?;
    let load_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let mut truncated_inputs = 0;
    let mut vectors = Vec::new();
    for chunk in &corpus {
        let result = backend.embed(&chunk.text)?;
        ensure!(result.tokens > 0, "empty tokenization");
        truncated_inputs += usize::from(result.truncated);
        vectors.push(result.vector);
    }
    let document_encode_ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut outcomes = Vec::new();
    let mut first_query_ms = 0.0;
    for case in &cases {
        let start = Instant::now();
        let query = backend.embed(&case.query)?;
        if outcomes.is_empty() {
            first_query_ms = start.elapsed().as_secs_f64() * 1000.0;
        }
        truncated_inputs += usize::from(query.truncated);
        let mut ranked: Vec<_> = vectors
            .iter()
            .enumerate()
            .map(|(i, vector)| {
                (
                    i,
                    vector
                        .iter()
                        .zip(&query.vector)
                        .map(|(a, b)| a * b)
                        .sum::<f32>(),
                )
            })
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let rank = ranked
            .iter()
            .position(|(i, _)| corpus[*i].heading == case.expected_heading)
            .map(|i| i + 1);
        let top = ranked
            .into_iter()
            .take(3)
            .map(|(i, cosine)| Hit {
                path: corpus[i].path.clone(),
                heading: corpus[i].heading.clone(),
                line: corpus[i].line,
                cosine,
            })
            .collect();
        outcomes.push(Outcome {
            query: case.query.clone(),
            expected_heading: case.expected_heading.clone(),
            rank,
            top,
        });
    }
    let start = Instant::now();
    for _ in 0..args.iterations {
        for case in &cases {
            backend.embed(&case.query)?;
        }
    }
    let repeated_query_mean_ms =
        start.elapsed().as_secs_f64() * 1000.0 / (f64::from(args.iterations) * cases.len() as f64);
    let report = Report {
        model_sha256: file_sha256(&model)?,
        tokenizer_sha256: file_sha256(&tokenizer)?,
        asset_bytes,
        runtime_bytes,
        runtime_build: ort::info().to_owned(),
        dimensions,
        threads: args.threads,
        max_tokens: args.max_tokens,
        load_ms,
        document_encode_ms,
        first_query_ms,
        repeated_query_mean_ms,
        chunks: corpus.len(),
        truncated_inputs,
        top1_correct: outcomes
            .iter()
            .filter(|outcome| outcome.rank == Some(1))
            .count(),
        recall_at_3: outcomes
            .iter()
            .filter(|outcome| outcome.rank.is_some_and(|rank| rank <= 3))
            .count() as f64
            / outcomes.len() as f64,
        mrr: outcomes
            .iter()
            .map(|outcome| outcome.rank.map_or(0.0, |rank| 1.0 / rank as f64))
            .sum::<f64>()
            / outcomes.len() as f64,
        outcomes,
    };
    let json = serde_json::to_string_pretty(&report)?;
    if let Some(path) = &args.report {
        fs::write(path, format!("{json}\n"))
            .with_context(|| format!("write report {}", path.display()))?;
    }
    if args.json {
        println!("{json}");
    } else {
        println!(
            "Bekko assets: {} bytes; runtime: {} bytes",
            report.asset_bytes, report.runtime_bytes
        );
        println!(
            "Load: {:.1} ms; document encode: {:.1} ms; repeated query: {:.1} ms",
            report.load_ms, report.document_encode_ms, report.repeated_query_mean_ms
        );
        println!(
            "Top-1: {}/{}; Recall@3: {:.3}; MRR: {:.3}; truncated inputs: {}",
            report.top1_correct,
            report.outcomes.len(),
            report.recall_at_3,
            report.mrr,
            report.truncated_inputs
        );
        for outcome in report.outcomes {
            println!("\n{} -> expected rank {:?}", outcome.query, outcome.rank);
            for hit in outcome.top {
                println!(
                    "  {:.4} {}:{} {}",
                    hit.cosine,
                    hit.path.display(),
                    hit.line,
                    hit.heading
                );
            }
        }
    }
    Ok(())
}

fn file_sha256(path: &Path) -> Result<String> {
    let mut input = fs::File::open(path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut input, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("bekko: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn flags_are_valid() {
        Args::command().debug_assert();
    }

    #[test]
    fn explicit_local_asset_paths_are_required() {
        assert!(Args::try_parse_from([
            "bekko",
            "--document",
            "decisions.md",
            "--cases",
            "cases.json"
        ])
        .is_err());
    }

    #[test]
    fn markdown_chunks_keep_source_lines() {
        let result = chunks(
            &PathBuf::from("decisions.md"),
            "# Test\n\n## First\nText\n\n## Second\nOther\n",
        );
        assert_eq!(result[1].line, 3);
        assert_eq!(result[1].heading, "First");
        assert_eq!(result[2].line, 6);
    }
}
