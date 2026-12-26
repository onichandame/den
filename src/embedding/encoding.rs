use anyhow::{bail, ensure, Context, Result};
use tokenizers::{Encoding, PostProcessor, Tokenizer, TruncationDirection};

// Keep truncation local to each inference call. The shared tokenizer must
// remain untruncated for chunk sizing. Reserve the template's special tokens
// before cutting the input so the final token is preserved.
pub fn encode_input(
    tokenizer: &Tokenizer,
    text: &str,
    max_tokens: usize,
) -> Result<(Encoding, bool)> {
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

pub fn mean_pool_normalize(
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
