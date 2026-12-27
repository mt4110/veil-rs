//! Staged Git workflow, local installer acceptance, and JA/EN onboarding verification
//! (replaces `scripts/check_staged_workflow.py`, `scripts/check_cli_install.py`,
//! `scripts/check_cli_onboarding.py`, and `scripts/test_install_cli.py`).

use crate::release::extract_verified_packet;
use crate::third_party::sha256_file;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::tempdir;

fn clean_env() -> BTreeMap<String, String> {
    std::env::vars()
        .filter(|(k, _)| {
            !k.starts_with("VEIL_")
                && !k.starts_with("GIT_")
                && !k.starts_with("LC_")
                && !matches!(k.as_str(), "LANG" | "ENV" | "BASH_ENV" | "CDPATH")
        })
        .collect()
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn snapshot_repo(repo: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut snap = BTreeMap::new();
    fn walk(dir: &Path, repo: &Path, snap: &mut BTreeMap<String, String>) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|e| format!("read_dir: {e}"))? {
            let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
            let p = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if p.is_dir() {
                walk(&p, repo, snap)?;
            } else if p.is_file() {
                let rel = p
                    .strip_prefix(repo)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                snap.insert(rel, sha256_file(&p)?);
            }
        }
        Ok(())
    }
    walk(repo, repo, &mut snap)?;
    for git_file in [".git/index", ".git/HEAD"] {
        let p = repo.join(git_file);
        if p.is_file() {
            snap.insert(git_file.to_owned(), sha256_file(&p)?);
        }
    }
    Ok(snap)
}

pub fn verify_staged_workflow(
    binary: &Path,
    language: Option<&str>,
    override_path: Option<&Path>,
) -> Result<Value, String> {
    let binary = fs::canonicalize(binary)
        .map_err(|e| format!("canonicalize binary {}: {e}", binary.display()))?;
    let scratch = tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let root = scratch.path().to_path_buf();
    let repo = root.join("project");
    let home = root.join("home");
    let hooks = root.join("empty-hooks");
    fs::create_dir_all(&repo).map_err(|e| format!("mkdir repo: {e}"))?;
    fs::create_dir_all(&home).map_err(|e| format!("mkdir home: {e}"))?;
    fs::create_dir_all(&hooks).map_err(|e| format!("mkdir hooks: {e}"))?;

    let mut env = clean_env();
    env.insert("HOME".into(), home.display().to_string());
    env.insert(
        "XDG_CONFIG_HOME".into(),
        home.join(".config").display().to_string(),
    );
    env.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
    env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
    env.insert("NO_COLOR".into(), "1".into());
    env.insert("LANG".into(), "C".into());
    if let Some(p) = override_path {
        env.insert("PATH".into(), p.display().to_string());
    }

    let git = |args: &[&str]| -> Result<(), String> {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(&repo).env_clear().envs(&env);
        let out = cmd.output().map_err(|e| format!("git {:?}: {e}", args))?;
        if !out.status.success() {
            return Err(format!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(())
    };

    git(&["init", "-q"])?;
    git(&["config", "user.name", "Workflow fixture"])?;
    git(&["config", "user.email", "fixture@example.invalid"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    git(&["config", "core.hooksPath", &hooks.display().to_string()])?;

    let source = repo.join("main.rs");
    let clean = "fn main() { println!(\"hello\"); }\n";
    let secret = format!("AKIA{}", "A".repeat(16));
    let fake_source = format!("const AWS_KEY: &str = \"{secret}\";\n");
    fs::write(&source, clean).map_err(|e| format!("write main.rs: {e}"))?;
    fs::write(repo.join(".gitignore"), "ignored.txt\n")
        .map_err(|e| format!("write .gitignore: {e}"))?;

    let mut results = Vec::new();
    let mut scan = |name: &str,
                    expected: i32,
                    args: &[&str],
                    cwd: &Path,
                    scanned: Option<u64>,
                    skipped: Option<u64>,
                    finding_path: Option<&str>|
     -> Result<(), String> {
        let before = snapshot_repo(&repo)?;
        let mut cmd = Command::new(&binary);
        if let Some(lang) = language {
            cmd.args(["--lang", lang]);
        }
        cmd.arg("scan")
            .args(args)
            .args([
                "--mask-mode",
                "redact",
                "--no-color",
                "--fail-on-findings",
                "1",
                "--format",
                "json",
            ])
            .current_dir(cwd)
            .env_clear()
            .envs(&env);
        let out = cmd
            .output()
            .map_err(|e| format!("{name}: exec veil: {e}"))?;
        let rc = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if rc != expected {
            return Err(format!("{name}: expected exit {expected}, got {rc}"));
        }
        if stdout.contains(&secret) || stderr.contains(&secret) {
            return Err(format!("{name}: fake secret was not redacted"));
        }
        if snapshot_repo(&repo)? != before {
            return Err(format!("{name}: source, index or HEAD changed"));
        }
        let mut scanned_out = Value::Null;
        let mut skipped_out = Value::Null;
        if expected != 2 {
            let report: Value =
                serde_json::from_str(&stdout).map_err(|e| format!("{name}: invalid JSON: {e}"))?;
            if report["schemaVersion"].as_str() != Some("veil-v1") {
                return Err(format!("{name}: wrong schema"));
            }
            let summary = &report["summary"];
            if let Some(exp_s) = scanned {
                if summary["scanned_files"].as_u64() != Some(exp_s) {
                    return Err(format!(
                        "{name}: expected scanned={exp_s}, got {}",
                        summary["scanned_files"]
                    ));
                }
            }
            if let Some(exp_k) = skipped {
                if summary["skipped_files"].as_u64() != Some(exp_k) {
                    return Err(format!(
                        "{name}: expected skipped={exp_k}, got {}",
                        summary["skipped_files"]
                    ));
                }
            }
            if let Some(fp) = finding_path {
                let found = report["findings"]
                    .as_array()
                    .map(|arr| arr.iter().any(|f| f["path"].as_str() == Some(fp)))
                    .unwrap_or(false);
                if !found {
                    return Err(format!("{name}: expected finding path `{fp}` missing"));
                }
            }
            scanned_out = summary["scanned_files"].clone();
            skipped_out = summary["skipped_files"].clone();
        }
        results.push(json!({
            "case": name,
            "exit": rc,
            "scanned_files": scanned_out,
            "skipped_files": skipped_out,
            "preserved": true,
        }));
        Ok(())
    };

    scan(
        "first-file-clean",
        0,
        &["main.rs"],
        &repo,
        Some(1),
        None,
        None,
    )?;
    scan(
        "staged-empty-before-first-commit",
        0,
        &["--staged"],
        &repo,
        Some(0),
        None,
        None,
    )?;
    git(&["add", "main.rs"])?;
    scan(
        "staged-clean-before-first-commit",
        0,
        &["--staged"],
        &repo,
        Some(1),
        None,
        None,
    )?;
    fs::write(&source, &fake_source).map_err(|e| format!("write secret: {e}"))?;
    git(&["add", "main.rs"])?;
    fs::write(&source, clean).map_err(|e| format!("restore clean: {e}"))?;
    scan(
        "working-copy-fixed",
        0,
        &["main.rs"],
        &repo,
        Some(1),
        None,
        None,
    )?;
    scan(
        "index-still-has-secret",
        1,
        &["--staged"],
        &repo,
        Some(1),
        None,
        Some("main.rs"),
    )?;
    git(&["add", "main.rs"])?;
    scan("restaged-fix", 0, &["--staged"], &repo, Some(1), None, None)?;

    fs::write(repo.join("unchanged.txt"), &fake_source)
        .map_err(|e| format!("write unchanged: {e}"))?;
    git(&["add", ".gitignore", "unchanged.txt"])?;
    git(&["commit", "-qm", "clean initial fixture"])?;
    scan(
        "empty-stage-after-commit",
        0,
        &["--staged"],
        &repo,
        Some(0),
        None,
        None,
    )?;
    fs::write(repo.join("untracked.txt"), &fake_source).unwrap();
    fs::write(repo.join("ignored.txt"), &fake_source).unwrap();
    fs::write(&source, &fake_source).unwrap();
    scan(
        "unstaged-and-untracked-not-inspected",
        0,
        &["--staged"],
        &repo,
        Some(0),
        None,
        None,
    )?;
    scan(
        "unstaged-change-visible-to-file-scan",
        1,
        &["main.rs"],
        &repo,
        None,
        None,
        Some("main.rs"),
    )?;
    fs::write(&source, clean).unwrap();

    let ignored_dir = repo.join("ignored-input");
    fs::create_dir_all(&ignored_dir).unwrap();
    fs::write(ignored_dir.join(".gitignore"), "secret.txt\n").unwrap();
    fs::write(ignored_dir.join("secret.txt"), &fake_source).unwrap();
    fs::write(ignored_dir.join("safe.txt"), "safe\n").unwrap();
    scan(
        "filesystem-ignored-secret-excluded",
        0,
        &["ignored-input"],
        &repo,
        Some(1),
        None,
        None,
    )?;
    fs::write(&source, &fake_source).unwrap();
    git(&["add", "main.rs"])?;
    scan(
        "next-change-staged",
        1,
        &["--staged"],
        &repo,
        Some(1),
        None,
        Some("main.rs"),
    )?;
    fs::write(&source, format!("{clean}// next edit\n")).unwrap();
    git(&["add", "main.rs"])?;
    scan(
        "next-change-fixed-and-restaged",
        0,
        &["--staged"],
        &repo,
        Some(1),
        None,
        None,
    )?;
    git(&["commit", "-qm", "next clean fixture"])?;

    let mut bin_bytes = vec![0u8, 1u8];
    bin_bytes.extend_from_slice(secret.as_bytes());
    fs::write(repo.join("asset.bin"), bin_bytes).unwrap();
    git(&["add", "asset.bin"])?;
    scan(
        "staged-binary-skipped",
        0,
        &["--staged"],
        &repo,
        Some(0),
        Some(1),
        None,
    )?;
    git(&["add", "-f", "ignored.txt"])?;
    scan(
        "force-added-ignored-secret-excluded",
        0,
        &["--staged"],
        &repo,
        Some(0),
        Some(1),
        None,
    )?;
    scan(
        "explicit-ignored-file",
        1,
        &["ignored.txt"],
        &repo,
        None,
        None,
        Some("ignored.txt"),
    )?;
    fs::write(repo.join("invalid-utf8.txt"), b"hello\xff\n").unwrap();
    scan(
        "incomplete-utf8-error",
        2,
        &["invalid-utf8.txt"],
        &repo,
        None,
        None,
        None,
    )?;
    scan(
        "missing-input-error",
        2,
        &["missing.rs"],
        &repo,
        None,
        None,
        None,
    )?;
    scan(
        "outside-git-error",
        2,
        &["--staged"],
        &home,
        None,
        None,
        None,
    )?;

    Ok(json!({
        "status": "pass",
        "cases": results,
    }))
}

#[cfg(unix)]
fn build_restricted_tools(tools: &Path, names: &[&str]) -> Result<(), String> {
    fs::create_dir_all(tools).map_err(|e| format!("mkdir tools: {e}"))?;
    for name in names {
        if let Some(exe) = find_in_path(name) {
            let link = tools.join(name);
            if !link.exists() {
                symlink(&exe, &link).map_err(|e| format!("symlink {name}: {e}"))?;
            }
        }
    }
    for forbidden in ["cargo", "rustc", "cc", "curl", "sudo"] {
        if tools.join(forbidden).exists() {
            return Err(format!("forbidden tool in restricted PATH: {forbidden}"));
        }
    }
    Ok(())
}

#[cfg(unix)]
pub fn run_check_cli_install(root: &Path, archive: &Path) -> Result<(), String> {
    let scratch = tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let base = fs::canonicalize(scratch.path()).map_err(|e| format!("canon scratch: {e}"))?;
    let packet = base.join("packet");
    fs::create_dir_all(&packet).map_err(|e| format!("mkdir packet: {e}"))?;
    let _ = extract_verified_packet(root, archive, "veil", &packet)?;

    let tools = base.join("tools");
    build_restricted_tools(
        &tools,
        &[
            "sh",
            "awk",
            "sha256sum",
            "shasum",
            "od",
            "tr",
            "cut",
            "uname",
            "dirname",
            "readlink",
            "cmp",
            "mkdir",
            "mktemp",
            "cp",
            "mv",
            "ln",
            "sed",
        ],
    )?;

    let version = String::from_utf8_lossy(
        &Command::new(packet.join("veil"))
            .arg("--version")
            .output()
            .map_err(|e| format!("veil --version: {e}"))?
            .stdout,
    )
    .trim()
    .to_owned();
    let ver_num = version.strip_prefix("veil ").unwrap_or(&version);
    let target = if cfg!(target_os = "macos") {
        "aarch64-darwin"
    } else {
        "x86_64-linux"
    };

    let make_case = |label: &str| -> Result<(PathBuf, PathBuf, BTreeMap<String, String>), String> {
        let dir = base.join(label);
        let prefix = dir.join("user's prefix with spaces");
        let home = dir.join("home");
        fs::create_dir_all(&home).map_err(|e| format!("mkdir home: {e}"))?;
        for rc in [
            ".zshrc",
            ".zprofile",
            ".bashrc",
            ".bash_profile",
            ".profile",
        ] {
            fs::write(home.join(rc), "# preserved installer test configuration\n")
                .map_err(|e| format!("write {rc}: {e}"))?;
        }
        let mut env = clean_env();
        env.insert("HOME".into(), home.display().to_string());
        env.insert("PATH".into(), tools.display().to_string());
        env.insert("LANG".into(), "C".into());
        Ok((prefix, home, env))
    };

    let verify_dotfiles_intact = |home: &Path| -> Result<(), String> {
        for rc in [
            ".zshrc",
            ".zprofile",
            ".bashrc",
            ".bash_profile",
            ".profile",
        ] {
            let txt = fs::read_to_string(home.join(rc)).map_err(|e| format!("read {rc}: {e}"))?;
            if txt != "# preserved installer test configuration\n" {
                return Err(format!("installer modified dotfile {rc}"));
            }
        }
        Ok(())
    };

    // Case 1: Install preserves packet, SHA256SUMS, and is idempotent
    let (prefix1, home1, env1) = make_case("case1")?;
    let out1 = Command::new("/bin/sh")
        .args([
            &packet.join("install.sh").display().to_string(),
            "--prefix",
            &prefix1.display().to_string(),
            "--lang",
            "en",
        ])
        .env_clear()
        .envs(&env1)
        .output()
        .map_err(|e| format!("install case1: {e}"))?;
    if !out1.status.success() {
        return Err(format!(
            "case1 install failed: {}{}",
            String::from_utf8_lossy(&out1.stdout),
            String::from_utf8_lossy(&out1.stderr)
        ));
    }
    verify_dotfiles_intact(&home1)?;
    let entry1 = prefix1.join("bin/veil");
    let dest1 = prefix1.join("share/veil").join(ver_num).join(target);
    if fs::canonicalize(&entry1).ok() != fs::canonicalize(dest1.join("veil")).ok() {
        return Err("case1 entry symlink does not resolve to installed veil binary".into());
    }
    let ino_before = fs::symlink_metadata(&entry1)
        .map_err(|e| format!("lstat entry1: {e}"))?
        .ino();
    let out1b = Command::new("/bin/sh")
        .args([
            &packet.join("install.sh").display().to_string(),
            "--prefix",
            &prefix1.display().to_string(),
            "--lang",
            "ja",
        ])
        .env_clear()
        .envs(&env1)
        .output()
        .map_err(|e| format!("install case1 idempotent: {e}"))?;
    if !out1b.status.success() {
        return Err("case1 idempotent install failed".into());
    }
    let ino_after = fs::symlink_metadata(&entry1)
        .map_err(|e| format!("lstat entry1 after: {e}"))?
        .ino();
    if ino_before != ino_after {
        return Err("case1 idempotent reinstall replaced symlink inode".into());
    }

    // Case 2: Printed export PATH line works in fresh interactive shell(s)
    let shells: &[&str] = if cfg!(target_os = "macos") {
        &["bash", "zsh"]
    } else {
        &["bash"]
    };
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    let path_line = stdout1
        .lines()
        .find(|l| l.starts_with("export PATH="))
        .ok_or("installer did not print export PATH= line")?;
    for shell in shells {
        let exe = find_in_path(shell).ok_or_else(|| format!("missing shell {shell}"))?;
        let settings = base.join(format!("shell-{shell}"));
        fs::create_dir_all(&settings).unwrap();
        let startup = settings.join(if *shell == "zsh" { ".zshrc" } else { ".bashrc" });
        fs::write(&startup, format!("{path_line}\n")).unwrap();
        let mut senv = env1.clone();
        senv.insert("ZDOTDIR".into(), settings.display().to_string());
        senv.insert("HISTFILE".into(), "/dev/null".into());
        let mut cmd = Command::new(exe);
        if *shell == "bash" {
            cmd.args([
                "--noprofile",
                "--rcfile",
                &startup.display().to_string(),
                "-ic",
                "command -v veil; veil --version",
            ]);
        } else {
            cmd.args(["-d", "-ic", "command -v veil; veil --version"]);
        }
        let r = cmd
            .env_clear()
            .envs(&senv)
            .output()
            .map_err(|e| format!("shell {shell}: {e}"))?;
        if !r.status.success() {
            return Err(format!(
                "shell {shell} check failed: {}",
                String::from_utf8_lossy(&r.stderr)
            ));
        }
        let lines: Vec<&str> = std::str::from_utf8(&r.stdout)
            .unwrap_or("")
            .lines()
            .collect();
        if lines != [entry1.display().to_string().as_str(), version.as_str()] {
            return Err(format!("shell {shell} unexpected output: {lines:?}"));
        }
    }

    // Case 3: Default prefix installs under $HOME/.local/bin/veil without touching dotfiles
    let (_, home3, env3) = make_case("case3")?;
    let out3 = Command::new("/bin/sh")
        .args([
            &packet.join("install.sh").display().to_string(),
            "--lang",
            "en",
        ])
        .env_clear()
        .envs(&env3)
        .output()
        .map_err(|e| format!("install case3: {e}"))?;
    if !out3.status.success() || !home3.join(".local/bin/veil").is_symlink() {
        return Err("case3 default prefix install failed".into());
    }
    verify_dotfiles_intact(&home3)?;

    // Case 4: Existing regular file at bin/veil is NEVER replaced (exit 2)
    let (prefix4, home4, env4) = make_case("case4")?;
    fs::create_dir_all(prefix4.join("bin")).unwrap();
    fs::write(prefix4.join("bin/veil"), b"preserve existing CLI").unwrap();
    let out4 = Command::new("/bin/sh")
        .args([
            &packet.join("install.sh").display().to_string(),
            "--prefix",
            &prefix4.display().to_string(),
            "--activate",
        ])
        .env_clear()
        .envs(&env4)
        .output()
        .map_err(|e| format!("install case4: {e}"))?;
    if out4.status.code() != Some(2)
        || fs::read(prefix4.join("bin/veil")).unwrap_or_default() != b"preserve existing CLI"
        || prefix4.join("share").exists()
    {
        return Err("case4 failed to protect existing regular CLI".into());
    }
    verify_dotfiles_intact(&home4)?;

    println!(
        "{}",
        json!({
            "status": "passed",
            "cases": 4,
            "skipped": 0,
            "platform": if cfg!(target_os = "macos") { "Darwin" } else { "Linux" },
            "architecture": std::env::consts::ARCH,
            "packet": "extracted native candidate",
            "interactive_shells": shells,
            "installer_path_excludes": ["cargo", "rustc", "cc", "curl", "sudo"],
        })
    );
    Ok(())
}

#[cfg(not(unix))]
pub fn run_check_cli_install(_root: &Path, _archive: &Path) -> Result<(), String> {
    Err("check-cli-install is Unix-only".into())
}

#[cfg(unix)]
pub fn run_check_cli_onboarding(root: &Path, archive: &Path) -> Result<(), String> {
    let scratch = tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let base = fs::canonicalize(scratch.path()).map_err(|e| format!("canon scratch: {e}"))?;
    let packet = base.join("packet");
    fs::create_dir_all(&packet).map_err(|e| format!("mkdir packet: {e}"))?;
    let _ = extract_verified_packet(root, archive, "veil", &packet)?;

    let tools = base.join("tools");
    build_restricted_tools(
        &tools,
        &[
            "sh",
            "bash",
            "zsh",
            "awk",
            "sha256sum",
            "shasum",
            "od",
            "tr",
            "cut",
            "uname",
            "dirname",
            "readlink",
            "cmp",
            "mkdir",
            "mktemp",
            "cp",
            "mv",
            "ln",
            "sed",
            "git",
        ],
    )?;

    let shells: &[&str] = if cfg!(target_os = "macos") {
        &["bash", "zsh"]
    } else {
        &["bash"]
    };
    for shell in shells {
        if !tools.join(shell).exists() {
            return Err(format!("required shell unavailable: {shell}"));
        }
    }

    let mut results = Vec::new();
    for language in ["ja", "en"] {
        let home = base.join(language);
        fs::create_dir_all(&home).map_err(|e| format!("mkdir home: {e}"))?;
        let prefix = home.join("veil tools");
        let mut env = clean_env();
        env.insert("HOME".into(), home.display().to_string());
        env.insert(
            "XDG_CONFIG_HOME".into(),
            home.join(".config").display().to_string(),
        );
        env.insert("PATH".into(), tools.display().to_string());
        env.insert("LANG".into(), "C".into());
        env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
        env.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
        env.insert("NO_COLOR".into(), "1".into());

        let inst = Command::new("/bin/sh")
            .args([
                &packet.join("install.sh").display().to_string(),
                "--prefix",
                &prefix.display().to_string(),
                "--lang",
                language,
            ])
            .env_clear()
            .envs(&env)
            .output()
            .map_err(|e| format!("onboarding install {language}: {e}"))?;
        if !inst.status.success() {
            return Err(format!(
                "Installer failed ({language}): {}{}",
                String::from_utf8_lossy(&inst.stdout),
                String::from_utf8_lossy(&inst.stderr)
            ));
        }
        let version = String::from_utf8_lossy(
            &Command::new(packet.join("veil"))
                .args(["--lang", "en", "--version"])
                .env_clear()
                .envs(&env)
                .output()
                .map_err(|e| format!("veil --version: {e}"))?
                .stdout,
        )
        .trim()
        .to_owned();
        let inst_out = String::from_utf8_lossy(&inst.stdout);
        let path_line = inst_out
            .lines()
            .find(|l| l.starts_with("export PATH="))
            .ok_or("onboarding installer missing export PATH= line")?;

        for shell in shells {
            let cmd_str = format!(
                "{path_line}\ncommand -v veil\nveil --version\nveil --lang {language} scan --help"
            );
            let mut cmd = Command::new(tools.join(shell));
            if *shell == "bash" {
                cmd.args(["--noprofile", "--norc", "-c", &cmd_str]);
            } else {
                cmd.args(["-d", "-f", "-c", &cmd_str]);
            }
            let child = cmd
                .current_dir(&home)
                .env_clear()
                .envs(&env)
                .output()
                .map_err(|e| format!("onboarding shell {shell}: {e}"))?;
            if !child.status.success() {
                return Err(format!(
                    "onboarding shell {shell} ({language}) failed: {}",
                    String::from_utf8_lossy(&child.stderr)
                ));
            }
            let out_txt = String::from_utf8_lossy(&child.stdout);
            let lines: Vec<&str> = out_txt.lines().collect();
            if lines.first().copied()
                != Some(prefix.join("bin/veil").display().to_string().as_str())
                || lines.get(1).copied() != Some(version.as_str())
            {
                return Err(format!(
                    "onboarding shell {shell} ({language}) version/path mismatch"
                ));
            }
            let guide = if language == "ja" {
                "getting-started.md"
            } else {
                "getting-started.en.md"
            };
            let usage_lbl = if language == "ja" {
                "使い方:"
            } else {
                "Usage:"
            };
            if !out_txt.contains(guide) || !out_txt.contains(usage_lbl) {
                return Err(format!(
                    "onboarding shell {shell} ({language}) help missing guide/usage"
                ));
            }
        }

        let workflow =
            verify_staged_workflow(&prefix.join("bin/veil"), Some(language), Some(&tools))?;
        let guide_path = packet.join("docs/cli").join(if language == "ja" {
            "getting-started.md"
        } else {
            "getting-started.en.md"
        });
        if !guide_path.is_file() {
            return Err(format!(
                "missing guide in archive: {}",
                guide_path.display()
            ));
        }
        results.push(json!({
            "language": language,
            "shells": shells,
            "workflow": workflow,
            "guide_in_archive": true,
        }));
    }

    println!(
        "{}",
        json!({
            "status": "pass",
            "platform": if cfg!(target_os = "macos") { "Darwin" } else { "Linux" },
            "architecture": std::env::consts::ARCH,
            "languages": results,
            "rust_on_path": false,
            "synthetic_only": true,
        })
    );
    Ok(())
}

#[cfg(not(unix))]
pub fn run_check_cli_onboarding(_root: &Path, _archive: &Path) -> Result<(), String> {
    Err("check-cli-onboarding is Unix-only".into())
}
