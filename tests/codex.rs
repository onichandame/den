#![cfg(feature = "codex")]

use serde_json::{json, Value};
use std::{
    env, fs,
    io::{Seek, Write},
    path::Path,
    process::{Command, Stdio},
};

const DEN: &str = env!("CARGO_BIN_EXE_den");

fn command() -> Command {
    let mut cmd = Command::new(DEN);
    cmd.arg("codex");
    cmd.env("PATH", test_path());
    cmd
}

fn test_path() -> std::ffi::OsString {
    let path = env::var_os("PATH").unwrap();
    let dir = Path::new(DEN).parent().unwrap().to_owned();
    env::join_paths(std::iter::once(dir).chain(env::split_paths(&path))).unwrap()
}

fn manage(home: &Path, action: &str, success: bool) -> String {
    let out = command()
        .arg(action)
        .arg("--codex-home")
        .arg(home)
        .output()
        .unwrap();
    assert_eq!(out.status.success(), success, "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn config(home: &Path) -> Value {
    serde_json::from_slice(&fs::read(home.join("hooks.json")).unwrap()).unwrap()
}

#[test]
fn install_update_and_uninstall_preserve_other_settings() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let hooks = home.join("hooks.json");
    let unrelated = json!({"description":"other","hooks":{"Stop":[], "SessionStart":[
        {"hooks":[{"type":"command","command":"other"}]}
    ]}});
    fs::write(&hooks, unrelated.to_string()).unwrap();
    let skill = home.join("skills/den/SKILL.md");
    manage(home, "install", true);
    let installed = fs::read(&hooks).unwrap();
    assert_eq!(
        fs::read(&skill).unwrap(),
        include_bytes!("../skills/den/SKILL.md")
    );
    let cfg = config(home);
    assert_eq!(cfg["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
    assert_eq!(cfg["hooks"]["SessionStart"][1]["matcher"], "^startup$");
    let startup = cfg["hooks"]["SessionStart"][1]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(startup.contains(" codex session-start --codex-home "));
    assert!(manage(home, "status", true).contains("configured"));
    manage(home, "install", true);
    assert_eq!(fs::read(&hooks).unwrap(), installed);
    fs::remove_file(&skill).unwrap();
    manage(home, "install", true);
    assert!(skill.is_file());
    manage(home, "uninstall", true);
    manage(home, "uninstall", true);
    assert_eq!(config(home), unrelated);
    assert!(!skill.exists());
    assert!(!home.join("skills/den").exists());
}

#[test]
fn user_edits_and_invalid_configuration_survive() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("codex");
    manage(&home, "status", true);
    manage(&home, "uninstall", true);
    assert!(!home.exists());
    fs::create_dir_all(&home).unwrap();
    let hooks = home.join("hooks.json");
    let skill = home.join("skills/den/SKILL.md");
    for bad in ["{", r#"{"hooks":{"SessionStart":{}}}"#] {
        fs::write(&hooks, bad).unwrap();
        manage(&home, "install", false);
        assert_eq!(fs::read_to_string(&hooks).unwrap(), bad);
        assert!(!skill.exists());
    }
    fs::remove_file(&hooks).unwrap();
    manage(&home, "install", true);
    let original = fs::read(&hooks).unwrap();
    let mut custom = config(&home);
    custom["hooks"]["SessionStart"][0]["hooks"][0]["timeout"] = json!(10);
    fs::write(&hooks, custom.to_string()).unwrap();
    manage(&home, "install", false);
    manage(&home, "uninstall", false);
    assert_eq!(config(&home), custom);
    fs::write(&hooks, original).unwrap();
    fs::write(&skill, "custom skill").unwrap();
    manage(&home, "install", false);
    manage(&home, "uninstall", true);
    assert!(!hooks.exists());
    manage(&home, "install", false);
    assert_eq!(fs::read_to_string(skill).unwrap(), "custom skill");
}

fn hint(cmd: &mut Command, input: &str) -> String {
    // A missing skill lets the child exit without reading stdin. Prepare
    // input before spawn so that path cannot race a write to a closed pipe.
    let mut event = tempfile::tempfile().unwrap();
    event.write_all(input.as_bytes()).unwrap();
    event.rewind().unwrap();
    let out = cmd.stdin(Stdio::from(event)).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn startup_points_to_the_installed_skill_only_in_selected_worktrees() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("den's test home");
    let skill = home.join("skills/den/SKILL.md");
    manage(&home, "install", true);
    let startup = || {
        let mut cmd = command();
        cmd.arg("session-start").arg("--codex-home").arg(&home);
        cmd
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sub = root.join("sub");
    fs::create_dir(&sub).unwrap();
    let event = json!({"cwd":sub,"hook_event_name":"SessionStart","source":"startup"}).to_string();
    let run = || hint(&mut startup(), &event);
    assert!(run().is_empty());
    assert!(Command::new("git")
        .current_dir(root)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let draft = root.join("private note.md");
    fs::write(&draft, "private contents").unwrap();
    assert!(run().is_empty());
    fs::write(root.join(".gitattributes"), "*.md den-knowledge\n").unwrap();
    let text = run();
    let output: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        output["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    let context = output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(context.contains(skill.to_str().unwrap()));
    assert!(!context.contains("private"));
    #[cfg(unix)]
    {
        let config = config(&home);
        let script = config["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let mut shell = Command::new("sh");
        shell.args(["-c", script]).env("PATH", test_path());
        assert_eq!(hint(&mut shell, &event), text);
    }
    fs::remove_file(&skill).unwrap();
    assert!(run().is_empty());
    manage(&home, "install", true);
    assert!(hint(&mut startup(), "{}").is_empty());
    assert!(hint(&mut startup(), &event.replace("startup", "resume")).is_empty());
    assert!(hint(startup().env("PATH", ""), &event).is_empty());
    fs::write(root.join(".gitignore"), "*.md\n").unwrap();
    assert!(run().is_empty());
    assert!(Command::new("git")
        .current_dir(root)
        .args(["add", "-f", "private note.md"])
        .status()
        .unwrap()
        .success());
    let index = fs::read(root.join(".git/index")).unwrap();
    assert_eq!(run(), text);
    fs::remove_file(draft).unwrap();
    assert!(run().is_empty());
    assert_eq!(index, fs::read(root.join(".git/index")).unwrap());
    assert!(!root.join(".den").exists());
}

#[test]
fn restores_empty_settings_and_does_not_install_with_wrong_path() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let hooks = home.join("hooks.json");
    assert!(!command()
        .env("PATH", "")
        .arg("install")
        .arg("--codex-home")
        .arg(home)
        .output()
        .unwrap()
        .status
        .success());
    assert!(!hooks.exists());
    for before in [
        json!({}),
        json!({"hooks":{}}),
        json!({"hooks":{"SessionStart":[]}}),
    ] {
        fs::write(&hooks, before.to_string()).unwrap();
        manage(home, "install", true);
        manage(home, "install", true);
        manage(home, "uninstall", true);
        assert_eq!(config(home), before);
    }
}
