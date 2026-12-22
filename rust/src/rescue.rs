//! Frees a bench Chromium whose crashed child is still held by the crash reporter.
//!
//! When the GPU process dies while `chrome_crashpad_handler` is attached to it, the
//! handler can leave the dead child as a traced zombie. The zygote then blocks in
//! `wait4`, the browser blocks on the zygote, and CDP stops answering for good.
//! Ending only the handler lets the kernel reap the child: tabs and logins survive.

use std::collections::HashMap;
use std::fs;
use std::time::{Duration, Instant};

/// A healthy crash report detaches well before this.
const STUCK_AFTER: Duration = Duration::from_secs(6);
const SCAN_EVERY: Duration = Duration::from_secs(3);

/// `(name, state, tracer)` from `/proc/PID/status`.
pub(crate) fn parse_status(text: &str) -> Option<(String, char, i32)> {
    let field = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)).map(str::trim);
    Some((
        field("Name:")?.to_string(),
        field("State:")?.chars().next()?,
        field("TracerPid:")?.parse().ok()?,
    ))
}

fn status(pid: i32) -> Option<(String, char, i32)> {
    parse_status(&fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
}

/// The crash reporter of a bench, never one from the human's own browser.
fn is_bench_crash_handler(pid: i32) -> bool {
    status(pid).is_some_and(|(name, _, _)| name.starts_with("chrome_crashpad"))
        && fs::read_to_string(format!("/proc/{pid}/cgroup"))
            .is_ok_and(|c| c.contains("/agent-bench@"))
}

/// Zombies still traced by a bench crash reporter, as `(zombie, handler)`.
fn held_zombies() -> Vec<(i32, i32)> {
    let Ok(dir) = fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter_map(|pid| match status(pid)? {
            (_, 'Z', tracer) if tracer > 0 && is_bench_crash_handler(tracer) => Some((pid, tracer)),
            _ => None,
        })
        .collect()
}

/// Pairs held for longer than `STUCK_AFTER`; forgets the ones that went away.
pub(crate) fn overdue(
    seen: &mut HashMap<(i32, i32), Instant>,
    held: &[(i32, i32)],
    now: Instant,
) -> Vec<(i32, i32)> {
    seen.retain(|pair, _| held.contains(pair));
    held.iter()
        .copied()
        .filter(|pair| now.duration_since(*seen.entry(*pair).or_insert(now)) >= STUCK_AFTER)
        .collect()
}

/// Runs apart from the supervisor lock, so a mute browser cannot delay its own rescue.
pub fn spawn() {
    std::thread::spawn(|| {
        let mut seen = HashMap::new();
        loop {
            for (zombie, handler) in overdue(&mut seen, &held_zombies(), Instant::now()) {
                // SIGKILL: the handler may be stopped or wedged and ignore SIGTERM.
                unsafe { libc::kill(handler, libc::SIGKILL) };
                eprintln!("agent-bench-views rescue: Chromium preso pelo registrador de falhas; encerrei {handler}, que segurava {zombie}");
            }
            std::thread::sleep(SCAN_EVERY);
        }
    });
}
