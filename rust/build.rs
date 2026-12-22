//! Records the source revision so a running supervisor can say what it is.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn main() {
    let dirty = git(&["status", "--porcelain", "--untracked-files=no", "--", "."]).is_some();
    let commit = match git(&["rev-parse", "--short=7", "HEAD"]) {
        Some(head) if dirty => format!("{head}-dirty"),
        Some(head) => head,
        None => "unknown".into(),
    };
    println!("cargo:rustc-env=AGENT_BENCH_COMMIT={commit}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    if let Some(head_log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        println!("cargo:rerun-if-changed={head_log}");
    }
}
