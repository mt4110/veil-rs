//! PR SOT guard for CI commits and staged Git indexes (replaces `scripts/check_pr_sot.py`).

use regex::Regex;
use std::path::Path;
use std::process::Command;

fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("git {:?}: {e}", args))?;
    if !out.status.success() {
        return Err(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

pub fn check_sot(root: &Path, base: &str, head: Option<&str>) -> Result<i32, String> {
    let revision = head.unwrap_or("HEAD");
    let ancestor_raw = git_bytes(root, &["merge-base", base, revision])?;
    let ancestor = String::from_utf8_lossy(&ancestor_raw).trim().to_owned();

    let mut args = vec!["diff", "--name-only", "-z", "--diff-filter=ACMRTD"];
    if let Some(h) = head {
        args.push(&ancestor);
        args.push(h);
    } else {
        args.push("--cached");
        args.push(&ancestor);
    }
    let diff_raw = git_bytes(root, &args)?;
    let paths: Vec<String> = diff_raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();

    if paths.is_empty()
        || paths
            .iter()
            .all(|p| p.starts_with("docs/") || p.starts_with(".github/"))
    {
        println!("SOT guard: docs/CI only or no changes; SOT not required.");
        return Ok(0);
    }

    let sot_re = Regex::new(r"^docs/pr/(?:PR-TBD-.*|PR-[0-9].*)\.md\z").unwrap();
    for path in &paths {
        if sot_re.is_match(path) {
            let spec = match head {
                Some(h) => format!("{h}:{path}"),
                None => format!(":{path}"),
            };
            if git_bytes(root, &["cat-file", "-e", &spec]).is_ok() {
                println!("SOT guard: changed SOT found: {path}");
                return Ok(0);
            }
        }
    }

    eprintln!("SOT guard: missing changed docs/pr/PR-TBD-*.md or PR-<number>-*.md.");
    eprintln!("README and changes outside docs/ or .github/ require a SOT in the PR diff.");
    eprintln!("Describe SOT / What / Verification / Evidence, then git add the document.");
    eprintln!("Compared against merge-base of {base} and {revision}; unstaged files do not count.");
    Ok(1)
}

pub fn run(root: &Path, base: Option<&str>, head: Option<&str>, staged: bool) -> i32 {
    if head.is_some() == staged {
        eprintln!("specify exactly one of --head or --staged");
        return 2;
    }
    let resolved_base = match base {
        Some(b) => b.to_owned(),
        None => {
            let cfg = Command::new("git")
                .args(["config", "--get", "sot.baseRef"])
                .current_dir(root)
                .output();
            match cfg {
                Ok(out) if matches!(out.status.code(), Some(0 | 1)) => {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                    if s.is_empty() {
                        "origin/main".to_owned()
                    } else {
                        s
                    }
                }
                _ => {
                    eprintln!("SOT guard: cannot read sot.baseRef");
                    return 2;
                }
            }
        }
    };
    match check_sot(root, &resolved_base, if staged { None } else { head }) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("SOT guard: cannot inspect Git snapshots: {err}");
            eprintln!(
                "Fetch the PR base or set git config sot.baseRef <base-ref>; commit blocked."
            );
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn git(dir: &Path, args: &[&str]) {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(st.success(), "git {:?} failed", args);
    }

    #[test]
    fn enforces_sot_for_code_changes_and_allows_docs_only() {
        let tmp = tempdir().unwrap();
        let repo = tmp.path();
        git(repo, &["init", "-q"]);
        git(repo, &["config", "user.name", "Test"]);
        git(repo, &["config", "user.email", "test@example.invalid"]);
        git(repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        git(repo, &["add", "README.md"]);
        git(repo, &["commit", "-qm", "base"]);
        let base_sha = String::from_utf8(git_bytes(repo, &["rev-parse", "HEAD"]).unwrap())
            .unwrap()
            .trim()
            .to_owned();

        // Docs-only change passes without SOT
        fs::create_dir_all(repo.join("docs")).unwrap();
        fs::write(repo.join("docs/note.md"), "ok\n").unwrap();
        git(repo, &["add", "docs/note.md"]);
        assert_eq!(check_sot(repo, &base_sha, None).unwrap(), 0);

        // Code change without SOT fails
        fs::write(repo.join("README.md"), "changed\n").unwrap();
        git(repo, &["add", "README.md"]);
        assert_eq!(check_sot(repo, &base_sha, None).unwrap(), 1);

        // Adding PR-TBD SOT passes
        fs::create_dir_all(repo.join("docs/pr")).unwrap();
        fs::write(repo.join("docs/pr/PR-TBD-demo.md"), "# SOT\n").unwrap();
        git(repo, &["add", "docs/pr/PR-TBD-demo.md"]);
        assert_eq!(check_sot(repo, &base_sha, None).unwrap(), 0);
    }
}
