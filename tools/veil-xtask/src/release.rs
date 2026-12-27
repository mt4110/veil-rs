//! CLI release metadata, document link audit, binary smoke tests, allowlisted bundle/ZIP creation,
//! and extracted archive verification (replaces `scripts/check_cli_release.py` and `scripts/verify_cli_archive.py`).

use crate::binary::{
    check_musl_link_map, check_windows_gnu_link_map, execution_context, inspect_linux_binary,
    inspect_windows_binary,
};
use crate::third_party::{
    check_dependencies, check_rust_version, sha256_bytes, sha256_file, validate, MANIFEST,
};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::tempdir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const PACKAGES: &[&str] = &["veil-config", "veil-core", "veil-cli"];
pub const ALIGNED_PACKAGES: &[&str] = &["veil-config", "veil-core", "veil-cli", "veil-lsp"];

pub const DOCUMENTS: &[&str] = &[
    "README.md",
    "README_EN.md",
    "LICENSE-MIT",
    "LICENSE-APACHE",
    "install.sh",
    "docs/cli/install.md",
    "docs/cli/install.en.md",
    "NOTICE",
    "THIRD_PARTY_NOTICES.md",
    MANIFEST,
    "docs/README.md",
    "docs/SSOT.md",
    "docs/DEVELOPMENT.md",
    "docs/DEVELOPMENT_EN.md",
    "docs/TESTING_SECRETS.md",
    "docs/architecture/local-oss.md",
    "docs/ci/oss-cli-release.md",
    "docs/cli/README.md",
    "docs/cli/getting-started.md",
    "docs/cli/getting-started.en.md",
    "docs/cli/usage-guidelines.md",
    "docs/cli/linux-distribution.md",
    "docs/cli/windows-distribution.md",
    "docs/cli/scan.md",
    "docs/cli/init.md",
    "docs/baseline/usage.md",
    "docs/json-schema.md",
    "docs/security/threat_model.md",
];

pub fn workspace_version(root: &Path) -> Result<String, String> {
    let raw =
        fs::read_to_string(root.join("Cargo.toml")).map_err(|e| format!("read Cargo.toml: {e}"))?;
    let val: toml::Value = toml::from_str(&raw).map_err(|e| format!("parse Cargo.toml: {e}"))?;
    val.get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .ok_or_else(|| "missing [workspace.package].version in Cargo.toml".into())
}

pub fn release_documents(root: &Path) -> Result<Vec<String>, String> {
    let inv = validate(root, false)?;
    let mut docs: Vec<String> = DOCUMENTS.iter().map(|s| (*s).to_owned()).collect();
    if let Some(files) = inv["files"].as_array() {
        for f in files {
            if let Some(p) = f["path"].as_str() {
                docs.push(p.to_owned());
            }
        }
    }
    Ok(docs)
}

pub fn regular_document(root: &Path, name: &str) -> Result<PathBuf, String> {
    let root = fs::canonicalize(root).map_err(|e| format!("canonicalize root: {e}"))?;
    let path = root.join(name);
    let mut cur = path.as_path();
    while cur != root {
        if let Ok(meta) = fs::symlink_metadata(cur) {
            if meta.file_type().is_symlink() {
                return Err(format!("symlink in release document: {name}"));
            }
        }
        let Some(p) = cur.parent() else {
            break;
        };
        cur = p;
    }
    let meta = fs::metadata(&path).map_err(|_| format!("missing release document: {name}"))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!("missing release document: {name}"));
    }
    let resolved =
        fs::canonicalize(&path).map_err(|_| format!("missing release document: {name}"))?;
    if resolved != path {
        return Err(format!("redirected release document: {name}"));
    }
    Ok(path)
}

fn strip_fenced_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    for line in text.lines() {
        let trimmed = line.trim_start_matches(' ');
        if let Some((fch, flen)) = fence {
            let count = trimmed.chars().take_while(|&c| c == fch).count();
            if count >= flen && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        let tick_count = trimmed.chars().take_while(|&c| c == '`').count();
        let tilde_count = trimmed.chars().take_while(|&c| c == '~').count();
        if tick_count >= 3 {
            fence = Some(('`', tick_count));
            continue;
        }
        if tilde_count >= 3 {
            fence = Some(('~', tilde_count));
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(val) = u8::from_str_radix(hex, 16) {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn posix_normpath(base_dir: &str, target: &str) -> String {
    let joined = if base_dir.is_empty() || base_dir == "." {
        target.to_owned()
    } else {
        format!("{base_dir}/{target}")
    };
    let mut stack: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.is_empty() || stack.last() == Some(&"..") {
                    stack.push("..");
                } else {
                    stack.pop();
                }
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

pub fn document_links(text: &str) -> Result<Vec<String>, String> {
    let mut cleaned = strip_fenced_code(text);
    let inline_code = Regex::new(r"`[^`\n]*`").unwrap();
    cleaned = inline_code.replace_all(&cleaned, "").into_owned();
    let html_comment = Regex::new(r"(?s)<!--.*?-->").unwrap();
    cleaned = html_comment.replace_all(&cleaned, "").into_owned();

    let ref_re = Regex::new(r"(?m)^ *\[([^\]]+)\]: *<?([^ >\n]+)>?").unwrap();
    let mut refs: BTreeMap<String, String> = BTreeMap::new();
    for cap in ref_re.captures_iter(&cleaned) {
        let k = cap.get(1).unwrap().as_str().trim().to_lowercase();
        let v = cap.get(2).unwrap().as_str().to_owned();
        refs.insert(k, v);
    }

    let inline_re =
        Regex::new(r#"!?\[[^\]\n]*\]\( *<?([^ >)\n]+)>?(?: +["'][^\n]*?["'])? *\)"#).unwrap();
    let mut links: Vec<String> = inline_re
        .captures_iter(&cleaned)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_owned()))
        .collect();
    let stripped_inline = inline_re.replace_all(&cleaned, "");
    if stripped_inline.contains("](") {
        return Err("unsupported or malformed inline Markdown link".into());
    }

    let ref_use_re = Regex::new(r"!?\[([^\]\n]+)\]\[([^\]\n]*)\]").unwrap();
    for cap in ref_use_re.captures_iter(&cleaned) {
        let label = cap.get(1).unwrap().as_str();
        let key_raw = cap.get(2).unwrap().as_str();
        let key = if key_raw.is_empty() { label } else { key_raw }
            .trim()
            .to_lowercase();
        let Some(target) = refs.get(&key) else {
            return Err(format!("undefined Markdown link reference: {key}"));
        };
        links.push(target.clone());
    }
    links.extend(refs.values().cloned());

    let html_attr = Regex::new(r#"(?i)\b(?:href|src)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap();
    for cap in html_attr.captures_iter(&cleaned) {
        if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
            links.push(m.as_str().to_owned());
        }
    }
    Ok(links)
}

pub fn check_document_links(root: &Path) -> Result<(), String> {
    let documents = release_documents(root)?;
    let allowed: BTreeSet<String> = documents.iter().cloned().collect();
    let mut notice_targets = BTreeSet::new();
    let id_re = Regex::new(r#"(?:id|name)=["']([^"']+)["']"#).unwrap();
    let heading_re = Regex::new(r"(?m)^ {0,3}#{1,6} +(.+?) *#* *$").unwrap();
    let tag_re = Regex::new(r"<[^>]+>").unwrap();

    for name in &documents {
        let path = regular_document(root, name)?;
        if !name.ends_with(".md") {
            continue;
        }
        let text =
            fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        for raw_link in document_links(&text)? {
            let link = html_unescape(&raw_link);
            if link.starts_with("http://")
                || link.starts_with("https://")
                || link.starts_with("mailto:")
            {
                continue;
            }
            if link.contains("://") || link.contains('?') {
                return Err(format!("unsupported bundle link in {name}: {raw_link}"));
            }
            let (path_part, fragment) = match link.split_once('#') {
                Some((p, f)) => (p, Some(f)),
                None => (link.as_str(), None),
            };
            if path_part.contains(':') {
                return Err(format!("unsupported bundle link in {name}: {raw_link}"));
            }
            let target = percent_decode(path_part);
            if target.contains('\\') || target.starts_with('/') {
                return Err(format!("absolute bundle link in {name}: {raw_link}"));
            }
            let base_dir = Path::new(name)
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let relative = if target.is_empty() {
                name.clone()
            } else {
                posix_normpath(&base_dir, &target)
            };
            if !allowed.contains(&relative) {
                return Err(format!(
                    "bundle link leaves the document allowlist: {name} -> {raw_link}"
                ));
            }
            let target_path = regular_document(root, &relative)?;
            if name == "THIRD_PARTY_NOTICES.md" {
                notice_targets.insert(relative.clone());
            }
            if let Some(frag) = fragment {
                let content_raw = fs::read_to_string(&target_path)
                    .map_err(|e| format!("read {}: {e}", target_path.display()))?;
                let content = strip_fenced_code(&content_raw);
                let mut anchors = BTreeSet::new();
                for cap in id_re.captures_iter(&content) {
                    anchors.insert(cap.get(1).unwrap().as_str().to_owned());
                }
                let mut seen: BTreeMap<String, usize> = BTreeMap::new();
                for cap in heading_re.captures_iter(&content) {
                    let h = tag_re
                        .replace_all(cap.get(1).unwrap().as_str(), "")
                        .trim()
                        .to_lowercase();
                    let slug: String = h
                        .chars()
                        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' '))
                        .map(|c| if c == ' ' { '-' } else { c })
                        .collect();
                    let idx = *seen.get(&slug).unwrap_or(&0);
                    seen.insert(slug.clone(), idx + 1);
                    if idx == 0 {
                        anchors.insert(slug);
                    } else {
                        anchors.insert(format!("{slug}-{idx}"));
                    }
                }
                if !anchors.contains(&percent_decode(frag)) {
                    return Err(format!("missing bundle anchor: {name} -> {raw_link}"));
                }
            }
        }
    }

    let static_docs: BTreeSet<String> = DOCUMENTS.iter().map(|s| (*s).to_owned()).collect();
    let mut required: BTreeSet<String> = allowed.difference(&static_docs).cloned().collect();
    required.insert("NOTICE".into());
    required.insert(MANIFEST.into());
    if !required.is_subset(&notice_targets) {
        return Err(
            "third-party index must link every license, source archive, NOTICE and manifest".into(),
        );
    }
    Ok(())
}

pub fn check_macos_linkage(output: &str) -> Result<(), String> {
    let lines: Vec<&str> = output.lines().collect();
    if lines.len() < 2 || !lines[0].ends_with(':') {
        return Err("could not read standalone macOS dependency information".into());
    }
    for line in &lines[1..] {
        let dep = line
            .trim()
            .split(" (compatibility version")
            .next()
            .unwrap_or("");
        if !dep.is_empty() && !dep.starts_with("/usr/lib/") && !dep.starts_with("/System/Library/")
        {
            return Err(format!(
                "standalone macOS CLI has a non-system dependency: {dep}"
            ));
        }
    }
    Ok(())
}

pub fn check_metadata(root: &Path) -> Result<String, String> {
    let cargo_raw =
        fs::read_to_string(root.join("Cargo.toml")).map_err(|e| format!("read Cargo.toml: {e}"))?;
    let cargo_toml: toml::Value =
        toml::from_str(&cargo_raw).map_err(|e| format!("parse Cargo.toml: {e}"))?;
    let ws_pkg = cargo_toml
        .get("workspace")
        .and_then(|w| w.get("package"))
        .ok_or("Cargo.toml missing [workspace.package]")?;
    let version = ws_pkg
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or("missing workspace version")?
        .to_owned();
    let ws_rust_ver = ws_pkg
        .get("rust-version")
        .and_then(|v| v.as_str())
        .ok_or("missing workspace rust-version")?;

    for name in ALIGNED_PACKAGES {
        let raw = fs::read_to_string(root.join("crates").join(name).join("Cargo.toml"))
            .map_err(|e| format!("read crates/{name}/Cargo.toml: {e}"))?;
        let val: toml::Value =
            toml::from_str(&raw).map_err(|e| format!("parse crates/{name}/Cargo.toml: {e}"))?;
        let pkg = val
            .get("package")
            .ok_or_else(|| format!("{name}: missing [package]"))?;
        if pkg.get("version").and_then(|v| v.as_str()) != Some(version.as_str()) {
            return Err(format!("{name}: version differs from workspace {version}"));
        }
        let inherits_rv = pkg
            .get("rust-version")
            .and_then(|v| v.get("workspace"))
            .and_then(|v| v.as_bool())
            == Some(true);
        if !inherits_rv {
            return Err(format!("{name}: must inherit workspace rust-version"));
        }
    }

    let nix_text =
        fs::read_to_string(root.join("flake.nix")).map_err(|e| format!("read flake.nix: {e}"))?;
    let nix_re = Regex::new(r#"pname\s*=\s*"veil";\s*version\s*=\s*"([^"\n]+)";"#).unwrap();
    let nix_vers: Vec<&str> = nix_re
        .captures_iter(&nix_text)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect();
    if nix_vers != [version.as_str()] {
        return Err("Nix CLI version differs from workspace".into());
    }

    let tc_raw = fs::read_to_string(root.join("rust-toolchain.toml"))
        .map_err(|e| format!("read rust-toolchain.toml: {e}"))?;
    let tc_toml: toml::Value =
        toml::from_str(&tc_raw).map_err(|e| format!("parse rust-toolchain.toml: {e}"))?;
    let channel = tc_toml
        .get("toolchain")
        .and_then(|t| t.get("channel"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if channel != ws_rust_ver {
        return Err("rust-toolchain and workspace rust-version differ".into());
    }

    check_document_links(root)?;
    Ok(version)
}

pub fn check_binary(
    binary: &Path,
    version: &str,
    windows_runner: Option<&str>,
) -> Result<(), String> {
    let binary = fs::canonicalize(binary)
        .map_err(|e| format!("canonicalize binary {}: {e}", binary.display()))?;
    if binary.file_name().and_then(|s| s.to_str()) == Some("veil.exe") {
        let _ = inspect_windows_binary(&binary)?;
    } else if cfg!(target_os = "macos") {
        let out = Command::new("otool")
            .args(["-L", &binary.display().to_string()])
            .output()
            .map_err(|e| format!("otool -L: {e}"))?;
        if !out.status.success() {
            return Err("otool -L failed".into());
        }
        check_macos_linkage(&String::from_utf8_lossy(&out.stdout))?;
    }

    let scratch = tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let root = scratch.path();

    let run_cli = |args: &[&str]| -> Result<(i32, String, String), String> {
        let mut cmd = if let Some(runner) = windows_runner {
            let mut c = Command::new(runner);
            c.arg(&binary);
            c
        } else {
            Command::new(&binary)
        };
        cmd.args(args).current_dir(root);
        for key in [
            "VEIL_REMOTE_RULES_URL",
            "VEIL_ORG_CONFIG",
            "VEIL_USER_CONFIG",
            "VEIL_ORG_RULES",
            "VEIL_FAIL_SCORE",
        ] {
            cmd.env_remove(key);
        }
        cmd.env("XDG_CONFIG_HOME", root.join("settings"));
        let out = cmd
            .output()
            .map_err(|e| format!("exec veil {:?}: {e}", args))?;
        Ok((
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    };

    let (rc, out, _) = run_cli(&["--version"])?;
    if rc != 0 || out.trim() != format!("veil {version}") {
        return Err("release binary version mismatch".into());
    }

    let (rc, help_out, _) = run_cli(&["--help"])?;
    let commands: BTreeSet<&str> = help_out
        .lines()
        .filter(|l| l.starts_with("  "))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    let has_required = commands.contains("scan") && commands.contains("verify");
    let has_excluded = ["detect", "prove", "decide", "case", "guardian", "legacy"]
        .iter()
        .any(|c| commands.contains(c));
    if rc != 0 || !has_required || has_excluded {
        return Err("release binary must use the default local OSS profile".into());
    }

    let (rc, ver_out, _) = run_cli(&["verify", "missing.zip", "--format", "json"])?;
    let ver_json: Value =
        serde_json::from_str(&ver_out).map_err(|_| "verify missing.zip non-JSON".to_owned())?;
    if rc != 2 || ver_json.get("status").and_then(Value::as_str) != Some("INVALID") {
        return Err("release binary must preserve existing v1 verification".into());
    }

    let token = format!("AKIA{}", "A".repeat(16));
    fs::write(
        root.join("sample.txt"),
        format!("private-neighbor-marker\naws_key={token}\n"),
    )
    .map_err(|e| format!("write sample.txt: {e}"))?;

    let (rc, scan_out, _) = run_cli(&[
        "scan",
        "sample.txt",
        "--format",
        "json",
        "--mask-mode",
        "redact",
    ])?;
    if rc != 0 {
        return Err("release scan failed".into());
    }
    let report: Value =
        serde_json::from_str(&scan_out).map_err(|_| "release JSON scan invalid JSON".to_owned())?;
    if report["schemaVersion"].as_str() != Some("veil-v1")
        || report["summary"]["scanned_files"].as_u64() != Some(1)
        || report["findings"].as_array().is_none_or(Vec::is_empty)
    {
        return Err("release JSON scan contract failed".into());
    }
    if scan_out.contains(&token) || scan_out.contains("private-neighbor-marker") {
        return Err("release JSON exposes raw data".into());
    }
    if root.join(".veil").exists() {
        return Err("normal scan unexpectedly created governance state".into());
    }

    let (rc, fail_out, _) = run_cli(&[
        "scan",
        "sample.txt",
        "--format",
        "json",
        "--mask-mode",
        "redact",
        "--fail-on-findings",
        "1",
    ])?;
    if rc != 1 || fail_out.contains(&token) {
        return Err("release binary must fail the finding threshold with masked output".into());
    }

    fs::write(root.join("safe.toml"), "").map_err(|e| format!("write safe.toml: {e}"))?;
    fs::write(root.join("plain.toml"), "[output]\nmask_mode = \"plain\"\n")
        .map_err(|e| format!("write plain.toml: {e}"))?;

    let cases: &[(&str, &[&str], bool)] = &[
        ("safe.toml", &[], false),
        ("safe.toml", &["--mask-mode", "redact"], false),
        ("safe.toml", &["--mask-mode", "partial"], false),
        ("safe.toml", &["--unsafe"], true),
        ("safe.toml", &["--mask-mode", "plain"], true),
        ("plain.toml", &[], false),
        ("plain.toml", &["--mask-mode", "redact"], false),
    ];
    for fmt in ["text", "json", "html", "md", "markdown", "table"] {
        for &(cfg_name, extra, reveal_raw) in cases {
            let mut argv = vec![
                "--config",
                cfg_name,
                "scan",
                "sample.txt",
                "--format",
                fmt,
                "--no-color",
                "--fail-on-findings",
                "1",
            ];
            argv.extend_from_slice(extra);
            let (rc, stdout, stderr) = run_cli(&argv)?;
            let expected_exit = if cfg_name == "plain.toml" { 2 } else { 1 };
            let valid_report = if expected_exit == 1 {
                stdout.contains("creds.aws.access_key_id")
            } else {
                stdout.is_empty()
            };
            if rc != expected_exit
                || !valid_report
                || stdout.contains(&token) != reveal_raw
                || stderr.contains(&token)
            {
                return Err(format!(
                    "release output masking contract failed: {fmt}, {cfg_name}, {extra:?}"
                ));
            }
        }
    }

    let (rc, miss_out, _) = run_cli(&["scan", "missing", "--format", "json"])?;
    if rc != 2 || !miss_out.is_empty() {
        return Err("release binary must reject missing paths".into());
    }
    Ok(())
}

pub fn bundle_files(binary_name: &str, root: &Path) -> Result<BTreeSet<String>, String> {
    if !matches!(binary_name, "veil" | "veil.exe") {
        return Err("unsupported bundle binary name".into());
    }
    let mut set: BTreeSet<String> = release_documents(root)?.into_iter().collect();
    set.insert(binary_name.to_owned());
    set.insert("SHA256SUMS".to_owned());
    Ok(set)
}

fn walk_bundle(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let p = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| format!("file_type {}: {e}", p.display()))?;
        out.push(p.clone());
        if ft.is_dir() && !ft.is_symlink() {
            walk_bundle(&p, out)?;
        }
    }
    Ok(())
}

pub fn check_bundle(root: &Path, binary_name: &str) -> Result<(), String> {
    let allowed = bundle_files(binary_name, root)?;
    let mut dirs = BTreeSet::new();
    for name in &allowed {
        let mut p = Path::new(name);
        while let Some(parent) = p.parent() {
            let s = parent.to_string_lossy().replace('\\', "/");
            if s.is_empty() || s == "." {
                break;
            }
            dirs.insert(s);
            p = parent;
        }
    }

    let mut entries = Vec::new();
    walk_bundle(root, &mut entries)?;
    let mut actual = BTreeSet::new();
    for p in entries {
        let name = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        let meta = fs::symlink_metadata(&p)
            .map_err(|e| format!("symlink_metadata {}: {e}", p.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("symlink in bundle: {name}"));
        }
        if meta.is_dir() && dirs.contains(&name) {
            continue;
        }
        if !meta.is_file() || !allowed.contains(&name) {
            return Err(format!("unapproved bundle entry: {name}"));
        }
        actual.insert(name);
    }
    if actual != allowed {
        return Err("bundle file set does not match the allowlist".into());
    }
    check_document_links(root)?;

    let sums_txt =
        fs::read_to_string(root.join("SHA256SUMS")).map_err(|e| format!("read SHA256SUMS: {e}"))?;
    let mut expected_entries = allowed.clone();
    expected_entries.remove("SHA256SUMS");
    let mut sums: BTreeMap<String, String> = BTreeMap::new();
    for line in sums_txt.lines() {
        let Some((digest, name)) = line.split_once("  ") else {
            return Err("invalid bundle checksum entry".into());
        };
        if !expected_entries.contains(name) || sums.contains_key(name) {
            return Err("invalid bundle checksum entry".into());
        }
        sums.insert(name.to_owned(), digest.to_owned());
    }
    if sums.len() != expected_entries.len() {
        return Err("incomplete bundle checksums".into());
    }
    for (name, expected_digest) in &sums {
        if sha256_file(&root.join(name))? != *expected_digest {
            return Err(format!("bundle checksum mismatch: {name}"));
        }
    }
    Ok(())
}

pub fn build_bundle(root: &Path, binary: &Path, output: &Path) -> Result<(), String> {
    check_document_links(root)?;
    let mut sources: BTreeMap<String, PathBuf> = BTreeMap::new();
    for name in release_documents(root)? {
        sources.insert(name.clone(), regular_document(root, &name)?);
    }
    let binary_name = if binary.extension().and_then(|s| s.to_str()) == Some("exe") {
        "veil.exe"
    } else {
        "veil"
    };
    let bmeta = fs::symlink_metadata(binary)
        .map_err(|e| format!("stat binary {}: {e}", binary.display()))?;
    if bmeta.file_type().is_symlink() || !bmeta.is_file() {
        return Err("bundle binary must be a regular file".into());
    }
    sources.insert(binary_name.to_owned(), binary.to_path_buf());

    if output.exists() {
        return Err(format!(
            "bundle output already exists: {}",
            output.display()
        ));
    }
    fs::create_dir_all(output).map_err(|e| format!("create bundle dir: {e}"))?;

    let mut sums = String::new();
    for (name, src) in &sources {
        let dest = output.join(name);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::copy(src, &dest).map_err(|e| format!("copy {name}: {e}"))?;
        let digest = sha256_file(&dest)?;
        sums.push_str(&format!("{digest}  {name}\n"));
    }
    fs::write(output.join("SHA256SUMS"), sums).map_err(|e| format!("write SHA256SUMS: {e}"))?;
    check_bundle(output, binary_name)
}

pub fn build_archive(bundle: &Path, binary_name: &str, output: &Path) -> Result<(), String> {
    check_bundle(bundle, binary_name)?;
    let canon_bundle = fs::canonicalize(bundle).map_err(|e| format!("canonicalize bundle: {e}"))?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir archive parent: {e}"))?;
        }
    }
    let resolved_out = fs::canonicalize(output.parent().unwrap_or(Path::new(".")))
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(output.file_name().unwrap_or_default());
    if resolved_out.starts_with(&canon_bundle) {
        return Err("archive output must be outside the staged bundle".into());
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|e| format!("create archive {}: {e}", output.display()))?;
    let mut writer = ZipWriter::new(file);
    for name in bundle_files(binary_name, bundle)? {
        let src = bundle.join(&name);
        #[cfg(unix)]
        let mode = fs::metadata(&src)
            .map(|m| m.permissions().mode())
            .unwrap_or(0o644);
        #[cfg(not(unix))]
        let mode = if name == binary_name { 0o755 } else { 0o644 };
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(mode);
        writer
            .start_file(&name, opts)
            .map_err(|e| format!("zip start_file {name}: {e}"))?;
        let data = fs::read(&src).map_err(|e| format!("read {name}: {e}"))?;
        writer
            .write_all(&data)
            .map_err(|e| format!("zip write {name}: {e}"))?;
    }
    writer.finish().map_err(|e| format!("zip finish: {e}"))?;
    Ok(())
}

pub fn extract_verified_packet(
    root: &Path,
    archive_path: &Path,
    binary_name: &str,
    dest: &Path,
) -> Result<usize, String> {
    let allowed = bundle_files(binary_name, root)?;
    let lower: BTreeSet<String> = allowed.iter().map(|s| s.to_lowercase()).collect();
    if lower.len() != allowed.len() {
        return Err("bundle paths collide on case-insensitive filesystems".into());
    }
    let ameta = fs::symlink_metadata(archive_path)
        .map_err(|e| format!("stat archive {}: {e}", archive_path.display()))?;
    if ameta.file_type().is_symlink() || !ameta.is_file() {
        return Err("archive must be a regular file".into());
    }
    let file = File::open(archive_path).map_err(|e| format!("open archive: {e}"))?;
    let mut zip = ZipArchive::new(file).map_err(|e| format!("open zip: {e}"))?;
    let mut seen = BTreeSet::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|e| format!("zip entry {i}: {e}"))?;
        let ename = entry
            .name()
            .map_err(|e| format!("zip entry name {i}: {e}"))?
            .into_owned();
        if !seen.insert(ename) {
            return Err("ZIP file set does not match the allowlist".into());
        }
    }
    if seen != allowed {
        return Err("ZIP file set does not match the allowlist".into());
    }

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("zip entry {i}: {e}"))?;
        let name = entry
            .name()
            .map_err(|e| format!("zip entry name {i}: {e}"))?
            .into_owned();
        if entry.encrypted() {
            return Err(format!(
                "ZIP entry must be an unencrypted regular file: {name}"
            ));
        }
        let mode = entry.unix_mode().unwrap_or(0);
        let fmt = mode & 0o170000;
        if fmt != 0 && fmt != 0o100000 {
            return Err(format!(
                "ZIP entry must be an unencrypted regular file: {name}"
            ));
        }
        let limit: u64 = if name == binary_name {
            128 * 1024 * 1024
        } else if name == "SHA256SUMS" {
            256 * 1024
        } else {
            fs::metadata(regular_document(root, &name)?)
                .map(|m| m.len())
                .unwrap_or(0)
        };
        if entry.size() == 0 || entry.size() > limit {
            return Err(format!("invalid ZIP entry size: {name}"));
        }
        if !matches!(
            entry.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        ) {
            return Err(format!("unsupported ZIP compression: {name}"));
        }
        let target = dest.join(&name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("create extracted {name}: {e}"))?;
        let mut buf = Vec::with_capacity(entry.size() as usize);
        entry
            .read_to_end(&mut buf)
            .map_err(|e| format!("read zip {name}: {e}"))?;
        out.write_all(&buf)
            .map_err(|e| format!("write extracted {name}: {e}"))?;

        #[cfg(unix)]
        if name == binary_name {
            if (mode & 0o100) == 0 {
                return Err("ZIP CLI has lost its executable permission".into());
            }
            fs::set_permissions(&target, fs::Permissions::from_mode(mode & 0o777))
                .map_err(|e| format!("chmod extracted {name}: {e}"))?;
        }
    }
    check_bundle(dest, binary_name)?;
    Ok(seen.len())
}

fn host_platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Darwin"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else {
        "Linux"
    }
}

fn host_machine_name() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => {
            if cfg!(target_os = "macos") {
                "arm64"
            } else {
                "aarch64"
            }
        }
        other => other,
    }
}

fn collect_files_rec(dir: &Path, root: &Path, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_files_rec(&p, root, out);
        } else if p.is_file() {
            if let Ok(rel) = p.strip_prefix(root) {
                out.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

pub fn source_fingerprint(root: &Path) -> Result<String, String> {
    let mut names: BTreeSet<String> = release_documents(root)?.into_iter().collect();
    for f in [
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        "flake.nix",
        "crates/veil-lsp/Cargo.toml",
        "tools/veil-xtask/Cargo.toml",
        "tools/veil-xtask/Cargo.lock",
    ] {
        if root.join(f).is_file() {
            names.insert(f.to_owned());
        }
    }
    for pkg in PACKAGES {
        names.insert(format!("crates/{pkg}/Cargo.toml"));
        collect_files_rec(&root.join("crates").join(pkg).join("src"), root, &mut names);
        collect_files_rec(
            &root.join("crates").join(pkg).join("tests"),
            root,
            &mut names,
        );
        let build_rs = format!("crates/{pkg}/build.rs");
        if root.join(&build_rs).is_file() {
            names.insert(build_rs);
        }
    }
    collect_files_rec(&root.join("crates/veil/rules"), root, &mut names);
    collect_files_rec(&root.join("tools/veil-xtask/src"), root, &mut names);
    collect_files_rec(&root.join(".github/workflows"), root, &mut names);
    if root.join(".gitattributes").is_file() {
        names.insert(".gitattributes".into());
    }

    let mut hasher = Sha256::new();
    for name in names {
        let p = regular_document(root, &name)?;
        let bytes = fs::read(&p).map_err(|e| format!("read {name}: {e}"))?;
        let file_digest = Sha256::digest(&bytes);
        hasher.update(name.as_bytes());
        hasher.update([0u8]);
        hasher.update(file_digest);
    }
    let out = hasher.finalize();
    Ok(sha256_bytes(&out).len().min(0).to_string().replace('0', "")
        + &out.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

pub fn run_check_cli_release(
    root: &Path,
    binary: Option<&Path>,
    bundle: Option<&Path>,
    archive: Option<&Path>,
) -> Result<(), String> {
    if bundle.is_some() && binary.is_none() {
        return Err("--bundle requires --binary".into());
    }
    if archive.is_some() && bundle.is_none() {
        return Err("--archive requires --bundle and --binary".into());
    }
    let version = check_metadata(root)?;
    check_dependencies(root)?;
    if let Some(bin) = binary {
        check_binary(bin, &version, None)?;
    }
    if let Some(bnd) = bundle {
        let rustc = Command::new("rustc")
            .arg("--version")
            .output()
            .map_err(|e| format!("rustc --version: {e}"))?;
        if !rustc.status.success() {
            return Err("rustc --version failed".into());
        }
        let rv = String::from_utf8_lossy(&rustc.stdout)
            .split_whitespace()
            .nth(1)
            .unwrap_or("")
            .to_owned();
        check_rust_version(root, &rv)?;
        build_bundle(root, binary.unwrap(), bnd)?;
    }
    if let Some(arc) = archive {
        let bname = if binary.unwrap().extension().and_then(|s| s.to_str()) == Some("exe") {
            "veil.exe"
        } else {
            "veil"
        };
        build_archive(bundle.unwrap(), bname, arc)?;
    }
    println!("CLI release checks passed: {version}");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn run_verify_cli_archive(
    root: &Path,
    archive: &Path,
    binary_name: &str,
    report_path: Option<&Path>,
    require_static: bool,
    link_map: Option<&Path>,
    execution_mode: &str,
    execution_host_arch: Option<&str>,
    emulator: Option<&str>,
    wine_runner: Option<&str>,
    windows_gnu_link_map: Option<&Path>,
) -> Result<(), String> {
    if require_static != link_map.is_some() {
        return Err("--require-static and --link-map must be supplied together".into());
    }
    let version = check_metadata(root)?;
    check_dependencies(root)?;
    let rustc_out = Command::new("rustc")
        .arg("-vV")
        .output()
        .map_err(|e| format!("rustc -vV: {e}"))?;
    if !rustc_out.status.success() {
        return Err("rustc -vV failed".into());
    }
    let rustc_str = String::from_utf8_lossy(&rustc_out.stdout).into_owned();
    let rustc_ver = rustc_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("");
    check_rust_version(root, rustc_ver)?;
    if require_static && rustc_ver != "1.92.0" {
        return Err(
            "musl runtime packet is reviewed for Rust 1.92.0; refresh before changing compiler"
                .into(),
        );
    }
    if wine_runner.is_some() && execution_mode != "emulated" {
        return Err("Wine must not be recorded as native Windows execution".into());
    }
    let mut windows_runtime: Option<Value> = None;
    let mut windows_link_map_sha: Option<String> = None;
    if let Some(wlm) = windows_gnu_link_map {
        if binary_name != "veil.exe" || require_static || rustc_ver != "1.92.0" {
            return Err("Windows GNU runtime audit requires Windows PE and Rust 1.92.0".into());
        }
        let inv = validate(root, false)?;
        let ids: BTreeSet<&str> = inv["native_components"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x["id"].as_str()).collect())
            .unwrap_or_default();
        if !ids.contains("mingw-w64-12.0.0") || !ids.contains("gcc-runtime-14.2.0") {
            return Err("Windows GNU runtime license packet is missing".into());
        }
        let wmeta = fs::symlink_metadata(wlm).map_err(|e| format!("stat link map: {e}"))?;
        if wmeta.file_type().is_symlink() || !wmeta.is_file() {
            return Err("Windows GNU link map must be a regular file".into());
        }
        let txt = fs::read_to_string(wlm).map_err(|e| format!("read win link map: {e}"))?;
        windows_runtime = Some(check_windows_gnu_link_map(&txt)?);
        windows_link_map_sha = Some(sha256_file(wlm)?);
    }

    if wine_runner.is_some() && (binary_name != "veil.exe" || !cfg!(target_os = "linux")) {
        return Err("Wine verification requires a Windows binary and a Linux host".into());
    }
    if require_static && (binary_name == "veil.exe" || !cfg!(target_os = "linux")) {
        return Err("static Linux verification requires a Linux ELF on a Linux host".into());
    }

    let scratch = tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let extracted = scratch.path();
    let entry_count = extract_verified_packet(root, archive, binary_name, extracted)?;
    for name in release_documents(root)? {
        let a =
            fs::read(extracted.join(&name)).map_err(|e| format!("read extracted {name}: {e}"))?;
        let b = fs::read(root.join(&name)).map_err(|e| format!("read source {name}: {e}"))?;
        if a != b {
            return Err(format!(
                "ZIP document differs from the current candidate: {name}"
            ));
        }
    }

    let bin_path = extracted.join(binary_name);
    let windows = if binary_name == "veil.exe" {
        Some(inspect_windows_binary(&bin_path)?)
    } else {
        None
    };
    check_binary(&bin_path, &version, wine_runner)?;
    let inventory = validate(extracted, false)?;
    let linux = if cfg!(target_os = "linux") && windows.is_none() {
        Some(inspect_linux_binary(&bin_path, require_static)?)
    } else {
        None
    };
    if require_static {
        let nids: BTreeSet<&str> = inventory["native_components"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x["id"].as_str()).collect())
            .unwrap_or_default();
        if !nids.contains("musl-1.2.3") || !nids.contains("llvm-libunwind-rust-1.92.0") {
            return Err("static Linux runtime license packet is missing".into());
        }
    }

    let platform_str = host_platform_name();
    let arch_str = host_machine_name();
    let bin_machine = windows
        .as_ref()
        .and_then(|w| w["machine"].as_str())
        .or_else(|| linux.as_ref().and_then(|l| l["elf_machine"].as_str()));

    let mut exec = if wine_runner.is_some() {
        if platform_str != "Linux" || windows.is_none() || execution_mode != "emulated" {
            return Err("Wine run requires Linux, PE and explicit emulated mode".into());
        }
        let mut r = execution_context(
            execution_mode,
            arch_str,
            bin_machine,
            execution_host_arch,
            emulator,
        )?;
        r["compatibility_layer"] = json!("Wine");
        r["windows_native"] = json!(false);
        r
    } else {
        if windows.is_some() && platform_str != "Windows" {
            return Err(
                "Windows-native verification requires a Windows host or explicit Wine runner"
                    .into(),
            );
        }
        let mut r = execution_context(
            execution_mode,
            arch_str,
            bin_machine,
            execution_host_arch,
            emulator,
        )?;
        if windows.is_some() {
            r["windows_native"] = json!(execution_mode == "native");
        }
        r
    };
    let _ = &mut exec;

    let mut report = json!({
        "schemaVersion": "veil-archive-check-v1",
        "status": "passed",
        "version": version,
        "platform": platform_str,
        "architecture": arch_str,
        "archive_sha256": sha256_file(archive)?,
        "binary_sha256": sha256_file(&bin_path)?,
        "archive_entries": entry_count,
        "checksum_entries": entry_count - 1,
        "third_party_packages": inventory["packages"].as_array().map_or(0, Vec::len),
        "third_party_payloads": inventory["files"].as_array().map_or(0, Vec::len),
        "native_components": inventory["native_components"].as_array().map_or(0, Vec::len),
        "linux_elf": linux,
        "windows_pe": windows,
        "checks": [
            "exact ZIP file set",
            "regular entries and executable permission",
            "SHA256SUMS",
            "license originals and source checksums",
            "document and attribution links",
            "documents match current source",
            "extracted CLI execution"
        ],
        "execution": exec,
        "rustc": rustc_str.trim(),
        "source_fingerprint": source_fingerprint(root)?,
    });

    if let Some(wr) = windows_runtime {
        report["windows_runtime"] = wr;
        report["windows_link_map_sha256"] = json!(windows_link_map_sha);
    }
    if let Some(lm) = link_map {
        let meta = fs::symlink_metadata(lm).map_err(|e| format!("stat link map: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("link map must be a regular file".into());
        }
        let lm_txt = fs::read_to_string(lm).map_err(|e| format!("read link map: {e}"))?;
        report["static_runtime"] = check_musl_link_map(&lm_txt)?;
        report["link_map_sha256"] = json!(sha256_file(lm)?);
    }

    if let Ok(rev) = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
    {
        if rev.status.success() {
            let dirty = Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(root)
                .output()
                .map(|o| !o.stdout.is_empty())
                .unwrap_or(false);
            report["source_revision"] = json!(String::from_utf8_lossy(&rev.stdout).trim());
            report["source_worktree_dirty"] = json!(dirty);
        }
    }

    if let Some(rp) = report_path {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(rp)
            .map_err(|e| format!("create report {}: {e}", rp.display()))?;
        f.write_all(serde_json::to_string_pretty(&report).unwrap().as_bytes())
            .and_then(|()| f.write_all(b"\n"))
            .map_err(|e| format!("write report: {e}"))?;
    }

    println!(
        "CLI archive verified after extraction: {} {}, {} files, mode={}",
        platform_str,
        arch_str,
        entry_count,
        report["execution"]["mode"].as_str().unwrap_or("unknown")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_linkage_rejects_non_system_dylibs() {
        let ok = "/path/veil:\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)\n";
        assert!(check_macos_linkage(ok).is_ok());

        let bad = "/path/veil:\n\t/opt/homebrew/lib/libssl.3.dylib (compatibility version 3.0.0)\n";
        assert!(check_macos_linkage(bad).is_err());
    }

    #[test]
    fn markdown_links_ignore_fenced_and_inline_code() {
        let md = "See [a](docs/a.md) and `ignored [x](bad.md)`.\n```\n[y](nope.md)\n```\n";
        let links = document_links(md).unwrap();
        assert_eq!(links, vec!["docs/a.md"]);
    }
}
