use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream as AsyncUnixStream;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HyprMonitor {
    pub id: i32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub scale: f64,
    #[serde(default)]
    pub focused: bool,
    #[serde(rename = "activeWorkspace")]
    pub active_workspace: WorkspaceRef,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct WorkspaceRef {
    #[serde(default)]
    pub id: i32,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HyprClient {
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub pid: i32,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub workspace: WorkspaceRef,
    #[serde(default)]
    pub monitor: i32,
    #[serde(default)]
    pub size: [i32; 2],
    #[serde(default)]
    pub floating: bool,
    #[serde(default)]
    pub xwayland: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ActiveWindow {
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub pid: i32,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub workspace: Option<WorkspaceRef>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum HyprEvent {
    Workspace { id: i32, name: String },
    FocusedMon { monitor: String, workspace: String },
    ActiveWindowV2 { address: String },
    OpenWindow { address: String, workspace: String, class: String, title: String },
    CloseWindow { address: String },
    MoveWindowV2 { address: String, workspace_id: i32 },
    Other(String),
}

/// Discover Hyprland socket dir directly without spawning `hyprctl` or `systemctl`.
pub fn hypr_socket_dir() -> Result<PathBuf> {
    let uid = unsafe { libc::getuid() };
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
    let hypr_base = runtime.join("hypr");
    if let Ok(sig) = env::var("HYPRLAND_INSTANCE_SIGNATURE")
        && !sig.is_empty()
    {
        let dir = hypr_base.join(&sig);
        if dir.join(".socket.sock").exists() {
            return Ok(dir);
        }
    }
    // Fallback: pick newest live instance directory in /run/user/UID/hypr/
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(&hypr_base) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.join(".socket.sock").exists() {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                if best.as_ref().is_none_or(|(bt, _)| mtime > *bt) {
                    best = Some((mtime, p));
                }
            }
        }
    }
    best.map(|(_, p)| p)
        .ok_or_else(|| anyhow!("Hyprland socket não encontrado em {}", hypr_base.display()))
}

/// Raw synchronous request to Hyprland `.socket.sock` (~0.15ms vs ~13ms for spawning `hyprctl`).
pub fn request(cmd: &str) -> Result<String> {
    let sock_path = hypr_socket_dir()?.join(".socket.sock");
    let mut stream = StdUnixStream::connect(&sock_path)
        .with_context(|| format!("conectando ao Hyprland em {}", sock_path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    stream.write_all(cmd.as_bytes())?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

pub fn monitors() -> Result<Vec<HyprMonitor>> {
    let raw = request("j/monitors")?;
    Ok(serde_json::from_str(&raw)?)
}

pub fn clients() -> Result<Vec<HyprClient>> {
    let raw = request("j/clients")?;
    Ok(serde_json::from_str(&raw)?)
}

pub fn active_window() -> Result<ActiveWindow> {
    let raw = request("j/activewindow")?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Ok(ActiveWindow::default());
    }
    Ok(serde_json::from_str(trimmed).unwrap_or_default())
}

pub fn focused_workspace() -> Result<Option<i32>> {
    Ok(monitors()?
        .into_iter()
        .find(|m| m.focused)
        .map(|m| m.active_workspace.id))
}

pub fn visible_workspaces() -> Result<Vec<i32>> {
    Ok(monitors()?
        .into_iter()
        .map(|m| m.active_workspace.id)
        .collect())
}

pub fn dispatch(dispatcher_cmd: &str) -> Result<String> {
    let reply = request(&format!("dispatch {dispatcher_cmd}"))?;
    if reply.trim() != "ok" && !reply.trim().is_empty() {
        // Hyprland returns "ok" on success.
        return Err(anyhow!("Hyprland dispatch recusou: {}", reply.trim()));
    }
    Ok(reply)
}

fn lua_quote(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

pub fn eval_lua(code: &str) -> Result<String> {
    let reply = request(&format!("eval {code}"))?;
    let trimmed = reply.trim();
    if trimmed != "ok" && !trimmed.is_empty() {
        return Err(anyhow!("Hyprland eval recusou: {trimmed}"));
    }
    Ok(reply)
}

/// Register a dynamic Hyprland rule BEFORE spawning `vncviewer` so the viewer window is
/// born silently inside the dedicated agent Station workspace and NEVER flashes on the user's workspace!
pub fn register_viewer_rule(_bench_name: &str, _title: &str, workspace_id: i32) -> Result<()> {
    let ws_spec = lua_quote(&format!("{workspace_id} silent"));
    let lua = format!(
        "hl.window_rule({{ name = \"agent-bench-viewer-spawn\", enabled = true, match = {{ class = \"^Vncviewer$\" }}, workspace = {ws_spec}, no_initial_focus = true }})"
    );
    if eval_lua(&lua).is_ok() {
        return Ok(());
    }
    // Fallback for classic (non-Lua) Hyprland
    let _ = request(&format!(
        "keyword windowrulev2 workspace {workspace_id} silent,class:^(Vncviewer)$"
    ));
    let _ = request("keyword windowrulev2 noinitialfocus,class:^(Vncviewer)$");
    Ok(())
}

pub fn move_window_silent(address: &str, workspace_id: i32) -> Result<()> {
    let addr = lua_quote(&format!("address:{address}"));
    let lua = format!(
        "hl.dispatch(hl.dsp.window.move({{ window = {addr}, workspace = {workspace_id}, follow = false }}))"
    );
    if eval_lua(&lua).is_ok() {
        return Ok(());
    }
    dispatch(&format!("movetoworkspacesilent {workspace_id},address:{address}"))?;
    Ok(())
}

pub fn focus_window(address: &str) -> Result<()> {
    let addr = lua_quote(&format!("address:{address}"));
    let lua = format!("hl.dispatch(hl.dsp.focus({{ window = {addr} }}))");
    if eval_lua(&lua).is_ok() {
        return Ok(());
    }
    dispatch(&format!("focuswindow address:{address}"))?;
    Ok(())
}

pub fn focus_workspace(workspace_id: i32) -> Result<()> {
    let ws = lua_quote(&workspace_id.to_string());
    let lua = format!("hl.dispatch(hl.dsp.focus({{ workspace = {ws} }}))");
    if eval_lua(&lua).is_ok() {
        return Ok(());
    }
    dispatch(&format!("workspace {workspace_id}"))?;
    Ok(())
}

pub fn close_active_window() -> Result<()> {
    if eval_lua("hl.dispatch(hl.dsp.window.close())").is_ok() {
        return Ok(());
    }
    dispatch("killactive")?;
    Ok(())
}

/// Switch all monitors to a yakumy.station Station number if Station is active,
/// or fall back to focusing each workspace of the station.
pub fn switch_station(station_num: u32, workspaces: &[i32]) -> Result<()> {
    // Try Station's own IPC / dispatch first; fall back to switching each workspace.
    if let Ok(status) = std::process::Command::new("omarchy-shell")
        .args(["yakumy.station", "station", &station_num.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        && status.success()
    {
        return Ok(());
    }
    // Fallback: switch every workspace of the station cleanly via Lua or classic dispatch.
    for &ws in workspaces {
        let _ = focus_workspace(ws);
    }
    Ok(())
}

pub fn parse_event_line(line: &str) -> HyprEvent {
    let Some((kind, data)) = line.split_once(">>") else {
        return HyprEvent::Other(line.to_string());
    };
    match kind {
        "workspacev2" => {
            if let Some((id_str, name)) = data.split_once(',')
                && let Ok(id) = id_str.parse::<i32>()
            {
                return HyprEvent::Workspace {
                    id,
                    name: name.to_string(),
                };
            }
            HyprEvent::Other(line.to_string())
        }
        "focusedmon" => {
            if let Some((mon, ws)) = data.split_once(',') {
                return HyprEvent::FocusedMon {
                    monitor: mon.to_string(),
                    workspace: ws.to_string(),
                };
            }
            HyprEvent::Other(line.to_string())
        }
        "activewindowv2" => HyprEvent::ActiveWindowV2 {
            address: format!("0x{}", data.trim_start_matches("0x")),
        },
        "openwindow" => {
            let parts: Vec<&str> = data.splitn(4, ',').collect();
            if parts.len() == 4 {
                return HyprEvent::OpenWindow {
                    address: format!("0x{}", parts[0].trim_start_matches("0x")),
                    workspace: parts[1].to_string(),
                    class: parts[2].to_string(),
                    title: parts[3].to_string(),
                };
            }
            HyprEvent::Other(line.to_string())
        }
        "closewindow" => HyprEvent::CloseWindow {
            address: format!("0x{}", data.trim_start_matches("0x")),
        },
        "movewindowv2" => {
            let parts: Vec<&str> = data.splitn(3, ',').collect();
            if parts.len() >= 2
                && let Ok(ws_id) = parts[1].parse::<i32>()
            {
                return HyprEvent::MoveWindowV2 {
                    address: format!("0x{}", parts[0].trim_start_matches("0x")),
                    workspace_id: ws_id,
                };
            }
            HyprEvent::Other(line.to_string())
        }
        _ => HyprEvent::Other(line.to_string()),
    }
}

/// Subscribe to Hyprland's `.socket2.sock` real-time event stream (zero polling!).
pub async fn subscribe_events() -> Result<BufReader<AsyncUnixStream>> {
    let sock_path = hypr_socket_dir()?.join(".socket2.sock");
    let stream = AsyncUnixStream::connect(&sock_path)
        .await
        .with_context(|| format!("conectando ao socket2 do Hyprland em {}", sock_path.display()))?;
    Ok(BufReader::new(stream))
}

pub async fn next_event(reader: &mut BufReader<AsyncUnixStream>) -> Result<Option<HyprEvent>> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(parse_event_line(line.trim_end_matches(['\r', '\n']))))
}

/// Return whether Hyprland has `xwayland:force_zero_scaling` enabled.
pub fn xwayland_force_zero_scaling() -> bool {
    let Ok(opt_raw) = request("j/getoption xwayland:force_zero_scaling") else {
        return false;
    };
    let Ok(opt) = serde_json::from_str::<serde_json::Value>(&opt_raw) else {
        return false;
    };
    opt.get("int").and_then(|v| v.as_i64()).is_some_and(|i| i != 0)
        || opt.get("bool").and_then(|v| v.as_bool()).unwrap_or(false)
}

/// Query browser scale factor from Hyprland if xwayland:force_zero_scaling is enabled.
pub fn browser_scale(agent_workspaces: &[i32]) -> Option<f64> {
    if !xwayland_force_zero_scaling() {
        return Some(1.0);
    }
    let mons = monitors().ok()?;
    for mon in &mons {
        if agent_workspaces.contains(&mon.active_workspace.id) {
            return Some(mon.scale);
        }
    }
    mons.first().map(|m| m.scale)
}
