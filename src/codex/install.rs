use super::{on_path, Action};
use anyhow::{bail, ensure, Context, Result};
use den::source::hash;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const SKILL: &[u8] = include_bytes!("../../skills/den/SKILL.md");

#[derive(Serialize, Deserialize)]
struct Receipt {
    binary: PathBuf,
    skill_sha256: String,
    created: Created,
}

// Restore pre-existing empty containers without retaining a copy of other
// hooks, which may contain personal data.
#[derive(Clone, Copy, Serialize, Deserialize)]
enum Created {
    File,
    Hooks,
    SessionStart,
    Group,
}

impl Created {
    fn detect(hooks: Option<&[u8]>, original: &Value) -> Self {
        if hooks.is_none() {
            Self::File
        } else if original.get("hooks").is_none() {
            Self::Hooks
        } else if original["hooks"].get("SessionStart").is_none() {
            Self::SessionStart
        } else {
            Self::Group
        }
    }
}

fn quote(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .context("expected a UTF-8 installation path")?;
    ensure!(
        Path::new(path).is_absolute() && !path.contains(['\r', '\n']),
        "invalid hook path"
    );
    #[cfg(unix)]
    let quoted = format!("'{}'", path.replace('\'', "'\\''"));
    #[cfg(windows)]
    let quoted = {
        let path = path.strip_prefix(r"\\?\").unwrap_or(path);
        ensure!(
            !path.contains(['"', '%', '!', '`', '$']),
            "unsupported Windows hook path"
        );
        format!("\"{path}\"")
    };
    Ok(quoted)
}

fn group(binary: &Path, home: &Path) -> Result<Value> {
    let command = format!(
        "{} codex session-start --codex-home {}",
        quote(binary)?,
        quote(home)?
    );
    #[cfg(windows)]
    let command = format!("cmd.exe /d /s /c \"{command}\"");
    Ok(json!({"matcher": "^startup$", "hooks": [{
        "type": "command", "command": command, "timeout": 5
    }]}))
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                meta.is_file(),
                "expected a regular file at {}",
                path.display()
            );
            Ok(Some(fs::read(path)?))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut data = serde_json::to_vec_pretty(value)?;
    data.push(b'\n');
    Ok(data)
}

// Replace each file atomically. On a later error, restore only files that
// still match what this invocation wrote.
fn replace(path: &Path, before: Option<&[u8]>, after: Option<&[u8]>) -> Result<()> {
    if before == after {
        return Ok(());
    }
    ensure!(
        read(path)?.as_deref() == before,
        "{} changed, please retry",
        path.display()
    );
    if let Some(bytes) = after {
        let parent = path.parent().context("missing parent")?;
        fs::create_dir_all(parent)?;
        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;
        if before.is_some() {
            temp.as_file()
                .set_permissions(fs::metadata(path)?.permissions())?;
            temp.persist(path)?;
        } else {
            temp.persist_noclobber(path)?;
        }
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn startup_groups(config: &mut Value) -> Result<&mut Vec<Value>> {
    config
        .as_object_mut()
        .context("expected a hooks.json object")?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("expected a hooks object")?
        .entry("SessionStart")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("expected a SessionStart array")
}

fn has_den_command(group: &Value) -> bool {
    group["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["command"].as_str())
        .any(|cmd| cmd.contains(" codex session-start"))
}

pub fn manage(home: &Path, action: Action) -> Result<()> {
    let dir = home.join("skills/den");
    for path in [home.join("skills"), dir.clone()] {
        ensure!(
            !path.is_symlink(),
            "refusing to manage linked directory {}",
            path.display()
        );
    }
    let skill_path = dir.join("SKILL.md");
    let hooks_path = home.join("hooks.json");
    let state_path = dir.join(".install.json");
    let skill = read(&skill_path)?;
    let hooks = read(&hooks_path)?;
    let state = read(&state_path)?;
    let receipt: Option<Receipt> = state
        .as_deref()
        .map(serde_json::from_slice)
        .transpose()
        .context("invalid den skill installation receipt")?;
    let mut config: Value = hooks
        .as_deref()
        .map(serde_json::from_slice)
        .transpose()
        .context("invalid hooks.json")?
        .unwrap_or_else(|| json!({}));
    let created = receipt
        .as_ref()
        .map_or_else(|| Created::detect(hooks.as_deref(), &config), |r| r.created);
    let groups = startup_groups(&mut config)?;
    let binary = env::current_exe()?;
    let expected = group(&binary, home)?;
    let previous = receipt
        .as_ref()
        .map(|r| group(&r.binary, home))
        .transpose()?;
    let managed = groups.iter().position(|g| Some(g) == previous.as_ref());
    let modified = skill.as_ref().is_some_and(|data| {
        receipt
            .as_ref()
            .is_none_or(|r| hash(data) != r.skill_sha256)
    });
    if matches!(action, Action::Status) {
        let skill_status = match skill.as_deref() {
            None => "missing",
            Some(_) if modified => "unmanaged or edited",
            Some(SKILL) => "installed",
            _ => "update available",
        };
        let hook_status = match managed {
            Some(i) if groups[i] == expected => "configured (check trust in /hooks)",
            Some(_) => "old binary path",
            None => "missing or unmanaged",
        };
        println!("Codex home: {}\nSkill: {skill_status}\nSessionStart: {hook_status}\nThis den on PATH: {}",
            home.display(), on_path());
        return Ok(());
    }
    let install = matches!(action, Action::Install);
    if !install && receipt.is_none() {
        println!("No managed den integration found.");
        return Ok(());
    }
    // Only replace the exact group recorded at installation.
    if groups
        .iter()
        .enumerate()
        .any(|(i, g)| Some(i) != managed && has_den_command(g))
    {
        bail!("unmanaged or edited den startup hook, review hooks.json before retrying");
    }
    let hook_changed = if install {
        managed.is_none_or(|i| groups[i] != expected)
    } else {
        managed.is_some()
    };
    let next_state = if install {
        ensure!(!modified, "refusing to overwrite {}", skill_path.display());
        ensure!(
            on_path(),
            "put the matching den from {} first on PATH",
            binary.parent().unwrap().display()
        );
        if let Some(i) = managed {
            groups[i] = expected;
        } else {
            groups.push(expected);
        }
        Some(encode(&Receipt {
            binary,
            skill_sha256: hash(SKILL),
            created,
        })?)
    } else {
        if let Some(i) = managed {
            groups.remove(i);
        }
        if groups.is_empty() && !matches!(created, Created::Group) {
            config["hooks"]
                .as_object_mut()
                .unwrap()
                .remove("SessionStart");
            if config["hooks"] == json!({}) && matches!(created, Created::File | Created::Hooks) {
                config.as_object_mut().unwrap().remove("hooks");
            }
        }
        None
    };
    let next_skill = if modified {
        skill.as_deref()
    } else {
        install.then_some(SKILL)
    };
    let next_hooks = if !hook_changed {
        hooks.clone()
    } else if config == json!({}) && matches!(created, Created::File) {
        None
    } else {
        Some(encode(&config)?)
    };

    let changes = [
        (&skill_path, skill.as_deref(), next_skill),
        (&hooks_path, hooks.as_deref(), next_hooks.as_deref()),
        (&state_path, state.as_deref(), next_state.as_deref()),
    ];
    for (i, &(path, before, after)) in changes.iter().enumerate() {
        if let Err(error) = replace(path, before, after) {
            for &(path, before, after) in changes[..i].iter().rev() {
                if let Err(e) = replace(path, after, before) {
                    eprintln!("Could not roll back {}: {e}", path.display());
                }
            }
            return Err(error).with_context(|| format!("update {}", path.display()));
        }
    }
    if install {
        println!(
            "Configured den in {}. Restart Codex and review the SessionStart hook in /hooks.",
            home.display()
        );
    } else {
        if modified {
            println!("Kept edited {}", skill_path.display());
        } else {
            let _ = fs::remove_dir(dir);
        }
        println!("Removed managed den integration from {}.", home.display());
    }
    Ok(())
}
