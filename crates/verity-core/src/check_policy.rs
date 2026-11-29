use crate::delegation::Obligation;
use crate::hygiene::tla_code;
use std::collections::BTreeSet;

pub fn runner_config(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let parent = lower.rsplit_once('/').map(|(parent, _)| parent);
    [
        "conftest.py",
        "pytest.ini",
        ".pytest.ini",
        "pyproject.toml",
        "tox.ini",
        "setup.cfg",
        "setup.py",
        "sitecustomize.py",
        "usercustomize.py",
        "package.json",
        "package-lock.json",
        "npm-shrinkwrap.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "cargo.toml",
        "cargo.lock",
        "requirements.txt",
        "rust-toolchain",
        "rust-toolchain.toml",
        ".npmrc",
        ".yarnrc",
        ".yarnrc.yml",
        ".pnp.cjs",
        "build.rs",
        "lakefile.lean",
        "lakefile.toml",
        "lake-manifest.json",
        "lean-toolchain",
        ".gitattributes",
        ".gitignore",
    ]
    .contains(&name)
        || (["config", "config.toml"].contains(&name)
            && parent.is_some_and(|parent| parent == ".cargo" || parent.ends_with("/.cargo")))
        || (["vitest.config.", "vitest.workspace.", "vite.config."]
            .iter()
            .any(|prefix| {
                name.strip_prefix(prefix).is_some_and(|extension| {
                    ["js", "ts", "mjs", "mts", "cjs", "cts"].contains(&extension)
                })
            }))
        || (name == "tsconfig.json" || (name.starts_with("tsconfig.") && name.ends_with(".json")))
        || (name == "__init__.py"
            && lower
                .split('/')
                .any(|part| ["test", "tests"].contains(&part)))
}

pub fn relevant_config(path: &str, project: &str) -> bool {
    if !runner_config(path) {
        return false;
    }
    project == "."
        || path.starts_with(&format!("{project}/"))
        || path.rsplit_once('/').is_none_or(|(parent, _)| {
            project == parent
                || project.starts_with(&format!("{parent}/"))
                || parent
                    .strip_suffix("/.cargo")
                    .is_some_and(|root| project == root || project.starts_with(&format!("{root}/")))
                || parent == ".cargo"
        })
}

pub fn baseline_file(path: &str, content: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let lower = path.to_ascii_lowercase();
    lower
        .split('/')
        .any(|part| ["test", "tests", "__tests__", "spec", "specs"].contains(&part))
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.starts_with("test_")
        || name.ends_with("_test.py")
        || runner_config(path)
        || ["#[test]", "#[cfg(test)]", "node:test", "unittest.TestCase"]
            .iter()
            .any(|pattern| content.contains(pattern))
        || content.lines().any(|line| {
            ["def test_", "async def test_", "test(", "it(", "describe("]
                .iter()
                .any(|pattern| line.trim_start().starts_with(pattern))
        })
}

pub fn accept_counts_core(executed: usize, failed: usize, skipped: usize, success: bool) -> bool {
    success && executed > 0 && failed == 0 && skipped == 0
}

pub fn accept_counts(
    executed: usize,
    failed: usize,
    skipped: usize,
    success: bool,
) -> Result<(), String> {
    if !accept_counts_core(executed, failed, skipped, success) {
        return Err(format!(
            "required tests did not pass: executed={executed}, failed={failed}, skipped={skipped}, process_success={success}"
        ));
    }
    Ok(())
}

pub fn parse_libtest(
    output: &str,
    required: &BTreeSet<String>,
) -> Result<(usize, usize, usize), String> {
    let mut observed = BTreeSet::new();
    let mut failed = 0;
    let mut skipped = 0;
    for line in output.lines() {
        let Some(case) = line.strip_prefix("test ") else {
            continue;
        };
        let Some((name, status)) = case.rsplit_once(" ... ") else {
            continue;
        };
        let name = name.strip_suffix(" - should panic").unwrap_or(name);
        if !required.contains(name) || !observed.insert(name.to_string()) {
            return Err("unexpected or duplicate libtest case".into());
        }
        match status {
            "ok" => {}
            "FAILED" => failed += 1,
            value if value.starts_with("ignored") => skipped += 1,
            _ => return Err("unsupported libtest status".into()),
        }
    }
    if observed != *required || !output.lines().any(|line| line.starts_with("test result: ")) {
        return Err("libtest omitted required cases or final summary".into());
    }
    Ok((observed.len() - skipped, failed, skipped))
}

fn find_byte(bytes: &[u8], needle: u8, start: usize) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_line_with_prefix<'a>(stdout: &'a str, prefix: &str) -> Option<&'a str> {
    let bytes = stdout.as_bytes();
    let len = bytes.len();
    let mut start = 0usize;
    while start <= len {
        let end = find_byte(bytes, b'\n', start).unwrap_or(len);
        let line_end = if end > start && bytes[end - 1] == b'\r' {
            end - 1
        } else {
            end
        };
        let line = &stdout[start..line_end];
        if line.starts_with(prefix) {
            return Some(line);
        }
        if end == len {
            break;
        }
        start = end + 1;
    }
    None
}

pub fn validate_lean_axioms(
    stdout: &str,
    obligations: &[Obligation],
    allowed: &[String],
) -> Result<(), String> {
    for obligation in obligations {
        let mut prefix = String::with_capacity(obligation.name.len() + 3);
        prefix.push('\'');
        prefix.push_str(&obligation.name);
        prefix.push_str("' ");
        let Some(line) = find_line_with_prefix(stdout, &prefix) else {
            let mut msg = String::from("Lean did not report axioms for ");
            msg.push_str(&obligation.name);
            return Err(msg);
        };
        if line.contains("does not depend on any axioms") {
            continue;
        }
        let line_bytes = line.as_bytes();
        let open = find_byte(line_bytes, b'[', 0).ok_or("malformed Lean axiom report")?;
        let close = find_byte(line_bytes, b']', open + 1).ok_or("malformed Lean axiom report")?;
        let axioms = &line[open + 1..close];
        let ax_bytes = axioms.as_bytes();
        let mut start = 0usize;
        while start <= ax_bytes.len() {
            let end = find_byte(ax_bytes, b',', start).unwrap_or(ax_bytes.len());
            let axiom = axioms[start..end].trim();
            if !axiom.is_empty() {
                if axiom == "sorryAx" {
                    return Err("unauthorized Lean axiom sorryAx".into());
                }
                if !allowed.iter().any(|name| name == axiom) {
                    let mut msg = String::from("unauthorized Lean axiom ");
                    msg.push_str(axiom);
                    return Err(msg);
                }
            }
            if end == ax_bytes.len() {
                break;
            }
            start = end + 1;
        }
    }
    Ok(())
}

pub fn validate_verus(stdout: &str, success: bool) -> Result<(), String> {
    if !success {
        return Err("Verus rejected the obligation".into());
    }
    let summary = stdout
        .lines()
        .find_map(|line| line.strip_prefix("verification results:: "))
        .ok_or("missing Verus verification summary")?;
    let (verified, errors) = summary
        .split_once(" verified, ")
        .ok_or("malformed Verus summary")?;
    let errors = errors
        .trim()
        .strip_suffix(" (partial verification with `--verify-*`)")
        .unwrap_or(errors.trim());
    if verified.parse::<usize>().ok().filter(|n| *n > 0).is_none() || errors != "0 errors" {
        return Err("Verus executed zero obligations or reported errors".into());
    }
    Ok(())
}

pub fn validate_tlc_obligations(config: &str, obligations: &[Obligation]) -> Result<(), String> {
    let code = tla_code(config);
    let headers = [
        "INIT",
        "NEXT",
        "SPECIFICATION",
        "CONSTANT",
        "CONSTANTS",
        "CONSTRAINT",
        "CONSTRAINTS",
        "ACTION_CONSTRAINT",
        "ACTION_CONSTRAINTS",
        "SYMMETRY",
        "VIEW",
        "CHECK_DEADLOCK",
        "POSTCONDITION",
        "ALIAS",
        "INVARIANT",
        "INVARIANTS",
        "PROPERTY",
        "PROPERTIES",
    ];
    let mut checking = false;
    let mut names = BTreeSet::new();
    for token in code.split_whitespace() {
        if headers.contains(&token) {
            checking = ["INVARIANT", "INVARIANTS", "PROPERTY", "PROPERTIES"].contains(&token);
        } else if checking {
            names.insert(token);
        }
    }
    if obligations.is_empty() {
        return Err("TLC requires nonempty fixed obligations".into());
    }
    for obligation in obligations {
        if !names.contains(obligation.name.as_str()) {
            return Err(format!(
                "TLC configuration omits required obligation {}",
                obligation.name
            ));
        }
    }
    Ok(())
}

pub fn tlc_help_version(output: &str, exit_code: Option<i32>) -> Result<String, String> {
    let version = output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("TLC - ")?
            .split_once(" - Version ")
            .map(|(_, version)| version.trim())
            .filter(|version| !version.is_empty())
    });
    match (exit_code, version) {
        (Some(0 | 1), Some(version)) => Ok(format!("TLC Version {version}")),
        _ => Err(format!(
            "unavailable: TLC help/version query failed (exit {exit_code:?}): {output}"
        )),
    }
}

pub fn validate_tlc(stdout: &str, success: bool) -> Result<(), String> {
    if !success
        || !stdout.contains("Model checking completed. No error has been found.")
        || !stdout.lines().any(|line| {
            line.split_once(" distinct states found")
                .and_then(|(before, _)| before.split_whitespace().last())
                .and_then(|count| count.replace(',', "").parse::<u64>().ok())
                .is_some_and(|count| count > 0)
        })
    {
        return Err("TLC did not finish a nonempty exhaustive exploration".into());
    }
    Ok(())
}
