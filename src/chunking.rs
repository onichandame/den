//! Library-backed chunking with exact offsets into unmodified UTF-8 source.

use std::{
    path::Path,
    sync::{Arc, LazyLock},
};

use anyhow::{ensure, Context, Result};
use ignore::types::{Types, TypesBuilder};
use serde::Serialize;
use text_splitter::{ChunkConfig, CodeSplitter, MarkdownSplitter, TextSplitter};
use tokenizers::Tokenizer;
use tree_sitter::Language;

use crate::source::hash;

static TYPES: LazyLock<Types> = LazyLock::new(|| {
    let mut builder = TypesBuilder::new();
    builder.add_defaults();
    for name in ["markdown", "rust", "py", "js", "ts", "go", "sh"] {
        builder.select(name);
    }
    // A distinct TSX grammar is required, even when the type library groups it with TS.
    builder.add("ts", "*.tsx").unwrap();
    builder.add("py", "*.pyi").unwrap();
    builder.build().expect("valid built-in type definitions")
});

pub fn route(path: &str) -> &'static str {
    // Select supported languages independently of rule precedence across types.
    let matched = TYPES.matched(path, false);
    let kind = matched
        .inner()
        .and_then(|glob| glob.file_type_def())
        .map(|def| def.name());
    match kind {
        Some("markdown") => "markdown",
        Some("rust") => "rust",
        Some("py") => "python",
        Some("js") => "javascript",
        Some("ts") if Path::new(path).extension().is_some_and(|ext| ext == "tsx") => "tsx",
        Some("ts") => "typescript",
        Some("go") => "go",
        Some("sh") => "bash",
        _ => "text",
    }
}

fn language(kind: &str) -> Option<Language> {
    Some(match kind {
        "rust" => tree_sitter_rust::LANGUAGE.into(),
        "python" => tree_sitter_python::LANGUAGE.into(),
        "javascript" => tree_sitter_javascript::LANGUAGE.into(),
        "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "bash" => tree_sitter_bash::LANGUAGE.into(),
        _ => return None,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct Chunk {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub start_column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub hash: String,
}

pub struct Chunker {
    tokenizer: Arc<Tokenizer>,
    max_tokens: usize,
    overlap: usize,
}

impl Chunker {
    pub fn new(mut tokenizer: Tokenizer, max_tokens: usize, overlap: usize) -> Result<Self> {
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(None)
            .map_err(|error| anyhow::anyhow!("disable tokenizer truncation: {error}"))?;
        Self::from_shared(Arc::new(tokenizer), max_tokens, overlap)
    }

    pub(crate) fn from_shared(
        tokenizer: Arc<Tokenizer>,
        max_tokens: usize,
        overlap: usize,
    ) -> Result<Self> {
        ensure!(
            (8..=510).contains(&max_tokens),
            "chunk-tokens must be between 8 and 510"
        );
        ensure!(
            overlap < max_tokens.min(256),
            "overlap must be smaller than min(256, chunk-tokens)"
        );
        Ok(Self {
            tokenizer,
            max_tokens,
            overlap,
        })
    }

    pub fn from_file(path: &Path, max_tokens: usize, overlap: usize) -> Result<Self> {
        let tokenizer = Tokenizer::from_file(path)
            .map_err(|error| anyhow::anyhow!("load tokenizer: {error}"))?;
        Self::new(tokenizer, max_tokens, overlap)
    }

    pub fn split(&self, path: &str, text: &str) -> Result<Vec<Chunk>> {
        let config = ChunkConfig::new(self.max_tokens.min(256)..=self.max_tokens)
            .with_sizer(self.tokenizer.as_ref())
            .with_overlap(self.overlap)?;
        let kind = route(path);
        let parts: Vec<(usize, &str)> = if kind == "markdown" {
            MarkdownSplitter::new(config).chunk_indices(text).collect()
        } else if let Some(language) = language(kind) {
            CodeSplitter::new(language, config)?
                .chunk_indices(text)
                .collect()
        } else {
            TextSplitter::new(config).chunk_indices(text).collect()
        };
        let mut lines = vec![0];
        lines.extend(text.match_indices('\n').map(|(index, _)| index + 1));
        let position = |offset| {
            let line = lines.partition_point(|start| *start <= offset) - 1;
            (line + 1, text[lines[line]..offset].chars().count() + 1)
        };
        parts
            .into_iter()
            .map(|(start, part)| {
                let end = start + part.len();
                ensure!(
                    text.get(start..end) == Some(part),
                    "splitter returned invalid source offsets for {path}"
                );
                let encoded = self
                    .tokenizer
                    .encode(part, true)
                    .map_err(|error| anyhow::anyhow!("count tokens: {error}"))?;
                ensure!(
                    encoded.len() <= 512,
                    "{path}: chunk exceeds 512 tokens including special tokens"
                );
                let (start_line, start_column) = position(start);
                let (end_line, end_column) = position(end);
                Ok(Chunk {
                    start_byte: start,
                    end_byte: end,
                    start_line,
                    start_column,
                    end_line,
                    end_column,
                    hash: hash(part.as_bytes()),
                })
            })
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("split {path}"))
    }
}
