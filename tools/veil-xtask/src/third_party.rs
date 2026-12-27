//! Third-party license inventory & Cargo.lock checksum validation
//! (replaces `scripts/check_third_party.py`).

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub const MANIFEST: &str = "third_party/manifest.json";
const SOURCE_PACKAGES: &[&str] = &["colored", "libgit2-sys"];

pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let out = h.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(64);
    for b in out {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(sha256_bytes(&bytes))
}

pub fn regular_file(root: &Path, name: &str) -> Result<PathBuf, String> {
    let path = root.join(name);
    let mut cur = path.as_path();
    while cur != root {
        if let Ok(meta) = fs::symlink_metadata(cur) {
            if meta.file_type().is_symlink() {
                return Err(format!("symlink in third-party payload: {name}"));
            }
        }
        let Some(p) = cur.parent() else {
            break;
        };
        cur = p;
    }
    let meta = fs::metadata(&path).map_err(|_| format!("missing third-party payload: {name}"))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!("missing third-party payload: {name}"));
    }
    Ok(path)
}

pub fn package_ids(tree: &str) -> Result<BTreeSet<(String, String)>, String> {
    let re = Regex::new(r"^([A-Za-z0-9_-]+) v([^ |]+)").unwrap();
    let mut result = BTreeSet::new();
    for line in tree.lines() {
        let caps = re
            .captures(line)
            .ok_or_else(|| format!("unrecognized Cargo dependency entry: {line}"))?;
        let name = caps.get(1).unwrap().as_str();
        let ver = caps.get(2).unwrap().as_str();
        if !matches!(name, "veil-cli" | "veil-core" | "veil-config") {
            result.insert((name.to_owned(), ver.to_owned()));
        } else if !line.contains(" (") {
            return Err("unexpected non-workspace veil dependency".into());
        }
    }
    Ok(result)
}

fn collect_all_entries(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry: {e}"))?;
        let p = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| format!("file_type {}: {e}", p.display()))?;
        out.push(p.clone());
        if ft.is_dir() && !ft.is_symlink() {
            collect_all_entries(&p, out)?;
        }
    }
    Ok(())
}

fn is_valid_posix_norm(name: &str) -> bool {
    if name.is_empty()
        || name.contains('\\')
        || name.contains('%')
        || name.starts_with('/')
        || name.contains("//")
    {
        return false;
    }
    let p = Path::new(name);
    for comp in p.components() {
        match comp {
            Component::Normal(os) => {
                let s = os.to_string_lossy();
                if s.starts_with('.') {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

pub fn validate(root: &Path, check_lock: bool) -> Result<Value, String> {
    let root = fs::canonicalize(root).map_err(|e| format!("canonicalize root: {e}"))?;
    let manifest_path = regular_file(&root, MANIFEST)?;
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("read {}: {e}", manifest_path.display()))?;
    let data: Value = serde_json::from_str(&raw).map_err(|e| format!("parse manifest: {e}"))?;

    if data["schemaVersion"].as_str() != Some("veil-third-party-v1")
        || data["profile"].as_str() != Some("veil-cli/default/normal,build/all-targets")
    {
        return Err("unsupported third-party inventory profile".into());
    }

    let packages = data["packages"]
        .as_array()
        .ok_or("manifest missing packages")?;
    let mut identities = BTreeSet::new();
    let mut owners = BTreeSet::new();
    for p in packages {
        let n = p["name"].as_str().ok_or("package missing name")?;
        let v = p["version"].as_str().ok_or("package missing version")?;
        if !identities.insert((n.to_owned(), v.to_owned())) {
            return Err("duplicate third-party package".into());
        }
        owners.insert(format!("{n}-{v}"));
    }

    let native_re = Regex::new(r"^[a-z0-9][a-z0-9._-]+$").unwrap();
    let empty_vec = Vec::new();
    let native = data
        .get("native_components")
        .and_then(Value::as_array)
        .unwrap_or(&empty_vec);
    let mut native_ids = BTreeSet::new();
    for comp in native {
        let id = comp["id"].as_str().ok_or("native component missing id")?;
        if !native_ids.insert(id.to_owned()) || !native_re.is_match(id) {
            return Err("invalid native component identity".into());
        }
        owners.insert(id.to_owned());
    }

    let rust_versions: Vec<String> = data["rust_versions"]
        .as_array()
        .ok_or("manifest missing rust_versions")?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let mut license_owners = owners.clone();
    for rv in &rust_versions {
        license_owners.insert(format!("rust-{rv}"));
    }

    let hex64 = Regex::new(r"^[0-9a-f]{64}$").unwrap();
    let attr_re = Regex::new(
        r"(?i)^(LICENSE|LICENCE|COPYING|NOTICE|COPYRIGHT|AUTHORS|SOURCE-ATTRIBUTION)(?:[._-]|$)",
    )
    .unwrap();

    let payloads = data["files"].as_array().ok_or("manifest missing files")?;
    let mut names = BTreeSet::new();
    for entry in payloads {
        let name = entry["path"].as_str().ok_or("file missing path")?;
        if !is_valid_posix_norm(name) || names.contains(name) {
            return Err(format!("invalid third-party path: {name}"));
        }
        let parts: Vec<&str> = name.split('/').collect();
        if parts.len() < 4
            || parts[0] != "third_party"
            || parts[1] != "licenses"
            || !name.ends_with(".txt")
        {
            if parts.len() != 3 || parts[0] != "third_party" || parts[1] != "sources" {
                return Err(format!("unapproved third-party payload: {name}"));
            }
            let src_ok = packages.iter().any(|p| {
                let pn = p["name"].as_str().unwrap_or("");
                let pv = p["version"].as_str().unwrap_or("");
                SOURCE_PACKAGES.contains(&pn) && parts[2] == format!("{pn}-{pv}.crate")
            });
            if !src_ok {
                return Err(format!("unapproved source archive: {name}"));
            }
        } else if !license_owners.contains(parts[2]) {
            return Err(format!("unapproved license owner: {name}"));
        } else {
            let last = *parts.last().unwrap();
            let prev = parts[parts.len() - 2];
            let ok = attr_re.is_match(last)
                || last == "COPYING3.txt"
                || (prev == "LICENSES" && matches!(last, "Apache-2.0.txt.txt" | "MIT.txt.txt"));
            if !ok {
                return Err(format!("unapproved attribution filename: {name}"));
            }
        }
        let expected_sha = entry["sha256"].as_str().unwrap_or("");
        if !hex64.is_match(expected_sha) {
            return Err("invalid payload checksum".into());
        }
        let origin = entry["origin"].as_str().unwrap_or("");
        if !origin.starts_with("https://") || origin.len() <= "https://".len() {
            return Err("license origin must be a public HTTPS URL".into());
        }
        let actual_sha = sha256_file(&regular_file(&root, name)?)?;
        if actual_sha != expected_sha {
            return Err(format!("third-party checksum mismatch: {name}"));
        }
        names.insert(name.to_owned());
    }

    let mut referenced = BTreeSet::new();
    for p in packages {
        let pn = p["name"].as_str().unwrap_or("");
        let pv = p["version"].as_str().unwrap_or("");
        let lic = p["license"].as_str().unwrap_or("");
        let chk = p["checksum"].as_str().unwrap_or("");
        let lfiles = p["license_files"].as_array();
        if lic.is_empty() || lfiles.is_none_or(Vec::is_empty) || !hex64.is_match(chk) {
            return Err(format!("incomplete package license: {pn}"));
        }
        let prefix = format!("third_party/licenses/{pn}-{pv}/");
        for lf in lfiles.unwrap() {
            let lfs = lf.as_str().unwrap_or("");
            if !names.contains(lfs) || !lfs.starts_with(&prefix) {
                return Err("invalid package license reference".into());
            }
            referenced.insert(lfs.to_owned());
        }
        let source = p.get("source_archive").and_then(Value::as_str);
        if SOURCE_PACKAGES.contains(&pn) && source.is_none() {
            return Err(format!("required source archive missing: {pn}"));
        }
        if let Some(src) = source {
            if !names.contains(src) || src != format!("third_party/sources/{pn}-{pv}.crate") {
                return Err("invalid source archive reference".into());
            }
            if sha256_file(&regular_file(&root, src)?)? != chk {
                return Err("source archive differs from Cargo.lock checksum".into());
            }
            referenced.insert(src.to_owned());
        }
    }

    for comp in native {
        let id = comp["id"].as_str().unwrap_or("");
        let lic = comp["license"].as_str().unwrap_or("");
        let lfiles = comp["license_files"].as_array();
        let prefix = format!("third_party/licenses/{id}/");
        if lic.is_empty() || lfiles.is_none_or(Vec::is_empty) {
            return Err("invalid native component license reference".into());
        }
        for lf in lfiles.unwrap() {
            let lfs = lf.as_str().unwrap_or("");
            if !names.contains(lfs) || !lfs.starts_with(&prefix) {
                return Err("invalid native component license reference".into());
            }
            referenced.insert(lfs.to_owned());
        }
    }

    for rv in &rust_versions {
        let required = format!("third_party/licenses/rust-{rv}/COPYRIGHT-library.html.txt");
        if !names.contains(&required) {
            return Err(format!("missing Rust standard library notices: {rv}"));
        }
        let prefix = format!("third_party/licenses/rust-{rv}/");
        for n in &names {
            if n.starts_with(&prefix) {
                referenced.insert(n.clone());
            }
        }
    }

    if referenced != names {
        return Err("unreferenced third-party payload".into());
    }

    let mut expected = names.clone();
    expected.insert(MANIFEST.to_owned());
    let mut dirs = BTreeSet::new();
    for n in &expected {
        let mut p = Path::new(n);
        while let Some(parent) = p.parent() {
            let s = parent.to_string_lossy().replace('\\', "/");
            if s.is_empty() || s == "." {
                break;
            }
            dirs.insert(s);
            p = parent;
        }
    }

    let mut walked = Vec::new();
    collect_all_entries(&root.join("third_party"), &mut walked)?;
    for p in walked {
        let rel = p
            .strip_prefix(&root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        let meta = fs::symlink_metadata(&p)
            .map_err(|e| format!("symlink_metadata {}: {e}", p.display()))?;
        let allowed_entry = expected.contains(&rel) || (meta.is_dir() && dirs.contains(&rel));
        if meta.file_type().is_symlink() || !allowed_entry {
            return Err(format!("unapproved third-party entry: {rel}"));
        }
    }

    if check_lock {
        let lock_path = regular_file(&root, "Cargo.lock")?;
        if sha256_file(&lock_path)? != data["cargo_lock_sha256"].as_str().unwrap_or("") {
            return Err("Cargo.lock changed; refresh the license inventory".into());
        }
        let lock_txt =
            fs::read_to_string(&lock_path).map_err(|e| format!("read Cargo.lock: {e}"))?;
        let lock_toml: toml::Value =
            toml::from_str(&lock_txt).map_err(|e| format!("parse Cargo.lock: {e}"))?;
        let mut locked: BTreeMap<(String, String), (Option<String>, Option<String>)> =
            BTreeMap::new();
        if let Some(arr) = lock_toml.get("package").and_then(|v| v.as_array()) {
            for item in arr {
                if let (Some(n), Some(v)) = (
                    item.get("name").and_then(|x| x.as_str()),
                    item.get("version").and_then(|x| x.as_str()),
                ) {
                    locked.insert(
                        (n.to_owned(), v.to_owned()),
                        (
                            item.get("checksum")
                                .and_then(|x| x.as_str())
                                .map(str::to_owned),
                            item.get("source")
                                .and_then(|x| x.as_str())
                                .map(str::to_owned),
                        ),
                    );
                }
            }
        }
        for p in packages {
            let pn = p["name"].as_str().unwrap_or("").to_owned();
            let pv = p["version"].as_str().unwrap_or("").to_owned();
            let chk = p["checksum"].as_str().unwrap_or("");
            let found = locked.get(&(pn.clone(), pv));
            let ok = matches!(
                found,
                Some((Some(c), Some(s)))
                    if c == chk && s == "registry+https://github.com/rust-lang/crates.io-index"
            );
            if !ok {
                return Err(format!("license inventory differs from Cargo.lock: {pn}"));
            }
        }
    }

    Ok(data)
}

pub fn check_dependencies(root: &Path) -> Result<(), String> {
    let data = validate(root, true)?;
    let out = Command::new("cargo")
        .args([
            "tree",
            "--locked",
            "-p",
            "veil-cli",
            "--target",
            "all",
            "-e",
            "normal,build",
            "--prefix",
            "none",
            "--format",
            "{p}",
        ])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cargo tree: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo tree failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let tree = String::from_utf8_lossy(&out.stdout);
    let actual = package_ids(&tree)?;
    let expected: BTreeSet<(String, String)> = data["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["name"].as_str().unwrap_or("").to_owned(),
                p["version"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    if actual != expected {
        return Err("default CLI dependency graph changed; refresh the license inventory".into());
    }
    Ok(())
}

pub fn check_rust_version(root: &Path, version: &str) -> Result<(), String> {
    let data = validate(root, false)?;
    let ok = data["rust_versions"]
        .as_array()
        .map(|arr| arr.iter().any(|v| v.as_str() == Some(version)))
        .unwrap_or(false);
    if !ok {
        return Err(format!(
            "Rust {version} has no reviewed standard library license packet; refresh before packaging"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cargo_tree_package_ids() {
        let tree = "veil-cli v0.22.2 (/repo/crates/veil-cli)\nserde v1.0.229\nregex v1.11.1 (*)\n";
        let ids = package_ids(tree).unwrap();
        assert!(ids.contains(&("serde".into(), "1.0.229".into())));
        assert!(ids.contains(&("regex".into(), "1.11.1".into())));
        assert!(!ids.iter().any(|(n, _)| n == "veil-cli"));
    }
}
