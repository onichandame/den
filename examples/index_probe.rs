//! Internal acceptance probe for index vectors and source references.
use anyhow::{Context, Result};
use clap::Parser;
use den::{
    database,
    embedding::Bekko,
    models::{ModelRef, ModelStore},
    source::repository,
};
use std::path::PathBuf;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    repo: Option<PathBuf>,
    #[arg(long)]
    runtime: PathBuf,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    query: String,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = Args::parse();
    let root = repository(args.repo.as_deref())?;
    let reference = ModelRef::read(&root)?.context("project model pin missing")?;
    let files = ModelStore::new(args.data_dir.as_deref())?.ensure(&reference, true)?;
    let runtime = args.runtime.canonicalize()?;
    ort::init_from(runtime.to_str().context("runtime path must be UTF-8")?).commit()?;
    let mut model = Bekko::load(&files.model, &files.tokenizer, 1, 512, 384)?;
    let embedding = model.embed(&args.query)?;
    let pool = database::open(&root.join(".den/index.sqlite")).await?;
    for candidate in database::nearest(&pool, &embedding.vector, 5).await? {
        match database::read_candidate(&root, &candidate) {
            Ok(text) => println!(
                "{}:{}:{} distance={:.4}\n{}\n",
                candidate.path,
                candidate.start_line,
                candidate.start_column,
                candidate.distance,
                text
            ),
            Err(error) => eprintln!("Stale {}: {error:#}", candidate.path),
        }
    }
    pool.close().await;
    Ok(())
}
