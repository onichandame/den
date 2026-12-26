//! Internal acceptance probe for index vectors and source references.
use anyhow::Result;
use clap::Parser;
use den::{database, embedding::Bekko, source::repository};
use std::path::PathBuf;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    repo: Option<PathBuf>,
    query: String,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = Args::parse();
    let root = repository(args.repo.as_deref())?;
    let model = Bekko::load(512)?;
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
