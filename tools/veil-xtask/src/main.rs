//! Pure Rust verification and release CLI for `veil-rs` (zero Python).

mod arch;
mod binary;
mod docs;
mod release;
mod sot;
mod third_party;
mod workflow;

use std::path::PathBuf;
use std::process::ExitCode;

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn usage() {
    eprintln!(
        "veil-xtask — Pure Rust architecture, release, archive, installer, and PR SOT verifier

USAGE:
  veil-xtask workspace-version
  veil-xtask check-architecture
  veil-xtask check-docs-taxonomy [--list]
  veil-xtask check-third-party
  veil-xtask check-pr-sot [--base REF] (--head REF | --staged)
  veil-xtask check-cli-release [--binary PATH] [--bundle DIR] [--archive ZIP]
  veil-xtask verify-cli-archive --archive ZIP [--binary-name veil|veil.exe] [--report PATH]
                                [--require-static] [--link-map PATH]
                                [--execution-mode native|emulated|unknown]
                                [--execution-host-architecture ARCH] [--emulator NAME]
                                [--wine-runner BIN] [--windows-gnu-link-map PATH]
  veil-xtask check-staged-workflow --binary PATH [--lang ja|en]
  veil-xtask check-cli-install --archive ZIP
  veil-xtask check-cli-onboarding --archive ZIP"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = repo_root();

    let res: Result<i32, String> = match args.first().map(String::as_str) {
        None | Some("-h" | "--help") => {
            usage();
            Ok(0)
        }
        Some("workspace-version") => release::workspace_version(&root).map(|v| {
            println!("{v}");
            0
        }),
        Some("check-architecture") => arch::run(&root).map(|()| 0),
        Some("check-docs-taxonomy") => {
            let list = args.iter().skip(1).any(|a| a == "--list");
            docs::run(&root, list).map(|()| 0)
        }
        Some("check-third-party") => third_party::check_dependencies(&root).map(|()| {
            println!("Third-party license inventory and payloads verified");
            0
        }),
        Some("check-pr-sot") => {
            let mut base: Option<String> = None;
            let mut head: Option<String> = None;
            let mut staged = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--staged" => {
                        staged = true;
                        i += 1;
                    }
                    "--base" => {
                        base = args.get(i + 1).cloned();
                        i += 2;
                    }
                    "--head" => {
                        head = args.get(i + 1).cloned();
                        i += 2;
                    }
                    other => {
                        eprintln!("unknown option: {other}");
                        return ExitCode::from(2);
                    }
                }
            }
            // Preserve the caller's committing worktree so linked-worktree hooks
            // resolve relative GIT_INDEX_FILE paths in the active checkout.
            let sot_cwd = std::env::current_dir().unwrap_or_else(|_| root.clone());
            Ok(sot::run(&sot_cwd, base.as_deref(), head.as_deref(), staged))
        }
        Some("check-cli-release") => {
            let mut binary: Option<PathBuf> = None;
            let mut bundle: Option<PathBuf> = None;
            let mut archive: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                let opt = args[i].as_str();
                let Some(val) = args.get(i + 1) else {
                    eprintln!("missing value for {opt}");
                    return ExitCode::from(2);
                };
                match opt {
                    "--binary" => binary = Some(PathBuf::from(val)),
                    "--bundle" => bundle = Some(PathBuf::from(val)),
                    "--archive" => archive = Some(PathBuf::from(val)),
                    other => {
                        eprintln!("unknown option: {other}");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            release::run_check_cli_release(
                &root,
                binary.as_deref(),
                bundle.as_deref(),
                archive.as_deref(),
            )
            .map(|()| 0)
        }
        Some("verify-cli-archive") => {
            let mut archive: Option<PathBuf> = None;
            let mut binary_name = if cfg!(windows) {
                "veil.exe".to_owned()
            } else {
                "veil".to_owned()
            };
            let mut report: Option<PathBuf> = None;
            let mut require_static = false;
            let mut link_map: Option<PathBuf> = None;
            let mut exec_mode = "unknown".to_owned();
            let mut exec_host_arch: Option<String> = None;
            let mut emulator: Option<String> = None;
            let mut wine_runner: Option<String> = None;
            let mut win_gnu_map: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--require-static" => {
                        require_static = true;
                        i += 1;
                    }
                    opt => {
                        let Some(val) = args.get(i + 1) else {
                            eprintln!("missing value for {opt}");
                            return ExitCode::from(2);
                        };
                        match opt {
                            "--archive" => archive = Some(PathBuf::from(val)),
                            "--binary-name" => binary_name = val.clone(),
                            "--report" => report = Some(PathBuf::from(val)),
                            "--link-map" => link_map = Some(PathBuf::from(val)),
                            "--execution-mode" => exec_mode = val.clone(),
                            "--execution-host-architecture" => exec_host_arch = Some(val.clone()),
                            "--emulator" => emulator = Some(val.clone()),
                            "--wine-runner" => wine_runner = Some(val.clone()),
                            "--windows-gnu-link-map" => win_gnu_map = Some(PathBuf::from(val)),
                            other => {
                                eprintln!("unknown option: {other}");
                                return ExitCode::from(2);
                            }
                        }
                        i += 2;
                    }
                }
            }
            let Some(arc) = archive else {
                eprintln!("--archive is required");
                return ExitCode::from(2);
            };
            release::run_verify_cli_archive(
                &root,
                &arc,
                &binary_name,
                report.as_deref(),
                require_static,
                link_map.as_deref(),
                &exec_mode,
                exec_host_arch.as_deref(),
                emulator.as_deref(),
                wine_runner.as_deref(),
                win_gnu_map.as_deref(),
            )
            .map(|()| 0)
        }
        Some("check-staged-workflow") => {
            let mut binary: Option<PathBuf> = None;
            let mut lang: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                let opt = args[i].as_str();
                let Some(val) = args.get(i + 1) else {
                    eprintln!("missing value for {opt}");
                    return ExitCode::from(2);
                };
                match opt {
                    "--binary" => binary = Some(PathBuf::from(val)),
                    "--lang" => lang = Some(val.clone()),
                    other => {
                        eprintln!("unknown option: {other}");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            let Some(bin) = binary else {
                eprintln!("--binary is required");
                return ExitCode::from(2);
            };
            workflow::verify_staged_workflow(&bin, lang.as_deref(), None).map(|v| {
                println!("{v}");
                0
            })
        }
        Some("check-cli-install") => {
            let mut archive: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--archive" {
                    archive = args.get(i + 1).map(PathBuf::from);
                    i += 2;
                } else {
                    eprintln!("unknown option: {}", args[i]);
                    return ExitCode::from(2);
                }
            }
            let Some(arc) = archive else {
                eprintln!("--archive is required");
                return ExitCode::from(2);
            };
            workflow::run_check_cli_install(&root, &arc).map(|()| 0)
        }
        Some("check-cli-onboarding") => {
            let mut archive: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--archive" {
                    archive = args.get(i + 1).map(PathBuf::from);
                    i += 2;
                } else {
                    eprintln!("unknown option: {}", args[i]);
                    return ExitCode::from(2);
                }
            }
            let Some(arc) = archive else {
                eprintln!("--archive is required");
                return ExitCode::from(2);
            };
            workflow::run_check_cli_onboarding(&root, &arc).map(|()| 0)
        }
        Some(other) => {
            eprintln!("unknown subcommand: {other}");
            usage();
            return ExitCode::from(2);
        }
    };

    match res {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("veil-xtask failed: {err}");
            ExitCode::from(1)
        }
    }
}
