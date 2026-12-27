//! Local OSS architecture boundary & dependency graph check (replaces `scripts/check_architecture.py`).

use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

pub const SUPPORTED: &[&str] = &["veil-config", "veil-core", "veil-cli"];

const FORBIDDEN: &[&str] = &[
    "reqwest",
    "ureq",
    "hyper",
    "tokio",
    "axum",
    "oauth2",
    "tauri",
    "openssl-sys",
    "libssh2-sys",
];

pub const EXCLUDED_RELEASE_PATHS: &[&str] = &[
    ".private",
    ".design",
    "crates/veil-core/src/breaker.rs",
    "crates/veil-core/src/case",
    "crates/veil-cli/src/commands/detect.rs",
    "crates/veil-cli/src/commands/prove.rs",
    "crates/veil-cli/src/commands/decide.rs",
    "crates/veil-cli/src/commands/case.rs",
    "schemas/attestation_v2.schema.json",
    "schemas/case_ledger_v1.schema.json",
    "schemas/patch_result_v1.schema.json",
    "schemas/remediation_task_v1.schema.json",
    "schemas/vex_export_v1.schema.json",
];

fn allowed_local(pkg: &str) -> &'static [&'static str] {
    match pkg {
        "veil-config" => &[],
        "veil-core" => &["veil-config"],
        "veil-cli" => &["veil-core", "veil-config"],
        _ => &[],
    }
}

pub fn is_forbidden(name: &str) -> bool {
    FORBIDDEN.contains(&name)
        || name.starts_with("sqlx")
        || name.starts_with("tauri-")
        || name.starts_with("veil-telemetry")
}

pub fn check_metadata(metadata: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(pkgs) = metadata.get("packages").and_then(Value::as_array) else {
        return vec!["metadata missing packages array".into()];
    };
    let mut by_id: BTreeMap<&str, &Value> = BTreeMap::new();
    for p in pkgs {
        if let Some(id) = p.get("id").and_then(Value::as_str) {
            by_id.insert(id, p);
        }
    }
    let defaults: BTreeSet<&str> = metadata
        .get("workspace_default_members")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(|id| by_id.get(id))
                .filter_map(|p| p.get("name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let expected: BTreeSet<&str> = SUPPORTED.iter().copied().collect();
    if defaults != expected {
        errors.push(format!(
            "default workspace must be {:?}, found {:?}",
            expected.iter().collect::<Vec<_>>(),
            defaults.iter().collect::<Vec<_>>()
        ));
    }

    for p in pkgs {
        let Some(name) = p.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !SUPPORTED.contains(&name) {
            continue;
        }
        let Some(deps) = p.get("dependencies").and_then(Value::as_array) else {
            continue;
        };
        for dep in deps {
            if dep.get("kind").and_then(Value::as_str) == Some("dev") {
                continue;
            }
            let dep_name = dep.get("name").and_then(Value::as_str).unwrap_or("");
            if is_forbidden(dep_name) {
                errors.push(format!("{name}: forbidden dependency {dep_name}"));
            }
            if dep_name == "git2" {
                let uses_default = dep
                    .get("uses_default_features")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let bad_feat = dep
                    .get("features")
                    .and_then(Value::as_array)
                    .map(|fs| {
                        fs.iter()
                            .filter_map(Value::as_str)
                            .any(|f| matches!(f, "https" | "ssh" | "vendored-openssl"))
                    })
                    .unwrap_or(false);
                if uses_default || bad_feat {
                    errors.push(format!("{name}: Git network transports must be disabled"));
                }
            }
            if dep.get("path").and_then(Value::as_str).is_some()
                && !allowed_local(name).contains(&dep_name)
            {
                errors.push(format!("{name}: forbidden local dependency {dep_name}"));
            }
        }
    }
    errors
}

pub fn check_tree(package: &str, output: &str) -> Vec<String> {
    let mut errors = BTreeSet::new();
    let ver_re = Regex::new(r"\+(\d+)\.(\d+)\.(\d+)").unwrap();
    for line in output.lines() {
        let name = line.split_whitespace().next().unwrap_or("");
        if name == "libgit2-sys" {
            let ok = ver_re.captures(line).and_then(|c| {
                let maj: u32 = c.get(1)?.as_str().parse().ok()?;
                let min: u32 = c.get(2)?.as_str().parse().ok()?;
                let pat: u32 = c.get(3)?.as_str().parse().ok()?;
                Some((maj, min, pat) >= (1, 9, 5))
            });
            if ok != Some(true) {
                errors.insert(format!(
                    "{package}: libgit2 1.9.5 or newer is required for the local pack-reading fix"
                ));
            }
        }
        if is_forbidden(name) || (name.starts_with("veil-") && !SUPPORTED.contains(&name)) {
            errors.insert(format!("{package}: forbidden transitive dependency {name}"));
        }
    }
    errors.into_iter().collect()
}

pub fn check_public_scope(root: &Path) -> Vec<String> {
    let mut errors = Vec::new();
    for name in EXCLUDED_RELEASE_PATHS {
        if root.join(name).exists() {
            errors.push(format!("excluded new release source: {name}"));
        }
    }
    let checks = [
        (
            "crates/veil-core/src/lib.rs",
            r"\bCircuitBreaker\b|pub\s+mod\s+case\b",
        ),
        (
            "crates/veil-cli/src/cli.rs",
            r"\bLegacyCommand\b|\b(?:DetectArgs|ProveArgs|DecideArgs|CaseCommand)\b",
        ),
        (
            "crates/veil-cli/src/main.rs",
            r"Commands::(?:Detect|Prove|Decide|Case|Legacy)\b",
        ),
    ];
    for (rel, pat) in checks {
        let p = root.join(rel);
        if p.is_file() {
            if let Ok(text) = fs::read_to_string(&p) {
                if Regex::new(pat).unwrap().is_match(&text) {
                    errors.push(format!("excluded new release API: {rel}"));
                }
            }
        }
    }
    errors
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_rs_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

fn collect_py_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let ns = name.to_string_lossy();
        if matches!(ns.as_ref(), ".git" | "target" | "node_modules" | ".local") {
            continue;
        }
        if p.is_dir() {
            collect_py_files(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("py") {
            out.push(p);
        }
    }
}

fn run_cargo(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("cargo")
        .args(args)
        .args(["--locked", "--offline"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cargo {:?}: {e}", args))?;
    if !out.status.success() {
        return Err(format!(
            "cargo {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("cargo utf8: {e}"))
}

pub fn run(root: &Path) -> Result<(), String> {
    let mut errors = check_public_scope(root);

    let meta_raw = run_cargo(root, &["metadata", "--format-version", "1", "--no-deps"])?;
    let meta: Value =
        serde_json::from_str(&meta_raw).map_err(|e| format!("parse cargo metadata: {e}"))?;
    errors.extend(check_metadata(&meta));

    for pkg in SUPPORTED {
        let tree = run_cargo(
            root,
            &[
                "tree",
                "-p",
                pkg,
                "--edges",
                "normal,build",
                "--prefix",
                "none",
            ],
        )?;
        errors.extend(check_tree(pkg, &tree));
    }

    let network = Regex::new(
        r"\b(?:reqwest|ureq|oauth2|tauri|sqlx)\s*::|\bstd\s*::\s*net\b|\b(?:TcpStream|UdpSocket|UnixStream)\b",
    )
    .unwrap();
    for pkg in SUPPORTED {
        let mut files = Vec::new();
        collect_rs_files(&root.join("crates").join(pkg).join("src"), &mut files);
        files.sort();
        for p in files {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            if rel == "crates/veil-cli/src/commands/guardian.rs" {
                continue;
            }
            if let Ok(txt) = fs::read_to_string(&p) {
                if network.is_match(&txt) {
                    errors.push(format!("{rel}: network/service code in local profile"));
                }
            }
        }
    }

    // Zero-Python hygiene guard across scripts/ and .github/
    let mut py_hits = Vec::new();
    collect_py_files(&root.join("scripts"), &mut py_hits);
    collect_py_files(&root.join(".github"), &mut py_hits);
    for hit in py_hits {
        let rel = hit
            .strip_prefix(root)
            .unwrap_or(&hit)
            .to_string_lossy()
            .replace('\\', "/");
        errors.push(format!("forbidden Python file in repo tooling: {rel}"));
    }

    let unique: BTreeSet<String> = errors.into_iter().collect();
    if !unique.is_empty() {
        for err in &unique {
            eprintln!("FAIL: {err}");
        }
        return Err(format!("{} architecture check failure(s)", unique.len()));
    }
    println!("architecture: local OSS crate boundaries and dependency graphs passed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_forbidden_deps_and_old_libgit2() {
        let meta = json!({
            "workspace_default_members": ["cfg", "core", "cli"],
            "packages": [
                {"id": "cfg", "name": "veil-config", "dependencies": []},
                {"id": "core", "name": "veil-core", "dependencies": [{"name": "reqwest", "kind": null}]},
                {"id": "cli", "name": "veil-cli", "dependencies": [{"name": "git2", "kind": null, "uses_default_features": true, "features": []}]}
            ]
        });
        let errs = check_metadata(&meta);
        assert!(errs
            .iter()
            .any(|e| e.contains("forbidden dependency reqwest")));
        assert!(errs.iter().any(|e| e.contains("Git network transports")));

        let tree_errs = check_tree("veil-cli", "libgit2-sys v0.18.0+1.9.0\ntokio v1.40.0\n");
        assert!(tree_errs.iter().any(|e| e.contains("libgit2 1.9.5")));
        assert!(tree_errs.iter().any(|e| e.contains("tokio")));
    }

    #[test]
    fn clean_tree_passes() {
        let errs = check_tree("veil-cli", "veil-cli v0.22.2\nlibgit2-sys v0.18.3+1.9.5\n");
        assert!(errs.is_empty());
    }
}
