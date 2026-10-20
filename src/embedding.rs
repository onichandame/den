//! Bekko ONNX prototype. Model and runtime files are supplied by the caller.

use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use ort::{session::Session, value::Tensor};
use tokenizers::{Tokenizer, TruncationParams};

pub struct Bekko {
    session: Session,
    tokenizer: Tokenizer,
    dimensions: usize,
}

pub struct Embedding {
    pub vector: Vec<f32>,
    pub tokens: usize,
    pub truncated: bool,
}

impl Bekko {
    /// The process must initialize ORT with an explicit runtime library first.
    pub fn load(
        model: &Path,
        tokenizer: &Path,
        threads: usize,
        max_tokens: usize,
        dimensions: usize,
    ) -> Result<Self> {
        ensure!(threads > 0, "threads must be positive");
        ensure!(
            (2..=8192).contains(&max_tokens),
            "max-tokens must be in 2..=8192"
        );
        ensure!(
            [64, 128, 256, 384].contains(&dimensions),
            "dimensions must be 64, 128, 256, or 384"
        );
        let mut tokenizer = Tokenizer::from_file(tokenizer)
            .map_err(|error| anyhow::anyhow!("load tokenizer: {error}"))?;
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: max_tokens,
                ..Default::default()
            }))
            .map_err(|error| anyhow::anyhow!("configure truncation: {error}"))?;
        let session = Session::builder()?
            .with_intra_threads(threads)?
            .with_inter_threads(1)?
            .commit_from_file(model)
            .with_context(|| format!("load ONNX model {}", model.display()))?;
        ensure!(
            session.inputs.len() == 2
                && session.inputs.iter().all(|input| {
                    ["input_ids", "attention_mask"].contains(&input.name.as_str())
                }),
            "expected input_ids and attention_mask inputs; received {:?}",
            session.inputs
        );
        Ok(Self {
            session,
            tokenizer,
            dimensions,
        })
    }

    pub fn embed(&mut self, text: &str) -> Result<Embedding> {
        ensure!(!text.trim().is_empty(), "cannot embed empty text");
        // Bekko uses raw text for queries and documents, with no E5-style prefix.
        let encoding = self
            .tokenizer
            .encode(text, true)
            .map_err(|error| anyhow::anyhow!("tokenize text: {error}"))?;
        let tokens = encoding.len();
        let ids: Vec<i64> = encoding
            .get_ids()
            .iter()
            .map(|&value| i64::from(value))
            .collect();
        let mask: Vec<i64> = encoding
            .get_attention_mask()
            .iter()
            .map(|&value| i64::from(value))
            .collect();
        let outputs = self.session.run(ort::inputs![
            "input_ids" => Tensor::from_array(([1, tokens], ids))?,
            "attention_mask" => Tensor::from_array(([1, tokens], mask.clone()))?,
        ])?;
        let output = outputs
            .get("last_hidden_state")
            .context("expected last_hidden_state output")?;
        let (shape, values) = output.try_extract_tensor::<f32>()?;
        ensure!(
            shape.as_ref() == [1, tokens as i64, 384],
            "unexpected output shape: {shape:?}"
        );
        let vector = mean_pool_normalize(values, &mask, 384, self.dimensions)?;
        Ok(Embedding {
            vector,
            tokens,
            truncated: !encoding.get_overflowing().is_empty(),
        })
    }
}

fn mean_pool_normalize(
    values: &[f32],
    mask: &[i64],
    hidden: usize,
    dimensions: usize,
) -> Result<Vec<f32>> {
    ensure!(
        dimensions > 0 && dimensions <= hidden,
        "invalid output dimensions"
    );
    ensure!(
        values.len() == mask.len() * hidden,
        "hidden-state size does not match mask"
    );
    let mut pooled = vec![0.0_f32; dimensions];
    let mut count = 0.0_f32;
    for (row, &active) in values.chunks_exact(hidden).zip(mask) {
        ensure!(active == 0 || active == 1, "invalid attention mask");
        if active == 0 {
            continue;
        }
        ensure!(
            row.iter().all(|value| value.is_finite()),
            "non-finite hidden state"
        );
        count += 1.0;
        for (target, &value) in pooled.iter_mut().zip(row) {
            *target += value;
        }
    }
    ensure!(count > 0.0, "attention mask contains no active tokens");
    for value in &mut pooled {
        *value /= count;
    }
    // Matryoshka truncation happens before normalization.
    let norm = pooled
        .iter()
        .map(|value| f64::from(*value).powi(2))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm <= 0.0 {
        bail!("invalid embedding norm");
    }
    for value in &mut pooled {
        *value = (f64::from(*value) / norm) as f32;
    }
    Ok(pooled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_is_excluded_and_result_is_unit_length() {
        let result = mean_pool_normalize(&[3.0, 4.0, 999.0, 999.0], &[1, 0], 2, 2).unwrap();
        assert!((result[0] - 0.6).abs() < 1e-6);
        assert!((result[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn truncated_dimensions_are_renormalized() {
        let result = mean_pool_normalize(&[3.0, 4.0], &[1], 2, 1).unwrap();
        assert_eq!(result, vec![1.0]);
    }

    #[test]
    fn invalid_states_are_rejected() {
        assert!(mean_pool_normalize(&[0.0], &[1], 1, 1).is_err());
        assert!(mean_pool_normalize(&[1.0], &[0], 1, 1).is_err());
        assert!(mean_pool_normalize(&[f32::NAN], &[1], 1, 1).is_err());
        assert!(mean_pool_normalize(&[1.0], &[1, 1], 1, 1).is_err());
    }
}
