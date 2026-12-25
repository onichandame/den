//! Stage a native release alongside its verified, relocatable dependencies.
use anyhow::{ensure, Context, Result};
use den::models::{select_reference, Bundle, ModelStore};
use std::{fs, path::PathBuf};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let exe = PathBuf::from(args.next().context("expected den executable")?);
    let output = PathBuf::from(args.next().context("expected new staging directory")?);
    let store = ModelStore::new(None)?;
    let files = store.ensure(&select_reference(&store, None, None)?)?;
    let runtime = store.ensure_runtime()?;
    let notices = runtime
        .parent()
        .and_then(|lib| lib.parent())
        .context("missing ONNX Runtime package")?;
    let bundle = Bundle::at(&output)?;
    fs::create_dir(&output)?;
    let dir = &bundle.directory;
    fs::create_dir(dir)?;
    // Quantize once while staging. End users load the verified ONNX directly.
    let status = std::process::Command::new("python")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/bekko_quantize.py"
        ))
        .arg(files.model)
        .arg(dir.join("model.onnx"))
        .args(["--block", "32"])
        .status()
        .context("run the release quantizer with Python 3.12")?;
    ensure!(status.success(), "Bekko INT4 conversion failed ({status})");
    fs::copy(files.tokenizer, dir.join("tokenizer.json"))?;
    fs::copy(&runtime, dir.join(bundle.library))?;
    fs::copy(notices.join("LICENSE"), dir.join("ONNX-LICENSE.txt"))?;
    fs::copy(
        notices.join("ThirdPartyNotices.txt"),
        dir.join("ThirdPartyNotices.txt"),
    )?;
    fs::write(
        dir.join("Bekko-LICENSE.txt"),
        include_str!("../docs/Bekko-LICENSE.txt"),
    )?;
    bundle.model()?;
    bundle.runtime()?;
    fs::copy(
        &exe,
        output.join(exe.file_name().context("expected filename")?),
    )?;
    Ok(())
}
