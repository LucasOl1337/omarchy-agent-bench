use crate::bench;
use crate::config::{
    BenchConfig, LayoutMode, Paths, VAULT, WorkspaceLayout, atomic_write_private,
    ensure_private_dir, resolve_layout, unix_now, validate_name,
};
use crate::control::{
    ControlMode, FileLock, bench_rpc, last_activity, load_owner, mode_of,
};
use crate::fila;
use crate::hypr::{self, HyprEvent};
use crate::profiles::{ProfileCatalog, gc_sessions};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

const LEAVE_GRACE_SECS: f64 = 1.2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewEntry {
    pub workspace: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    pub viewer_pid: Option<u32>,
    pub launched: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_exit_code: Option<i32>,
    /// Temporary workspace when user uses `peek` to pull a bench to their current Station.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peeked_workspace: Option<i32>,
}

struct Supervisor {
    paths: Paths,
    cfg: BenchConfig,
    layout: WorkspaceLayout,
    monitor_areas: BTreeMap<i32, u64>,
    entries: BTreeMap<String, ViewEntry>,
    processes: HashMap<String, Child>,
    retry_at: HashMap<String, Instant>,
    departed_since: HashMap<String, Instant>,
    applied_geometry: HashMap<String, (u32, u32)>,
    last_bar_json: String,
    last_gc: Instant,
}

impl Supervisor {
    fn compute_monitor_areas(
        layout: &WorkspaceLayout,
        live_mons: &[(String, u32, u32, String)],
    ) -> BTreeMap<i32, u64> {
        let by_name: HashMap<&str, u64> = live_mons
            .iter()
            .map(|(n, w, h, _)| (n.as_str(), (*w as u64) * (*h as u64)))
            .collect();
        let mut areas = BTreeMap::new();
        for (&ws, mon_name) in &layout.workspace_monitors {
            if let Some(&area) = by_name.get(mon_name.as_str()) {
                areas.insert(ws, area);
            }
        }
        areas
    }

    fn new(paths: Paths, cfg: BenchConfig) -> Self {
        let live_mons: Vec<(String, u32, u32, String)> = hypr::monitors()
            .unwrap_or_default()
            .into_iter()
            .map(|m| (m.name, m.width, m.height, m.description))
            .collect();
        let layout = resolve_layout(&paths, &cfg, &live_mons);
        let monitor_areas = Self::compute_monitor_areas(&layout, &live_mons);
        let mut entries = BTreeMap::new();
        if let Ok(text) = fs::read_to_string(paths.views_json())
            && let Ok(old) = serde_json::from_str::<BTreeMap<String, ViewEntry>>(&text)
        {
            for (name, mut e) in old {
                e.viewer_pid = None;
                e.launched = false;
                entries.insert(name, e);
            }
        }
        Self {
            paths,
            cfg,
            layout,
            monitor_areas,
            entries,
            processes: HashMap::new(),
            retry_at: HashMap::new(),
            departed_since: HashMap::new(),
            applied_geometry: HashMap::new(),
            last_bar_json: String::new(),
            last_gc: Instant::now(),
        }
    }

    fn refresh_layout(&mut self) {
        let live_mons: Vec<(String, u32, u32, String)> = hypr::monitors()
            .unwrap_or_default()
            .into_iter()
            .map(|m| (m.name, m.width, m.height, m.description))
            .collect();
        self.layout = resolve_layout(&self.paths, &self.cfg, &live_mons);
        self.monitor_areas = Self::compute_monitor_areas(&self.layout, &live_mons);
    }

    /// Pick best workspace slot for a bench:
    /// - In Station mode (3 monitors): `cofre` goes to the ultrawide center monitor (`vault_workspace`);
    ///   other benches balance across the lateral monitors first (preferring larger monitor area on ties),
    ///   then least-loaded monitor overall.
    /// - In Classic mode: first free unused workspace in the configured range.
    fn pick_slot(&self, name: &str) -> (i32, Option<String>) {
        if name == VAULT {
            let ws = self.layout.vault_workspace;
            let mon = self.layout.workspace_monitors.get(&ws).cloned();
            return (ws, mon);
        }

        let mut counts: BTreeMap<i32, usize> = self
            .layout
            .workspaces
            .iter()
            .map(|&w| (w, 0usize))
            .collect();
        for (other_name, entry) in &self.entries {
            if other_name != name
                && let Some(c) = counts.get_mut(&entry.workspace)
            {
                *c += 1;
            }
        }

        if self.layout.mode == LayoutMode::Station {
            // Keep vault_workspace clean for `cofre` while lateral monitors have room (< 3 benches each).
            // On ties, prefer the wider/higher-area lateral monitor (e.g. 2560x1440 DP-1 before 1920x1080 HDMI-A-1).
            let lateral_best = counts
                .iter()
                .filter(|&(&ws, _)| ws != self.layout.vault_workspace)
                .min_by_key(|&(&ws, &cnt)| {
                    let area = self.monitor_areas.get(&ws).copied().unwrap_or(0);
                    (cnt, std::cmp::Reverse(area), ws)
                })
                .map(|(&ws, &cnt)| (ws, cnt));
            if let Some((ws, cnt)) = lateral_best
                && cnt < 3
            {
                return (ws, self.layout.workspace_monitors.get(&ws).cloned());
            }
        }

        let chosen = counts
            .into_iter()
            .min_by_key(|&(ws, cnt)| {
                let area = self.monitor_areas.get(&ws).copied().unwrap_or(0);
                (cnt, std::cmp::Reverse(area), ws)
            })
            .map(|(ws, _)| ws)
            .unwrap_or(self.layout.vault_workspace);
        (chosen, self.layout.workspace_monitors.get(&chosen).cloned())
    }

    fn save_registry(&self) {
        if let Ok(json_bytes) = serde_json::to_vec_pretty(&self.entries) {
            let _ = atomic_write_private(&self.paths.views_json(), &json_bytes);
        }
        let mut tsv = String::new();
        for (name, e) in &self.entries {
            tsv.push_str(&format!("{name}\t{}\n", e.workspace));
        }
        let _ = atomic_write_private(&self.paths.view_workspaces_tsv(), tsv.as_bytes());
    }

    fn viewer_title(name: &str) -> String {
        format!("Bancada dos agentes — {name} - TigerVNC")
    }

    fn find_viewer_window(&self, name: &str) -> Option<hypr::HyprClient> {
        let entry = self.entries.get(name)?;
        let pid = entry.viewer_pid? as i32;
        let expected_title = Self::viewer_title(name);
        hypr::clients().ok()?.into_iter().find(|c| {
            c.pid == pid && c.class == "Vncviewer" && c.title == expected_title
        })
    }

    fn live_bench(&self, name: &str) -> Result<Value> {
        bench_rpc(&self.paths, name, &json!({ "action": "status" }), 2)
    }

    fn ensure_viewer(&mut self, name: &str, reopen: bool) -> Result<Value> {
        let name = validate_name(name)?;
        if let Some(child) = self.processes.get_mut(&name)
            && matches!(child.try_wait(), Ok(None))
            && let Some(e) = self.entries.get(&name)
            && e.viewer_pid.is_some()
            && self.layout.contains(e.workspace)
            && self.paths.bench_runtime(&name).join("control.sock").exists()
        {
            return self.entry_reply(&name);
        }
        let info = self.live_bench(&name)?;
        if !self.entries.contains_key(&name) {
            let (ws, mon) = self.pick_slot(&name);
            self.entries.insert(
                name.clone(),
                ViewEntry {
                    workspace: ws,
                    monitor: mon,
                    viewer_pid: None,
                    launched: false,
                    last_exit_code: None,
                    peeked_workspace: None,
                },
            );
            self.save_registry();
            self.publish_bar();
        }
        if let Some(e) = self.entries.get(&name)
            && !self.layout.contains(e.workspace)
        {
            let (ws, mon) = self.pick_slot(&name);
            if let Some(entry) = self.entries.get_mut(&name) {
                entry.workspace = ws;
                entry.monitor = mon;
            }
            self.save_registry();
        }

        // Check if existing viewer process exited.
        if let Some(child) = self.processes.get_mut(&name)
            && let Ok(Some(status)) = child.try_wait()
        {
            self.processes.remove(&name);
            let code = status.code().unwrap_or(-1);
            if let Some(entry) = self.entries.get_mut(&name) {
                entry.viewer_pid = None;
                entry.last_exit_code = Some(code);
                if code != 0 {
                    entry.launched = false;
                    self.retry_at
                        .insert(name.clone(), Instant::now() + Duration::from_secs(3));
                }
            }
            self.save_registry();
        }

        if !reopen
            && self
                .retry_at
                .get(&name)
                .is_some_and(|t| Instant::now() < *t)
        {
            return self.entry_reply(&name);
        }

        let need_spawn = !self.processes.contains_key(&name)
            && (reopen || !self.entries.get(&name).is_some_and(|e| e.launched));

        if need_spawn {
            let viewer_sock = info
                .get("viewer_socket")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("bancada sem viewer_socket"))?;
            let target_ws = self.entries[&name].workspace;
            // Register silent workspace + no_initial_focus rule BEFORE spawning so the viewer is
            // born inside the agent Station and never flashes on the human's active workspace!
            let _ = hypr::register_viewer_rule(&name, &Self::viewer_title(&name), target_ws);
            let remote_resize = if self.cfg.remote_resize { "1" } else { "0" };
            let log_path = self.paths.bench_runtime(&name).join("viewer.log");
            let logfile = OpenOptions::new().create(true).append(true).open(&log_path)?;
            let child = Command::new("vncviewer")
                .args([
                    "-ViewOnly=0",
                    "-Shared",
                    "-AcceptClipboard=0",
                    "-SendClipboard=0",
                    "-SendPrimary=0",
                    "-SetPrimary=0",
                    &format!("-RemoteResize={remote_resize}"),
                    "-FullscreenSystemKeys=0",
                    viewer_sock,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::from(logfile.try_clone()?))
                .stderr(Stdio::from(logfile))
                .spawn()?;
            let pid = child.id();
            self.processes.insert(name.clone(), child);
            if let Some(entry) = self.entries.get_mut(&name) {
                entry.viewer_pid = Some(pid);
                entry.launched = true;
            }
            self.save_registry();
            self.publish_bar();

            // Wait up to 4s for window to map, then silently move to target workspace if needed.
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                if let Some(c) = self.processes.get_mut(&name)
                    && c.try_wait().ok().flatten().is_some()
                {
                    self.processes.remove(&name);
                    bail!("Viewer encerrou; consulte {}", log_path.display());
                }
                if let Some(win) = self.find_viewer_window(&name) {
                    if win.workspace.id != target_ws {
                        let _ = hypr::move_window_silent(&win.address, target_ws);
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            self.fit_viewers_geometry();
        }

        self.entry_reply(&name)
    }

    /// Fit each live bench's Xvnc viewport to the actual Hyprland window size of its Vncviewer
    /// (clamped to safe bounds so wide monitors have zero gray borders and split screens stay usable).
    /// When a bench resizes, triggers background window re-tiling so Chromium windows immediately fill
    /// the updated canvas.
    fn fit_viewers_geometry(&mut self) -> Value {
        if self.entries.is_empty() {
            return json!({ "ok": true, "resized": [], "errors": [] });
        }
        let all_clients = match hypr::clients() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("agent-bench-views fit hypr::clients error: {e}");
                return json!({ "ok": false, "error": e.to_string() });
            }
        };
        let mut to_resize: Vec<(String, u32, u32)> = Vec::new();
        for (name, entry) in &self.entries {
            let Some(pid) = entry.viewer_pid else {
                continue;
            };
            let expected_title = Self::viewer_title(name);
            let Some(win) = all_clients.iter().find(|c| {
                c.class == "Vncviewer" && (c.pid == pid as i32 || c.title == expected_title)
            }) else {
                continue;
            };
            if win.size[0] <= 0 || win.size[1] <= 0 {
                continue;
            }
            let (tw, th) = crate::config::clamp_viewport(win.size[0], win.size[1]);
            let live_cur = bench::current_geometry(&self.paths, name);
            if tw.abs_diff(live_cur.0) >= 8 || th.abs_diff(live_cur.1) >= 8 {
                to_resize.push((name.clone(), tw, th));
            } else {
                self.applied_geometry.insert(name.clone(), live_cur);
            }
        }
        let mut resized = Vec::new();
        let mut errors = Vec::new();
        for (name, tw, th) in to_resize {
            match bench::resize_bench(&self.paths, &name, tw as i32, th as i32) {
                Ok(res) => {
                    self.applied_geometry.insert(name.clone(), (tw, th));
                    let changed = res.get("changed").and_then(|v| v.as_bool()).unwrap_or(false);
                    if changed {
                        spawn_background_tile(&self.paths, &name);
                        resized.push(json!({ "bench": name, "geometry": format!("{tw}x{th}") }));
                    }
                }
                Err(e) => {
                    eprintln!("agent-bench-views fit resize {name} ({tw}x{th}) failed: {e}");
                    errors.push(json!({ "bench": name, "error": e.to_string() }));
                }
            }
        }
        json!({ "ok": errors.is_empty(), "resized": resized, "errors": errors })
    }

    fn dock(&mut self, name: &str) -> Result<Value> {
        if self.paths.bench_runtime(name).join("human-control").exists() {
            bail!("Bancada sob controle humano; aguarde a devolução.");
        }
        // Fast path: if viewer is already running and not peeked elsewhere, skip Hyprland IPC!
        if self.processes.contains_key(name)
            && let Some(e) = self.entries.get(name)
            && e.viewer_pid.is_some()
            && e.peeked_workspace.is_none()
        {
            return self.entry_reply(name);
        }
        let reply = self.ensure_viewer(name, true)?;
        let target_ws = self.entries[name].workspace;
        if let Some(win) = self.find_viewer_window(name)
            && win.workspace.id != target_ws
            && self.entries[name].peeked_workspace.is_none()
        {
            let _ = hypr::move_window_silent(&win.address, target_ws);
        }
        Ok(reply)
    }

    fn set_human_mode(&mut self, name: &str, mode: ControlMode) -> Result<Value> {
        let _ = self.live_bench(name)?;
        let rt = self.paths.bench_runtime(name);
        let hold = rt.join("human-control");
        let coop = rt.join("human-coop");

        match mode {
            ControlMode::Humano => {
                let Some(_lock) = FileLock::try_exclusive(&rt.join("input.lock"))? else {
                    bail!(
                        "Há uma operação em andamento nesta bancada. Tente assumir novamente ao terminar."
                    );
                };
                self.ensure_viewer(name, true)?;
                let _ = fs::write(&hold, b"");
                let _ = fs::remove_file(&coop);
                if let Err(err) = bench_rpc(
                    &self.paths,
                    name,
                    &json!({ "action": "human-input", "enabled": true }),
                    5,
                ) {
                    let _ = fs::remove_file(&hold);
                    bail!("A bancada {name} não liberou mouse/teclado: {err}");
                }
            }
            ControlMode::Coop => {
                if hold.exists() {
                    return self.entry_reply(name);
                }
                self.ensure_viewer(name, true)?;
                let _ = fs::write(&coop, b"");
                if let Err(err) = bench_rpc(
                    &self.paths,
                    name,
                    &json!({ "action": "human-input", "enabled": true }),
                    5,
                ) {
                    let _ = fs::remove_file(&coop);
                    bail!("A bancada {name} não liberou mouse/teclado em coop: {err}");
                }
            }
            ControlMode::Agente => {
                let _ = bench_rpc(
                    &self.paths,
                    name,
                    &json!({ "action": "human-input", "enabled": false }),
                    5,
                );
                let _ = fs::remove_file(&hold);
                let _ = fs::remove_file(&coop);
            }
        }
        self.publish_bar();
        self.entry_reply(name)
    }

    /// Event-driven auto-coop on focus inside Station 8:
    /// focusing a bench viewer enables `coop` only on that viewer and returns other coop benches to `agente`.
    fn on_active_window_changed(&mut self, address: &str) {
        if self.entries.is_empty() {
            return;
        }
        let Ok(all_clients) = hypr::clients() else {
            return;
        };
        let focused_bench = all_clients.iter().find(|c| c.address == address).and_then(|c| {
            if c.class != "Vncviewer" {
                return None;
            }
            self.entries
                .iter()
                .find(|(n, e)| e.viewer_pid == Some(c.pid as u32) && Self::viewer_title(n) == c.title)
                .map(|(n, _)| n.clone())
        });

        let names: Vec<String> = self.entries.keys().cloned().collect();
        for name in names {
            let rt = self.paths.bench_runtime(&name);
            let is_paused = rt.join("human-control").exists();
            let is_coop = rt.join("human-coop").exists();
            if focused_bench.as_deref() == Some(name.as_str()) {
                if !is_paused && !is_coop {
                    let _ = self.set_human_mode(&name, ControlMode::Coop);
                }
            } else if is_coop && !is_paused {
                let _ = self.set_human_mode(&name, ControlMode::Agente);
            }
        }
    }

    /// Auto-resume when user leaves the Station/workspace of a bench (zero polling when no bench is in human/coop!).
    fn check_departed(&mut self) {
        let active_human: Vec<String> = self
            .entries
            .keys()
            .filter(|n| {
                let rt = self.paths.bench_runtime(n);
                rt.join("human-control").exists() || rt.join("human-coop").exists()
            })
            .cloned()
            .collect();
        if active_human.is_empty() {
            self.departed_since.clear();
            return;
        }
        let Ok(visible) = hypr::visible_workspaces() else {
            return;
        };
        let now = Instant::now();
        for name in active_human {
            let ws = self.entries[&name]
                .peeked_workspace
                .unwrap_or(self.entries[&name].workspace);
            if visible.contains(&ws) {
                self.departed_since.remove(&name);
                continue;
            }
            let since = *self.departed_since.entry(name.clone()).or_insert(now);
            if now.duration_since(since).as_secs_f64() >= LEAVE_GRACE_SECS {
                let _ = self.set_human_mode(&name, ControlMode::Agente);
                self.departed_since.remove(&name);
                eprintln!("agent-bench-views auto-resume: {name}");
            }
        }
    }

    /// Pull a bench viewer temporarily to the user's current workspace (`peek`), or return it to Station 8.
    fn toggle_peek(&mut self, name: &str) -> Result<Value> {
        let name = validate_name(name)?;
        self.ensure_viewer(&name, true)?;
        let already_peeked = self.entries[&name].peeked_workspace.is_some();
        let win = self
            .find_viewer_window(&name)
            .ok_or_else(|| anyhow!("Viewer da bancada {name} não encontrado"))?;
        if already_peeked {
            let home_ws = self.entries[&name].workspace;
            hypr::move_window_silent(&win.address, home_ws)?;
            self.entries.get_mut(&name).unwrap().peeked_workspace = None;
            self.save_registry();
            self.publish_bar();
            Ok(json!({ "name": name, "peeked": false, "workspace": home_ws }))
        } else {
            let current_ws = hypr::focused_workspace()?
                .ok_or_else(|| anyhow!("Workspace focado indisponível"))?;
            hypr::move_window_silent(&win.address, current_ws)?;
            let _ = hypr::focus_window(&win.address);
            self.entries.get_mut(&name).unwrap().peeked_workspace = Some(current_ws);
            self.save_registry();
            let _ = self.set_human_mode(&name, ControlMode::Coop);
            Ok(json!({ "name": name, "peeked": true, "workspace": current_ws }))
        }
    }

    fn scan_benches(&mut self) {
        let mut alive = Vec::new();
        if let Ok(rd) = fs::read_dir(&self.paths.runtime_dir) {
            for entry in rd.flatten() {
                if !entry.path().join("control.sock").exists() {
                    continue;
                }
                if let Some(name) = entry.file_name().to_str()
                    && self.live_bench(name).is_ok()
                {
                    alive.push(name.to_string());
                }
            }
        }
        alive.sort();
        for name in &alive {
            let _ = self.ensure_viewer(name, false);
        }
        let dead: Vec<String> = self
            .entries
            .keys()
            .filter(|n| !alive.contains(n))
            .cloned()
            .collect();
        for name in dead {
            if let Some(mut child) = self.processes.remove(&name) {
                let _ = child.kill();
                let _ = child.wait();
            }
            self.entries.remove(&name);
            self.departed_since.remove(&name);
            self.applied_geometry.remove(&name);
            self.save_registry();
        }
        self.fit_viewers_geometry();
    }

    /// Publish rich, privacy-safe `bar.json` for the Omarchy/Station QML widget (`lol.benches`).
    fn publish_bar(&mut self) {
        let now = unix_now();
        let catalog = ProfileCatalog::load(&self.paths);
        let mut benches = BTreeMap::new();
        let mut total_missions = 0usize;

        for (name, entry) in &self.entries {
            let owner = load_owner(&self.paths, name)
                .map(|o| o.last_actor)
                .unwrap_or_else(|| "unknown".into());
            let idle = last_activity(&self.paths, name).map(|ts| {
                let raw = (now - ts).max(0.0) as u64;
                if raw >= 60 { raw - (raw % 10) } else { raw }
            });
            let (mode, mode_since) = mode_of(&self.paths, name);
            let kind = if name == VAULT {
                "cofre"
            } else if catalog.is_persistent(name) {
                "persistente"
            } else {
                "descartavel"
            };
            let missions = crate::web::live_mission_summaries(&self.paths, name);
            total_missions += missions.len();
            let pending_list = crate::web::pending_checkpoints(&self.paths, name);
            let pending = pending_list.first().map(|p| {
                json!({
                    "count": pending_list.len(),
                    "mission": p.mission,
                    "reason": p.reason.chars().take(120).collect::<String>(),
                })
            });
            let waiting = if mode == ControlMode::Humano {
                Some("humano pausou o agente".to_string())
            } else {
                fila::waiting_reason_for(&self.paths, &self.cfg, name)
            };
            let profile_desc = catalog
                .profiles
                .get(name)
                .map(|p| p.description.clone());

            benches.insert(
                name.clone(),
                json!({
                    "workspace": entry.peeked_workspace.unwrap_or(entry.workspace),
                    "home_workspace": entry.workspace,
                    "monitor": entry.monitor,
                    "peeked": entry.peeked_workspace.is_some(),
                    "owner": owner,
                    "kind": kind,
                    "profile_description": profile_desc,
                    "mode": mode.as_str(),
                    "mode_since": mode_since,
                    "human": mode == ControlMode::Humano,
                    "coop": mode == ControlMode::Coop,
                    "active": idle.is_some_and(|s| s < 60),
                    "idle_seconds": idle,
                    "missions": missions,
                    "pending": pending,
                    "waiting": waiting,
                }),
            );
        }

        let payload = json!({
            "updated": now,
            "engine": "rust",
            "station": self.layout.station,
            "workspaces": self.layout.workspaces,
            "idle_timeout_seconds": self.cfg.idle_seconds,
            "bench_count": benches.len(),
            "mission_count": total_missions,
            "benches": benches,
            "saved_profiles": catalog.search(None),
        });

        // Compare without `updated` timestamp to avoid disk churn when nothing changed.
        let mut fingerprint = payload.clone();
        if let Some(obj) = fingerprint.as_object_mut() {
            obj.remove("updated");
        }
        let fp_str = serde_json::to_string(&fingerprint).unwrap_or_default();
        if fp_str != self.last_bar_json {
            if let Ok(bytes) = serde_json::to_vec(&payload) {
                let _ = atomic_write_private(&self.paths.bar_json(), &bytes);
            }
            self.last_bar_json = fp_str;
        }
    }

    fn entry_reply(&self, name: &str) -> Result<Value> {
        let entry = self
            .entries
            .get(name)
            .ok_or_else(|| anyhow!("Bancada {name} não registrada"))?;
        let (mode, _) = mode_of(&self.paths, name);
        Ok(json!({
            "name": name,
            "workspace": entry.workspace,
            "monitor": entry.monitor,
            "viewer_pid": entry.viewer_pid,
            "launched": entry.launched,
            "peeked_workspace": entry.peeked_workspace,
            "mode": mode.as_str(),
        }))
    }

    fn resolve_here(&self, name: &str) -> Result<String> {
        if name != "--here" && name != "aqui" {
            return validate_name(name);
        }
        if let Ok(win) = hypr::active_window()
            && win.class == "Vncviewer"
            && let Some((found, _)) = self
                .entries
                .iter()
                .find(|(n, e)| e.viewer_pid == Some(win.pid as u32) || Self::viewer_title(n) == win.title)
        {
            return Ok(found.clone());
        }
        if let Ok(Some(ws)) = hypr::focused_workspace() {
            let matches: Vec<String> = self
                .entries
                .iter()
                .filter(|(_, e)| e.peeked_workspace.unwrap_or(e.workspace) == ws)
                .map(|(n, _)| n.clone())
                .collect();
            if matches.len() == 1 {
                return Ok(matches[0].clone());
            }
            if matches.len() > 1 {
                bail!("Várias bancadas neste monitor. Clique na janela desejada e aperte Super+Alt+A.");
            }
        }
        bail!(
            "Nenhuma bancada focada aqui. Use {} para ver as bancadas.",
            self.layout.label()
        )
    }

    fn handle_rpc(&mut self, req: Value) -> Value {
        let action = req.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let res = match action {
            "ensure" => self.ensure_viewer(name, true),
            "dock" => self.dock(name),
            "collaborate" => self
                .resolve_here(name)
                .and_then(|n| self.set_human_mode(&n, ControlMode::Humano)),
            "coop" => self
                .resolve_here(name)
                .and_then(|n| self.set_human_mode(&n, ControlMode::Coop)),
            "resume" => self
                .resolve_here(name)
                .and_then(|n| self.set_human_mode(&n, ControlMode::Agente)),
            "toggle-control" => self.resolve_here(name).and_then(|n| {
                let (cur, _) = mode_of(&self.paths, &n);
                let next = if cur == ControlMode::Humano {
                    ControlMode::Coop
                } else {
                    ControlMode::Humano
                };
                self.set_human_mode(&n, next)
            }),
            "peek" => self.toggle_peek(name),
            "status" => Ok(self
                .entries
                .get(name)
                .and_then(|e| serde_json::to_value(e).ok())
                .unwrap_or_else(|| json!({}))),
            "layout" => Ok(serde_json::to_value(&self.layout).unwrap_or_else(|_| json!({}))),
            "bar" => {
                self.publish_bar();
                Ok(json!({ "ok": true }))
            }
            "fit" => Ok(self.fit_viewers_geometry()),
            "refresh" => {
                self.refresh_layout();
                self.scan_benches();
                self.publish_bar();
                Ok(json!({ "ok": true, "benches": self.entries.len() }))
            }
            other => Err(anyhow!("Ação desconhecida no views: {other}")),
        };
        if matches!(
            action,
            "collaborate" | "coop" | "resume" | "toggle-control" | "peek"
        ) {
            self.publish_bar();
        }
        match res {
            Ok(v) => v,
            Err(e) => json!({ "error": e.to_string() }),
        }
    }
}

/// Run the event-driven views supervisor (`agent-bench-views.service`):
/// - Listens to Hyprland `.socket2.sock` for real-time workspace/focus events (0% idle CPU!)
/// - Serves Unix socket `views.sock`
/// - Reaps idle benches, promotes heavy GPU queue, and auto-cleans expired disposable profiles.
pub async fn run_supervisor(paths: &Paths, cfg: &BenchConfig) -> Result<()> {
    ensure_private_dir(&paths.runtime_dir)?;
    let sock_path = paths.views_sock();
    let _ = fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;

    let sup = Arc::new(Mutex::new(Supervisor::new(paths.clone(), cfg.clone())));
    // Notify systemd IMMEDIATELY after views.sock is bound so restart never times out
    // even when many benches need viewers re-attached in scan_benches()!
    notify_systemd_ready();
    let sup_init = Arc::clone(&sup);
    tokio::task::spawn_blocking(move || {
        let mut s = sup_init.lock().unwrap();
        s.scan_benches();
        s.publish_bar();
    });

    // Event-driven Hyprland listener task (auto-reconnects if Hyprland restarts).
    let sup_hypr = Arc::clone(&sup);
    tokio::spawn(async move {
        loop {
            match hypr::subscribe_events().await {
                Ok(mut reader) => {
                    while let Ok(Some(ev)) = hypr::next_event(&mut reader).await {
                        match ev {
                            HyprEvent::ActiveWindowV2 { address } => {
                                sup_hypr.lock().unwrap().on_active_window_changed(&address);
                            }
                            HyprEvent::Workspace { .. }
                            | HyprEvent::FocusedMon { .. }
                            | HyprEvent::OpenWindow { .. }
                            | HyprEvent::CloseWindow { .. }
                            | HyprEvent::MoveWindowV2 { .. } => {
                                let mut s = sup_hypr.lock().unwrap();
                                s.check_departed();
                                s.fit_viewers_geometry();
                                s.publish_bar();
                            }
                            _ => {}
                        }
                    }
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    });

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    // Low-frequency maintenance timers (zero 1s hyprctl polling!):
    // - departed grace check only when someone is actively in human/coop (2s)
    // - bench scan + bar refresh every 15s (immediate on any RPC or Hyprland event)
    // - reaper + fila promotion + auto-gc every 60s
    let mut departed_tick = tokio::time::interval(Duration::from_secs(2));
    let mut scan_tick = tokio::time::interval(Duration::from_secs(15));
    let mut reap_tick = tokio::time::interval(Duration::from_secs(60));

    loop {
        tokio::select! {
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
            _ = departed_tick.tick() => {
                // O(1) fast check: touches Hyprland ONLY if a bench actually has human-control/coop!
                sup.lock().unwrap().check_departed();
            }
            _ = scan_tick.tick() => {
                let mut s = sup.lock().unwrap();
                s.scan_benches();
                s.publish_bar();
            }
            _ = reap_tick.tick() => {
                let (paths_c, cfg_c) = {
                    let s = sup.lock().unwrap();
                    (s.paths.clone(), s.cfg.clone())
                };
                let stopped = bench::reap_idle(&paths_c, &cfg_c);
                if !stopped.is_empty() {
                    eprintln!("agent-bench-views reap: {}", stopped.join(","));
                }
                let _ = fila::promote(&paths_c, &cfg_c);
                let mut s = sup.lock().unwrap();
                if s.last_gc.elapsed() >= Duration::from_secs(3600) {
                    let _ = gc_sessions(&paths_c, crate::config::DEFAULT_GC_DAYS, true, true);
                    s.last_gc = Instant::now();
                }
                s.scan_benches();
                s.publish_bar();
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let sup_c = Arc::clone(&sup);
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut br = BufReader::new(reader);
                    let mut line = String::new();
                    if br.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let reply = match serde_json::from_str::<Value>(&line) {
                        Ok(req) => sup_c.lock().unwrap().handle_rpc(req),
                        Err(e) => json!({ "error": format!("JSON inválido: {e}") }),
                    };
                    let mut bytes = serde_json::to_vec(&reply).unwrap_or_else(|_| b"{}".to_vec());
                    bytes.push(b'\n');
                    let _ = writer.write_all(&bytes).await;
                    let _ = writer.flush().await;
                });
            }
        }
    }

    let _ = fs::remove_file(&sock_path);
    Ok(())
}

/// Trigger background window re-tiling after a bench's Xvnc geometry changes.
fn spawn_background_tile(paths: &Paths, name: &str) {
    let p = paths.clone();
    let n = name.to_string();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let _ = crate::web::tile_bench(&p, &n, true).await;
        });
    }
}

/// Notify systemd (`Type=notify`) that `views.sock` is bound and ready to accept RPCs.
fn notify_systemd_ready() {
    use std::os::linux::net::SocketAddrExt;
    let Ok(sock) = std::env::var("NOTIFY_SOCKET") else {
        return;
    };
    if sock.is_empty() {
        return;
    }
    if let Ok(dgram) = std::os::unix::net::UnixDatagram::unbound() {
        if let Some(abstract_name) = sock.strip_prefix('@') {
            if let Ok(addr) = std::os::unix::net::SocketAddr::from_abstract_name(abstract_name) {
                let _ = dgram.send_to_addr(b"READY=1\n", &addr);
            }
        } else {
            let _ = dgram.send_to(b"READY=1\n", sock);
        }
    }
}
