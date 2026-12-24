//! The Git for Windows distribution runs pre-commit with the same sh as Unix.

use std::{fs, io::Write, path::Path};

use anyhow::{Context, Result};

use crate::source::git_path;

const HEADER: &str = "#!/bin/sh\nset -eu\n# den-managed-pre-commit-v1\n";

const ARGS: &str = "' index --staged --repo \"$(git rev-parse --show-toplevel)\"\n";

fn script(executable: &Path) -> Result<String> {
    let binary = executable
        .to_str()
        .context("den executable path must be UTF-8")?;
    #[cfg(windows)]
    let binary = binary
        .strip_prefix(r"\\?\UNC\")
        .map(|tail| format!("//{tail}"))
        .unwrap_or_else(|| binary.strip_prefix(r"\\?\").unwrap_or(binary).to_owned())
        .replace('\\', "/");
    let binary = binary.replace('\'', "'\\''");
    Ok(format!("{HEADER}exec '{binary}{ARGS}"))
}

fn managed(script_text: &str) -> bool {
    let Some(quoted) = script_text
        .strip_prefix(HEADER)
        .and_then(|s| s.strip_prefix("exec '"))
        .and_then(|s| s.strip_suffix(ARGS))
    else {
        return false;
    };
    // Re-render the recovered executable to reject added shell commands,
    // including hand-edited hooks which retained the original marker.
    let binary = quoted.replace("'\\''", "'");
    let path = Path::new(&binary);
    path.is_absolute() && script(path).is_ok_and(|generated| generated == script_text)
}

pub fn install(root: &Path, force: bool) -> Result<()> {
    // Asking Git for the leaf would resolve an existing pre-commit symlink.
    let parent = git_path(root, &["--git-path", "hooks"])?;
    let hook = parent.join("pre-commit");
    let script = script(&std::env::current_exe()?)?;

    // Git may redirect hooks to a directory shared by unrelated repositories.
    // Check before creating any directories, including through junctions.
    let ancestor = parent
        .ancestors()
        .find(|p| p.exists())
        .context("missing hooks directory")?
        .canonicalize()?;
    let common = git_path(root, &["--git-common-dir"])?.canonicalize()?;
    if !ancestor.starts_with(root) && !ancestor.starts_with(common) {
        println!(
            "Hooks directory outside this repository at {}; add this script manually:\n\n{script}",
            parent.display()
        );
        return Ok(());
    }

    let replace = match hook.symlink_metadata() {
        Ok(meta) => {
            let managed = meta.is_file() && fs::read_to_string(&hook).is_ok_and(|s| managed(&s));
            if !managed {
                println!(
                    "Existing hook found at {}; add this script manually:\n\n{script}",
                    hook.display()
                );
                return Ok(());
            }
            if !force {
                println!(
                    "den pre-commit hook is already installed at {}",
                    hook.display()
                );
                return Ok(());
            }
            true
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.into()),
    };
    fs::create_dir_all(&parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(script.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    if replace {
        file.persist(&hook)?;
    } else {
        file.persist_noclobber(&hook)?;
    }
    println!("installed den pre-commit hook at {}", hook.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::git;

    #[test]
    fn respect_local_hooks_path_and_protect_manual_hooks() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        git(&root, &["init", "-q"], None).unwrap();
        git(&root, &["config", "core.hooksPath", "custom hooks"], None).unwrap();
        let path = root.join("custom hooks/pre-commit");
        install(&root, false).unwrap();
        let installed = fs::read_to_string(&path).unwrap();
        assert!(installed.starts_with(HEADER));
        assert!(installed.contains(" index --staged "));
        assert!(!installed.contains('\r'));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(path.metadata().unwrap().permissions().mode() & 0o111, 0);
        }

        let previous = script(&root.join("old den's path")).unwrap();
        fs::write(&path, &previous).unwrap();
        install(&root, false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), previous);
        install(&root, true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), installed);

        for custom in [
            format!("{HEADER}exec 'user-lint'\n"),
            format!("{HEADER}exec 'user-lint{ARGS}"),
            format!("{installed}echo user-hook\n"),
            installed.replace(ARGS, &format!("' && exec 'user-lint{ARGS}")),
        ] {
            fs::write(&path, &custom).unwrap();
            install(&root, true).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), custom);
        }
    }

    #[test]
    fn refuse_shared_directory_and_dangling_symlink() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        git(&root, &["init", "-q"], None).unwrap();
        let external = tempfile::tempdir().unwrap();
        let shared = external.path().join("shared");
        git(
            &root,
            &["config", "core.hooksPath", shared.to_str().unwrap()],
            None,
        )
        .unwrap();
        install(&root, true).unwrap();
        assert!(!shared.exists());
        #[cfg(unix)]
        {
            git(&root, &["config", "core.hooksPath", "."], None).unwrap();
            let target = root.join("not-a-hook");
            std::os::unix::fs::symlink(&target, root.join("pre-commit")).unwrap();
            install(&root, true).unwrap();
            assert!(!target.exists());
            assert!(root.join("pre-commit").is_symlink());
        }
    }
}
