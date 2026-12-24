//! One CPU session for Bekko inference. Each call owns its input and output tensors.

use std::{
    path::Path,
    ptr::{self, NonNull},
    sync::Arc,
};

use anyhow::{bail, ensure, Context, Result};
use ort::{
    session::Session,
    value::{DynValue, Tensor},
    AsPointer,
};
use tokenizers::{Encoding, PostProcessor, Tokenizer, TruncationDirection};

use crate::chunking::Chunker;

pub struct Bekko {
    session: Session,
    tokenizer: Arc<Tokenizer>,
    max_tokens: usize,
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
            .with_truncation(None)
            .map_err(|error| anyhow::anyhow!("disable tokenizer truncation: {error}"))?;
        // Only the default CPU provider is supported for concurrent runs.
        let session = Session::builder()?
            .with_no_environment_execution_providers()?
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
            tokenizer: Arc::new(tokenizer),
            max_tokens,
            dimensions,
        })
    }

    /// Splitting must count every token, even beyond the inference limit.
    pub fn chunker(&self, max_tokens: usize, overlap: usize) -> Result<Chunker> {
        Chunker::from_shared(Arc::clone(&self.tokenizer), max_tokens, overlap)
    }

    // ort 2.0.0-rc.10 requires &mut Session for its high-level API.
    // Use synchronous OrtApi::Run directly so CPU workers can share one session.
    // https://onnxruntime.ai/docs/reference/high-level-design.html#key-design-decisions
    fn run_cpu(&self, ids: &Tensor<i64>, mask: &Tensor<i64>) -> Result<DynValue> {
        let names = [c"input_ids".as_ptr(), c"attention_mask".as_ptr()];
        let inputs = [ids.ptr(), mask.ptr()];
        let outputs = [c"last_hidden_state".as_ptr()];
        let mut output = ptr::null_mut();
        // SAFETY: The opaque session and both tensors live through this call.
        // CPU Run supports concurrent callers. Names, tensors and output slots
        // are independent per invocation. No mutable Rust session alias is made.
        unsafe {
            let status = (ort::api().Run)(
                self.session.ptr().cast_mut(),
                ptr::null(),
                names.as_ptr(),
                inputs.as_ptr(),
                inputs.len(),
                outputs.as_ptr(),
                outputs.len(),
                &mut output,
            );
            ort::error::status_to_result(status)?;
            let output = NonNull::new(output).context("missing last_hidden_state")?;
            // The result owns this OrtValue and retains the originating session.
            Ok(DynValue::from_ptr(output, Some(self.session.inner())))
        }
    }

    pub fn embed(&self, text: &str) -> Result<Embedding> {
        ensure!(!text.trim().is_empty(), "cannot embed empty text");
        // Bekko uses raw text for queries and documents, with no E5-style prefix.
        let (encoding, truncated) = encode_input(&self.tokenizer, text, self.max_tokens)?;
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
        let ids = Tensor::from_array(([1, tokens], ids))?;
        let attention = Tensor::from_array(([1, tokens], mask.clone()))?;
        let output = self.run_cpu(&ids, &attention)?;
        let (shape, values) = output.try_extract_tensor::<f32>()?;
        ensure!(
            shape.as_ref() == [1, tokens as i64, 384],
            "unexpected output shape: {shape:?}"
        );
        let vector = mean_pool_normalize(values, &mask, 384, self.dimensions)?;
        Ok(Embedding {
            vector,
            tokens,
            truncated,
        })
    }
}

// Keep truncation local to each inference call. The shared tokenizer must
// remain untruncated for chunk sizing. Reserve the template's special tokens
// before cutting the input so the final token is preserved.
fn encode_input(tokenizer: &Tokenizer, text: &str, max_tokens: usize) -> Result<(Encoding, bool)> {
    let special = tokenizer
        .get_post_processor()
        .map_or(0, |p| p.added_tokens(false));
    let budget = max_tokens
        .checked_sub(special)
        .context("token limit below special token count")?;
    let mut input = tokenizer
        .encode_fast(text, false)
        .map_err(|error| anyhow::anyhow!("tokenize text: {error}"))?;
    let truncated = input.len() > budget;
    if truncated {
        input.truncate(budget, 0, TruncationDirection::Right);
        drop(input.take_overflowing());
    }
    let encoding = tokenizer
        .post_process(input, None, true)
        .map_err(|error| anyhow::anyhow!("add special tokens: {error}"))?;
    Ok((encoding, truncated))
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
    fn inference_limits_match_native_truncation_without_changing_chunk_sizing() {
        use tokenizers::{
            models::wordlevel::WordLevel, pre_tokenizers::whitespace::Whitespace,
            processors::template::TemplateProcessing, TruncationParams,
        };

        let model = WordLevel::builder()
            .vocab(
                [("first".into(), 3), ("last".into(), 4)]
                    .into_iter()
                    .collect(),
            )
            .build()
            .unwrap();
        let mut tokenizer = Tokenizer::new(model);
        tokenizer.with_pre_tokenizer(Some(Whitespace));
        tokenizer.with_post_processor(Some(
            TemplateProcessing::builder()
                .try_single("<bos> $A <eos>")
                .unwrap()
                .special_tokens(vec![("<bos>", 2), ("<eos>", 1)])
                .build()
                .unwrap(),
        ));
        let text = "first first first last";
        for limit in [2, 3, 5, 6, 7] {
            let mut native = tokenizer.clone();
            native
                .with_truncation(Some(TruncationParams {
                    max_length: limit,
                    ..Default::default()
                }))
                .unwrap();
            let expected = native.encode(text, true).unwrap();
            let (actual, truncated) = encode_input(&tokenizer, text, limit).unwrap();
            assert_eq!(actual.get_ids(), expected.get_ids());
            assert_eq!(actual.get_attention_mask(), expected.get_attention_mask());
            assert_eq!(truncated, limit < 6);
            assert_eq!(tokenizer.encode(text, false).unwrap().len(), 4);
        }
    }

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
