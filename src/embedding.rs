//! Fixed, CPU-only Bekko encoder. Only the worker inflates the assets.
pub mod encoding;
mod engine;

use crate::{chunking::Chunker, models::*};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokenizers::Tokenizer;

// Use named statics so codegen cannot inline another copy of either asset.
static WEIGHTS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/weights.zst"));
static TOKENIZER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tokenizer.zst"));

fn inflate(frame: &[u8], size: usize, digest: &str) -> Result<Vec<u8>> {
    let bytes = zstd::bulk::decompress(frame, size).context("decompress embedded asset")?;
    ensure!(
        bytes.len() == size && format!("{:x}", Sha256::digest(&bytes)) == digest,
        "invalid embedded asset, reinstall den"
    );
    Ok(bytes)
}

pub struct Bekko {
    engine: engine::Engine,
    tokenizer: Arc<Tokenizer>,
    max_tokens: usize,
}

pub struct Embedding {
    pub vector: Vec<f32>,
    pub tokens: usize,
    pub truncated: bool,
}

impl Bekko {
    pub fn load(max_tokens: usize) -> Result<Self> {
        ensure!(
            (2..=512).contains(&max_tokens),
            "max_tokens must be 2..=512"
        );
        let mut tokenizer =
            Tokenizer::from_bytes(inflate(TOKENIZER, TOKENIZER_BYTES, TOKENIZER_SHA256)?)
                .map_err(|e| anyhow::anyhow!("load embedded tokenizer: {e}"))?;
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(None)
            .map_err(|e| anyhow::anyhow!("disable tokenizer truncation: {e}"))?;
        let engine = engine::Engine::load(inflate(WEIGHTS, WEIGHTS_BYTES, WEIGHTS_SHA256)?)?;
        Ok(Self {
            engine,
            tokenizer: Arc::new(tokenizer),
            max_tokens,
        })
    }

    pub fn chunker(&self, max_tokens: usize, overlap: usize) -> Result<Chunker> {
        Chunker::from_shared(Arc::clone(&self.tokenizer), max_tokens, overlap)
    }

    pub fn embed(&self, text: &str) -> Result<Embedding> {
        ensure!(!text.trim().is_empty(), "cannot embed empty text");
        let (encoding, truncated) = encoding::encode_input(&self.tokenizer, text, self.max_tokens)?;
        let ids = encoding.get_ids();
        let mask = encoding
            .get_attention_mask()
            .iter()
            .copied()
            .map(i64::from)
            .collect::<Vec<_>>();
        ensure!(
            !ids.is_empty() && ids.len() <= self.max_tokens && mask.iter().all(|&m| m == 1),
            "expected one unpadded sequence"
        );
        let values = self.engine.run(ids)?;
        let vector = encoding::mean_pool_normalize(&values, &mask, 384, 384)?;
        Ok(Embedding {
            vector,
            tokens: ids.len(),
            truncated,
        })
    }
}
