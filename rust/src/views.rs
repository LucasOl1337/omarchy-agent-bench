use crate::bench;
use crate::config::{
    BenchConfig, LayoutMode, MIN_VIEWPORT_HEIGHT, MIN_VIEWPORT_WIDTH, Paths, VAULT,
    WorkspaceLayout, atomic_write_private, ensure_private_dir, resolve_layout,
    resolve_layout_for_bench, unix_now, validate_name, viewer_target_viewport,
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
const HUMAN_OPEN_GRACE_SECS: u64 = 60;

/// Match Combo's tv-layout.lua. A second line means a desktop test session.
/// Use the session marker, not the active workspace: a transient focus change
/// must not release the TV. With no monitor mapping, defer automatic viewers.
pub(crate) fn combo_reserves_output(paths: &Paths, monitor: Option<&str>) -> bool {
    let Some(runtime) = paths.runtime_dir.parent() else { return false };
    let tv = runtime.join("tv-gaming");
    let Ok(marker) = fs::read_to_string(tv.join("active")) else { return false };
    if marker.lines().nth(1).is_some() {
        return false;
    }
    let Ok(output) = fs::read_to_string(tv.join("tv-output")) else { return false };
    let output = output.trim();
    !output.is_empty() && monitor.is_none_or(|name| name == output)
}

/// A layer-shell menu can leave activewindow pointing at a hidden viewer.
/// Preserve the window if visibility cannot be confirmed.
fn focused_viewer_pid() -> i32 {
    let Ok(win) = hypr::active_window() else { return 0 };
    if win.class == "Vncviewer"
        && let Some(ws) = win.workspace
        && hypr::visible_workspaces().is_ok_and(|shown| !shown.contains(&ws.id))
    {
        return 0;
    }
    win.pid
}

/// Inputs to decide whether a bench's TigerVNC viewer window should be open in the Station.
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewerNeed {
    pub no_viewers: bool,
    pub peeked: bool,
    pub human_or_coop: bool,
    pub human_opened_recently: bool,
    pub has_visible_work: bool,
    pub has_pending_checkpoint: bool,
    pub heavy_active: bool,
    pub cdp_clients: usize,
    pub recent_activity: bool,
}

/// Pure decision helper: show a Station viewer only when the human asked for it or when the
/// bench actually has visible work on screen (never for empty blue desktops or `standby.html`).
pub fn should_show_viewer(n: &ViewerNeed) -> bool {
    if n.no_viewers {
        return false;
    }
    if n.peeked || n.human_or_coop || n.human_opened_recently {
        return true;
    }
    if !n.has_visible_work {
        return false;
    }
    n.has_pending_checkpoint || n.heavy_active || n.cdp_clients > 0 || n.recent_activity
}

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
    /// Viewer fechado por ociosidade; o Xvnc continua vivo.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parked: bool,
}

/// Estimate the smallest tile area under Hyprland's default `dwindle` spiral layout
/// when a monitor of `area` hosts `count` windows:
/// 1 -> area, 2 -> area/2, 3 -> area/4, 4 -> area/8, ...
fn dwindle_min_tile_area(area: u64, count: usize) -> u64 {
    let shift = count.saturating_sub(1).min(20) as u32;
    area >> shift
}

/// Pure slot-selection helper for Station & Classic layouts.
/// - `cofre` always prefers `layout.vault_workspace` (widest monitor).
/// - In Station mode:
///   1. Prefer empty monitors first (largest logical area first) so no screen sits idle.
///   2. Otherwise maximize the resulting smallest-tile area under Hyprland's dwindle layout
///      (`area >> count`), preventing 1/8 spiral cramping on one monitor while another has room.
pub fn choose_station_workspace(
    bench_name: &str,
    layout: &WorkspaceLayout,
    monitor_areas: &BTreeMap<i32, u64>,
    counts: &BTreeMap<i32, usize>,
) -> i32 {
    if bench_name == VAULT {
        return layout.vault_workspace;
    }

    if layout.mode == LayoutMode::Station && layout.packed {
        // Fill monitors in the configured order: the first one whose smallest dwindle tile
        // still holds a minimum viewport wins; otherwise the one with the roomiest tile.
        let min_area = u64::from(MIN_VIEWPORT_WIDTH) * u64::from(MIN_VIEWPORT_HEIGHT);
        let tile_after = |ws: &i32| {
            let cnt = counts.get(ws).copied().unwrap_or(0);
            dwindle_min_tile_area(monitor_areas.get(ws).copied().unwrap_or(0), cnt + 1)
        };
        if let Some(ws) = layout
            .workspaces
            .iter()
            .find(|ws| tile_after(ws) >= min_area)
        {
            return *ws;
        }
        if let Some(ws) = layout
            .workspaces
            .iter()
            .enumerate()
            .max_by_key(|(i, ws)| (tile_after(ws), std::cmp::Reverse(*i)))
            .map(|(_, ws)| *ws)
        {
            return ws;
        }
    }

    if layout.mode == LayoutMode::Station {
        let empty_best = layout
            .workspaces
            .iter()
            .copied()
            .filter(|ws| counts.get(ws).copied().unwrap_or(0) == 0)
            .max_by_key(|ws| {
                let area = monitor_areas.get(ws).copied().unwrap_or(0);
                (area, std::cmp::Reverse(*ws))
            });
        if let Some(ws) = empty_best {
            return ws;
        }

        let best = layout.workspaces.iter().copied().max_by_key(|ws| {
            let cnt = counts.get(ws).copied().unwrap_or(0);
            let area = monitor_areas.get(ws).copied().unwrap_or(1_000_000);
            let min_tile_after = dwindle_min_tile_area(area, cnt + 1);
            (min_tile_after, std::cmp::Reverse(cnt), area, std::cmp::Reverse(*ws))
        });
        if let Some(ws) = best {
            return ws;
        }
    }

    layout
        .workspaces
        .iter()
        .copied()
        .min_by_key(|ws| {
            let cnt = counts.get(ws).copied().unwrap_or(0);
            let area = monitor_areas.get(ws).copied().unwrap_or(0);
            (cnt, std::cmp::Reverse(area), *ws)
        })
        .unwrap_or(layout.vault_workspace)
}

/// Compute ideal target viewer counts per workspace in a Station given `benches`,
/// monitor logical areas, and non-viewer background window counts (`base_counts`).
pub fn ideal_station_counts(
    benches: &[String],
    layout: &WorkspaceLayout,
    monitor_areas: &BTreeMap<i32, u64>,
    base_counts: &BTreeMap<i32, usize>,
) -> BTreeMap<i32, usize> {
    let mut sim_counts: BTreeMap<i32, usize> = layout
        .workspaces
        .iter()
        .map(|&ws| (ws, base_counts.get(&ws).copied().unwrap_or(0)))
        .collect();
    let mut viewer_targets: BTreeMap<i32, usize> =
        layout.workspaces.iter().map(|&ws| (ws, 0usize)).collect();

    let mut ordered: Vec<&str> = benches.iter().map(String::as_str).collect();
    ordered.sort_by(|a, b| match (*a == VAULT, *b == VAULT) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.cmp(b),
    });

    for name in ordered {
        let ws = choose_station_workspace(name, layout, monitor_areas, &sim_counts);
        *sim_counts.entry(ws).or_insert(0) += 1;
        *viewer_targets.entry(ws).or_insert(0) += 1;
    }
    viewer_targets
}

struct Supervisor {
    paths: Paths,
    cfg: BenchConfig,
    layout: WorkspaceLayout,
    live_monitors: Vec<(String, u32, u32, String)>,
    monitor_logical_areas: HashMap<String, u64>,
    entries: BTreeMap<String, ViewEntry>,
    processes: HashMap<String, Child>,
    retry_at: HashMap<String, Instant>,
    departed_since: HashMap<String, Instant>,
    applied_geometry: HashMap<String, (u32, u32)>,
    human_opened_at: HashMap<String, Instant>,
    last_bar_json: String,
    last_gc: Instant,
}

impl Supervisor {
    fn snapshot_live_monitors() -> (Vec<(String, u32, u32, String)>, HashMap<String, u64>) {
        let mons = hypr::monitors().unwrap_or_default();
        let mut live = Vec::with_capacity(mons.len());
        let mut logical_areas = HashMap::with_capacity(mons.len());
        for m in mons {
            let scale = if m.scale.is_finite() && m.scale > 0.25 {
                m.scale
            } else {
                1.0
            };
            let lw = ((m.width as f64) / scale).round().max(1.0) as u64;
            let lh = ((m.height as f64) / scale).round().max(1.0) as u64;
            logical_areas.insert(m.name.clone(), lw * lh);
            live.push((m.name, m.width, m.height, m.description));
        }
        (live, logical_areas)
    }

    fn compute_monitor_areas(&self, layout: &WorkspaceLayout) -> BTreeMap<i32, u64> {
        let mut areas = BTreeMap::new();
        for (&ws, mon_name) in &layout.workspace_monitors {
            if let Some(&area) = self.monitor_logical_areas.get(mon_name) {
                areas.insert(ws, area);
            }
        }
        areas
    }

    fn layout_for_bench(&self, name: &str) -> WorkspaceLayout {
        resolve_layout_for_bench(
            &self.paths,
            &self.cfg,
            name,
            &self.layout,
            &self.live_monitors,
        )
    }

    fn new(paths: Paths, cfg: BenchConfig) -> Self {
        let (live_monitors, monitor_logical_areas) = Self::snapshot_live_monitors();
        let layout = resolve_layout(&paths, &cfg, &live_monitors);
        let mut entries = BTreeMap::new();
        if let Ok(text) = fs::read_to_string(paths.views_json())
            && let Ok(old) = serde_json::from_str::<BTreeMap<String, ViewEntry>>(&text)
        {
            for (name, mut e) in old {
                e.viewer_pid = None;
                // Uma bancada recolhida continua recolhida depois de reiniciar o supervisor.
                e.launched = e.parked;
                entries.insert(name, e);
            }
        }
        Self {
            paths,
            cfg,
            layout,
            live_monitors,
            monitor_logical_areas,
            entries,
            processes: HashMap::new(),
            retry_at: HashMap::new(),
            departed_since: HashMap::new(),
            applied_geometry: HashMap::new(),
            human_opened_at: HashMap::new(),
            last_bar_json: String::new(),
            last_gc: Instant::now(),
        }
    }

    fn refresh_layout(&mut self) {
        self.cfg = self.paths.load_config();
        let (live_monitors, monitor_logical_areas) = Self::snapshot_live_monitors();
        self.live_monitors = live_monitors;
        self.monitor_logical_areas = monitor_logical_areas;
        self.layout = resolve_layout(&self.paths, &self.cfg, &self.live_monitors);
    }

    fn non_viewer_counts(&self, layout: &WorkspaceLayout) -> BTreeMap<i32, usize> {
        let mut counts: BTreeMap<i32, usize> =
            layout.workspaces.iter().map(|&w| (w, 0usize)).collect();
        if let Ok(clients) = hypr::clients() {
            for c in clients {
                if c.class != "Vncviewer"
                    && let Some(cnt) = counts.get_mut(&c.workspace.id)
                {
                    *cnt += 1;
                }
            }
        }
        counts
    }

    /// Pick best workspace slot for a bench on its assigned Station (default Station 9,
    /// or per-bench override like `dailywork-campanhas = 7`), distributing proportionally
    /// across available monitors and respecting non-viewer apps already on that Station.
    /// Only visible (unparked) viewers count toward monitor occupancy.
    fn pick_slot(&self, name: &str) -> (i32, Option<String>) {
        let bench_layout = self.layout_for_bench(name);
        let areas = self.compute_monitor_areas(&bench_layout);
        let mut counts = self.non_viewer_counts(&bench_layout);
        for (other_name, entry) in &self.entries {
            if other_name != name
                && !entry.parked
                && entry.viewer_pid.is_some()
                && let Some(c) = counts.get_mut(&entry.workspace)
            {
                *c += 1;
            }
        }
        let chosen = choose_station_workspace(name, &bench_layout, &areas, &counts);
        (chosen, bench_layout.workspace_monitors.get(&chosen).cloned())
    }

    /// Rebalance visible viewers across each Station's monitors:
    /// - Moves any viewer currently outside its assigned Station (e.g. legacy 28-30 or Station 7 override).
    /// - Rebalances monitors within each Station when counts deviate from the area-proportional ideal
    ///   (e.g. a monitor became empty after a bench closed, or `cofre` isn't on the ultrawide).
    /// - Never moves viewers that are currently `peeked` or under active human/coop control.
    /// - Parked benches do not occupy visible monitor slots, though their home workspace stays valid.
    fn rebalance_viewers(&mut self) -> Value {
        let mut moved = Vec::new();
        let mut registry_dirty = false;

        // Keep parked benches' home workspace aligned with current Station layout without Hyprland IPC.
        let parked_names: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| e.parked || e.viewer_pid.is_none())
            .map(|(n, _)| n.clone())
            .collect();
        for name in parked_names {
            let bl = self.layout_for_bench(&name);
            if let Some(e) = self.entries.get_mut(&name) {
                if !bl.contains(e.workspace) {
                    e.workspace = bl.vault_workspace;
                    registry_dirty = true;
                }
                let expected_mon = bl.workspace_monitors.get(&e.workspace).cloned();
                if e.monitor != expected_mon {
                    e.monitor = expected_mon;
                    registry_dirty = true;
                }
            }
        }

        // Group ONLY visible (unparked, live viewer) benches by their resolved Station key.
        let mut groups: BTreeMap<Option<u32>, (WorkspaceLayout, Vec<String>)> = BTreeMap::new();
        for (name, entry) in &self.entries {
            if entry.parked || entry.viewer_pid.is_none() {
                continue;
            }
            let bl = self.layout_for_bench(name);
            let key = bl.station;
            groups
                .entry(key)
                .or_insert_with(|| (bl, Vec::new()))
                .1
                .push(name.clone());
        }

        if groups.is_empty() {
            if registry_dirty {
                self.save_registry();
                self.publish_bar();
            }
            return json!({ "ok": true, "moved": moved });
        }

        let all_clients = hypr::clients().unwrap_or_default();

        for (_station_key, (group_layout, names)) in groups {
            let areas = self.compute_monitor_areas(&group_layout);
            let mut base_counts: BTreeMap<i32, usize> =
                group_layout.workspaces.iter().map(|&w| (w, 0usize)).collect();
            for c in &all_clients {
                if c.class != "Vncviewer"
                    && let Some(cnt) = base_counts.get_mut(&c.workspace.id)
                {
                    *cnt += 1;
                }
            }

            let target_counts = ideal_station_counts(&names, &group_layout, &areas, &base_counts);

            // Track movable vs pinned (peeked / human / coop) benches.
            let mut actual_counts: BTreeMap<i32, usize> =
                group_layout.workspaces.iter().map(|&w| (w, 0usize)).collect();
            let mut out_of_station = Vec::new();

            for name in &names {
                let Some(entry) = self.entries.get(name) else {
                    continue;
                };
                if group_layout.contains(entry.workspace) {
                    *actual_counts.entry(entry.workspace).or_insert(0) += 1;
                } else {
                    out_of_station.push(name.clone());
                }
            }

            let is_movable = |paths: &Paths, entry: &ViewEntry, name: &str| -> bool {
                if entry.peeked_workspace.is_some() {
                    return false;
                }
                let rt = paths.bench_runtime(name);
                !rt.join("human-control").exists() && !rt.join("human-coop").exists()
            };

            // 1. Ensure `cofre` is on `vault_workspace` if movable.
            if names.iter().any(|n| n == VAULT)
                && let Some(entry) = self.entries.get(VAULT).cloned()
                && entry.workspace != group_layout.vault_workspace
                && is_movable(&self.paths, &entry, VAULT)
            {
                let old_ws = entry.workspace;
                let new_ws = group_layout.vault_workspace;
                if let Some(c) = actual_counts.get_mut(&old_ws) {
                    *c = c.saturating_sub(1);
                }
                *actual_counts.entry(new_ws).or_insert(0) += 1;
                out_of_station.retain(|n| n != VAULT);
                let new_mon = group_layout.workspace_monitors.get(&new_ws).cloned();
                if let Some(e) = self.entries.get_mut(VAULT) {
                    e.workspace = new_ws;
                    e.monitor = new_mon.clone();
                }
                if let Some(win) = self.find_viewer_window(VAULT)
                    && win.workspace.id != new_ws
                {
                    let _ = hypr::move_window_silent(&win.address, new_ws);
                }
                moved.push(json!({ "bench": VAULT, "from": old_ws, "to": new_ws, "monitor": new_mon }));
                registry_dirty = true;
            }

            // 2. Relocate any bench currently outside its Station's workspaces.
            for name in out_of_station {
                let Some(entry) = self.entries.get(&name).cloned() else {
                    continue;
                };
                if !is_movable(&self.paths, &entry, &name) {
                    continue;
                }
                let mut combined = base_counts.clone();
                for (&ws, &cnt) in &actual_counts {
                    *combined.entry(ws).or_insert(0) += cnt;
                }
                let new_ws = choose_station_workspace(&name, &group_layout, &areas, &combined);
                let new_mon = group_layout.workspace_monitors.get(&new_ws).cloned();
                *actual_counts.entry(new_ws).or_insert(0) += 1;
                if let Some(e) = self.entries.get_mut(&name) {
                    e.workspace = new_ws;
                    e.monitor = new_mon.clone();
                }
                if let Some(win) = self.find_viewer_window(&name)
                    && win.workspace.id != new_ws
                {
                    let _ = hypr::move_window_silent(&win.address, new_ws);
                }
                moved.push(json!({ "bench": name, "from": entry.workspace, "to": new_ws, "monitor": new_mon }));
                registry_dirty = true;
            }

            // 3. Rebalance excess -> deficit within this Station (Station mode only).
            if group_layout.mode == LayoutMode::Station {
                loop {
                    let deficit_ws = group_layout
                        .workspaces
                        .iter()
                        .copied()
                        .filter(|ws| {
                            actual_counts.get(ws).copied().unwrap_or(0)
                                < target_counts.get(ws).copied().unwrap_or(0)
                        })
                        .max_by_key(|ws| {
                            let area = areas.get(ws).copied().unwrap_or(0);
                            (area, std::cmp::Reverse(*ws))
                        });
                    let excess_ws = group_layout
                        .workspaces
                        .iter()
                        .copied()
                        .filter(|ws| {
                            actual_counts.get(ws).copied().unwrap_or(0)
                                > target_counts.get(ws).copied().unwrap_or(0)
                        })
                        .max_by_key(|ws| {
                            let diff = actual_counts
                                .get(ws)
                                .copied()
                                .unwrap_or(0)
                                .saturating_sub(target_counts.get(ws).copied().unwrap_or(0));
                            (diff, *ws)
                        });

                    let (Some(dst), Some(src)) = (deficit_ws, excess_ws) else {
                        break;
                    };

                    // Pick a movable non-vault bench on `src` (prefer non-cofre).
                    let candidate = names
                        .iter()
                        .filter(|n| n.as_str() != VAULT)
                        .find(|n| {
                            self.entries.get(*n).is_some_and(|e| {
                                e.workspace == src && is_movable(&self.paths, e, n)
                            })
                        })
                        .cloned();

                    let Some(name) = candidate else {
                        break;
                    };

                    if let Some(c) = actual_counts.get_mut(&src) {
                        *c = c.saturating_sub(1);
                    }
                    *actual_counts.entry(dst).or_insert(0) += 1;
                    let new_mon = group_layout.workspace_monitors.get(&dst).cloned();
                    if let Some(e) = self.entries.get_mut(&name) {
                        e.workspace = dst;
                        e.monitor = new_mon.clone();
                    }
                    if let Some(win) = self.find_viewer_window(&name)
                        && win.workspace.id != dst
                    {
                        let _ = hypr::move_window_silent(&win.address, dst);
                    }
                    moved.push(json!({ "bench": name, "from": src, "to": dst, "monitor": new_mon }));
                    registry_dirty = true;
                }
            }

            // 4. Sync monitor label and live window position for every entry in this Station.
            for name in &names {
                if let Some(e) = self.entries.get_mut(name) {
                    let expected_mon = group_layout.workspace_monitors.get(&e.workspace).cloned();
                    if e.monitor != expected_mon {
                        e.monitor = expected_mon;
                        registry_dirty = true;
                    }
                }
                if let Some(e) = self.entries.get(name)
                    && e.peeked_workspace.is_none()
                    && let Some(win) = self.find_viewer_window(name)
                    && win.workspace.id != e.workspace
                {
                    let _ = hypr::move_window_silent(&win.address, e.workspace);
                }
            }
        }

        if registry_dirty {
            self.save_registry();
            self.publish_bar();
        }
        if !moved.is_empty() {
            // Let Hyprland finish re-tiling before fitting Xvnc viewports.
            std::thread::sleep(Duration::from_millis(120));
            self.fit_viewers_geometry();
        }
        json!({ "ok": true, "moved": moved })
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

    /// A Station só mostra bancada que está de fato sendo usada (página real no Chromium, app/jogo
    /// aberto no X11, ou aberta explicitamente pelo humano). Bancada vazia ou só na tela azul de
    /// standby fica recolhida (`parked`) enquanto Xvnc/Chromium seguem prontos em segundo plano.
    fn wants_viewer(&self, name: &str) -> bool {
        if self.cfg.no_viewers {
            return false;
        }
        let peeked = self
            .entries
            .get(name)
            .is_some_and(|e| e.peeked_workspace.is_some());
        let human_or_coop = mode_of(&self.paths, name).0 != ControlMode::Agente;
        let human_opened_recently = self
            .human_opened_at
            .get(name)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(HUMAN_OPEN_GRACE_SECS));
        if peeked || human_or_coop || human_opened_recently {
            return true;
        }
        // Mapping or closing a background TigerVNC window can refocus the Station.
        // Keep Xvnc running without a local viewer until Combo releases this output.
        let monitor = match self.live_monitors.as_slice() {
            [only] => Some(only.0.as_str()),
            _ => self.entries.get(name).and_then(|e| e.monitor.as_deref()),
        };
        if combo_reserves_output(&self.paths, monitor) {
            return false;
        }
        let has_visible_work = bench::has_visible_work(&self.paths, name);
        if !has_visible_work {
            return false;
        }
        let need = ViewerNeed {
            no_viewers: false,
            peeked: false,
            human_or_coop: false,
            human_opened_recently: false,
            has_visible_work: true,
            has_pending_checkpoint: !crate::web::pending_checkpoints(&self.paths, name).is_empty(),
            heavy_active: fila::is_heavy_active(&self.paths, name),
            cdp_clients: bench::cdp_clients(&self.paths, name),
            recent_activity: last_activity(&self.paths, name)
                .is_some_and(|ts| unix_now() - ts < self.cfg.idle_seconds as f64),
        };
        should_show_viewer(&need)
    }

    fn register_entry(&mut self, name: &str) {
        if self.entries.contains_key(name) {
            return;
        }
        let (ws, mon) = self.pick_slot(name);
        self.entries.insert(
            name.to_string(),
            ViewEntry {
                workspace: ws,
                monitor: mon,
                viewer_pid: None,
                launched: true,
                last_exit_code: None,
                peeked_workspace: None,
                parked: true,
            },
        );
        self.save_registry();
        self.publish_bar();
    }

    /// Fecha o viewer de uma bancada ociosa sem tocar no Xvnc. Fica `parked` até voltar a ter
    /// uso real na tela; uma ação explícita do humano (visit, dock, peek, modo humano) reabre na
    /// hora. Nunca fecha a janela que o humano está olhando.
    fn park_viewer(&mut self, name: &str, focused_pid: i32) {
        let Some(entry) = self.entries.get(name) else {
            return;
        };
        if entry.viewer_pid.is_some_and(|p| p as i32 == focused_pid) {
            return;
        }
        if entry.parked && entry.viewer_pid.is_none() && !self.processes.contains_key(name) {
            return;
        }
        if let Some(mut child) = self.processes.remove(name) {
            let _ = child.kill();
            let _ = child.wait();
        } else if let Some(win) = self.find_viewer_window(name) {
            unsafe {
                libc::kill(win.pid, libc::SIGTERM);
            }
        }
        if let Some(e) = self.entries.get_mut(name) {
            e.viewer_pid = None;
            e.launched = true;
            e.parked = true;
        }
        self.human_opened_at.remove(name);
        self.applied_geometry.remove(name);
        self.save_registry();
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

    /// Sync a bench's viewer with whether it actually has visible work on screen.
    /// Used by agent paths (`ensure`, `acquire_control`, `agent-bench-web`, `launch`) so idle
    /// benches stay parked without flashing blue windows, while real work opens immediately.
    fn sync_bench(&mut self, name: &str) -> Result<Value> {
        let name = validate_name(name)?;
        if self.cfg.no_viewers {
            let _ = self.live_bench(&name)?;
            return Ok(json!({ "name": name, "viewer": false, "no_viewers": true }));
        }
        if !self.entries.contains_key(&name) {
            let _ = self.live_bench(&name)?;
            self.register_entry(&name);
        }
        if self.wants_viewer(&name) {
            let bench_layout = self.layout_for_bench(&name);
            if let Some(child) = self.processes.get_mut(&name)
                && matches!(child.try_wait(), Ok(None))
                && let Some(e) = self.entries.get(&name)
                && !e.parked
                && e.viewer_pid.is_some()
                && e.peeked_workspace.is_none()
                && bench_layout.contains(e.workspace)
            {
                self.publish_bar();
                return self.entry_reply(&name);
            }
            if let Some(e) = self.entries.get_mut(&name)
                && e.parked
            {
                e.parked = false;
                e.launched = false;
            }
            let reply = self.ensure_viewer(&name, false, false)?;
            self.rebalance_viewers();
            self.publish_bar();
            Ok(reply)
        } else {
            let already_parked = self
                .entries
                .get(&name)
                .is_some_and(|e| e.parked && e.viewer_pid.is_none())
                && !self.processes.contains_key(&name);
            if !already_parked {
                self.park_viewer(&name, focused_viewer_pid());
                self.rebalance_viewers();
            }
            self.publish_bar();
            self.entry_reply(&name)
        }
    }

    fn ensure_viewer(&mut self, name: &str, reopen: bool, mark_human_open: bool) -> Result<Value> {
        let name = validate_name(name)?;
        if self.cfg.no_viewers {
            // Host only serves benches to another PC: no window on this user's screen.
            let _ = self.live_bench(&name)?;
            return Ok(json!({ "name": name, "viewer": false, "no_viewers": true }));
        }
        if mark_human_open {
            self.human_opened_at.insert(name.clone(), Instant::now());
        }
        if reopen
            && let Some(e) = self.entries.get_mut(&name)
            && e.parked
        {
            e.parked = false;
            e.launched = false;
        }
        let bench_layout = self.layout_for_bench(&name);
        if let Some(child) = self.processes.get_mut(&name)
            && matches!(child.try_wait(), Ok(None))
            && let Some(e) = self.entries.get(&name)
            && e.viewer_pid.is_some()
            && bench_layout.contains(e.workspace)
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
                    parked: false,
                },
            );
            self.save_registry();
            self.publish_bar();
        }
        if let Some(e) = self.entries.get(&name)
            && !bench_layout.contains(e.workspace)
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
        if !self
            .entries
            .values()
            .any(|e| !e.parked && e.viewer_pid.is_some())
        {
            return json!({ "ok": true, "resized": [], "errors": [] });
        }
        let all_clients = match hypr::clients() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("agent-bench-views fit hypr::clients error: {e}");
                return json!({ "ok": false, "error": e.to_string() });
            }
        };
        let force_zero_scaling = hypr::xwayland_force_zero_scaling();
        let monitor_scales: HashMap<i32, f64> = hypr::monitors()
            .unwrap_or_default()
            .into_iter()
            .map(|m| (m.id, if m.scale.is_finite() && m.scale > 0.25 { m.scale } else { 1.0 }))
            .collect();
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
            let mon_scale = monitor_scales.get(&win.monitor).copied().unwrap_or(1.0);
            let (tw, th) = viewer_target_viewport(
                win.size[0],
                win.size[1],
                mon_scale,
                win.xwayland,
                force_zero_scaling,
            );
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
        let reply = self.ensure_viewer(name, true, true)?;
        if self.cfg.no_viewers {
            return Ok(reply);
        }
        let target_ws = self.entries[name].workspace;
        if let Some(win) = self.find_viewer_window(name)
            && win.workspace.id != target_ws
            && self.entries[name].peeked_workspace.is_none()
        {
            let _ = hypr::move_window_silent(&win.address, target_ws);
        }
        Ok(reply)
    }

    fn set_human_mode(
        &mut self,
        name: &str,
        mode: ControlMode,
        explicit_human: bool,
    ) -> Result<Value> {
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
                self.ensure_viewer(name, true, explicit_human)?;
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
                if explicit_human {
                    self.ensure_viewer(name, true, true)?;
                }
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
                self.human_opened_at.remove(name);
            }
        }
        self.publish_bar();
        self.entry_reply(name)
    }

    /// Event-driven auto-coop on focus inside Station:
    /// focusing a bench viewer enables `coop` only on that viewer and returns other coop benches to `agente`.
    fn on_active_window_changed(&mut self, address: &str) {
        if self.entries.is_empty() {
            return;
        }
        let Ok(all_clients) = hypr::clients() else {
            return;
        };
        let focused_bench = all_clients.iter().find(|c| c.address == address).and_then(|c| {
            if c.class != "Vncviewer"
                || !hypr::visible_workspaces().is_ok_and(|shown| shown.contains(&c.workspace.id))
            {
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
                    let _ = self.set_human_mode(&name, ControlMode::Coop, false);
                }
            } else if is_coop && !is_paused {
                let _ = self.set_human_mode(&name, ControlMode::Agente, false);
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
        let mut parked_any = false;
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
                let _ = self.set_human_mode(&name, ControlMode::Agente, false);
                self.departed_since.remove(&name);
                if !self.wants_viewer(&name) {
                    self.park_viewer(&name, 0);
                    parked_any = true;
                }
                eprintln!("agent-bench-views auto-resume: {name}");
            }
        }
        if parked_any {
            self.rebalance_viewers();
            self.publish_bar();
        }
    }

    /// Pull a bench viewer temporarily to the user's current workspace (`peek`), or return it to Station 8.
    fn toggle_peek(&mut self, name: &str) -> Result<Value> {
        let name = validate_name(name)?;
        self.ensure_viewer(&name, true, true)?;
        if self.cfg.no_viewers {
            bail!("Esta máquina só hospeda bancadas (no_viewers): sem viewer para espiar.");
        }
        let already_peeked = self.entries[&name].peeked_workspace.is_some();
        let win = self
            .find_viewer_window(&name)
            .ok_or_else(|| anyhow!("Viewer da bancada {name} não encontrado"))?;
        if already_peeked {
            let home_ws = self.entries[&name].workspace;
            hypr::move_window_silent(&win.address, home_ws)?;
            self.entries.get_mut(&name).unwrap().peeked_workspace = None;
            self.human_opened_at.remove(&name);
            if mode_of(&self.paths, &name).0 == ControlMode::Coop {
                let _ = self.set_human_mode(&name, ControlMode::Agente, false);
            }
            if !self.wants_viewer(&name) {
                self.park_viewer(&name, 0);
                self.rebalance_viewers();
            }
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
            let _ = self.set_human_mode(&name, ControlMode::Coop, true);
            Ok(json!({ "name": name, "peeked": true, "workspace": current_ws }))
        }
    }

    fn scan_benches(&mut self) {
        let alive = alive_benches(&self.paths);
        let mut focused_cache: Option<i32> = None;
        for name in &alive {
            self.register_entry(name);
            if self.wants_viewer(name) {
                if let Some(e) = self.entries.get_mut(name)
                    && e.parked
                {
                    e.parked = false;
                    e.launched = false;
                }
                let _ = self.ensure_viewer(name, false, false);
            } else {
                let needs_close = self
                    .entries
                    .get(name)
                    .is_some_and(|e| !e.parked || e.viewer_pid.is_some())
                    || self.processes.contains_key(name);
                if needs_close {
                    let focused = *focused_cache.get_or_insert_with(focused_viewer_pid);
                    self.park_viewer(name, focused);
                }
            }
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
            self.human_opened_at.remove(&name);
            self.applied_geometry.remove(&name);
            self.save_registry();
        }
        self.rebalance_viewers();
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

            let bench_station = self.layout_for_bench(name).station;
            benches.insert(
                name.clone(),
                json!({
                    "workspace": entry.peeked_workspace.unwrap_or(entry.workspace),
                    "home_workspace": entry.workspace,
                    "station": bench_station,
                    "monitor": entry.monitor,
                    "peeked": entry.peeked_workspace.is_some(),
                    "parked": entry.parked,
                    "viewer_open": !entry.parked && entry.viewer_pid.is_some(),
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
            "engine_version": crate::bench::ENGINE_VERSION,
            "engine_commit": crate::bench::ENGINE_COMMIT,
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
            "ensure" => self.ensure_viewer(name, true, true),
            "sync" => self.sync_bench(name),
            "dock" => self.dock(name),
            "collaborate" => self
                .resolve_here(name)
                .and_then(|n| self.set_human_mode(&n, ControlMode::Humano, true)),
            "coop" => self
                .resolve_here(name)
                .and_then(|n| self.set_human_mode(&n, ControlMode::Coop, true)),
            "resume" => self
                .resolve_here(name)
                .and_then(|n| self.set_human_mode(&n, ControlMode::Agente, true)),
            "toggle-control" => self.resolve_here(name).and_then(|n| {
                let (cur, _) = mode_of(&self.paths, &n);
                let next = if cur == ControlMode::Humano {
                    ControlMode::Coop
                } else {
                    ControlMode::Humano
                };
                self.set_human_mode(&n, next, true)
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
            "rebalance" => {
                self.refresh_layout();
                Ok(self.rebalance_viewers())
            }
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
    crate::rescue::spawn();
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
    // - bench scan + bar refresh every 5s (immediate on any RPC or Hyprland event)
    // - reaper + fila promotion + auto-gc every 60s
    let mut departed_tick = tokio::time::interval(Duration::from_secs(2));
    let mut scan_tick = tokio::time::interval(Duration::from_secs(5));
    let mut reap_tick = tokio::time::interval(Duration::from_secs(60));
    let mut reaping: Option<tokio::task::JoinHandle<()>> = None;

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
                // Keep the default group in sync when a bench returns to it after hotplug.
                if !s.cfg.single_monitor_bench_stations.is_empty() {
                    s.refresh_layout();
                }
                s.scan_benches();
                s.publish_bar();
            }
            _ = reap_tick.tick() => {
                // Stopping benches takes seconds: never on this loop, which also accepts requests.
                if reaping.as_ref().is_none_or(|r| r.is_finished()) {
                    let sup_r = Arc::clone(&sup);
                    reaping = Some(tokio::task::spawn_blocking(move || reap_round(&sup_r)));
                }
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

/// Idle reaper, heavy queue promotion and hourly profile cleanup.
fn reap_round(sup: &Mutex<Supervisor>) {
    let (paths, cfg, open_viewers) = {
        let s = sup.lock().unwrap();
        let open: Vec<String> = s
            .entries
            .iter()
            .filter(|(_, e)| e.viewer_pid.is_some() && !e.parked)
            .map(|(n, _)| n.clone())
            .collect();
        (s.paths.clone(), s.cfg.clone(), open)
    };
    let stopped = bench::reap_idle(&paths, &cfg, &open_viewers);
    if !stopped.is_empty() {
        eprintln!("agent-bench-views reap: {}", stopped.join(","));
    }
    let _ = fila::promote(&paths, &cfg);
    let kept = crate::shared::keep_house(&paths);
    if !kept.is_empty() {
        eprintln!("agent-bench-views cofre: {}", kept.join(","));
    }
    let gc_due = {
        let mut s = sup.lock().unwrap();
        let due = s.last_gc.elapsed() >= Duration::from_secs(3600);
        if due {
            s.last_gc = Instant::now();
        }
        due
    };
    if gc_due {
        let _ = gc_sessions(&paths, crate::config::DEFAULT_GC_DAYS, true, true);
    }
    let mut s = sup.lock().unwrap();
    s.scan_benches();
    s.publish_bar();
}

/// Benches answering on their control socket. Asked all at once, so a slow one costs its
/// own 2s timeout and not one after the other.
fn alive_benches(paths: &Paths) -> Vec<String> {
    let Ok(rd) = fs::read_dir(&paths.runtime_dir) else { return Vec::new() };
    let names: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().join("control.sock").exists())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    let mut alive: Vec<String> = std::thread::scope(|scope| {
        let asks: Vec<_> = names
            .into_iter()
            .map(|n| scope.spawn(move || bench_rpc(paths, &n, &json!({ "action": "status" }), 2).is_ok().then_some(n)))
            .collect();
        asks.into_iter().filter_map(|a| a.join().ok().flatten()).collect()
    });
    alive.sort();
    alive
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
