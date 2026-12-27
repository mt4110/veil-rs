//! Public docs taxonomy check (replaces `scripts/check_docs_taxonomy.py`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const RULES: &[(&str, &str)] = &[
    ("docs/README.md", "active"),
    ("docs/architecture/**", "active"),
    ("docs/SSOT.md", "active"),
    ("docs/DEVELOPMENT.md", "active"),
    ("docs/DEVELOPMENT_EN.md", "active"),
    ("docs/TESTING_SECRETS.md", "active"),
    ("docs/baseline/**", "reference"),
    ("docs/ci/**", "reference"),
    ("docs/cli/**", "reference"),
    ("docs/guardian/**", "reference"),
    ("docs/guardrails/**", "reference"),
    ("docs/integrations/**", "reference"),
    ("docs/json-schema.md", "reference"),
    ("docs/prompts/**", "reference"),
    ("docs/rules.md", "reference"),
    ("docs/rules/**", "reference"),
    ("docs/runbook/**", "reference"),
    ("docs/security/threat_model.md", "reference"),
    ("docs/templates/**", "reference"),
    ("docs/pr/README.md", "reference"),
    ("docs/pr/sot_template.md", "reference"),
    ("docs/ops/*CONTRACT*.md", "reference"),
    ("docs/ops/LOCAL_STORAGE_POLICY_v1.md", "reference"),
    ("docs/ops/REVIEWBUNDLE_PACK_CONTRACT_v1.md", "reference"),
    ("docs/ops/REVIEW_BUNDLE.md", "reference"),
    ("docs/ops/REVIEW_BUNDLE_CONTRACT_v1.md", "reference"),
    ("docs/ops/STDOUT_CONTRACT_v1.md", "reference"),
    ("docs/dogfood/README.md", "reference"),
    ("docs/pr/_archive/**", "archive"),
    ("docs/pr/evidence/**", "archive"),
    ("docs/pr/PR-*.md", "archive"),
    ("docs/pr/PR-TBD-*.md", "archive"),
    ("docs/pr/*/implementation_plan.md", "archive"),
    ("docs/pr/*/plan.md", "archive"),
    ("docs/pr/*/task.md", "archive"),
    ("docs/ai/**", "archive"),
    ("docs/design/**", "archive"),
    ("docs/dogfood/**", "archive"),
    ("docs/evidence/**", "archive"),
    ("docs/epics/**", "archive"),
    ("docs/ops/**", "archive"),
    ("docs/perf/**", "archive"),
    ("docs/phase16/**", "archive"),
    ("docs/phase17/**", "archive"),
    ("docs/roadmap/**", "archive"),
    ("docs/security/dependabot/**", "archive"),
    ("docs/security_review.md", "archive"),
    ("docs/v0.20.0-planning/**", "archive"),
];

/// Matches Python `fnmatch.fnmatch` semantics where `*` matches any sequence of characters
/// (including `/`), matching the exact rule table from `check_docs_taxonomy.py`.
pub fn fnmatch_simple(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn classify_rel(rel: &str) -> Option<&'static str> {
    for (pattern, status) in RULES {
        if fnmatch_simple(rel, pattern) {
            return Some(status);
        }
    }
    None
}

fn collect_md(dir: &Path, base: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(rel) = p.strip_prefix(base) {
            if rel.components().next().and_then(|c| c.as_os_str().to_str()) == Some("sales") {
                continue;
            }
        }
        if p.is_dir() {
            collect_md(&p, base, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("md") {
            out.push(p);
        }
    }
}

pub fn run(root: &Path, list: bool) -> Result<(), String> {
    let base = root.join("docs");
    let mut files = Vec::new();
    if base.exists() {
        collect_md(&base, &base, &mut files);
    }
    files.sort();

    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut unclassified = Vec::new();
    let mut classified = Vec::new();

    for path in files {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        match classify_rel(&rel) {
            Some(status) => {
                *counts.entry(status).or_insert(0) += 1;
                classified.push((rel, status));
            }
            None => unclassified.push(rel),
        }
    }

    let total = classified.len() + unclassified.len();
    println!(
        "docs taxonomy: total={total} active={} reference={} archive={}",
        counts.get("active").copied().unwrap_or(0),
        counts.get("reference").copied().unwrap_or(0),
        counts.get("archive").copied().unwrap_or(0),
    );
    if list {
        for (rel, status) in &classified {
            println!("{status:<9} {rel}");
        }
    }
    if !unclassified.is_empty() {
        println!("unclassified:");
        for rel in &unclassified {
            println!("  {rel}");
        }
        return Err(format!(
            "{} unclassified public markdown doc(s)",
            unclassified.len()
        ));
    }
    println!("all public markdown docs are classified");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_docs_and_rejects_unknown() {
        assert_eq!(classify_rel("docs/README.md"), Some("active"));
        assert_eq!(classify_rel("docs/cli/install.md"), Some("reference"));
        assert_eq!(classify_rel("docs/pr/PR-TBD-test.md"), Some("archive"));
        assert_eq!(classify_rel("docs/unclassified_root.md"), None);
    }
}
