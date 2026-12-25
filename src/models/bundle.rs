//! Read-only release assets. Never look in the working directory or PATH.
use super::{runtime_asset, verify_hash, ModelFiles, ModelRef, BEKKO, DEFAULT_REVISION};
use anyhow::{bail, Context, Result};
use std::{
    fs::File,
    path::{Path, PathBuf},
};

// Derived from DEFAULT_REVISION by scripts/bekko_quantize.py --block 32.
const INT4_SHA256: &str = "732ea2a9df3ab53fb3b5b4b334f476ea198188c57c2cebb348c640edbb2af80e";

pub struct Bundle {
    pub directory: PathBuf,
    pub library: &'static str,
    asset: &'static str,
}

impl Bundle {
    pub fn at(parent: &Path) -> Result<Self> {
        let (asset, _, library) = runtime_asset()?;
        Ok(Self {
            directory: parent.join(format!(
                "den-assets-{}-int4-32-{}-{asset}",
                &DEFAULT_REVISION[..12],
                &INT4_SHA256[..12]
            )),
            library,
            asset,
        })
    }

    pub fn discover() -> Result<Option<Self>> {
        let exe = std::env::current_exe()?;
        let Ok(bundle) = Self::at(exe.parent().context("missing executable directory")?) else {
            // Unpackaged development builds can supply a custom runtime.
            return Ok(None);
        };
        Ok(bundle.directory.try_exists()?.then_some(bundle))
    }

    fn verified(&self, name: &str, hash: &str) -> Result<PathBuf> {
        let path = self.directory.join(name);
        File::open(&path)
            .map_err(anyhow::Error::from)
            .and_then(|file| verify_hash(file, hash))
            .with_context(|| {
                format!(
                    "invalid bundled file {}. Reinstall the full den archive",
                    path.display()
                )
            })?;
        Ok(path)
    }

    pub fn model(&self) -> Result<ModelFiles> {
        Ok(ModelFiles {
            reference: ModelRef::new(BEKKO.into(), DEFAULT_REVISION.into())?,
            model: self.verified("model.onnx", INT4_SHA256)?,
            model_sha256: INT4_SHA256.to_owned(),
            tokenizer: self.verified(
                "tokenizer.json",
                "8bd47075711f75a143d1b78e01a41cc65c1c591b00d3cfeffc23db07adce1392",
            )?,
        })
    }

    pub fn runtime(&self) -> Result<PathBuf> {
        // Hash the native library itself, before passing it to the dynamic loader.
        let hash = match self.asset {
            "onnxruntime-linux-aarch64-1.22.0" => {
                "0afd69a0ae38c5099fd0e8604dda398ac43dee67cd9c6394b5142b19e82528de"
            }
            "onnxruntime-linux-x64-1.22.0" => {
                "3da6146e14e7b8aaec625dde11d6114c7457c87a5f93d744897da8781e35c673"
            }
            "onnxruntime-osx-arm64-1.22.0" => {
                "2b885992d3d6fa4130d39ec84a80d7504ff52750027c547bb22c86165f19406a"
            }
            "onnxruntime-osx-x86_64-1.22.0" => {
                "283e595e61cf65df7a6b1d59a1616cbd35c8b6399dd90d799d99b71a3ff83160"
            }
            "onnxruntime-win-arm64-1.22.0" => {
                "79281671a386ed1baab9dbdbb09fe55f99577011472e9526cf9d0b468bb6bcc7"
            }
            "onnxruntime-win-x64-1.22.0" => {
                "579b636403983254346a5c1d80bd28f1519cd1e284cd204f8d4ff41f8d711559"
            }
            _ => bail!("missing runtime digest for {}", self.asset),
        };
        self.verified(self.library, hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_modified_assets_fail_verification() {
        let root = tempfile::tempdir().unwrap();
        let Ok(bundle) = Bundle::at(root.path()) else {
            return; // No release for this platform.
        };
        std::fs::create_dir(&bundle.directory).unwrap();
        assert!(bundle.model().is_err());
        std::fs::write(bundle.directory.join("model.onnx"), b"wrong model").unwrap();
        std::fs::write(bundle.directory.join(bundle.library), b"wrong runtime").unwrap();
        for error in [bundle.model().unwrap_err(), bundle.runtime().unwrap_err()] {
            assert!(format!("{error:#}").contains("SHA-256 mismatch"));
        }
    }
}
