use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use chrono_tz::America::Sao_Paulo;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const VAULT: &str = "cofre";
pub const EPHEMERAL_MARK: &str = ".efemero";
pub const CDP_PORT_BASE: u16 = 19000;
pub const DEFAULT_STATION: u32 = 8;
pub const DEFAULT_GEOMETRY: &str = "1600x1000";
pub const MIN_VIEWPORT_WIDTH: u32 = 960;
pub const MIN_VIEWPORT_HEIGHT: u32 = 640;
pub const MAX_VIEWPORT_WIDTH: u32 = 3840;
pub const MAX_VIEWPORT_HEIGHT: u32 = 2160;
pub const DEFAULT_IDLE_SECONDS: u64 = 15 * 60;
pub const DEFAULT_GC_DAYS: u64 = 30;
pub const EPHEMERAL_AUTO_CLEAN_HOURS: u64 = 24;
pub const MAX_AGENT_TABS: usize = 12;
pub const MAX_MISSION_TABS: usize = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BenchConfig {
    /// Dedicated Station number (1..10) when yakumy.station is active.
    /// With 3 monitors, Station 9 maps to workspaces [25, 26, 27].
    pub station: Option<u32>,
    /// Per-bench Station overrides (e.g. `dailywork-campanhas = 7` so it lives on DailyWork's Station 7).
    #[serde(default)]
    pub bench_stations: BTreeMap<String, u32>,
    /// Overrides for a single Station output, before any per-Station monitor filtering.
    pub single_monitor_bench_stations: BTreeMap<String, u32>,
    /// Per-Station monitor preference, keyed by Station number (e.g. `7 = ["DP-1", "HDMI-A-1"]`).
    /// Benches on that Station use only these monitors and pack into the first one that still
    /// fits, spilling to the next only when the tile would drop below the minimum viewport.
    #[serde(default)]
    pub station_monitors: BTreeMap<String, Vec<String>>,
    /// Benches whose Chromium never closes for inactivity, so their screen stays a fixed,
    /// always-ready surface (e.g. `always_open = ["dailywork-campanhas"]`).
    #[serde(default)]
    pub always_open: Vec<String>,
    /// Preferred monitor name or description substring for the vault (`cofre`).
    /// Defaults to the widest landscape monitor (e.g. 3440x1440 ultrawide DP-3).
    pub vault_monitor: Option<String>,
    /// Fixed Xvnc geometry so tiling viewers never shrink/break agent page layout.
    pub geometry: String,
    /// Allow viewer RemoteResize (false by default in Station tiling mode).
    pub remote_resize: bool,
    /// Idle timeout in seconds before reaping inactive benches (default: 900s).
    pub idle_seconds: u64,
    /// Persistent benches idle for this long stop completely (Xvnc + service, profile kept);
    /// the next `ensure`/`cdp`/`agent-bench-web` starts them again. `None` keeps the old
    /// behaviour (only Chromium closes).
    pub stop_idle_seconds: Option<u64>,
    /// Benches that never stop for inactivity (shared or someone else's), on top of `cofre`
    /// and `always_open`.
    pub never_stop: Vec<String>,
    /// Close an idle bench's Chromium when the bench's anonymous memory passes this many MiB
    /// (leaky renderer on a standby tab). `None` disables it.
    pub browser_recycle_mib: Option<u64>,
    /// Heavy GPU/3D queue settings.
    pub heavy_slots: usize,
    pub vram_min_free_mib: u64,
    pub cpu_quota_normal: String,
    /// Explicit workspace override (e.g. notebook without Station).
    pub workspaces: Option<Vec<i32>>,
    /// Benches that live on another machine, by SSH host (e.g. `napassarela-temu = "pc-isa"`).
    /// `ensure`/`cdp`/`browser-status`/`agent-bench-web` run there over SSH and the remote CDP
    /// is exposed on a local port by `agent-bench-tunnel@NAME.service`.
    pub remote_benches: BTreeMap<String, String>,
    /// Never open Station viewers (machine that only hosts benches for another PC, so its own
    /// user never gets bench windows on her screen).
    pub no_viewers: bool,
    /// Extra WebSocket origins Chromium accepts on CDP (`--remote-allow-origins`), for a host
    /// whose benches are reached through another machine's SSH tunnel on a different port
    /// (e.g. `["http://127.0.0.1:29100"]`). Never `*`: any page could then drive the browser.
    pub cdp_allow_origins: Vec<String>,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            station: None,
            bench_stations: BTreeMap::new(),
            single_monitor_bench_stations: BTreeMap::new(),
            station_monitors: BTreeMap::new(),
            always_open: Vec::new(),
            vault_monitor: None,
            geometry: DEFAULT_GEOMETRY.to_string(),
            remote_resize: false,
            idle_seconds: env::var("AGENT_BENCH_IDLE_SECONDS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_IDLE_SECONDS),
            stop_idle_seconds: None,
            never_stop: Vec::new(),
            browser_recycle_mib: None,
            heavy_slots: env::var("AGENT_BENCH_VAGAS_PESADAS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2),
            vram_min_free_mib: env::var("AGENT_BENCH_VRAM_LIVRE_MIN")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(9000),
            cpu_quota_normal: env::var("AGENT_BENCH_COTA_FORA_DA_FILA")
                .unwrap_or_else(|_| "300%".to_string()),
            workspaces: None,
            remote_benches: BTreeMap::new(),
            no_viewers: false,
            cdp_allow_origins: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub sessions_dir: PathBuf,
    pub openbox_xml: PathBuf,
    #[allow(dead_code)]
    pub hypr_lua: PathBuf,
}

impl Paths {
    pub fn discover() -> Self {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let xdg_config = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let xdg_state = env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"));
        let uid = unsafe { libc::getuid() };
        let runtime_root = env::var_os("AGENT_BENCH_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}/agent-bench")));
        let sessions_dir = env::var_os("AGENT_BENCH_SESSIONS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let agents_sessions = home.join(".agents/desktop/sessions");
                if agents_sessions.exists() {
                    agents_sessions
                } else {
                    home.join(".local/share/omarchy-agent-bench/desktop/sessions")
                }
            });
        let openbox_xml = env::var_os("AGENT_BENCH_OPENBOX_XML")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let candidates = [
                    home.join(".agents/desktop/openbox.xml"),
                    home.join(".local/share/omarchy-agent-bench/desktop/openbox.xml"),
                    xdg_config.join("agent-bench/openbox.xml"),
                ];
                candidates
                    .into_iter()
                    .find(|p| p.exists())
                    .unwrap_or_else(|| xdg_config.join("agent-bench/openbox.xml"))
            });

        Self {
            config_dir: xdg_config.join("agent-bench"),
            state_dir: xdg_state.join("agent-bench"),
            runtime_dir: runtime_root,
            sessions_dir,
            openbox_xml,
            hypr_lua: xdg_config.join("hypr/agent-bench.lua"),
            home,
        }
    }

    pub fn bench_runtime(&self, name: &str) -> PathBuf {
        self.runtime_dir.join(name)
    }

    pub fn bench_state(&self, name: &str) -> PathBuf {
        self.sessions_dir.join(name)
    }

    pub fn views_sock(&self) -> PathBuf {
        self.runtime_dir.join("views.sock")
    }

    pub fn views_json(&self) -> PathBuf {
        self.runtime_dir.join("views.json")
    }

    pub fn view_workspaces_tsv(&self) -> PathBuf {
        self.runtime_dir.join("view-workspaces.tsv")
    }

    pub fn bar_json(&self) -> PathBuf {
        self.runtime_dir.join("bar.json")
    }

    pub fn fila_json(&self) -> PathBuf {
        self.state_dir.join("fila.json")
    }

    pub fn profiles_json(&self) -> PathBuf {
        self.config_dir.join("profiles.json")
    }

    pub fn config_toml(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn load_config(&self) -> BenchConfig {
        let mut cfg = fs::read_to_string(self.config_toml())
            .ok()
            .and_then(|s| toml::from_str::<BenchConfig>(&s).ok())
            .unwrap_or_default();
        if let Ok(st) = env::var("AGENT_BENCH_STATION")
            && let Ok(n) = st.parse::<u32>()
        {
            cfg.station = Some(n);
        }
        cfg
    }
}

/// Resolved workspace layout: either Station mode (3 monitors synchronized on Station N)
/// or Classic / per-monitor block mode (e.g. notebook workspaces 26-30 or 6-11).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceLayout {
    pub mode: LayoutMode,
    pub station: Option<u32>,
    /// Workspace IDs owned by agent benches.
    pub workspaces: Vec<i32>,
    /// Mapping of workspace ID -> monitor name (when pinned in Station mode).
    pub workspace_monitors: BTreeMap<i32, String>,
    /// Preferred workspace ID for `cofre` (widest monitor in Station mode, or first slot).
    pub vault_workspace: i32,
    /// Fill `workspaces` in order instead of balancing (set by `[station_monitors]`).
    #[serde(default)]
    pub packed: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    Station,
    Classic,
}

impl WorkspaceLayout {
    pub fn label(&self) -> String {
        if let Some(st) = self.station {
            let ids: Vec<String> = self.workspaces.iter().map(|w| w.to_string()).collect();
            format!("Station {st} (Super+{st}, workspaces {})", ids.join(", "))
        } else if let (Some(first), Some(last)) = (self.workspaces.first(), self.workspaces.last()) {
            format!("{first}–{last}")
        } else {
            "6–11".to_string()
        }
    }

    pub fn contains(&self, ws: i32) -> bool {
        self.workspaces.contains(&ws)
    }
}

#[derive(Debug, Deserialize)]
struct StationConfigFile {
    #[serde(rename = "workspaceMode")]
    workspace_mode: Option<String>,
    #[serde(default)]
    enabled: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct StationMapFile {
    mapping: Option<StationMappingInner>,
}

#[derive(Debug, Deserialize)]
struct StationMappingInner {
    outputs: Vec<String>,
}

/// Resolve Station N's workspace layout using yakumy.station outputs (or live monitors).
pub fn resolve_station_layout(
    paths: &Paths,
    station_num: u32,
    vault_monitor: Option<&str>,
    live_monitors: &[(String, u32, u32, String)],
) -> WorkspaceLayout {
    let outputs = station_outputs(paths, live_monitors);
    station_layout(&outputs, station_num, vault_monitor, live_monitors)
}

fn station_outputs(paths: &Paths, live_monitors: &[(String, u32, u32, String)]) -> Vec<String> {
    let xdg_config = paths.config_dir.parent().unwrap_or(&paths.home);
    let xdg_state = paths.state_dir.parent().unwrap_or(&paths.home);
    let station_cfg_path = xdg_config.join("omarchy/station/config.json");
    let station_map_path = xdg_state.join("omarchy/station/workspace-map.json");

    let station_cfg: Option<StationConfigFile> = fs::read_to_string(&station_cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    fs::read_to_string(&station_map_path)
        .ok()
        .and_then(|s| serde_json::from_str::<StationMapFile>(&s).ok())
        .and_then(|m| m.mapping)
        .map(|m| m.outputs)
        .filter(|v| !v.is_empty())
        .or_else(|| station_cfg.map(|c| c.enabled).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| {
            if !live_monitors.is_empty() {
                live_monitors.iter().map(|m| m.0.clone()).collect()
            } else {
                vec!["HDMI-A-1".into(), "DP-1".into(), "DP-3".into()]
            }
        })
}

fn station_layout(
    outputs: &[String],
    station_num: u32,
    vault_monitor: Option<&str>,
    live_monitors: &[(String, u32, u32, String)],
) -> WorkspaceLayout {
    let station_num = station_num.max(1);
    let n = outputs.len() as i32;
    let mut workspaces = Vec::with_capacity(outputs.len());
    let mut workspace_monitors = BTreeMap::new();
    for (i, output) in outputs.iter().enumerate() {
        // Exact yakumy.station Grid.js formula: (s - 1) * n + i + 1
        let ws_id = (station_num as i32 - 1) * n + (i as i32) + 1;
        workspaces.push(ws_id);
        workspace_monitors.insert(ws_id, output.clone());
    }

    let vault_ws = pick_vault_workspace(&workspace_monitors, vault_monitor, live_monitors);

    WorkspaceLayout {
        mode: LayoutMode::Station,
        station: Some(station_num),
        workspaces,
        workspace_monitors,
        vault_workspace: vault_ws,
        packed: false,
    }
}

/// Restrict a Station layout to the monitors listed in `[station_monitors]`, in that order.
/// Unknown monitors are ignored; with none matching the layout stays untouched.
pub fn apply_station_monitors(cfg: &BenchConfig, mut layout: WorkspaceLayout) -> WorkspaceLayout {
    let Some(station) = layout.station else {
        return layout;
    };
    let Some(wanted) = cfg.station_monitors.get(&station.to_string()) else {
        return layout;
    };
    let ordered: Vec<i32> = wanted
        .iter()
        .filter_map(|mon| {
            layout
                .workspace_monitors
                .iter()
                .find(|(_, m)| m.eq_ignore_ascii_case(mon))
                .map(|(&ws, _)| ws)
        })
        .fold(Vec::new(), |mut acc, ws| {
            if !acc.contains(&ws) {
                acc.push(ws);
            }
            acc
        });
    if ordered.is_empty() {
        return layout;
    }
    layout.workspace_monitors.retain(|ws, _| ordered.contains(ws));
    if !ordered.contains(&layout.vault_workspace) {
        layout.vault_workspace = ordered[0];
    }
    layout.workspaces = ordered;
    layout.packed = true;
    layout
}

/// Resolve workspace layout from config, yakumy.station files, or legacy workspaces file.
/// Precedence:
/// 1. Explicit `cfg.workspaces` in `config.toml`
/// 2. Station mode (`cfg.station` in `config.toml` or active `yakumy.station` in `station` mode)
/// 3. Legacy `~/.config/agent-bench/workspaces` file (notebooks / non-Station machines)
/// 4. Default classic range 6–11
pub fn resolve_layout(paths: &Paths, cfg: &BenchConfig, live_monitors: &[(String, u32, u32, String)]) -> WorkspaceLayout {
    if let Some(explicit) = &cfg.workspaces
        && !explicit.is_empty()
    {
        return WorkspaceLayout {
            mode: LayoutMode::Classic,
            station: None,
            workspaces: explicit.clone(),
            workspace_monitors: BTreeMap::new(),
            vault_workspace: explicit[0],
            packed: false,
        };
    }

    let xdg_config = paths.config_dir.parent().unwrap_or(&paths.home);
    let xdg_state = paths.state_dir.parent().unwrap_or(&paths.home);

    // Check if yakumy.station is installed & in station mode, OR explicitly configured via cfg.station.
    let station_cfg_path = xdg_config.join("omarchy/station/config.json");
    let station_cfg: Option<StationConfigFile> = fs::read_to_string(&station_cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let station_mode_active = station_cfg
        .as_ref()
        .and_then(|c| c.workspace_mode.as_deref())
        == Some("station");

    if cfg.station.is_some() || station_mode_active {
        let station_num = cfg.station.unwrap_or(DEFAULT_STATION).max(1);
        return apply_station_monitors(
            cfg,
            resolve_station_layout(
                paths,
                station_num,
                cfg.vault_monitor.as_deref(),
                live_monitors,
            ),
        );
    }

    // Legacy Omarchy 4.5 workspaces file (~/.config/agent-bench/workspaces) for non-Station hosts.
    let ws_file = paths.config_dir.join("workspaces");
    let state_file = xdg_state.join("omarchy/monitor-workspaces");
    if let Some(ws) = parse_legacy_workspaces(
        &fs::read_to_string(&ws_file).unwrap_or_default(),
        &fs::read_to_string(&state_file).unwrap_or_default(),
    ) {
        return WorkspaceLayout {
            mode: LayoutMode::Classic,
            station: None,
            workspaces: ws.clone(),
            workspace_monitors: BTreeMap::new(),
            vault_workspace: ws[0],
            packed: false,
        };
    }

    WorkspaceLayout {
        mode: LayoutMode::Classic,
        station: None,
        workspaces: vec![6, 7, 8, 9, 10, 11],
        workspace_monitors: BTreeMap::new(),
        vault_workspace: 6,
        packed: false,
    }
}

/// Resolve the effective workspace layout for a specific bench name, honoring `[bench_stations]` overrides.
pub fn resolve_layout_for_bench(
    paths: &Paths,
    cfg: &BenchConfig,
    bench_name: &str,
    default_layout: &WorkspaceLayout,
    live_monitors: &[(String, u32, u32, String)],
) -> WorkspaceLayout {
    let regular = cfg.bench_stations.get(bench_name).copied().filter(|&n| n >= 1);
    let single = cfg
        .single_monitor_bench_stations
        .get(bench_name)
        .copied()
        .filter(|&n| (1..=10).contains(&n) && default_layout.mode == LayoutMode::Station);
    if regular.is_none() && single.is_none() {
        return default_layout.clone();
    }

    // A three-output Station can reserve just one monitor for viewers. Count
    // the full map before filtering, using the same snapshot for workspace IDs.
    let outputs = station_outputs(paths, live_monitors);
    let Some(station) = single
        .filter(|_| outputs.len() == 1)
        .or(regular)
        .or(default_layout.station)
    else {
        return default_layout.clone();
    };
    apply_station_monitors(
        cfg,
        station_layout(&outputs, station, cfg.vault_monitor.as_deref(), live_monitors),
    )
}

fn pick_vault_workspace(
    ws_monitors: &BTreeMap<i32, String>,
    preferred: Option<&str>,
    live_monitors: &[(String, u32, u32, String)],
) -> i32 {
    if let Some(pref) = preferred {
        for (&ws, mon) in ws_monitors {
            if mon.eq_ignore_ascii_case(pref) {
                return ws;
            }
            if let Some((_, _, _, desc)) = live_monitors.iter().find(|m| m.0 == *mon)
                && desc.to_lowercase().contains(&pref.to_lowercase())
            {
                return ws;
            }
        }
    }
    // Prefer widest live monitor (ultrawide 3440x1440 wins automatically!)
    let mut best: Option<(u32, i32)> = None;
    for (&ws, mon) in ws_monitors {
        if let Some((_, w, _, _)) = live_monitors.iter().find(|m| m.0 == *mon) {
            if best.is_none_or(|(bw, _)| *w > bw) {
                best = Some((*w, ws));
            }
        }
    }
    if let Some((_, ws)) = best {
        return ws;
    }
    *ws_monitors.keys().next_back().unwrap_or(&22)
}

pub fn parse_legacy_workspaces(config_text: &str, state_text: &str) -> Option<Vec<i32>> {
    for line in config_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, "monitor=");
        let range_part = parts.next()?.trim();
        let monitor_prefix = parts.next().map(str::trim);
        let (a_str, b_str) = range_part.split_once('-')?;
        let first: i32 = a_str.trim().parse().ok()?;
        let last: i32 = b_str.trim().parse().ok()?;
        if first < 1 || first > last || last - first >= 10 {
            return None;
        }
        let mut base = 0;
        if let Some(prefix) = monitor_prefix {
            for sline in state_text.lines() {
                let cols: Vec<&str> = sline.split('\t').collect();
                if cols.len() == 3
                    && let Ok(block) = cols[0].parse::<i32>()
                    && cols[2].starts_with(prefix)
                    && last <= 10
                {
                    base = block * 10;
                    break;
                }
            }
        }
        return Some((base + first..=base + last).collect());
    }
    None
}

/// Validate strict bench/mission identifier: `[a-z0-9][a-z0-9-]{0,39}`.
pub fn validate_name(name: &str) -> Result<String> {
    if name.is_empty() || name.len() > 40 {
        bail!("Use um nome com letras minúsculas, números e hífen (1 a 40 caracteres).");
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        bail!("Nome inválido '{name}': deve começar com letra minúscula ou número.");
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        bail!("Nome inválido '{name}': use apenas letras minúsculas, números e hífen.");
    }
    Ok(name.to_string())
}

/// Normalize user/agent-supplied name (strip accents, lowercase, replace spaces/underscores with `-`).
pub fn normalize_name(raw: &str) -> Result<String> {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = true;
    for ch in raw.chars() {
        let mapped = strip_pt_accent(ch).to_ascii_lowercase();
        if mapped.is_ascii_lowercase() || mapped.is_ascii_digit() {
            out.push(mapped);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > 40 {
        out.truncate(40);
        while out.ends_with('-') {
            out.pop();
        }
    }
    validate_name(&out)
}

fn strip_pt_accent(ch: char) -> char {
    match ch {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'Á' | 'À' | 'Â' | 'Ã' | 'Ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => 'u',
        'ç' | 'Ç' => 'c',
        'ñ' | 'Ñ' => 'n',
        other => other,
    }
}

/// Current timestamp formatted in Brasília timezone (America/Sao_Paulo).
pub fn now_brt_iso() -> String {
    Utc::now().with_timezone(&Sao_Paulo).to_rfc3339()
}

pub fn now_brt_stamp() -> String {
    Utc::now()
        .with_timezone(&Sao_Paulo)
        .format("%Y%m%d-%H%M%S")
        .to_string()
}

#[allow(dead_code)]
pub fn format_brt(ts: f64) -> String {
    DateTime::<Utc>::from_timestamp(ts as i64, 0)
        .map(|dt| dt.with_timezone(&Sao_Paulo).format("%H:%M").to_string())
        .unwrap_or_else(|| "??:??".to_string())
}

pub fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn ensure_private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if !path.exists() {
        fs::create_dir_all(path)?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub fn atomic_write_private(path: &Path, content: &[u8]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", rand::random::<u32>()));
    fs::write(&tmp, content)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Parse `"WxH"` geometry string into `(width, height)`.
pub fn parse_geometry(geom: &str) -> Option<(u32, u32)> {
    let (ws, hs) = geom.trim().split_once('x')?;
    let w = ws.parse::<u32>().ok()?;
    let h = hs.parse::<u32>().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

/// Clamp a Hyprland viewer window size to safe, even-dimension Xvnc viewport bounds
/// so wide monitors use 100% of their area without gray borders while split small monitors
/// never crush websites into broken mobile layouts.
pub fn clamp_viewport(width: i32, height: i32) -> (u32, u32) {
    let w = (width.max(0) as u32).clamp(MIN_VIEWPORT_WIDTH, MAX_VIEWPORT_WIDTH) & !1;
    let h = (height.max(0) as u32).clamp(MIN_VIEWPORT_HEIGHT, MAX_VIEWPORT_HEIGHT) & !1;
    (w, h)
}

/// Convert a Hyprland logical client size into the target Xvnc viewport dimensions.
/// When an XWayland viewer (`vncviewer`) runs under `xwayland:force_zero_scaling = true`,
/// its X11 framebuffer is in physical monitor pixels (`logical * scale`), so we multiply
/// by the monitor scale to eliminate gray margins and double-shrinking inside Chromium.
pub fn viewer_target_viewport(
    logical_w: i32,
    logical_h: i32,
    monitor_scale: f64,
    is_xwayland: bool,
    force_zero_scaling: bool,
) -> (u32, u32) {
    let scale = if is_xwayland && force_zero_scaling && monitor_scale.is_finite() && monitor_scale > 0.25 {
        monitor_scale
    } else {
        1.0
    };
    let eff_w = ((logical_w.max(0) as f64) * scale).round() as i32;
    let eff_h = ((logical_h.max(0) as f64) * scale).round() as i32;
    clamp_viewport(eff_w, eff_h)
}
