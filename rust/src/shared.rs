//! Rules of a shared bench (`cofre`): one logged-in browser used by many agents.
//!
//! Agents use their own tab there and nothing else. Programs run in a bench of
//! their own, actions that touch the whole screen take a short turn, idle tabs
//! are closed and pinned sites come back after a browser restart.

use crate::config::{Paths, VAULT, atomic_write_private, unix_now};
use crate::control::{FileLock, bench_rpc};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::env;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

/// A turn lapses this long after its holder's last action.
const TURN_TTL_SECS: f64 = 20.0;
const TURN_WAIT: Duration = Duration::from_secs(25);
const IDLE_TAB_SECS: f64 = 3.0 * 3600.0;
const MEMORY_WAIT: Duration = Duration::from_secs(60);
/// Window and capture tools. None of them starts another program.
const WINDOW_TOOLS: &[&str] = &[
    "import", "true", "wmctrl", "xclip", "xdotool", "xprop", "xrandr", "xwininfo",
];
const XDOTOOL_CHANGES: &[&str] = &[
    "click", "key", "keydown", "keyup", "mousedown", "mousemove", "mousemove_relative", "mouseup",
    "set_desktop", "set_window", "type", "windowactivate", "windowclose", "windowfocus",
    "windowkill", "windowmap", "windowminimize", "windowmove", "windowquit", "windowraise",
    "windowreparent", "windowsize", "windowstate", "windowunmap",
];
/// Input tools of the desktop driver that act on whatever is on screen.
const INPUT_TOOLS: &[&str] = &["click", "drag", "hotkey", "press_key", "scroll", "type_text"];

pub fn is_shared(name: &str) -> bool {
    match env::var("AGENT_BENCH_COMPARTILHADAS") {
        Ok(list) => list.split(',').any(|n| n.trim() == name),
        Err(_) => name == VAULT,
    }
}

pub fn is_input_tool(tool: &str) -> bool {
    INPUT_TOOLS.contains(&tool)
}

fn base_name(program: &str) -> Option<&str> {
    let path = Path::new(program);
    let trusted = !program.contains('/') || path.parent() == Some(Path::new("/usr/bin"));
    trusted.then(|| path.file_name()?.to_str()).flatten()
}

/// Only window tools run inside a shared bench: a test suite or a second browser
/// there eats the memory of everyone's logged-in browser.
pub fn refuse_program(name: &str, argv: &[String]) -> Result<()> {
    if !is_shared(name) || argv.is_empty() {
        return Ok(());
    }
    let tool = base_name(&argv[0]).filter(|b| WINDOW_TOOLS.contains(b));
    // xdotool can run programs through `exec`, `behave` and script files.
    let runs_programs = tool == Some("xdotool")
        && (argv[1..].iter().any(|a| a == "exec" || a == "-" || a.starts_with("behave"))
            || argv.get(1).is_some_and(|a| a.contains('/')));
    if tool.is_some() && !runs_programs {
        return Ok(());
    }
    bail!(
        "cofre_fechado: '{name}' é o navegador logado de todos os agentes; nele se usa só a sua aba \
         (agent-bench-web --bench {name} --mission SUA). Testes, scripts e outros navegadores rodam \
         em bancada própria: agent-bench ensure NOME && agent-bench exec NOME -- COMANDO"
    )
}

/// The bench's own browser on its own profile: without this exception a shared
/// bench can never reopen Chromium after a restart.
pub fn is_own_browser(argv: &[String], profile: &Path) -> bool {
    let program = argv.first().and_then(|p| base_name(p));
    let own_dir = format!("--user-data-dir={}", profile.display());
    let mut dirs = argv.iter().filter(|a| a.starts_with("--user-data-dir"));
    matches!(program, Some("chromium" | "chromium-browser" | "google-chrome-stable"))
        && dirs.next() == Some(&own_dir)
        && dirs.next().is_none()
        && !argv.iter().any(|a| a.starts_with("--headless"))
}

/// Whether a window tool changes the screen others are using, not just reads it.
pub fn changes_screen(argv: &[String]) -> bool {
    let Some(tool) = argv.first().and_then(|p| base_name(p)) else { return false };
    let args = &argv[1..];
    let has = |list: &[&str]| args.iter().any(|a| list.contains(&a.as_str()));
    match tool {
        "xdotool" => has(XDOTOOL_CHANGES),
        "wmctrl" => has(&["-a", "-c", "-e", "-r", "-R", "-s"]),
        "xrandr" => args.iter().any(|a| !["-q", "--query", "--current", "--listmonitors"].contains(&a.as_str())),
        "xclip" => !has(&["-o", "-out"]),
        _ => false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub holder: String,
    pub what: String,
    pub until: f64,
}

/// `Err` carries the turn of someone else that is still running.
pub fn claim(current: Option<Turn>, me: &str, what: &str, now: f64) -> Result<Turn, Turn> {
    match current {
        Some(t) if t.holder != me && t.until > now => Err(t),
        _ => Ok(Turn { holder: me.into(), what: what.into(), until: now + TURN_TTL_SECS }),
    }
}

/// The agent behind this process, so that its successive commands share one turn.
fn holder_id() -> String {
    if let Ok(id) = env::var("AGENT_BENCH_AGENTE") {
        return id;
    }
    let mut pid = std::process::id() as i32;
    while pid > 1 {
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else { break };
        let Some((head, tail)) = stat.rsplit_once(')') else { break };
        let comm = head.split_once('(').map(|(_, c)| c).unwrap_or("");
        if ["agy", "claude", "codex", "cursor-agent", "gemini", "opencode", "pi"].contains(&comm) {
            return format!("{comm}:{pid}");
        }
        pid = tail.split_whitespace().nth(1).and_then(|p| p.parse().ok()).unwrap_or(0);
    }
    format!("sessao:{}", unsafe { libc::getsid(0) })
}

/// Before an action on the whole screen of a shared bench. Waits for another
/// agent's turn to lapse; tabs driven by `agent-bench-web` never need one.
pub fn take_turn(paths: &Paths, name: &str, what: &str) -> Result<()> {
    if !is_shared(name) {
        return Ok(());
    }
    let dir = paths.bench_runtime(name);
    let file = dir.join("vez.json");
    let me = holder_id();
    let deadline = Instant::now() + TURN_WAIT;
    loop {
        let busy = {
            let _lock = FileLock::exclusive(&dir.join("vez.lock"))?;
            let current = fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok());
            match claim(current, &me, what, unix_now()) {
                Ok(turn) => {
                    atomic_write_private(&file, &serde_json::to_vec(&turn)?)?;
                    return Ok(());
                }
                Err(busy) => busy,
            }
        };
        if Instant::now() >= deadline {
            bail!(
                "vez_ocupada: {} está usando a tela inteira de '{name}' ({}). Sua aba continua \
                 livre pelo agent-bench-web; tente de novo em {:.0}s.",
                busy.holder,
                busy.what,
                (busy.until - unix_now()).max(1.0)
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Sites listed in `fixas.txt` of the bench, one URL per line.
pub fn pinned(paths: &Paths, name: &str) -> Vec<String> {
    fs::read_to_string(paths.bench_state(name).join("fixas.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("https://") || l.starts_with("http://"))
        .map(str::to_string)
        .collect()
}

fn field_kib(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(key))?.split_whitespace().next()?.parse().ok()
}

/// Low free memory, or every task stalling on memory for a fifth of the time.
pub fn memory_tight(meminfo: &str, pressure: &str, min_gib: u64) -> bool {
    let low = field_kib(meminfo, "MemAvailable:").is_some_and(|k| k < min_gib * 1024 * 1024);
    let stalled = pressure
        .lines()
        .find(|l| l.starts_with("full "))
        .and_then(|l| l.split_whitespace().find_map(|f| f.strip_prefix("avg10=")))
        .and_then(|v| v.parse::<f64>().ok())
        .is_some_and(|v| v > 20.0);
    low || stalled
}

/// Holds back one more bench while the PC is out of memory.
pub fn wait_for_memory(name: &str) -> Result<()> {
    if is_shared(name) {
        return Ok(());
    }
    let min_gib = env::var("AGENT_BENCH_MEM_MIN_GIB").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    let read = |p: &str| fs::read_to_string(p).unwrap_or_default();
    let deadline = Instant::now() + MEMORY_WAIT;
    while memory_tight(&read("/proc/meminfo"), &read("/proc/pressure/memory"), min_gib) {
        if Instant::now() >= deadline {
            bail!(
                "pc_sem_memoria: não abri a bancada '{name}' porque o PC está sem memória. Encerre \
                 bancadas suas que já terminaram (agent-bench stop NOME) e tente de novo."
            );
        }
        std::thread::sleep(Duration::from_secs(3));
    }
    Ok(())
}

/// Every reaper round: brings back a closed shared browser that has pinned sites
/// and closes its tabs nobody has touched for hours.
pub fn keep_house(paths: &Paths) -> Vec<String> {
    let mut done = Vec::new();
    let Ok(rd) = fs::read_dir(&paths.runtime_dir) else { return done };
    for entry in rd.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
        let human = ["human-control", "human-coop"].iter().any(|f| entry.path().join(f).exists());
        if !is_shared(&name) || human || !entry.path().join("control.sock").exists() {
            continue;
        }
        let keep = pinned(paths, &name);
        let snap = crate::bench::browser_snapshot(paths, &name);
        if snap.status != "conectado" {
            if !keep.is_empty()
                && snap.pid.is_none()
                && let Ok(info) = bench_rpc(paths, &name, &json!({ "action": "status" }), 2)
                && crate::bench::open_browser(paths, &name, &info, &[]).is_ok()
            {
                done.push(format!("{name}(navegador reaberto)"));
            }
            continue;
        }
        let idle = env::var("AGENT_BENCH_ABA_PARADA_SEGUNDOS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(IDLE_TAB_SECS);
        let closed = crate::web::close_idle_tabs(paths, &name, idle, &keep);
        if closed > 0 {
            done.push(format!("{name}({closed} abas paradas)"));
        }
    }
    done
}
