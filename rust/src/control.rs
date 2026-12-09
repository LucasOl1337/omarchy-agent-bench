use crate::config::{Paths, atomic_write_private, ensure_private_dir, unix_now};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

pub const HARNESSES: &[&str] = &[
    "antigravity",
    "claude",
    "codex",
    "cursor",
    "gemini",
    "grok",
    "hermes",
    "jcode",
    "opencode",
    "pi",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnerRecord {
    pub owner: String,
    pub claimed_at: f64,
    pub owner_origin: String,
    pub metadata_version: u32,
    pub last_actor: String,
    pub last_seen_at: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ControlMode {
    Agente,
    Coop,
    Humano,
}

impl ControlMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Agente => "agente",
            Self::Coop => "coop",
            Self::Humano => "humano",
        }
    }
}

pub struct FileLock {
    _file: File,
}

impl FileLock {
    pub fn shared(path: &Path) -> Result<Self> {
        Self::acquire(path, libc::LOCK_SH)
    }

    pub fn exclusive(path: &Path) -> Result<Self> {
        Self::acquire(path, libc::LOCK_EX)
    }

    pub fn try_exclusive(path: &Path) -> Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                return Ok(None);
            }
            return Err(err.into());
        }
        Ok(Some(Self { _file: file }))
    }

    fn acquire(path: &Path, op: libc::c_int) -> Result<Self> {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), op) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self { _file: file })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Send one JSON-line RPC request to a Unix socket and return parsed reply (propagating `error`).
pub fn rpc(sock_path: &Path, payload: &Value, timeout_secs: u64) -> Result<Value> {
    let mut stream = UnixStream::connect(sock_path)
        .with_context(|| format!("sem resposta em {}", sock_path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(timeout_secs)))?;
    stream.set_write_timeout(Some(Duration::from_secs(timeout_secs)))?;
    let mut body = serde_json::to_vec(payload)?;
    body.push(b'\n');
    stream.write_all(&body)?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        bail!("conexão encerrada sem resposta em {}", sock_path.display());
    }
    let reply: Value = serde_json::from_str(&line)?;
    if let Some(err) = reply.get("error").and_then(|v| v.as_str()) {
        bail!("{err}");
    }
    Ok(reply)
}

pub fn views_rpc(paths: &Paths, action: &str, name: &str) -> Result<Value> {
    rpc(
        &paths.views_sock(),
        &serde_json::json!({ "action": action, "name": name }),
        15,
    )
    .map_err(|e| {
        anyhow!(
            "Acompanhamento indisponível ({e}). Verifique agent-bench-views.service; sem entrada no desktop humano."
        )
    })
}

pub fn bench_rpc(paths: &Paths, name: &str, payload: &Value, timeout_secs: u64) -> Result<Value> {
    rpc(&paths.bench_runtime(name).join("control.sock"), payload, timeout_secs)
}

pub fn mode_of(paths: &Paths, name: &str) -> (ControlMode, Option<f64>) {
    let rt = paths.bench_runtime(name);
    let human = rt.join("human-control");
    if human.exists() {
        return (ControlMode::Humano, mtime_secs(&human));
    }
    let coop = rt.join("human-coop");
    if coop.exists() {
        return (ControlMode::Coop, mtime_secs(&coop));
    }
    (ControlMode::Agente, last_activity(paths, name))
}

pub fn mtime_secs(path: &Path) -> Option<f64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs_f64())
}

pub fn touch_activity(paths: &Paths, name: &str) {
    let rt = paths.bench_runtime(name);
    let _ = ensure_private_dir(&rt);
    let _ = fs::write(rt.join("last_activity"), format!("{}\n", unix_now()));
}

pub fn last_activity(paths: &Paths, name: &str) -> Option<f64> {
    let rt = paths.bench_runtime(name);
    if let Ok(text) = fs::read_to_string(rt.join("last_activity"))
        && let Ok(ts) = text.trim().parse::<f64>()
    {
        return Some(ts);
    }
    mtime_secs(&rt.join("control.sock"))
}

/// Acquire shared control lease for an agent action: refuses immediately if Lucas paused the bench,
/// updates last activity, and notifies views supervisor (fast path skips Hyprland if already docked).
pub fn acquire_control(paths: &Paths, name: &str) -> Result<FileLock> {
    let rt = paths.bench_runtime(name);
    let lock = FileLock::shared(&rt.join("input.lock"))?;
    if rt.join("human-control").exists() {
        bail!(
            "O humano assumiu esta bancada. Aguarde ele devolver o controle; não execute resume por conta própria."
        );
    }
    touch_activity(paths, name);
    // Server without Hyprland (VPS station): there is no human desktop to dock the viewer into.
    if crate::hypr::hypr_socket_dir().is_ok() {
        let _ = views_rpc(paths, "dock", name)?;
    }
    Ok(lock)
}

/// Infer calling agent harness/origin from env vars or ancestor process tree in `/proc`.
pub fn infer_owner() -> String {
    if let Ok(explicit) = env::var("AGENT_BENCH_OWNER")
        && !explicit.trim().is_empty()
    {
        return explicit.trim().to_string();
    }
    if let Ok(maestri) = env::var("MAESTRI_AGENT_NAME")
        && !maestri.trim().is_empty()
    {
        return format!("maestri:{}", maestri.trim());
    }
    if let Ok(rotulo) = env::var("DESPACHO_ROTULO")
        && !rotulo.trim().is_empty()
    {
        return format!("hermes {}", rotulo.trim());
    }
    if env::var_os("DESPACHO_ID").is_some() || env::var_os("HERMES_SESSION_CHAT_ID").is_some() {
        return "hermes".to_string();
    }
    for (var, label) in [
        ("ANTIGRAVITY_CONVERSATION_ID", "antigravity"),
        ("CURSOR_TRACE_ID", "cursor"),
        ("CURSOR_SESSION", "cursor"),
        ("CLAUDECODE", "claude"),
        ("CLAUDE_CODE", "claude"),
        ("CODEX_HOME", "codex"),
        ("PI_SESSION", "pi"),
        ("HERMES_HOME", "hermes"),
        ("OPENCODE", "opencode"),
        ("GEMINI_CLI", "gemini"),
    ] {
        if env::var_os(var).is_some() {
            return label.to_string();
        }
    }
    owner_from_ancestors(unsafe { libc::getppid() }).unwrap_or_else(|| "agente".to_string())
}

pub fn owner_from_ancestors(mut pid: i32) -> Option<String> {
    for _ in 0..40 {
        if pid <= 1 {
            return None;
        }
        let cmdline = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let args: Vec<String> = cmdline
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        if args.iter().any(|a| a.contains("/.hermes/despachos/") || a.contains("despachar")) {
            return Some("hermes".to_string());
        }
        let names: Vec<String> = args
            .iter()
            .take(2)
            .filter_map(|a| Path::new(a).file_name().map(|n| n.to_string_lossy().to_lowercase()))
            .collect();
        if names.first().is_some_and(|n| n.starts_with("electron"))
            && args.iter().any(|a| a.contains("Daily Work app"))
        {
            return Some("dailywork".to_string());
        }
        if names.iter().any(|n| n == "claude9r" || n == "dsh") {
            return Some("hermes".to_string());
        }
        for &h in HARNESSES {
            if names
                .iter()
                .any(|n| n == h || n.starts_with(&format!("{h}-")) || n.starts_with(&format!("{h}.")))
            {
                return Some(h.to_string());
            }
        }
        pid = parent_pid(pid)?;
    }
    None
}

pub fn parent_pid(pid: i32) -> Option<i32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(1)?.parse().ok()
}

pub fn proc_start_ticks(pid: i32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(19)?.parse().ok()
}

pub fn load_owner(paths: &Paths, name: &str) -> Option<OwnerRecord> {
    for candidate in [
        paths.bench_state(name).join("owner.json"),
        paths.bench_runtime(name).join("owner.json"),
    ] {
        if let Ok(text) = fs::read_to_string(candidate)
            && let Ok(rec) = serde_json::from_str::<OwnerRecord>(&text)
            && !rec.owner.is_empty()
        {
            return Some(rec);
        }
    }
    None
}

pub fn claim_owner(paths: &Paths, name: &str, explicit: Option<&str>) -> Result<OwnerRecord> {
    let actor = explicit
        .map(str::to_string)
        .unwrap_or_else(infer_owner);
    let now = unix_now();
    // Fast path: avoid locking + 2 atomic writes on every web command when same actor just acted!
    if let Some(prev) = load_owner(paths, name)
        && prev.last_actor == actor
        && (now - prev.last_seen_at) < 30.0
    {
        return Ok(prev);
    }
    let rt = paths.bench_runtime(name);
    let st = paths.bench_state(name);
    ensure_private_dir(&rt)?;
    ensure_private_dir(&st)?;
    let _lock = FileLock::exclusive(&st.join("owner.lock"))?;
    let rec = match load_owner(paths, name) {
        Some(mut prev) => {
            prev.metadata_version = 2;
            prev.last_actor = actor;
            prev.last_seen_at = now;
            prev
        }
        None => OwnerRecord {
            owner: actor.clone(),
            claimed_at: now,
            owner_origin: "first_observed_actor".into(),
            metadata_version: 2,
            last_actor: actor,
            last_seen_at: now,
        },
    };
    let data = serde_json::to_vec_pretty(&rec)?;
    atomic_write_private(&st.join("owner.json"), &data)?;
    atomic_write_private(&rt.join("owner.json"), &data)?;
    Ok(rec)
}

/// Build clean systemd user environment (even when called from harnesses with custom XDG_RUNTIME_DIR).
pub fn systemd_env() -> Result<Vec<(String, String)>> {
    let uid = unsafe { libc::getuid() };
    let runtime = format!("/run/user/{uid}");
    let bus = format!("{runtime}/bus");
    if !Path::new(&bus).exists() {
        bail!("USER_BUS_INDISPONIVEL: socket local ausente em {bus}");
    }
    let mut out: Vec<(String, String)> = env::vars()
        .filter(|(k, _)| k != "XDG_RUNTIME_DIR" && k != "DBUS_SESSION_BUS_ADDRESS")
        .collect();
    out.push(("XDG_RUNTIME_DIR".into(), runtime));
    out.push(("DBUS_SESSION_BUS_ADDRESS".into(), format!("unix:path={bus}")));
    Ok(out)
}
