//! One CPU session for Bekko inference. Each call owns its input and output tensors.

use std::{
    path::Path,
    ptr::{self, NonNull},
    sync::Arc,
};

use anyhow::{ensure, Context, Result};
use ort::{
    session::Session,
    value::{DynValue, Tensor},
    AsPointer,
};
use tokenizers::Tokenizer;

use den::embedding::encoding::{encode_input, mean_pool_normalize};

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
