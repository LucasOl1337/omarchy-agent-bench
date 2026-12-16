//! Remote benches: a bench listed in `[remote_benches]` (e.g. `napassarela-temu = "pc-isa"`)
//! lives on another machine running agent-bench. Every consumer on this machine keeps calling
//! `agent-bench cdp/ensure/browser-status` and `agent-bench-web` with the same name; this module
//! runs the command on the remote host over SSH and exposes the remote Chromium CDP on a fixed
//! local port through a persistent SSH tunnel (`agent-bench-tunnel@NAME.service`), so the
//! returned `browser_url`/`port`/`webSocketDebuggerUrl` are local.
//!
//! Profiles and cookies never move: the remote bench keeps its own profile and logs in there.
//! `AGENT_BENCH_LOCAL=1` bypasses the routing (diagnostics, rollback of the local bench).

use crate::bench::http_local_get_json;
use crate::config::{BenchConfig, Paths, atomic_write_private, ensure_private_dir};
use crate::control::{FileLock, systemd_env};
use crate::profiles::ProfileCatalog;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const TUNNEL_PORT_FIRST: u16 = 29100;
pub const TUNNEL_PORT_LAST: u16 = 29199;

/// Secret handed over by the local `fill-secret` proxy through SSH stdin (`--secret-stdin`).
/// Only the CLI sets it, never the MCP server (whose stdin is the protocol stream).
pub static SECRET_FROM_STDIN: OnceLock<String> = OnceLock::new();

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TunnelState {
    pub host: String,
    pub local_port: u16,
    #[serde(default)]
    pub remote_port: Option<u16>,
}

/// Remote host for `name`, or `None` when the bench is local (or `AGENT_BENCH_LOCAL=1`).
pub fn remote_host(cfg: &BenchConfig, name: &str) -> Option<String> {
    if env::var("AGENT_BENCH_LOCAL").is_ok_and(|v| v == "1") {
        return None;
    }
    cfg.remote_benches
        .get(name)
        .map(|h| h.trim().to_string())
        .filter(|h| valid_host(h))
}

pub fn valid_host(h: &str) -> bool {
    !h.is_empty()
        && !h.starts_with('-')
        && h.len() <= 253
        && h.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@'))
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn state_dir(paths: &Paths) -> PathBuf {
    paths.state_dir.join("remote")
}

fn state_path(paths: &Paths, name: &str) -> PathBuf {
    state_dir(paths).join(format!("{name}.json"))
}

fn control_path(paths: &Paths, name: &str) -> PathBuf {
    paths.runtime_dir.join("remote").join(format!("{name}.ssh"))
}

pub fn tunnel_unit(name: &str) -> String {
    format!("agent-bench-tunnel@{name}.service")
}

fn load_state(paths: &Paths, name: &str) -> Option<TunnelState> {
    fs::read_to_string(state_path(paths, name))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

fn save_state(paths: &Paths, name: &str, st: &TunnelState) -> Result<()> {
    ensure_private_dir(&state_dir(paths))?;
    atomic_write_private(&state_path(paths, name), &serde_json::to_vec_pretty(st)?)
}

/// Ports already promised to other remote benches.
fn reserved_ports(paths: &Paths, except: &str) -> Vec<u16> {
    let Ok(rd) = fs::read_dir(state_dir(paths)) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                return None;
            }
            if p.file_stem().and_then(|s| s.to_str()) == Some(except) {
                return None;
            }
            fs::read_to_string(&p)
                .ok()
                .and_then(|t| serde_json::from_str::<TunnelState>(&t).ok())
                .map(|s| s.local_port)
        })
        .collect()
}

pub fn pick_port(reserved: &[u16], is_free: impl Fn(u16) -> bool) -> Option<u16> {
    (TUNNEL_PORT_FIRST..=TUNNEL_PORT_LAST).find(|p| !reserved.contains(p) && is_free(*p))
}

fn port_free(p: u16) -> bool {
    TcpListener::bind(("127.0.0.1", p)).is_ok()
}

fn ssh_base(paths: &Paths) -> Vec<String> {
    let mut v = vec!["ssh".to_string()];
    // Always the user's config: /etc/ssh/ssh_config.d may be unreadable in sandboxes.
    let cfg = paths.home.join(".ssh/config");
    if cfg.exists() {
        v.push("-F".into());
        v.push(cfg.to_string_lossy().into_owned());
    }
    for o in ["BatchMode=yes", "ConnectTimeout=10"] {
        v.push("-o".into());
        v.push(o.into());
    }
    v
}

/// Run `remote_cmd` (a shell string) on `host`, reusing the tunnel's SSH connection when it
/// is up. Returns (exit code, stdout, stderr). Never inherits stdio, so a stray background
/// SSH master can not hold the caller's pipes open.
pub fn run_ssh(
    paths: &Paths,
    name: &str,
    host: &str,
    remote_cmd: &str,
    stdin_data: Option<&[u8]>,
    timeout: Duration,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut argv = ssh_base(paths);
    let sock = control_path(paths, name);
    argv.push("-o".into());
    argv.push("ControlMaster=no".into());
    argv.push("-o".into());
    if sock.exists() {
        argv.push(format!("ControlPath={}", sock.display()));
    } else {
        argv.push("ControlPath=none".into());
    }
    if stdin_data.is_none() {
        argv.push("-n".into());
    }
    argv.push("--".into());
    argv.push(host.into());
    argv.push(remote_cmd.into());
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(if stdin_data.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("executando ssh")?;
    if let (Some(data), Some(mut sin)) = (stdin_data, child.stdin.take()) {
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = sin.write_all(&data);
        });
    }
    let mut so = child.stdout.take().ok_or_else(|| anyhow!("ssh sem stdout"))?;
    let mut se = child.stderr.take().ok_or_else(|| anyhow!("ssh sem stderr"))?;
    let to = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let te = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("REMOTO_TIMEOUT: {host} não respondeu em {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = to.join().unwrap_or_default();
    let err = te.join().unwrap_or_default();
    Ok((status.code().unwrap_or(255), out, err))
}

pub fn remote_command(argv: &[String]) -> String {
    let quoted: Vec<String> = argv.iter().map(|a| shell_quote(a)).collect();
    format!("PATH=\"$HOME/.local/bin:$PATH\" exec {}", quoted.join(" "))
}

fn run_agent_bench(
    paths: &Paths,
    name: &str,
    host: &str,
    argv: &[String],
    stdin_data: Option<&[u8]>,
    timeout: Duration,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut full = vec!["agent-bench".to_string()];
    full.extend(argv.iter().cloned());
    let res = run_ssh(paths, name, host, &remote_command(&full), stdin_data, timeout)?;
    if res.0 == 255 {
        let err = String::from_utf8_lossy(&res.2);
        bail!("REMOTO_SSH_FALHOU: {host}: {}", err.trim().lines().last().unwrap_or("ssh falhou"));
    }
    Ok(res)
}

fn parse_json(out: &[u8], err: &[u8], host: &str) -> Result<Value> {
    let text = String::from_utf8_lossy(out);
    let trimmed = text.trim();
    serde_json::from_str(trimmed).map_err(|_| {
        let e = String::from_utf8_lossy(err);
        anyhow!(
            "REMOTO_RESPOSTA_INVALIDA ({host}): {}",
            e.trim().lines().last().or_else(|| trimmed.lines().last()).unwrap_or("sem saída")
        )
    })
}

/// First contact: allocate the local port and make sure the remote profile is persistent
/// (otherwise the remote engine marks it disposable and wipes the login when it stops).
fn prepare(paths: &Paths, name: &str, host: &str) -> Result<TunnelState> {
    ensure_private_dir(&state_dir(paths))?;
    let _lock = FileLock::exclusive(&state_dir(paths).join(".alloc.lock"))?;
    if let Some(mut st) = load_state(paths, name) {
        if st.host != host {
            st.host = host.to_string();
            st.remote_port = None;
            save_state(paths, name, &st)?;
        }
        return Ok(st);
    }
    let catalog = ProfileCatalog::load(paths);
    let desc = catalog
        .profiles
        .get(name)
        .map(|p| p.description.clone())
        .unwrap_or_else(|| "bancada remota persistente".into());
    let (code, _, err) = run_agent_bench(
        paths,
        name,
        host,
        &["profile-save".into(), name.into(), desc],
        None,
        Duration::from_secs(30),
    )?;
    if code != 0 {
        bail!(
            "REMOTO_PERFIL: profile-save {name} em {host} falhou: {}",
            String::from_utf8_lossy(&err).trim()
        );
    }
    let port = pick_port(&reserved_ports(paths, name), port_free)
        .ok_or_else(|| anyhow!("Sem porta livre para túnel em {TUNNEL_PORT_FIRST}-{TUNNEL_PORT_LAST}"))?;
    let st = TunnelState { host: host.to_string(), local_port: port, remote_port: None };
    save_state(paths, name, &st)?;
    Ok(st)
}

fn systemctl(args: &[&str]) -> Result<bool> {
    let env_vars = systemd_env()?;
    let st = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .env_clear()
        .envs(env_vars)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("executando systemctl --user")?;
    Ok(st.success())
}

fn wait_cdp(port: u16, secs: u64) -> Option<Value> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Ok(v) = http_local_get_json(port, "/json/version", "GET") {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Point the bench's tunnel at `remote_port` and wait for the local CDP to answer.
pub fn ensure_tunnel(paths: &Paths, name: &str, host: &str, remote_port: u16) -> Result<(u16, Value)> {
    let _lock = FileLock::exclusive(&state_dir(paths).join(format!("{name}.lock")))?;
    let mut st = prepare(paths, name, host)?;
    let unit = tunnel_unit(name);
    let retarget = st.remote_port != Some(remote_port);
    if retarget {
        st.remote_port = Some(remote_port);
        save_state(paths, name, &st)?;
        systemctl(&["restart", &unit])?;
    } else if !systemctl(&["is-active", "--quiet", &unit])? {
        systemctl(&["start", &unit])?;
    }
    if let Some(v) = wait_cdp(st.local_port, 15) {
        return Ok((st.local_port, v));
    }
    // Tunnel up but stale (remote restarted under the same port, network blip): one restart.
    systemctl(&["restart", &unit])?;
    wait_cdp(st.local_port, 15)
        .map(|v| (st.local_port, v))
        .ok_or_else(|| anyhow!("TUNEL_SEM_CDP: {unit} não expôs o CDP de {host} em 127.0.0.1:{}", st.local_port))
}

/// Rewrite a remote browser snapshot so every endpoint is local. The remote PID is kept only
/// as `remote_pid`: a local process with the same number must never be touched.
pub fn localize_snapshot(snap: &mut Value, host: &str, local: Option<(u16, &Value)>) {
    let Some(obj) = snap.as_object_mut() else {
        return;
    };
    if let Some(pid) = obj.remove("pid") {
        obj.insert("remote_pid".into(), pid);
    }
    obj.insert("remote".into(), json!(host));
    let Some((port, version)) = local else {
        obj.remove("browser_url");
        obj.remove("webSocketDebuggerUrl");
        if let Some(p) = obj.remove("port") {
            obj.insert("remote_port".into(), p);
        }
        return;
    };
    if let Some(p) = obj.remove("port") {
        obj.insert("remote_port".into(), p);
    }
    obj.insert("port".into(), json!(port));
    obj.insert("browser_url".into(), json!(format!("http://127.0.0.1:{port}")));
    let ws = version
        .get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            obj.get("webSocketDebuggerUrl")
                .and_then(|v| v.as_str())
                .and_then(|u| u.find("/devtools/").map(|i| format!("ws://127.0.0.1:{port}{}", &u[i..])))
        });
    if let Some(ws) = ws {
        obj.insert("webSocketDebuggerUrl".into(), json!(ws));
    }
}

fn localize_cdp(paths: &Paths, name: &str, host: &str, snap: &mut Value) -> Result<()> {
    let connected = snap.get("status").and_then(|v| v.as_str()) == Some("conectado");
    let rport = snap.get("port").and_then(|v| v.as_u64()).and_then(|p| u16::try_from(p).ok());
    match (connected, rport) {
        (true, Some(rp)) => {
            let (lp, version) = ensure_tunnel(paths, name, host, rp)?;
            localize_snapshot(snap, host, Some((lp, &version)));
        }
        _ => localize_snapshot(snap, host, None),
    }
    Ok(())
}

/// `ensure`/`cdp` of a remote bench (the remote engine starts Xvnc + Chromium as needed).
pub fn ensure(paths: &Paths, name: &str, host: &str, with_browser: bool, url: Option<&str>) -> Result<Value> {
    prepare(paths, name, host)?;
    let mut argv = vec!["ensure".to_string(), name.to_string()];
    if with_browser || url.is_some() {
        argv.push("--browser".into());
    }
    if let Some(u) = url {
        argv.push(format!("--url={u}"));
    }
    let (code, out, err) = run_agent_bench(paths, name, host, &argv, None, Duration::from_secs(120))?;
    if code != 0 {
        bail!(
            "REMOTO_ENSURE ({host}): {}",
            String::from_utf8_lossy(&err).trim().lines().last().unwrap_or("falhou")
        );
    }
    let mut info = parse_json(&out, &err, host)?;
    if let Some(obj) = info.as_object_mut() {
        obj.insert("remote".into(), json!(host));
        for k in ["display", "viewer_socket", "socket", "env"] {
            if let Some(v) = obj.remove(k) {
                obj.insert(format!("remote_{k}"), v);
            }
        }
        if let Some(cdp) = obj.get_mut("cdp") {
            localize_cdp(paths, name, host, cdp)?;
        }
    }
    Ok(info)
}

pub fn browser_status(paths: &Paths, name: &str, host: &str) -> Result<Value> {
    let (_, out, err) = run_agent_bench(
        paths,
        name,
        host,
        &["browser-status".into(), name.into()],
        None,
        Duration::from_secs(60),
    )?;
    let mut snap = parse_json(&out, &err, host)?;
    localize_cdp(paths, name, host, &mut snap)?;
    Ok(snap)
}

/// Plain passthrough (status, doctor, exec, launch, clipboard…): output and exit code as-is.
pub fn passthrough(paths: &Paths, name: &str, host: &str, argv: &[String], stdin_data: Option<&[u8]>) -> Result<i32> {
    let (code, out, err) = run_agent_bench(paths, name, host, argv, stdin_data, Duration::from_secs(330))?;
    std::io::stdout().write_all(&out)?;
    std::io::stderr().write_all(&err)?;
    Ok(code)
}

pub fn stop(paths: &Paths, name: &str, host: &str, preserve_profile: bool) -> Result<i32> {
    let mut argv = vec!["stop".to_string(), name.to_string()];
    if preserve_profile {
        argv.push("--preserve-profile".into());
    }
    let code = passthrough(paths, name, host, &argv, None)?;
    let _ = systemctl(&["stop", &tunnel_unit(name)]);
    Ok(code)
}

fn fetch_remote_file(paths: &Paths, name: &str, host: &str, remote: &str, local: &Path) -> Result<()> {
    let (code, out, err) = run_ssh(
        paths,
        name,
        host,
        &format!("cat -- {}", shell_quote(remote)),
        None,
        Duration::from_secs(60),
    )?;
    if code != 0 {
        bail!("REMOTO_ARQUIVO: {}", String::from_utf8_lossy(&err).trim());
    }
    if let Some(parent) = local.parent() {
        fs::create_dir_all(parent)?;
    }
    atomic_write_private(local, &out)
}

/// Desktop capture of a remote bench, copied to `local`.
pub fn desktop_screenshot(paths: &Paths, name: &str, host: &str, local: &Path) -> Result<()> {
    let tmp = format!("$HOME/.cache/agent-bench/shots/{name}-{:08x}.png", rand::random::<u32>());
    let cmd = format!(
        "umask 077; mkdir -p \"$HOME/.cache/agent-bench/shots\" && PATH=\"$HOME/.local/bin:$PATH\" agent-bench screenshot {n} \"{tmp}\" >/dev/null && cat \"{tmp}\"; rc=$?; rm -f \"{tmp}\"; exit $rc",
        n = shell_quote(name)
    );
    let (code, out, err) = run_ssh(paths, name, host, &cmd, None, Duration::from_secs(60))?;
    if code != 0 || out.is_empty() {
        bail!("screenshot remoto falhou em {host}: {}", String::from_utf8_lossy(&err).trim());
    }
    atomic_write_private(local, &out)
}

fn push_remote_file(paths: &Paths, name: &str, host: &str, local: &Path, token: &str) -> Result<String> {
    let data = fs::read(local).with_context(|| format!("lendo {}", local.display()))?;
    let base = local
        .file_name()
        .and_then(|b| b.to_str())
        .ok_or_else(|| anyhow!("arquivo sem nome: {}", local.display()))?;
    let cmd = format!(
        "umask 077; d=\"$HOME/.cache/agent-bench/uploads/{token}\"; mkdir -p \"$d\" && cat > \"$d\"/{b} && printf '%s' \"$d\"/{b}",
        b = shell_quote(base)
    );
    let (code, out, err) = run_ssh(paths, name, host, &cmd, Some(&data), Duration::from_secs(120))?;
    if code != 0 {
        bail!("REMOTO_UPLOAD: {}", String::from_utf8_lossy(&err).trim());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn val_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `agent-bench web` argv for the remote engine. Values go as `--flag=value` so a text that
/// starts with `-` is never parsed as an option.
pub fn web_argv(args: &Value) -> Vec<String> {
    let g = |k: &str| args.get(k);
    let mut v = vec![
        "web".to_string(),
        format!("--bench={}", g("bench").and_then(val_str).unwrap_or_default()),
        format!("--mission={}", g("mission").and_then(val_str).unwrap_or_default()),
    ];
    const FLAGS: &[(&str, &str)] = &[
        ("tab", "--tab"),
        ("url", "--url"),
        ("ref", "--ref"),
        ("mark", "--mark"),
        ("text", "--text"),
        ("key", "--key"),
        ("query", "--query"),
        ("since", "--since"),
        ("snapshot", "--snapshot"),
        ("frame", "--frame"),
        ("popup", "--popup"),
        ("output", "--output"),
        ("reason", "--reason"),
        ("next_step", "--next-step"),
        ("vault_item", "--vault-item"),
        ("vault_profile", "--vault-profile"),
        ("origin", "--origin"),
        ("field", "--field"),
        ("timeout_ms", "--timeout-ms"),
        ("offset", "--offset"),
        ("limit", "--limit"),
        ("x", "--x"),
        ("y", "--y"),
        ("dx", "--dx"),
        ("dy", "--dy"),
    ];
    for (k, flag) in FLAGS {
        if let Some(s) = g(k).and_then(val_str) {
            v.push(format!("{flag}={s}"));
        }
    }
    if g("marks").and_then(|m| m.as_bool()) == Some(true) {
        v.push("--marks".into());
    }
    for (k, flag) in [("keep_tabs", "--keep-tab"), ("files", "--file")] {
        if let Some(arr) = g(k).and_then(|a| a.as_array()) {
            for item in arr.iter().filter_map(val_str) {
                v.push(format!("{flag}={item}"));
            }
        }
    }
    if let Some(steps) = g("steps") {
        v.push(format!("--steps-json={steps}"));
    }
    v.push("--".into());
    v.push(g("action").and_then(val_str).unwrap_or_default());
    v
}

fn local_screenshot_path(paths: &Paths, name: &str, mission: &str, raw: Option<&str>) -> Result<PathBuf> {
    if let Some(r) = raw.map(str::trim).filter(|r| !r.is_empty()) {
        let p = PathBuf::from(r);
        return Ok(if p.is_absolute() { p } else { env::current_dir()?.join(p) });
    }
    let dir = paths.bench_state(name).join("capturas");
    ensure_private_dir(&dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    Ok(dir.join(format!("{mission}-{stamp}.png")))
}

/// `agent-bench-web` / MCP `bench_web` against a remote bench. Mission state lives remotely.
pub async fn web(paths: &Paths, name: &str, host: &str, mut args: Value) -> Result<Value> {
    prepare(paths, name, host)?;
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mission = args.get("mission").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut stdin_secret: Option<Vec<u8>> = None;
    let mut local_shot: Option<PathBuf> = None;

    match action.as_str() {
        "fill-secret" => {
            let item = args
                .get("vault_item")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("vault_item_required: informe --vault-item com o nome exato do item no cofre"))?
                .to_string();
            let profile = args
                .get("vault_profile")
                .and_then(|v| v.as_str())
                .filter(|s| matches!(*s, "pessoal" | "teiax"))
                .unwrap_or("pessoal")
                .to_string();
            let mut cmd = Command::new("cofre");
            cmd.args([profile.as_str(), "pega", item.as_str()]);
            if let Some(f) = args.get("field").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                cmd.arg(f);
            }
            let out = cmd
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .map_err(|e| anyhow!("cofre_exec_failed: {e}"))?;
            if !out.status.success() {
                bail!("cofre_fetch_failed: cofre {profile} pega falhou (exit {})", out.status);
            }
            let mut secret = out.stdout;
            while secret.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                secret.pop();
            }
            if secret.is_empty() {
                bail!("cofre_empty_secret: item sem valor");
            }
            stdin_secret = Some(secret);
        }
        "screenshot" => {
            let raw = args.get("output").and_then(|v| v.as_str()).map(str::to_string);
            local_shot = Some(local_screenshot_path(paths, name, &mission, raw.as_deref())?);
            if let Some(o) = args.as_object_mut() {
                o.remove("output");
            }
        }
        "upload" => {
            let files: Vec<String> = args
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|f| f.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let token = format!("{name}-{:08x}", rand::random::<u32>());
            let mut remote_files = Vec::new();
            for f in files {
                remote_files.push(push_remote_file(paths, name, host, Path::new(&f), &token)?);
            }
            args["files"] = json!(remote_files);
        }
        _ => {}
    }

    let mut argv = web_argv(&args);
    if stdin_secret.is_some() {
        let pos = argv.len() - 2; // before `-- ACTION`
        argv.insert(pos, "--secret-stdin".into());
    }
    let timeout = args.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(0) / 1000 + 180;
    let res = run_agent_bench(paths, name, host, &argv, stdin_secret.as_deref(), Duration::from_secs(timeout));
    drop(stdin_secret);
    let (_, out, err) = res?;
    let mut val = parse_json(&out, &err, host)?;
    if let Some(e) = val.get("error").and_then(|v| v.as_str()) {
        bail!("{e}");
    }
    if let (Some(local), Some(remote_path)) =
        (local_shot, val.get("path").and_then(|v| v.as_str()).map(str::to_string))
    {
        fetch_remote_file(paths, name, host, &remote_path, &local)?;
        val["path"] = json!(local.to_string_lossy());
        val["remote_path"] = json!(remote_path);
    }
    if let Some(o) = val.as_object_mut() {
        o.insert("remote".into(), json!(host));
    }
    Ok(val)
}

/// `agent-bench _tunnel NAME`, run by `agent-bench-tunnel@NAME.service`: replaces itself with
/// `ssh -N -L 127.0.0.1:LOCAL:127.0.0.1:REMOTE HOST`, which is also the bench's SSH master.
pub fn exec_tunnel(paths: &Paths, name: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let st = load_state(paths, name).ok_or_else(|| anyhow!("sem estado de túnel para {name}"))?;
    let rport = st
        .remote_port
        .ok_or_else(|| anyhow!("túnel {name} ainda sem porta remota (rode agent-bench cdp {name})"))?;
    if !valid_host(&st.host) {
        bail!("host inválido no estado do túnel {name}");
    }
    let sock = control_path(paths, name);
    if let Some(parent) = sock.parent() {
        ensure_private_dir(parent)?;
    }
    let _ = fs::remove_file(&sock);
    let mut argv = ssh_base(paths);
    for o in [
        "ExitOnForwardFailure=yes".to_string(),
        "ServerAliveInterval=15".to_string(),
        "ServerAliveCountMax=3".to_string(),
        "ControlMaster=yes".to_string(),
        format!("ControlPath={}", sock.display()),
        "ControlPersist=no".to_string(),
    ] {
        argv.push("-o".into());
        argv.push(o);
    }
    argv.push("-N".into());
    argv.push("-L".into());
    argv.push(format!("127.0.0.1:{}:127.0.0.1:{rport}", st.local_port));
    argv.push("--".into());
    argv.push(st.host.clone());
    let err = Command::new(&argv[0]).args(&argv[1..]).exec();
    Err(anyhow!("exec ssh: {err}"))
}
