mod mcp;

use std::env;
use std::path::PathBuf;
use std::process;
use verity_core::json::escape_json_string;
use verity_core::TaskId;
use verity_runtime::handoff::RunLog;
use verity_runtime::orchestrator::{approve_and_merge, handoff_to_json, load_handoff, MergeResult};

fn usage() {
    eprintln!("Verity {}\nCommands:\n  verity delegate <request-json|@request-file|->\n  verity results <repo>\n  verity review <repo> <task-id>\n  verity cancel <repo> <task-id>\n  verity cleanup <repo> <task-id> <expected-candidate>\n  verity merge <repo> <task-id> <target-ref> <approved-digest>\n  verity capabilities\n  verity schema\n  verity log <repo>\n  verity mcp", env!("CARGO_PKG_VERSION"));
}

fn fail(error: &str) -> ! {
    eprintln!("{error}");
    process::exit(1)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        process::exit(2);
    }

    match args[0].as_str() {
        "mcp" => {
            if let Err(e) = mcp::run_mcp_stdio() {
                eprintln!("mcp error: {}", e);
                process::exit(1);
            }
        }
        "capabilities" => println!("{}", verity_core::delegation::capabilities()),
        "schema" => println!("{}", verity_core::delegation::request_schema()),
        "delegate" => {
            if args.len() != 2 {
                usage();
                process::exit(2);
            }
            let raw = if args[1] == "-" {
                use std::io::Read;
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .unwrap_or_else(|error| fail(&error.to_string()));
                text
            } else if let Some(path) = args[1].strip_prefix('@') {
                std::fs::read_to_string(path).unwrap_or_else(|error| fail(&error.to_string()))
            } else {
                args[1].clone()
            };
            let request = verity_core::delegation::DelegationRequest::from_json(&raw)
                .unwrap_or_else(|error| fail(&error));
            let options = verity_runtime::delegation::DelegateOptions::from_environment();
            let cancelled = options.cancelled.clone();
            ctrlc::set_handler(move || {
                cancelled.store(true, std::sync::atomic::Ordering::Relaxed)
            })
            .unwrap_or_else(|error| fail(&format!("cannot install native cancellation handler: {error}")));
            let result = verity_runtime::delegation::delegate_with_options(request, options)
                .unwrap_or_else(|error| fail(&error));
            println!("{}", result.to_json());
        }
        "results" | "delegation-results" => {
            if args.len() != 2 {
                usage();
                process::exit(2);
            }
            let results = verity_runtime::delegation::list_results(std::path::Path::new(&args[1]))
                .unwrap_or_else(|error| fail(&error));
            println!(
                "[{}]",
                results
                    .iter()
                    .map(|result| result.to_json())
                    .collect::<Vec<_>>()
                    .join(",")
            );
        }
        "cleanup" | "delegation-cleanup" => {
            if args.len() != 4 {
                usage();
                process::exit(2);
            }
            let result = verity_runtime::delegation::cleanup(
                std::path::Path::new(&args[1]),
                &args[2],
                &args[3],
            )
            .unwrap_or_else(|error| fail(&error));
            println!("{}", result.to_json());
        }
        "cancel" | "delegation-cancel" => {
            if args.len() != 3 {
                usage();
                process::exit(2);
            }
            verity_runtime::delegation::cancel(std::path::Path::new(&args[1]), &args[2])
                .unwrap_or_else(|error| fail(&error));
            println!(
                "{{\"status\":\"cancellation_requested\",\"task_id\":{}}}",
                escape_json_string(&args[2])
            );
        }
        "spawn" | "run-readonly" => fail("legacy execution command retired; use verity delegate with an explicit provider, model and four-mode request"),
        "review" => {
            if args.len() != 3 {
                usage();
                process::exit(2);
            }
            let repo_dir = PathBuf::from(&args[1]);
            let task_id = TaskId::parse(&args[2]).unwrap_or_else(|e| {
                eprintln!("invalid task id: {}", e);
                process::exit(2);
            });
            match verity_runtime::delegation::try_load_result(&repo_dir, &args[2]) {
                Ok(Some(result)) => {
                    println!("{}", result.to_json());
                    return;
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("review failed: {}", e);
                    process::exit(1);
                }
            }
            match load_handoff(&repo_dir, &task_id) {
                Ok(record) => {
                    println!("{}", handoff_to_json(&record));
                }
                Err(e) => {
                    eprintln!("review failed: {}", e);
                    process::exit(1);
                }
            }
        }
        "merge" => {
            if args.len() == 5 {
                let repo = PathBuf::from(&args[1]);
                let task_id = TaskId::parse(&args[2]).unwrap_or_else(|e| {
                    eprintln!("invalid task id: {}", e);
                    process::exit(2);
                });
                let target_ref = &args[3];
                let approved_digest = &args[4];
                match approve_and_merge(&repo, &task_id, target_ref, approved_digest) {
                    Ok(MergeResult::Merged {
                        commit,
                        already_merged,
                    }) => {
                        println!(
                            "{{\"status\":\"merged\",\"commit\":{},\"already_merged\":{}}}",
                            escape_json_string(commit.as_str()),
                            already_merged
                        );
                    }
                    Ok(MergeResult::Conflict { conflicted_paths }) => {
                        let paths: Vec<String> = conflicted_paths
                            .iter()
                            .map(|p| escape_json_string(p.as_str()))
                            .collect();
                        println!(
                            "{{\"status\":\"conflict\",\"paths\":[{}]}}",
                            paths.join(",")
                        );
                        process::exit(1);
                    }
                    Err(e) => {
                        eprintln!("merge failed: {}", e);
                        process::exit(1);
                    }
                }
            } else {
                usage();
                process::exit(2);
            }
        }
        "log" => {
            if args.len() != 2 {
                usage();
                process::exit(2);
            }
            let repo = PathBuf::from(&args[1]);
            match RunLog::open(&repo).and_then(|l| l.read_lines()) {
                Ok(lines) => {
                    for line in lines {
                        println!("{}", line);
                    }
                }
                Err(e) => {
                    eprintln!("log error: {}", e);
                    process::exit(1);
                }
            }
        }
        _ => {
            usage();
            process::exit(2);
        }
    }
}
