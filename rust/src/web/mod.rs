pub mod cdp;

use crate::bench;
use crate::config::{
    MAX_AGENT_TABS, MAX_MISSION_TABS, Paths, atomic_write_private, ensure_private_dir,
    normalize_name, now_brt_iso, now_brt_stamp, unix_now, validate_name,
};
use crate::control::{FileLock, acquire_control};
use crate::profiles::ProfileCatalog;
use crate::web::cdp::CdpClient;
use anyhow::{Result, anyhow, bail};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SNAPSHOT_HISTORY: usize = 3;
const MAX_SNAPSHOT_NODES: usize = 50_000;
const PENDING_TTL_SECS: f64 = 24.0 * 3600.0;
const SENT_HERE_TTL_SECS: f64 = 2.0 * 3600.0;
const SHOT_RETENTION_DAYS: f64 = 7.0;
const WHATSAPP_URL: &str = "https://web.whatsapp.com/";

const ACTION_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "switch",
    "menuitem",
    "tab",
    "slider",
    "spinbutton",
    "option",
    "treeitem",
];

const REGION_ROLES: &[&str] = &[
    "RootWebArea",
    "main",
    "navigation",
    "region",
    "article",
    "complementary",
    "form",
    "dialog",
    "banner",
    "contentinfo",
    "list",
    "group",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingCheckpoint {
    pub mission: String,
    pub tab: String,
    pub reason: String,
    pub next_step: String,
    pub at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionSummary {
    pub mission: String,
    pub tabs: usize,
    pub has_pending: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_action: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MissionState {
    #[serde(default)]
    browser: String,
    #[serde(default)]
    tabs: BTreeMap<String, TabRecord>,
    /// Preserved across Chromium crashes/restarts so 24h `keep-tab` checkpoints are NEVER silently wiped!
    #[serde(default)]
    preserved_checkpoints: Vec<PendingCheckpoint>,
    #[serde(default)]
    last_action: Option<String>,
    #[serde(default)]
    last_updated: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TabRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    opened_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint: Option<CheckpointData>,
    #[serde(default)]
    frame: Vec<Value>,
    #[serde(default)]
    refs: HashMap<String, RefInfo>,
    #[serde(default)]
    snapshots: Vec<StoredSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_snapshot: Option<String>,
    #[serde(default)]
    marks: HashMap<String, MarkInfo>,
    #[serde(default)]
    frame_refs: HashMap<String, FrameRefInfo>,
    #[serde(default)]
    popup_candidates: HashMap<String, Value>,
    #[serde(default)]
    used_backends: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CheckpointData {
    reason: String,
    next_step: String,
    at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RefInfo {
    backend: Option<i64>,
    role: String,
    node: String,
    id: String,
    #[serde(default)]
    actionable: bool,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MarkInfo {
    x: f64,
    y: f64,
    role: String,
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FrameRefInfo {
    frame_id: String,
    availability: String,
    kind: String, // "local" | "oopif"
    #[serde(skip_serializing_if = "Option::is_none")]
    oopif_target_id: Option<String>,
    url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSnapshot {
    token: String,
    url: String,
    frame_id: String,
    items: Vec<Value>,
    refs: HashMap<String, RefInfo>,
}

/// Summarize active missions for `bar.json` and `agent-bench list` (privacy-safe: NO URLs or titles).
pub fn live_mission_summaries(paths: &Paths, bench_name: &str) -> Vec<MissionSummary> {
    let digests = mission_digests(paths, bench_name);
    if digests.is_empty() {
        return Vec::new();
    }
    // No CDP here: the supervisor lists every bench under its lock, and a mute browser
    // would stall all other requests for as long as the read takes.
    let current_browser = bench::browser_identity(paths, bench_name).unwrap_or_default();
    let now = unix_now();
    let mut out: Vec<MissionSummary> = digests
        .iter()
        .filter_map(|(mission, d)| {
            let live = !current_browser.is_empty() && d.browser == current_browser && d.tabs > 0;
            let has_pending = d.checkpoints.iter().any(|c| now - c.at <= PENDING_TTL_SECS);
            (live || has_pending).then(|| MissionSummary {
                mission: mission.clone(),
                tabs: if live { d.tabs } else { 0 },
                has_pending,
                last_action: d.last_action.clone(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.mission.cmp(&b.mission));
    out
}

pub fn pending_checkpoints(paths: &Paths, bench_name: &str) -> Vec<PendingCheckpoint> {
    let now = unix_now();
    mission_digests(paths, bench_name)
        .iter()
        .flat_map(|(_, d)| &d.checkpoints)
        .filter(|c| now - c.at <= PENDING_TTL_SECS)
        .cloned()
        .collect()
}

/// What the supervisor needs from a mission file, kept in memory while the file is unchanged.
struct MissionDigest {
    browser: String,
    tabs: usize,
    last_action: Option<String>,
    checkpoints: Vec<PendingCheckpoint>,
}

type DigestCache = HashMap<PathBuf, (std::time::SystemTime, u64, Arc<MissionDigest>)>;

/// Shared benches pile up over a thousand finished missions. Parsing all of them on every
/// request kept the supervisor busy for seconds, so only new or changed files are read.
fn mission_digests(paths: &Paths, bench_name: &str) -> Vec<(String, Arc<MissionDigest>)> {
    static CACHE: Mutex<Option<DigestCache>> = Mutex::new(None);
    let dir = paths.bench_state(bench_name).join("web-missions");
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut guard = CACHE.lock().unwrap();
    let cache = guard.get_or_insert_with(HashMap::new);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(mission) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string) else {
            continue;
        };
        let Ok((modified, len)) = entry.metadata().and_then(|m| Ok((m.modified()?, m.len()))) else {
            continue;
        };
        seen.insert(p.clone());
        if let Some((m, l, d)) = cache.get(&p)
            && *m == modified
            && *l == len
        {
            out.push((mission, Arc::clone(d)));
            continue;
        }
        let Some(st) = fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str::<MissionState>(&s).ok())
        else {
            continue;
        };
        let mut checkpoints: Vec<PendingCheckpoint> = st
            .tabs
            .iter()
            .filter_map(|(tab, rec)| {
                let cp = rec.checkpoint.as_ref()?;
                Some(PendingCheckpoint {
                    mission: mission.clone(),
                    tab: tab.clone(),
                    reason: cp.reason.clone(),
                    next_step: cp.next_step.clone(),
                    at: cp.at,
                })
            })
            .collect();
        checkpoints.extend(st.preserved_checkpoints.iter().cloned());
        let digest = Arc::new(MissionDigest {
            browser: st.browser,
            tabs: st.tabs.len(),
            last_action: st.last_action,
            checkpoints,
        });
        cache.insert(p, (modified, len, Arc::clone(&digest)));
        out.push((mission, digest));
    }
    cache.retain(|p, _| !p.starts_with(&dir) || seen.contains(p));
    out
}

/// Tabs of a mission quiet for `idle_secs`, without a checkpoint and off the pinned sites.
pub(crate) fn idle_tab_ids(state_json: &str, now: f64, idle_secs: f64, live: &HashMap<String, String>, keep: &[String]) -> Vec<String> {
    let Ok(st) = serde_json::from_str::<MissionState>(state_json) else {
        return Vec::new();
    };
    if now - st.last_updated < idle_secs {
        return Vec::new();
    }
    st.tabs
        .iter()
        .filter(|(_, rec)| rec.checkpoint.is_none())
        .filter(|(tab, _)| {
            live.get(*tab)
                .is_some_and(|url| !keep.iter().any(|k| url.starts_with(k.as_str())))
        })
        .map(|(tab, _)| tab.clone())
        .collect()
}

/// Closes idle tabs of a shared bench and returns how many. Always leaves one page open.
pub fn close_idle_tabs(paths: &Paths, bench_name: &str, idle_secs: f64, keep: &[String]) -> usize {
    let run = async {
        let Some(ws_url) = bench::browser_snapshot(paths, bench_name).ws_url else {
            return Ok(0);
        };
        let dir = paths.bench_state(bench_name).join("web-missions");
        let Some(_lock) = FileLock::try_exclusive(&dir.join("web.lock"))? else {
            return Ok(0);
        };
        let mut cdp = CdpClient::connect(&ws_url).await?;
        let targets = cdp.call("Target.getTargets", json!({}), None).await?;
        let mut live: HashMap<String, String> = targets
            .get("targetInfos")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
            .filter_map(|t| {
                Some((t.get("targetId")?.as_str()?.to_string(), t.get("url")?.as_str()?.to_string()))
            })
            .collect();
        let mut closed = 0;
        for entry in fs::read_dir(&dir)?.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let idle = idle_tab_ids(&text, unix_now(), idle_secs, &live, keep);
            if idle.is_empty() {
                continue;
            }
            let Ok(mut state) = serde_json::from_str::<MissionState>(&text) else { continue };
            for tab in idle {
                if live.len() <= 1 {
                    break;
                }
                if cdp.call("Target.closeTarget", json!({ "targetId": tab }), None).await.is_ok() {
                    live.remove(&tab);
                    state.tabs.remove(&tab);
                    closed += 1;
                }
            }
            atomic_write_private(&path, &serde_json::to_vec(&state)?)?;
        }
        cdp.close().await;
        Ok::<usize, anyhow::Error>(closed)
    };
    // The reaper is synchronous; give the CDP calls their own small runtime.
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| rt.block_on(run).ok())
                .unwrap_or(0)
        })
        .join()
        .unwrap_or(0)
    })
}

/// Locate a mission's live tab across benches for `agent-bench focus-mission`.
pub fn find_mission_tab(
    paths: &Paths,
    mission: &str,
    bench_opt: Option<&str>,
) -> Result<(String, String)> {
    let mission = normalize_name(mission)?;
    let candidates: Vec<String> = if let Some(b) = bench_opt {
        vec![normalize_name(b)?]
    } else {
        let mut names = Vec::new();
        if let Ok(rd) = fs::read_dir(&paths.runtime_dir) {
            for e in rd.flatten() {
                if e.path().join("control.sock").exists()
                    && let Some(n) = e.file_name().to_str()
                {
                    names.push(n.to_string());
                }
            }
        }
        names.sort();
        names
    };

    for b in candidates {
        let path = paths
            .bench_state(&b)
            .join("web-missions")
            .join(format!("{mission}.json"));
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(st) = serde_json::from_str::<MissionState>(&text) else {
            continue;
        };
        if let Some(tab) = st.tabs.keys().next() {
            return Ok((b, tab.clone()));
        }
    }
    bail!("Missão '{mission}' não tem aba ativa em nenhuma bancada aberta.")
}

pub async fn bring_tab_to_front(paths: &Paths, bench_name: &str, tab_id: &str) -> Result<()> {
    let snap = bench::browser_snapshot(paths, bench_name);
    let ws_url = snap
        .ws_url
        .ok_or_else(|| anyhow!("Navegador da bancada {bench_name} não está conectado"))?;
    let mut cdp = CdpClient::connect(&ws_url).await?;
    if let Ok(win) = cdp
        .call("Browser.getWindowForTarget", json!({ "targetId": tab_id }), None)
        .await
        && let Some(wid) = win.get("windowId").and_then(|v| v.as_i64())
    {
        let state = win
            .pointer("/bounds/windowState")
            .and_then(|v| v.as_str())
            .unwrap_or("normal");
        if state != "normal" {
            let _ = cdp
                .call(
                    "Browser.setWindowBounds",
                    json!({ "windowId": wid, "bounds": { "windowState": "normal" } }),
                    None,
                )
                .await;
        }
    }
    let sid = cdp.attach(tab_id).await?;
    let _ = cdp.call("Page.bringToFront", json!({}), Some(&sid)).await;
    cdp.close().await;
    Ok(())
}

const ACTIVE_STAGE_WINDOW_SECS: f64 = 180.0;
const MAX_STAGE_SLOTS: usize = 4;
const TILE_GAP_PX: i32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TileRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StageSlot {
    mission: String,
    tab: String,
    window_id: i64,
    rect: TileRect,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StageLayoutCache {
    geometry: String,
    browser: String,
    slots: Vec<StageSlot>,
}

/// Compute non-overlapping tile rectangles for `count` active mission windows
/// inside a bench viewport `(view_w, view_h)`.
/// - 1 window: full viewport (100%)
/// - 2 windows: 50/50 side-by-side (or stacked on portrait monitors)
/// - 3 windows: 3 side-by-side columns on ultrawides (>=2200px), or 2 top + 1 full-width bottom
/// - 4+ windows: clean 2x2 grid (capped at 4 visible stage slots)
pub fn compute_tile_rects(view_w: u32, view_h: u32, count: usize) -> Vec<TileRect> {
    let w = view_w.max(320) as i32;
    let h = view_h.max(240) as i32;
    let gap = TILE_GAP_PX;
    match count {
        0 => Vec::new(),
        1 => vec![TileRect {
            left: 0,
            top: 0,
            width: w,
            height: h,
        }],
        2 => {
            if w >= h {
                let w0 = (w - gap) / 2;
                let w1 = w - gap - w0;
                vec![
                    TileRect { left: 0, top: 0, width: w0, height: h },
                    TileRect { left: w0 + gap, top: 0, width: w1, height: h },
                ]
            } else {
                let h0 = (h - gap) / 2;
                let h1 = h - gap - h0;
                vec![
                    TileRect { left: 0, top: 0, width: w, height: h0 },
                    TileRect { left: 0, top: h0 + gap, width: w, height: h1 },
                ]
            }
        }
        3 => {
            if w >= 2200 {
                let w0 = (w - 2 * gap) / 3;
                let w1 = w0;
                let w2 = w - 2 * gap - w0 - w1;
                vec![
                    TileRect { left: 0, top: 0, width: w0, height: h },
                    TileRect { left: w0 + gap, top: 0, width: w1, height: h },
                    TileRect { left: w0 + w1 + 2 * gap, top: 0, width: w2, height: h },
                ]
            } else {
                let w0 = (w - gap) / 2;
                let w1 = w - gap - w0;
                let h0 = (h - gap) / 2;
                let h1 = h - gap - h0;
                vec![
                    TileRect { left: 0, top: 0, width: w0, height: h0 },
                    TileRect { left: w0 + gap, top: 0, width: w1, height: h0 },
                    TileRect { left: 0, top: h0 + gap, width: w, height: h1 },
                ]
            }
        }
        _ => {
            let w0 = (w - gap) / 2;
            let w1 = w - gap - w0;
            let h0 = (h - gap) / 2;
            let h1 = h - gap - h0;
            vec![
                TileRect { left: 0, top: 0, width: w0, height: h0 },
                TileRect { left: w0 + gap, top: 0, width: w1, height: h0 },
                TileRect { left: 0, top: h0 + gap, width: w0, height: h1 },
                TileRect { left: w0 + gap, top: h0 + gap, width: w1, height: h1 },
            ]
        }
    }
}

fn stage_cache_path(paths: &Paths, bench_name: &str) -> std::path::PathBuf {
    paths.bench_runtime(bench_name).join("stage-layout.json")
}

fn load_stage_cache(paths: &Paths, bench_name: &str) -> Option<StageLayoutCache> {
    let text = fs::read_to_string(stage_cache_path(paths, bench_name)).ok()?;
    serde_json::from_str(&text).ok()
}

fn stage_slot_count(paths: &Paths, bench_name: &str) -> usize {
    load_stage_cache(paths, bench_name)
        .map(|c| c.slots.len())
        .unwrap_or(0)
}

/// Collect recently active missions (`<= ACTIVE_STAGE_WINDOW_SECS` old, always including `current_mission`)
/// using file mtime pre-filtering so historical mission files cost zero JSON parses.
fn collect_active_stage_candidates(
    paths: &Paths,
    bench_name: &str,
    current_browser: &str,
    current_mission: Option<&str>,
    preferred_tab: Option<&str>,
) -> Vec<(String, String, f64)> {
    let dir = paths.bench_state(bench_name).join("web-missions");
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let now = unix_now();
    let sys_now = std::time::SystemTime::now();
    let mut found: Vec<(String, String, f64)> = Vec::new();

    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(m_name) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let is_current = current_mission == Some(m_name);
        if !is_current {
            // Fast mtime filter: skip inactive historical missions without opening the file!
            let recent_mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mt| sys_now.duration_since(mt).ok())
                .is_some_and(|age| age.as_secs_f64() <= ACTIVE_STAGE_WINDOW_SECS + 5.0);
            if !recent_mtime {
                continue;
            }
        }
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(st) = serde_json::from_str::<MissionState>(&text) else {
            continue;
        };
        if !current_browser.is_empty() && !st.browser.is_empty() && st.browser != current_browser {
            continue;
        }
        if st.tabs.is_empty() {
            continue;
        }
        if !is_current && now - st.last_updated > ACTIVE_STAGE_WINDOW_SECS {
            continue;
        }
        let tab = if is_current
            && let Some(pt) = preferred_tab
            && st.tabs.contains_key(pt)
        {
            pt.to_string()
        } else if let Some(t) = st.tabs.keys().next_back() {
            t.clone()
        } else {
            continue;
        };
        found.push((m_name.to_string(), tab, st.last_updated));
    }

    // Cap to MAX_STAGE_SLOTS keeping current_mission + most recently active others.
    if found.len() > MAX_STAGE_SLOTS {
        found.sort_by(|a, b| {
            let a_cur = current_mission == Some(a.0.as_str());
            let b_cur = current_mission == Some(b.0.as_str());
            b_cur
                .cmp(&a_cur)
                .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
        });
        found.truncate(MAX_STAGE_SLOTS);
    }

    // Stable alphabetical slot ordering so windows NEVER jump left<->right on alternate clicks!
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// Arrange active mission Chromium windows side-by-side inside the bench viewport using CDP
/// `Browser.setWindowBounds`, and minimize inactive background windows so they never cover active work.
/// Fast-path returns in <0.2ms with zero CDP calls when active missions, tabs, and geometry are unchanged.
async fn sync_stage_layout(
    paths: &Paths,
    bench_name: &str,
    current_browser: &str,
    cdp: &mut CdpClient,
    current_mission: Option<&str>,
    preferred_tab: Option<&str>,
    force: bool,
) -> Result<bool> {
    let (view_w, view_h) = bench::current_geometry(paths, bench_name);
    let scale = bench::current_browser_scale(paths, bench_name);
    let dip_w = ((view_w as f64) / scale).floor().max(320.0) as u32;
    let dip_h = ((view_h as f64) / scale).floor().max(240.0) as u32;
    let geom_str = format!("{view_w}x{view_h}@{scale:.2}");

    let candidates = collect_active_stage_candidates(
        paths,
        bench_name,
        current_browser,
        current_mission,
        preferred_tab,
    );

    if !force
        && let Some(cache) = load_stage_cache(paths, bench_name)
        && cache.geometry == geom_str
        && cache.browser == current_browser
        && !candidates.is_empty()
        && cache.slots.len() == candidates.len()
        && cache
            .slots
            .iter()
            .zip(candidates.iter())
            .all(|(s, (m, t, _))| s.mission == *m && s.tab == *t)
    {
        return Ok(false);
    }

    bench::sync_openbox_no_maximize(paths, bench_name);

    let targets_raw = cdp
        .call("Target.getTargets", json!({}), None)
        .await?
        .get("targetInfos")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let live_page_ids: HashSet<String> = targets_raw
        .iter()
        .filter(|info| info.get("type").and_then(|v| v.as_str()) == Some("page"))
        .filter_map(|info| info.get("targetId").and_then(|v| v.as_str()).map(str::to_string))
        .collect();

    if live_page_ids.is_empty() {
        return Ok(false);
    }

    // Filter candidates to live pages; if none active in the last 3 min (e.g. manual `tile` on an idle bench),
    // pick the most recently updated live mission tab, or fall back to the first live page (e.g. standby.html).
    let mut active_pairs: Vec<(String, String)> = candidates
        .into_iter()
        .filter(|(_, t, _)| live_page_ids.contains(t))
        .map(|(m, t, _)| (m, t))
        .collect();

    if active_pairs.is_empty() {
        let mut fallback_mission: Option<(f64, String, String)> = None;
        if let Ok(rd) = fs::read_dir(paths.bench_state(bench_name).join("web-missions")) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Some(m_name) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Ok(text) = fs::read_to_string(&p)
                    && let Ok(st) = serde_json::from_str::<MissionState>(&text)
                    && (current_browser.is_empty() || st.browser.is_empty() || st.browser == current_browser)
                    && let Some(live_tid) = st.tabs.keys().rev().find(|t| live_page_ids.contains(*t))
                    && fallback_mission.as_ref().is_none_or(|(ts, _, _)| st.last_updated > *ts)
                {
                    fallback_mission = Some((st.last_updated, m_name.to_string(), live_tid.clone()));
                }
            }
        }
        if let Some((_, m, t)) = fallback_mission {
            active_pairs.push((m, t));
        } else if let Some(first_tid) = targets_raw
            .iter()
            .filter(|info| info.get("type").and_then(|v| v.as_str()) == Some("page"))
            .filter_map(|info| info.get("targetId").and_then(|v| v.as_str()))
            .next()
        {
            active_pairs.push(("_standby".to_string(), first_tid.to_string()));
        }
    }

    // Resolve unique Chromium windowIds for stage targets.
    let mut stage_entries: Vec<(String, String, i64, String)> = Vec::new();
    let mut stage_window_ids: HashSet<i64> = HashSet::new();
    for (mission, tid) in active_pairs {
        if let Ok(win) = cdp
            .call("Browser.getWindowForTarget", json!({ "targetId": tid }), None)
            .await
            && let Some(wid) = win.get("windowId").and_then(|v| v.as_i64())
            && stage_window_ids.insert(wid)
        {
            let wstate = win
                .pointer("/bounds/windowState")
                .and_then(|v| v.as_str())
                .unwrap_or("normal")
                .to_string();
            stage_entries.push((mission, tid, wid, wstate));
        }
    }

    if stage_entries.is_empty() {
        return Ok(false);
    }

    let rects = compute_tile_rects(dip_w, dip_h, stage_entries.len());
    let mut slots = Vec::with_capacity(stage_entries.len());

    // First pass: restore any maximized/minimized stage windows to `normal` so Openbox completes
    // its X11 Unmaximize/Restore before we apply exact tile bounds!
    let mut restored_any = false;
    for (_, _, wid, wstate) in &stage_entries {
        if wstate != "normal" {
            let _ = cdp
                .call(
                    "Browser.setWindowBounds",
                    json!({ "windowId": wid, "bounds": { "windowState": "normal" } }),
                    None,
                )
                .await;
            restored_any = true;
        }
    }
    if restored_any {
        tokio::time::sleep(Duration::from_millis(90)).await;
    }

    for ((mission, tid, wid, _), rect) in stage_entries.into_iter().zip(rects.into_iter()) {
        let _ = cdp
            .call(
                "Browser.setWindowBounds",
                json!({
                    "windowId": wid,
                    "bounds": {
                        "left": rect.left,
                        "top": rect.top,
                        "width": rect.width,
                        "height": rect.height
                    }
                }),
                None,
            )
            .await;
        slots.push(StageSlot {
            mission,
            tab: tid,
            window_id: wid,
            rect,
        });
    }

    // Minimize non-stage background windows so inactive/stale tabs never cover or fight active tiled missions.
    let mut minimized_wids: HashSet<i64> = HashSet::new();
    for tid in &live_page_ids {
        if let Ok(win) = cdp
            .call("Browser.getWindowForTarget", json!({ "targetId": tid }), None)
            .await
            && let Some(wid) = win.get("windowId").and_then(|v| v.as_i64())
            && !stage_window_ids.contains(&wid)
            && minimized_wids.insert(wid)
        {
            let wstate = win
                .pointer("/bounds/windowState")
                .and_then(|v| v.as_str())
                .unwrap_or("normal");
            if wstate != "minimized" {
                let _ = cdp
                    .call(
                        "Browser.setWindowBounds",
                        json!({ "windowId": wid, "bounds": { "windowState": "minimized" } }),
                        None,
                    )
                    .await;
            }
        }
    }

    let cache = StageLayoutCache {
        geometry: geom_str,
        browser: current_browser.to_string(),
        slots,
    };
    if let Ok(bytes) = serde_json::to_vec(&cache) {
        let _ = atomic_write_private(&stage_cache_path(paths, bench_name), &bytes);
    }
    Ok(true)
}

/// Public entrypoint for `agent-bench tile <bench>` and post-resize layout sync from `views`.
pub async fn tile_bench(paths: &Paths, bench_name: &str, force: bool) -> Result<Value> {
    let bench_name = normalize_name(bench_name)?;
    let snap = bench::browser_snapshot(paths, &bench_name);
    let Some(ws_url) = snap.ws_url else {
        return Ok(json!({ "bench": bench_name, "tiled": false, "reason": "no_browser" }));
    };
    let mut cdp = CdpClient::connect(&ws_url).await?;
    let changed = sync_stage_layout(paths, &bench_name, &ws_url, &mut cdp, None, None, force).await?;
    cdp.close().await;
    let cache = load_stage_cache(paths, &bench_name).unwrap_or_default();
    Ok(json!({
        "bench": bench_name,
        "geometry": cache.geometry,
        "tiled": true,
        "changed": changed,
        "slots": cache.slots,
    }))
}

/// Main entrypoint for `agent-bench-web` CLI and `bench_web` MCP tool.
pub async fn run(paths: &Paths, mut args: Value) -> Result<Value> {
    let raw_action = args
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("action_invalid"))?
        .to_string();
    let raw_bench = args
        .get("bench")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("bench_invalid"))?
        .to_string();
    let raw_mission = args
        .get("mission")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("mission_invalid"))?
        .to_string();

    let bench_name = normalize_name(&raw_bench)?;
    let mission_name = normalize_name(&raw_mission)?;
    args["bench"] = json!(bench_name);
    args["mission"] = json!(mission_name);

    // Bench hosted by another machine (`[remote_benches]`): the remote engine does the work.
    if let Some(host) = crate::remote::remote_host(&paths.load_config(), &bench_name) {
        return crate::remote::web(paths, &bench_name, &host, args).await;
    }

    // Auto-revive stopped bench or browser cleanly.
    let mut notes = serde_json::Map::new();
    if raw_bench != bench_name || raw_mission != mission_name {
        notes.insert(
            "normalized".into(),
            json!({ "bench": bench_name, "mission": mission_name }),
        );
    }

    let mut snap = bench::browser_snapshot(paths, &bench_name);
    if !paths.bench_runtime(&bench_name).join("control.sock").exists() || snap.status != "conectado" {
        let _ = bench::ensure(paths, &bench_name, None, true, None)?;
        snap = bench::browser_snapshot(paths, &bench_name);
        notes.insert("started".into(), json!("bench_or_browser"));
    }
    if snap.status != "conectado" {
        bail!(
            "browser_location_invalid: navegador da bancada {} não está conectado ({})",
            bench_name,
            snap.status
        );
    }
    let ws_url = snap
        .ws_url
        .clone()
        .ok_or_else(|| anyhow!("endpoint_invalid: sem webSocketDebuggerUrl"))?;

    let _ctrl_lock = acquire_control(paths, &bench_name)?;
    let _ = crate::control::claim_owner(paths, &bench_name, None);

    let missions_dir = paths.bench_state(&bench_name).join("web-missions");
    ensure_private_dir(&missions_dir)?;
    let _web_lock = FileLock::exclusive(&missions_dir.join("web.lock"))?;
    let state_path = missions_dir.join(format!("{mission_name}.json"));

    let mut state: MissionState = fs::read_to_string(&state_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    // Resilient browser restart handling: NEVER silently wipe pending checkpoints!
    let mut browser_restarted = false;
    let mut lost_tabs: Vec<String> = Vec::new();
    if !state.browser.is_empty() && state.browser != ws_url {
        let now = unix_now();
        for (tab, rec) in &state.tabs {
            if let Some(cp) = &rec.checkpoint
                && now - cp.at <= PENDING_TTL_SECS
            {
                state.preserved_checkpoints.push(PendingCheckpoint {
                    mission: mission_name.clone(),
                    tab: tab.clone(),
                    reason: cp.reason.clone(),
                    next_step: cp.next_step.clone(),
                    at: cp.at,
                });
            }
        }
        lost_tabs = state.tabs.values().filter_map(|r| r.url.clone()).collect();
        state.tabs.clear();
        state.browser = ws_url.clone();
        browser_restarted = true;
    } else if state.browser.is_empty() {
        state.browser = ws_url.clone();
    }

    let mut cdp = CdpClient::connect(&ws_url).await?;
    let tab_arg = args.get("tab").and_then(|v| v.as_str()).map(str::to_string);
    audit_event(paths, &bench_name, &mission_name, &raw_action, "requested", tab_arg.as_deref(), None);

    // Pre-sync stage layout for interactive actions on existing tabs (fast-path <0.2ms, 0 CDP calls when unchanged).
    if matches!(
        raw_action.as_str(),
        "navigate" | "click" | "fill" | "fill-secret" | "scroll" | "screenshot" | "observe" | "key"
    ) {
        let _ = sync_stage_layout(
            paths,
            &bench_name,
            &ws_url,
            &mut cdp,
            Some(&mission_name),
            tab_arg.as_deref(),
            false,
        )
        .await;
    }

    let op_res = if raw_action == "batch" {
        execute_batch(paths, &mut cdp, &mut state, &bench_name, &mission_name, &args).await
    } else {
        execute_single(paths, &mut cdp, &mut state, &bench_name, &mission_name, &args, None).await
    };

    if let Ok(val) = &op_res
        && let Some(url) = args.get("url").and_then(|v| v.as_str())
        && let Some(rec) = val.get("tab").and_then(|v| v.as_str()).and_then(|t| state.tabs.get_mut(t))
    {
        rec.url = Some(url.to_string());
    }
    state.last_action = Some(raw_action.clone());
    state.last_updated = unix_now();
    let _ = atomic_write_private(&state_path, &serde_json::to_vec(&state)?);
    if matches!(raw_action.as_str(), "open" | "close" | "finish" | "batch") {
        let active_tab = op_res
            .as_ref()
            .ok()
            .and_then(|v| v.get("tab").and_then(|t| t.as_str()));
        let force_retile = matches!(raw_action.as_str(), "open" | "close" | "finish");
        let _ = sync_stage_layout(
            paths,
            &bench_name,
            &ws_url,
            &mut cdp,
            Some(&mission_name),
            active_tab.or(tab_arg.as_deref()),
            force_retile,
        )
        .await;
    }
    if matches!(
        raw_action.as_str(),
        "open" | "navigate" | "close" | "finish" | "batch"
    ) {
        let _ = crate::control::views_rpc(paths, "sync", &bench_name);
    }
    cdp.close().await;

    match op_res {
        Ok(mut val) => {
            audit_event(
                paths,
                &bench_name,
                &mission_name,
                &raw_action,
                "returned",
                val.get("tab").and_then(|v| v.as_str()).or(tab_arg.as_deref()),
                None,
            );
            if browser_restarted {
                notes.insert("browser_restarted".into(), json!(true));
                if !lost_tabs.is_empty() {
                    notes.insert("lost_tabs".into(), json!(lost_tabs));
                }
                if !state.preserved_checkpoints.is_empty() {
                    notes.insert(
                        "preserved_checkpoints".into(),
                        serde_json::to_value(&state.preserved_checkpoints)?,
                    );
                }
            }
            if let Some(obj) = val.as_object_mut() {
                for (k, v) in notes {
                    obj.insert(k, v);
                }
            }
            Ok(val)
        }
        Err(err) => {
            let code = err.to_string();
            let err_code = code.split(':').next().unwrap_or("error");
            audit_event(
                paths,
                &bench_name,
                &mission_name,
                &raw_action,
                "error_reconcile",
                tab_arg.as_deref(),
                Some(err_code),
            );
            if browser_restarted {
                bail!(
                    "{err}. O navegador da bancada reiniciou desde a sua última ação; abra de novo: {}",
                    if lost_tabs.is_empty() { "suas abas".to_string() } else { lost_tabs.join(" ") }
                );
            }
            Err(err)
        }
    }
}

#[derive(Default)]
struct BatchCache {
    tab: Option<String>,
    sid: Option<String>,
    tab_url: Option<String>,
}

/// Execute multiple web actions on ONE warm CDP WebSocket connection in a single turn!
/// Reuses the attached CDP target session across consecutive same-tab steps.
async fn execute_batch(
    paths: &Paths,
    cdp: &mut CdpClient,
    state: &mut MissionState,
    bench_name: &str,
    mission_name: &str,
    args: &Value,
) -> Result<Value> {
    let steps = args
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("batch_invalid: informe array 'steps'"))?;
    if steps.is_empty() || steps.len() > 20 {
        bail!("batch_invalid: steps deve ter entre 1 e 20 passos");
    }
    let mut results = Vec::with_capacity(steps.len());
    let mut current_tab = args.get("tab").and_then(|v| v.as_str()).map(str::to_string);
    let mut cache = BatchCache::default();

    for (idx, step) in steps.iter().enumerate() {
        let mut step_args = step.clone();
        if let Some(obj) = step_args.as_object_mut() {
            obj.insert("bench".into(), json!(bench_name));
            obj.insert("mission".into(), json!(mission_name));
            if !obj.contains_key("tab")
                && let Some(ref t) = current_tab
            {
                obj.insert("tab".into(), json!(t));
            }
        }
        match execute_single(
            paths,
            cdp,
            state,
            bench_name,
            mission_name,
            &step_args,
            Some(&mut cache),
        )
        .await
        {
            Ok(res) => {
                if let Some(t) = res.get("tab").and_then(|v| v.as_str()) {
                    current_tab = Some(t.to_string());
                }
                results.push(json!({ "step": idx, "ok": true, "result": res }));
            }
            Err(err) => {
                results.push(json!({ "step": idx, "ok": false, "error": err.to_string() }));
                return Ok(json!({
                    "batch_completed": false,
                    "failed_at": idx,
                    "tab": current_tab,
                    "results": results,
                }));
            }
        }
    }
    Ok(json!({
        "batch_completed": true,
        "steps_run": results.len(),
        "tab": current_tab,
        "results": results,
    }))
}

async fn execute_single(
    paths: &Paths,
    cdp: &mut CdpClient,
    state: &mut MissionState,
    bench_name: &str,
    mission_name: &str,
    args: &Value,
    mut batch_cache: Option<&mut BatchCache>,
) -> Result<Value> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("action_invalid"))?;

    let needs_target_scan = matches!(
        action,
        "tabs" | "hygiene" | "finish" | "open" | "close" | "popups" | "adopt" | "frames"
    );
    let requested_tab = args.get("tab").and_then(|v| v.as_str());
    let can_reuse_session = !needs_target_scan
        && batch_cache.as_ref().is_some_and(|c| {
            c.sid.is_some()
                && c.tab.is_some()
                && (requested_tab.is_none() || requested_tab == c.tab.as_deref())
        });

    let (tab, mut sid, tab_url, live_all) = if can_reuse_session {
        let c = batch_cache.as_ref().unwrap();
        (
            c.tab.clone().unwrap(),
            c.sid.clone().unwrap(),
            c.tab_url.clone(),
            HashMap::new(),
        )
    } else {
        if let Some(c) = batch_cache.as_deref_mut()
            && needs_target_scan
        {
            *c = BatchCache::default();
        }
        let targets_raw = cdp
            .call("Target.getTargets", json!({}), None)
            .await?
            .get("targetInfos")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut live_all: HashMap<String, Value> = HashMap::new();
        let mut live_pages: HashMap<String, Value> = HashMap::new();
        for info in targets_raw {
            if let Some(tid) = info.get("targetId").and_then(|v| v.as_str()) {
                if info.get("type").and_then(|v| v.as_str()) == Some("page") {
                    live_pages.insert(tid.to_string(), info.clone());
                }
                live_all.insert(tid.to_string(), info);
            }
        }

        match action {
            "tabs" => {
                let closed: Vec<String> = state
                    .tabs
                    .keys()
                    .filter(|t| !live_pages.contains_key(*t))
                    .cloned()
                    .collect();
                for t in &closed {
                    state.tabs.remove(t);
                }
                let tabs: Vec<Value> = state
                    .tabs
                    .iter()
                    .filter_map(|(t, rec)| {
                        let info = live_pages.get(t)?;
                        let mut row = json!({
                            "tab": t,
                            "url": info.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                            "title": info.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                        });
                        if let Some(op) = &rec.opened_by {
                            row["opened_by"] = json!(op);
                        }
                        Some(row)
                    })
                    .collect();
                return Ok(json!({ "tabs": tabs, "closed": closed }));
            }
            "hygiene" => {
                let own: Vec<String> = state
                    .tabs
                    .keys()
                    .filter(|t| live_pages.contains_key(*t))
                    .cloned()
                    .collect();
                let blank = live_pages
                    .values()
                    .filter(|v| {
                        v.get("url")
                            .and_then(|u| u.as_str())
                            .is_some_and(bench::is_idle_url)
                    })
                    .count();
                return Ok(json!({
                    "pages": live_pages.len(),
                    "blank": blank,
                    "own_tabs": own,
                    "mission_limit": MAX_MISSION_TABS,
                    "browser_limit": MAX_AGENT_TABS,
                }));
            }
            "finish" => {
                let keep: HashSet<String> = args
                    .get("keep_tabs")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let reason = args.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim();
                let next_step = args
                    .get("next_step")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if !keep.is_empty() && (reason.is_empty() || next_step.is_empty()) {
                    bail!("checkpoint_required: retained tabs require reason and next_step");
                }
                let mut closed = Vec::new();
                let mut remaining_live = live_pages.len();
                let existing: Vec<String> = state.tabs.keys().cloned().collect();
                for tab in existing {
                    if keep.contains(&tab) {
                        if let Some(rec) = state.tabs.get_mut(&tab) {
                            rec.checkpoint = Some(CheckpointData {
                                reason: reason.to_string(),
                                next_step: next_step.to_string(),
                                at: unix_now(),
                            });
                        }
                        continue;
                    }
                    if live_pages.contains_key(&tab) {
                        if remaining_live <= 1 {
                            // Keep Chromium alive & warm on dark standby page instead of killing browser or showing white about:blank!
                            return_tab_to_standby(paths, bench_name, cdp, &tab).await;
                        } else {
                            let _ = cdp
                                .call("Target.closeTarget", json!({ "targetId": tab }), None)
                                .await;
                            remaining_live = remaining_live.saturating_sub(1);
                        }
                    }
                    state.tabs.remove(&tab);
                    closed.push(tab);
                }
                // Also tidy up any leftover unowned raw `about:blank` tabs so benches never sit on bright white screens.
                let other_owned = other_mission_tabs(paths, bench_name, mission_name);
                let mut converted_one_standby = false;
                for (tid, info) in &live_pages {
                    if closed.contains(tid) || keep.contains(tid) || other_owned.contains(tid) {
                        continue;
                    }
                    let u = info.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    if u == "about:blank" {
                        if !converted_one_standby && remaining_live <= 1 {
                            return_tab_to_standby(paths, bench_name, cdp, tid).await;
                            converted_one_standby = true;
                        } else if remaining_live > 1 {
                            let _ = cdp
                                .call("Target.closeTarget", json!({ "targetId": tid }), None)
                                .await;
                            remaining_live = remaining_live.saturating_sub(1);
                        }
                    }
                }
                let mut kept_vec: Vec<String> = keep.into_iter().collect();
                kept_vec.sort();
                return Ok(json!({
                    "closed": closed,
                    "kept": kept_vec,
                    "complete": kept_vec.is_empty(),
                }));
            }
            "open" => {
                let url = require_url(args.get("url").and_then(|v| v.as_str()).unwrap_or(""))?;
                let own_live: Vec<String> = state
                    .tabs
                    .keys()
                    .filter(|t| live_pages.contains_key(*t))
                    .cloned()
                    .collect();
                if let Some(same) = own_live.iter().find(|t| {
                    live_pages
                        .get(*t)
                        .and_then(|info| info.get("url"))
                        .and_then(|v| v.as_str())
                        .is_some_and(|existing| same_page(&url, existing))
                }) {
                    return Ok(json!({
                        "tab": same,
                        "reused": true,
                        "effect": "unchanged",
                        "next": "observe",
                    }));
                }
                if own_live.len() >= MAX_MISSION_TABS {
                    bail!("mission_tab_quota: two owned tabs already live; navigate an existing tab or close one");
                }
                let other_owned = other_mission_tabs(paths, bench_name, mission_name);
                let unowned_idle: Vec<String> = live_pages
                    .iter()
                    .filter(|(tid, info)| {
                        !state.tabs.contains_key(*tid)
                            && !other_owned.contains(*tid)
                            && info
                                .get("url")
                                .and_then(|v| v.as_str())
                                .is_some_and(bench::is_idle_url)
                    })
                    .map(|(tid, _)| tid.clone())
                    .collect();

                if unowned_idle.is_empty() && live_pages.len() >= MAX_AGENT_TABS {
                    bail!(
                        "tab_quota: {} pages already live in this browser (limit {})",
                        live_pages.len(),
                        MAX_AGENT_TABS
                    );
                }

                // Reuse an unowned standby/about:blank window instead of spawning a duplicate window
                // and leaving an orphan blank window behind!
                let (tab, sid) = if let Some(idle_tid) = unowned_idle.first().cloned() {
                    for extra in unowned_idle.iter().skip(1) {
                        let _ = cdp
                            .call("Target.closeTarget", json!({ "targetId": extra }), None)
                            .await;
                    }
                    state.tabs.insert(idle_tid.clone(), TabRecord::default());
                    let sid = cdp.attach(&idle_tid).await?;
                    let nav = cdp
                        .call("Page.navigate", json!({ "url": url }), Some(&sid))
                        .await?;
                    if let Some(err) = nav.get("errorText").and_then(|v| v.as_str()) {
                        bail!("navigation_failed: {err}");
                    }
                    (idle_tid, sid)
                } else {
                    // Another mission already owns the existing window(s); open a dedicated window directly at `url`.
                    let created = cdp
                        .call(
                            "Target.createTarget",
                            json!({ "url": url, "newWindow": true }),
                            None,
                        )
                        .await?;
                    let tab = created
                        .get("targetId")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("cdp_error: Target.createTarget sem targetId"))?
                        .to_string();
                    state.tabs.insert(tab.clone(), TabRecord::default());
                    let sid = cdp.attach(&tab).await?;
                    (tab, sid)
                };
                wait_page_ready(cdp, &sid, Duration::from_millis(1200), Some(&url)).await;
                show_agent_cursor(paths, bench_name, cdp, &sid, mission_name, "abriu página", None, false).await;
                if let Some(c) = batch_cache {
                    c.tab = Some(tab.clone());
                    c.sid = Some(sid);
                    c.tab_url = Some(url);
                }
                return Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }));
            }
            _ => {}
        }

        // Resolve tab (auto-select if mission owns exactly 1 live tab).
        let tab = resolve_mission_tab(state, &live_pages, requested_tab)?;

        if action == "close" {
            if live_pages.len() <= 1 {
                return_tab_to_standby(paths, bench_name, cdp, &tab).await;
            } else {
                let _ = cdp
                    .call("Target.closeTarget", json!({ "targetId": tab }), None)
                    .await;
            }
            state.tabs.remove(&tab);
            return Ok(json!({ "tab": tab, "closed": true }));
        }

        if action == "popups" || action == "adopt" {
            return operate_popups(state, &live_pages, &tab, action, args);
        }

        let sid = cdp.attach(&tab).await?;
        let tab_url = live_pages
            .get(&tab)
            .and_then(|info| info.get("url"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if let Some(c) = batch_cache.as_deref_mut() {
            c.tab = Some(tab.clone());
            c.sid = Some(sid.clone());
            c.tab_url = tab_url.clone();
        }
        (tab, sid, tab_url, live_all)
    };

    if action == "whatsapp-state" {
        let expr = r#"(() => {
            if (location.origin !== 'https://web.whatsapp.com') return 'wrong_origin';
            const controls = [...document.querySelectorAll('button, [role="button"], a')]
                .map(n => (n.innerText || n.getAttribute('aria-label') || '').trim());
            if (controls.some(t => /^(use here|usar aqui)$/i.test(t))) return 'busy';
            if (document.querySelector('#pane-side')) return 'paired';
            if (controls.some(t => /^(link|log in) with phone number|^(conectar|entrar|vincular) com (o )?número/i.test(t))
                || document.querySelector('canvas[aria-label*="QR"], [data-ref] canvas')) return 'pairing_required';
            return 'loading';
        })()"#;
        let eval = cdp
            .call("Runtime.evaluate", json!({ "expression": expr, "returnByValue": true }), Some(&sid))
            .await?;
        let st = eval
            .pointer("/result/value")
            .and_then(|v| v.as_str())
            .unwrap_or("loading");
        return Ok(json!({ "tab": tab, "state": st }));
    }

    if action == "navigate" {
        let url = require_url(args.get("url").and_then(|v| v.as_str()).unwrap_or(""))?;
        if let Some(rec) = state.tabs.get_mut(&tab) {
            rec.refs.clear();
            rec.marks.clear();
            rec.used_backends.clear();
        }
        let nav = cdp
            .call("Page.navigate", json!({ "url": url }), Some(&sid))
            .await?;
        if let Some(err) = nav.get("errorText").and_then(|v| v.as_str()) {
            bail!("navigation_failed: {err}");
        }
        wait_page_ready(cdp, &sid, Duration::from_millis(1200), Some(&url)).await;
        show_agent_cursor(paths, bench_name, cdp, &sid, mission_name, "navegou", None, false).await;
        if let Some(c) = batch_cache {
            c.tab_url = Some(url);
        }
        return Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }));
    }

    if action == "wait" {
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(5000)
            .clamp(100, 30_000);
        let query = args.get("query").and_then(|v| v.as_str()).map(str::to_lowercase);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        let mut matched = false;
        let mut poll_ms: u64 = 25;
        while tokio::time::Instant::now() < deadline {
            if let Some(ref q) = query {
                let eval = cdp
                    .call(
                        "Runtime.evaluate",
                        json!({
                            "expression": "document.body ? document.body.innerText.toLowerCase() : ''",
                            "returnByValue": true
                        }),
                        Some(&sid),
                    )
                    .await?;
                if eval
                    .pointer("/result/value")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| t.contains(q.as_str()))
                {
                    matched = true;
                    break;
                }
            } else {
                let ready = cdp
                    .call(
                        "Runtime.evaluate",
                        json!({ "expression": "document.readyState", "returnByValue": true }),
                        Some(&sid),
                    )
                    .await?;
                if ready.pointer("/result/value").and_then(|v| v.as_str()) == Some("complete") {
                    matched = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(poll_ms)).await;
            poll_ms = (poll_ms * 2).min(100);
        }
        return Ok(json!({ "tab": tab, "matched": matched, "waited": true }));
    }

    // Handle frame selection — including OOPIFs (out-of-process cross-origin iframes)!
    let mut selected_frame_id: Option<String> = None;
    if action == "frames" {
        return discover_frames(cdp, &sid, &live_all, state, &tab).await;
    }
    if let Some(fref) = args.get("frame").and_then(|v| v.as_str()) {
        let info = state
            .tabs
            .get(&tab)
            .and_then(|r| r.frame_refs.get(fref))
            .cloned()
            .ok_or_else(|| anyhow!("frame_not_discovered: rode frames antes de usar --frame"))?;
        if info.availability != "available" {
            bail!("frame_unavailable: frame não disponível");
        }
        if info.kind == "oopif"
            && let Some(oopif_tid) = &info.oopif_target_id
        {
            // Attach directly to the OOPIF target session!
            sid = cdp.attach(oopif_tid).await?;
        } else {
            selected_frame_id = Some(info.frame_id.clone());
        }
    }

    match action {
        "observe" => {
            observe_page(paths, bench_name, cdp, &sid, state, &tab, selected_frame_id.as_deref(), args).await
        }
        "read" => read_stored_snapshot(state, &tab, args),
        "screenshot" => take_screenshot(paths, bench_name, mission_name, cdp, &sid, state, &tab, args).await,
        "click" => {
            smart_click(
                paths,
                bench_name,
                mission_name,
                cdp,
                &sid,
                state,
                &tab,
                tab_url.as_deref(),
                args,
            )
            .await
        }
        "fill" => smart_fill(paths, bench_name, mission_name, cdp, &sid, state, &tab, args).await,
        "fill-secret" => smart_fill_secret(paths, bench_name, mission_name, cdp, &sid, state, &tab, args).await,
        "upload" => upload_files(cdp, &sid, state, &tab, args).await,
        "key" => {
            let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("");
            show_agent_cursor(paths, bench_name, cdp, &sid, mission_name, &format!("tecla {key}"), None, false).await;
            send_key(cdp, &sid, key).await?;
            if key == "Enter" {
                record_send_marker(paths, bench_name, cdp, &sid, tab_url.as_deref()).await;
            }
            Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }))
        }
        "scroll" => {
            let metrics = cdp.call("Page.getLayoutMetrics", json!({}), Some(&sid)).await?;
            let w = metrics
                .pointer("/cssVisualViewport/clientWidth")
                .and_then(|v| v.as_f64())
                .unwrap_or(1200.0);
            let h = metrics
                .pointer("/cssVisualViewport/clientHeight")
                .and_then(|v| v.as_f64())
                .unwrap_or(800.0);
            let x = args.get("x").and_then(|v| v.as_f64()).unwrap_or(w / 2.0);
            let y = args.get("y").and_then(|v| v.as_f64()).unwrap_or(h / 2.0);
            let dx = args.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let dy = args.get("dy").and_then(|v| v.as_f64()).unwrap_or(600.0);
            show_agent_cursor(paths, bench_name, cdp, &sid, mission_name, "rolando", Some((x, y)), false).await;
            cdp.call(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy }),
                Some(&sid),
            )
            .await?;
            Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }))
        }
        other => bail!("action_invalid: {other}"),
    }
}

fn other_mission_tabs(paths: &Paths, bench_name: &str, current_mission: &str) -> HashSet<String> {
    let mut owned = HashSet::new();
    let dir = paths.bench_state(bench_name).join("web-missions");
    let Ok(rd) = fs::read_dir(&dir) else {
        return owned;
    };
    let current_file = format!("{current_mission}.json");
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if p.file_name().and_then(|n| n.to_str()) == Some(current_file.as_str()) {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&p)
            && let Ok(st) = serde_json::from_str::<MissionState>(&text)
        {
            for tid in st.tabs.keys() {
                owned.insert(tid.clone());
            }
        }
    }
    owned
}

async fn return_tab_to_standby(
    paths: &Paths,
    bench_name: &str,
    cdp: &mut CdpClient,
    tab: &str,
) {
    let standby_url = bench::ensure_standby_page(paths, bench_name)
        .unwrap_or_else(|_| "about:blank".into());
    if let Ok(sid) = cdp.attach(tab).await {
        let _ = cdp
            .call("Page.navigate", json!({ "url": standby_url }), Some(&sid))
            .await;
    }
}

async fn wait_page_ready(
    cdp: &mut CdpClient,
    sid: &str,
    max_wait: Duration,
    expected_url: Option<&str>,
) {
    let deadline = tokio::time::Instant::now() + max_wait;
    let wait_non_idle = expected_url.is_some_and(|u| !bench::is_idle_url(u));
    let expr = if wait_non_idle {
        "(document.readyState === 'interactive' || document.readyState === 'complete') && location.href !== 'about:blank' && !location.href.endsWith('/standby.html')"
    } else {
        "document.readyState === 'interactive' || document.readyState === 'complete'"
    };
    let mut poll_ms: u64 = 20;
    while tokio::time::Instant::now() < deadline {
        if let Ok(res) = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": expr, "returnByValue": true }),
                Some(sid),
            )
            .await
            && res.pointer("/result/value").and_then(|v| v.as_bool()) == Some(true)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(poll_ms)).await;
        poll_ms = (poll_ms * 2).min(80);
    }
}

fn resolve_mission_tab(
    state: &MissionState,
    live_pages: &HashMap<String, Value>,
    requested: Option<&str>,
) -> Result<String> {
    if let Some(tab) = requested {
        if !state.tabs.contains_key(tab) {
            bail!("tab_not_owned: use open ou tabs para esta missão");
        }
        if !live_pages.contains_key(tab) {
            bail!("tab_closed: aba fechou; reconcilie com tabs ou abra novamente");
        }
        return Ok(tab.to_string());
    }
    let own_live: Vec<String> = state
        .tabs
        .keys()
        .filter(|t| live_pages.contains_key(*t))
        .cloned()
        .collect();
    if own_live.len() == 1 {
        return Ok(own_live[0].clone());
    }
    bail!("tab_required: informe --tab (missão tem {} abas vivas)", own_live.len())
}

async fn discover_frames(
    cdp: &mut CdpClient,
    sid: &str,
    live_all: &HashMap<String, Value>,
    state: &mut MissionState,
    tab: &str,
) -> Result<Value> {
    // Enable auto-attach briefly so Chromium surfaces OOPIF iframe targets in Target.getTargets!
    let _ = cdp
        .call(
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true }),
            Some(sid),
        )
        .await;
    let tree = cdp
        .call("Page.getFrameTree", json!({}), Some(sid))
        .await?
        .get("frameTree")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let mut oopif_by_id: HashMap<String, String> = HashMap::new();
    for (tid, info) in live_all {
        if info.get("type").and_then(|v| v.as_str()) == Some("iframe") {
            oopif_by_id.insert(tid.clone(), tid.clone());
        }
    }
    // Re-query targets after setAutoAttach to catch newly exposed OOPIFs.
    if let Ok(t2) = cdp.call("Target.getTargets", json!({}), None).await
        && let Some(arr) = t2.get("targetInfos").and_then(|v| v.as_array())
    {
        for info in arr {
            if info.get("type").and_then(|v| v.as_str()) == Some("iframe")
                && let Some(tid) = info.get("targetId").and_then(|v| v.as_str())
            {
                oopif_by_id.insert(tid.to_string(), tid.to_string());
            }
        }
    }

    let token = format!("{:016x}", rand::random::<u64>());
    let mut refs = HashMap::new();
    let mut out_frames = Vec::new();
    let root_id = tree
        .pointer("/frame/id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut stack = vec![(tree, 0usize)];
    let mut idx = 0usize;
    while let Some((node, depth)) = stack.pop() {
        let fid = node
            .pointer("/frame/id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let url = node
            .pointer("/frame/url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = node
            .pointer("/frame/name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if fid != root_id && !fid.is_empty() {
            idx += 1;
            let fref = format!("{token}:{idx}");
            let (kind, oopif_tid) = if let Some(tid) = oopif_by_id.get(&fid) {
                ("oopif".to_string(), Some(tid.clone()))
            } else {
                ("local".to_string(), None)
            };
            refs.insert(
                fref.clone(),
                FrameRefInfo {
                    frame_id: fid.clone(),
                    availability: "available".into(),
                    kind: kind.clone(),
                    oopif_target_id: oopif_tid,
                    url: url.clone(),
                },
            );
            out_frames.push(json!({
                "frame": fref,
                "frame_id": fid,
                "url": url,
                "name": name,
                "depth": depth,
                "kind": kind,
                "availability": "available",
            }));
        }
        if let Some(children) = node.get("childFrames").and_then(|v| v.as_array()) {
            for ch in children.iter().rev() {
                stack.push((ch.clone(), depth + 1));
            }
        }
    }

    if let Some(rec) = state.tabs.get_mut(tab) {
        rec.frame_refs = refs;
    }
    Ok(json!({
        "tab": tab,
        "frames": out_frames,
        "coverage": "local frames and OOPIF targets supported via CDP flatten attach",
    }))
}

async fn observe_page(
    paths: &Paths,
    bench_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    state: &mut MissionState,
    tab: &str,
    frame_id: Option<&str>,
    args: &Value,
) -> Result<Value> {
    // Auto-wait up to 1.5s if AX tree is empty (fixes open/navigate -> observe race!).
    let ax_params = match frame_id {
        Some(fid) => json!({ "frameId": fid }),
        None => json!({}),
    };
    let mut nodes = Vec::new();
    for attempt in 0..5 {
        let ax = cdp
            .call("Accessibility.getFullAXTree", ax_params.clone(), Some(sid))
            .await?;
        nodes = ax
            .get("nodes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if nodes.len() > 1 || attempt == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if nodes.is_empty() {
        bail!("observation_empty: árvore de acessibilidade vazia");
    }
    if nodes.len() > MAX_SNAPSHOT_NODES {
        bail!("observation_too_large: excede limite de {MAX_SNAPSHOT_NODES} nós");
    }

    let tree = cdp
        .call("Page.getFrameTree", json!({}), Some(sid))
        .await?
        .get("frameTree")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let url = tree
        .pointer("/frame/url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let cur_frame_id = frame_id
        .map(str::to_string)
        .unwrap_or_else(|| {
            tree.pointer("/frame/id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        });

    let token = format!("{:016x}", rand::random::<u64>());
    let mut items = Vec::new();
    let mut refs = HashMap::new();

    for n in &nodes {
        if n.get("ignored").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        let role = n
            .pointer("/role/value")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if role == "InlineTextBox" || role == "none" {
            continue;
        }
        let name = n
            .pointer("/name/value")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let backend = n.get("backendDOMNodeId").and_then(|v| v.as_i64());
        let is_std_action = ACTION_ROLES.contains(&role);
        let is_region = REGION_ROLES.contains(&role);

        // Extract properties (including focusable/clickable hints for modern SPAs!).
        let mut focusable = false;
        let mut props_map = serde_json::Map::new();
        if let Some(props) = n.get("properties").and_then(|v| v.as_array()) {
            for p in props {
                let pname = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let pval = p.pointer("/value/value").cloned().unwrap_or(Value::Null);
                if pname == "focusable" && pval.as_bool() == Some(true) {
                    focusable = true;
                }
                if matches!(
                    pname,
                    "checked" | "selected" | "expanded" | "disabled" | "required" | "url"
                ) {
                    props_map.insert(pname.to_string(), pval);
                }
            }
        }
        // Smart SPA actionability: focusable DOM-backed controls (e.g. React <div role="generic" tabindex=0>)
        // are actionable instead of throwing `not_actionable`!
        let actionable = backend.is_some() && (is_std_action || (focusable && !name.is_empty()));

        if name.is_empty() && !is_std_action && !is_region {
            continue;
        }

        let node_id = n
            .get("nodeId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let identity = backend
            .map(|b| format!("dom:{b}"))
            .unwrap_or_else(|| format!("ax:{token}:{node_id}"));
        let ref_id = format!("{token}:{}", refs.len() + 1);

        let mut item = json!({
            "id": identity,
            "ref": ref_id,
            "role": role,
            "name": name,
            "actionable": actionable,
        });
        if let Some(obj) = item.as_object_mut() {
            for (k, v) in props_map {
                obj.insert(k, v);
            }
            if let Some(val_obj) = n.get("value") {
                let raw_val = val_obj
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                obj.insert("value".into(), json!(raw_val));
            }
        }
        refs.insert(
            ref_id,
            RefInfo {
                backend,
                role: role.to_string(),
                node: node_id,
                id: identity,
                actionable,
                name,
            },
        );
        items.push(item);
    }

    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(160)
        .clamp(1, 1000) as usize;

    let filtered: Vec<Value> = if query.is_empty() {
        items.clone()
    } else {
        items
            .iter()
            .filter(|i| i.to_string().to_lowercase().contains(&query))
            .cloned()
            .collect()
    };

    let page_slice: Vec<Value> = filtered.iter().skip(offset).take(limit).cloned().collect();
    let next_offset = if offset + limit < filtered.len() {
        Some(offset + limit)
    } else {
        None
    };

    let sent_here = check_sent_here(paths, bench_name, &url);

    let snapshot = StoredSnapshot {
        token: token.clone(),
        url: url.clone(),
        frame_id: cur_frame_id.clone(),
        items: items.clone(),
        refs: refs.clone(),
    };

    let rec = state.tabs.entry(tab.to_string()).or_default();
    let since_delta = args.get("since").and_then(|v| v.as_str()).and_then(|base| {
        rec.snapshots
            .iter()
            .find(|s| s.token == base && s.url == url)
            .map(|prev| diff_snapshots(prev, &snapshot, &query))
    });

    rec.snapshots.push(snapshot);
    while rec.snapshots.len() > SNAPSHOT_HISTORY {
        rec.snapshots.remove(0);
    }
    rec.refs = refs;
    rec.latest_snapshot = Some(token.clone());
    rec.used_backends.clear();

    let mut resp = json!({
        "tab": tab,
        "url": url,
        "snapshot": token,
        "frame_id": cur_frame_id,
        "source": "captured",
        "total": filtered.len(),
        "snapshot_total": items.len(),
        "next_offset": next_offset,
        "sent_here": sent_here,
    });
    if let Some((changes, delta_summary)) = since_delta {
        resp["mode"] = json!("delta");
        resp["changes"] = json!(changes);
        resp["delta"] = delta_summary;
    } else {
        resp["mode"] = json!("full");
        resp["items"] = json!(page_slice);
    }
    Ok(resp)
}

fn diff_snapshots(prev: &StoredSnapshot, curr: &StoredSnapshot, query: &str) -> (Vec<Value>, Value) {
    let filter = |items: &[Value]| -> HashMap<String, Value> {
        items
            .iter()
            .filter(|i| query.is_empty() || i.to_string().to_lowercase().contains(query))
            .filter_map(|i| {
                let id = i.get("id")?.as_str()?.to_string();
                Some((id, i.clone()))
            })
            .collect()
    };
    let old = filter(&prev.items);
    let new = filter(&curr.items);
    let mut changes = Vec::new();
    let (mut added, mut changed, mut removed, mut unchanged) = (0usize, 0, 0, 0);
    for (id, item) in &new {
        match old.get(id) {
            None => {
                added += 1;
                changes.push(json!({ "change": "added", "item": item }));
            }
            Some(prev_item) => {
                if prev_item.get("name") != item.get("name")
                    || prev_item.get("value") != item.get("value")
                    || prev_item.get("checked") != item.get("checked")
                {
                    changed += 1;
                    changes.push(json!({ "change": "changed", "before": prev_item, "item": item }));
                } else {
                    unchanged += 1;
                }
            }
        }
    }
    for (id, item) in &old {
        if !new.contains_key(id) {
            removed += 1;
            changes.push(json!({ "change": "removed", "before": item }));
        }
    }
    (
        changes,
        json!({
            "status": "compared",
            "base": prev.token,
            "added": added,
            "changed": changed,
            "removed": removed,
            "unchanged": unchanged,
        }),
    )
}

fn read_stored_snapshot(state: &MissionState, tab: &str, args: &Value) -> Result<Value> {
    let rec = state
        .tabs
        .get(tab)
        .ok_or_else(|| anyhow!("tab_not_owned"))?;
    let snap_id = args
        .get("snapshot")
        .and_then(|v| v.as_str())
        .or(rec.latest_snapshot.as_deref())
        .ok_or_else(|| anyhow!("stale_snapshot: rode observe primeiro"))?;
    let snap = rec
        .snapshots
        .iter()
        .find(|s| s.token == snap_id)
        .ok_or_else(|| anyhow!("stale_snapshot: snapshot expirado"))?;

    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(160)
        .clamp(1, 1000) as usize;

    let filtered: Vec<Value> = if query.is_empty() {
        snap.items.clone()
    } else {
        snap.items
            .iter()
            .filter(|i| i.to_string().to_lowercase().contains(&query))
            .cloned()
            .collect()
    };
    let slice: Vec<Value> = filtered.iter().skip(offset).take(limit).cloned().collect();
    let next_offset = if offset + limit < filtered.len() {
        Some(offset + limit)
    } else {
        None
    };
    Ok(json!({
        "tab": tab,
        "url": snap.url,
        "snapshot": snap.token,
        "source": "stored",
        "mode": "full",
        "total": filtered.len(),
        "snapshot_total": snap.items.len(),
        "items": slice,
        "next_offset": next_offset,
    }))
}

/// Set-of-Marks screenshot (`--marks`): overlays temporary numbered badges `[1] [2] ...`
/// on every visible interactive element, captures PNG, and cleans up immediately!
async fn take_screenshot(
    paths: &Paths,
    bench_name: &str,
    mission_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    state: &mut MissionState,
    tab: &str,
    args: &Value,
) -> Result<Value> {
    let with_marks = args.get("marks").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut marks_out = serde_json::Map::new();

    if with_marks {
        let inject_js = r#"(() => {
            const old = document.getElementById('__agent_bench_som__');
            if (old) old.remove();
            const root = document.createElement('div');
            root.id = '__agent_bench_som__';
            root.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647;';
            const sels = 'a,button,input,textarea,select,[role="button"],[role="link"],[role="tab"],[role="menuitem"],[role="checkbox"],[onclick],[tabindex]:not([tabindex="-1"])';
            const els = [...document.querySelectorAll(sels)];
            const marks = {};
            let idx = 0;
            for (const el of els) {
                const r = el.getBoundingClientRect();
                if (r.width < 6 || r.height < 6 || r.bottom < 0 || r.right < 0 || r.top > window.innerHeight || r.left > window.innerWidth) continue;
                const st = getComputedStyle(el);
                if (st.visibility === 'hidden' || st.display === 'none' || parseFloat(st.opacity) === 0) continue;
                idx++;
                if (idx > 80) break;
                const tag = document.createElement('div');
                tag.textContent = String(idx);
                tag.style.cssText = `position:fixed;left:${Math.max(0,r.left)}px;top:${Math.max(0,r.top)}px;background:#ff3b30;color:#fff;font:700 11px/14px monospace;padding:0 4px;border-radius:3px;box-shadow:0 1px 2px rgba(0,0,0,.6);`;
                root.appendChild(tag);
                marks[String(idx)] = {
                    x: Math.round(r.left + r.width / 2),
                    y: Math.round(r.top + r.height / 2),
                    role: el.getAttribute('role') || el.tagName.toLowerCase(),
                    name: (el.getAttribute('aria-label') || el.innerText || el.placeholder || el.value || '').trim().slice(0, 80)
                };
            }
            document.documentElement.appendChild(root);
            return marks;
        })()"#;

        if let Ok(res) = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": inject_js, "returnByValue": true }),
                Some(sid),
            )
            .await
            && let Some(obj) = res.pointer("/result/value").and_then(|v| v.as_object())
        {
            let rec = state.tabs.entry(tab.to_string()).or_default();
            rec.marks.clear();
            for (k, v) in obj {
                if let Ok(mi) = serde_json::from_value::<MarkInfo>(v.clone()) {
                    rec.marks.insert(k.clone(), mi);
                }
                marks_out.insert(k.clone(), v.clone());
            }
        }
    }

    let _ = cdp
        .call(
            "Runtime.evaluate",
            json!({ "expression": "(() => { const h = document.getElementById('__agent_bench_hud__'); if (h) h.style.display = 'none'; })()" }),
            Some(sid),
        )
        .await;

    let cap_res = cdp
        .call(
            "Page.captureScreenshot",
            json!({ "format": "png", "captureBeyondViewport": false }),
            Some(sid),
        )
        .await;

    let _ = cdp
        .call(
            "Runtime.evaluate",
            json!({ "expression": "(() => { const h = document.getElementById('__agent_bench_hud__'); if (h) h.style.display = ''; })()" }),
            Some(sid),
        )
        .await;

    if with_marks {
        let _ = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": "document.getElementById('__agent_bench_som__')?.remove()" }),
                Some(sid),
            )
            .await;
    }

    let img_b64 = cap_res?
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("screenshot_failed: sem dados PNG"))?
        .to_string();
    let bytes = base64::engine::general_purpose::STANDARD.decode(&img_b64)?;
    let out_path = resolve_screenshot_path(paths, bench_name, mission_name, args.get("output").and_then(|v| v.as_str()))?;
    let final_path = write_unique_file(&out_path, &bytes)?;

    let mut resp = json!({ "tab": tab, "path": final_path.to_string_lossy() });
    if with_marks {
        resp["marks"] = Value::Object(marks_out);
    }
    Ok(resp)
}

/// Smart click:
/// 1) Supports Set-of-Marks `--mark N` directly;
/// 2) Accepts DOM-backed SPA clickable elements (not just 12 rigid ARIA roles);
/// 3) Multi-point hit-test across the element box if center pixel is obscured by SVG/overlay!
async fn smart_click(
    paths: &Paths,
    bench_name: &str,
    mission_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    state: &mut MissionState,
    tab: &str,
    tab_url: Option<&str>,
    args: &Value,
) -> Result<Value> {
    // Route 1: Click by Set-of-Marks number (`--mark 14`)
    if let Some(mark_key) = args
        .get("mark")
        .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
    {
        let mark = state
            .tabs
            .get(tab)
            .and_then(|r| r.marks.get(&mark_key))
            .cloned()
            .ok_or_else(|| anyhow!("stale_mark: tire screenshot --marks antes de clicar na marca {mark_key}"))?;
        show_agent_cursor(paths, bench_name, cdp, sid, mission_name, "clicando", Some((mark.x, mark.y)), true).await;
        dispatch_mouse_click(cdp, sid, mark.x, mark.y).await?;
        let repeat_send =
            maybe_track_send_control(paths, bench_name, cdp, sid, tab_url, &mark.name).await;
        return Ok(json!({
            "tab": tab,
            "mark": mark_key,
            "x": mark.x,
            "y": mark.y,
            "effect": "dispatched",
            "repeat_send": repeat_send,
            "next": "observe",
        }));
    }

    // Route 2: Semantic ref click with multi-point hit-test
    let ref_id = args
        .get("ref")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("stale_ref: informe --ref ou --mark"))?;
    let info = state
        .tabs
        .get(tab)
        .and_then(|r| r.refs.get(ref_id))
        .cloned()
        .ok_or_else(|| anyhow!("stale_ref: observe de novo antes de clicar"))?;
    let backend = info
        .backend
        .ok_or_else(|| anyhow!("not_actionable: elemento sem nó DOM; use screenshot --marks"))?;

    let resolved = cdp
        .call("DOM.resolveNode", json!({ "backendNodeId": backend }), Some(sid))
        .await?;
    let obj_id = resolved
        .pointer("/object/objectId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("node_unavailable: observe novamente"))?
        .to_string();

    // Fused single-round-trip check: StaticText->parentElement promotion, connected/clickable check,
    // instant scrollIntoView, geometry rect, and 5-point elementFromPoint hit-test in 1 CDP call!
    let probe = cdp
        .call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": obj_id,
                "functionDeclaration": r#"function(){
                    const el = this.nodeType === 1 ? this : this.parentElement;
                    if (!el || !el.isConnected || el.disabled) return { ok: false, reason: 'disconnected_or_disabled' };
                    const st = getComputedStyle(el);
                    const clickable = ['A','BUTTON','INPUT','SELECT','TEXTAREA','LABEL','SUMMARY'].includes(el.tagName)
                        || el.hasAttribute('onclick') || el.tabIndex >= 0
                        || st.cursor === 'pointer'
                        || !!el.closest('a,button,[role="button"],[role="link"],[onclick],[tabindex]:not([tabindex="-1"])');
                    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
                    const r = el.getBoundingClientRect();
                    if (r.width <= 0 || r.height <= 0) return { ok: true, clickable, visible: false };
                    const pts = [
                        [r.left + r.width * 0.50, r.top + r.height * 0.50],
                        [r.left + r.width * 0.25, r.top + r.height * 0.50],
                        [r.left + r.width * 0.75, r.top + r.height * 0.50],
                        [r.left + r.width * 0.50, r.top + r.height * 0.25],
                        [r.left + r.width * 0.50, r.top + r.height * 0.75]
                    ];
                    const doc = el.ownerDocument;
                    for (const [cx, cy] of pts) {
                        const hit = doc.elementFromPoint(cx, cy);
                        if (hit && (hit === el || el.contains(hit) || hit.contains(el))) {
                            return { ok: true, clickable, visible: true, hit: true, x: cx, y: cy };
                        }
                    }
                    return { ok: true, clickable, visible: true, hit: false };
                }"#,
                "returnByValue": true
            }),
            Some(sid),
        )
        .await?;
    cdp.fire_and_forget("Runtime.releaseObject", json!({ "objectId": obj_id }), Some(sid))
        .await;

    let pv = probe.pointer("/result/value").cloned().unwrap_or_default();
    if pv.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        bail!("node_unavailable: elemento desconectado ou desabilitado; rode observe");
    }
    if !info.actionable && pv.get("clickable").and_then(|v| v.as_bool()) != Some(true) {
        bail!("not_actionable: este elemento parece apenas texto; escolha o controle clicável ou use screenshot --marks");
    }
    if pv.get("visible").and_then(|v| v.as_bool()) != Some(true) {
        bail!("not_visible: elemento fora da área visível");
    }
    if pv.get("hit").and_then(|v| v.as_bool()) != Some(true) {
        bail!("target_obscured: elemento coberto por sobreposição/modal; faça screenshot --marks");
    }
    let x = pv.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let y = pv.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);

    show_agent_cursor(paths, bench_name, cdp, sid, mission_name, "clicando", Some((x, y)), true).await;
    dispatch_mouse_click(cdp, sid, x, y).await?;
    if let Some(rec) = state.tabs.get_mut(tab) {
        rec.used_backends.push(backend);
    }
    let repeat_send =
        maybe_track_send_control(paths, bench_name, cdp, sid, tab_url, &info.name).await;

    Ok(json!({
        "tab": tab,
        "effect": "dispatched",
        "repeat_send": repeat_send,
        "next": "observe",
    }))
}

/// Live multiplayer-style agent cursor + name/origin pill + bench mode badge inside Chromium.
/// Pure `pointer-events: none` DOM overlay built exclusively with `createElementNS`/`createElement`
/// (zero `innerHTML`, so it works even on strict Trusted Types sites like Google/Gmail!),
/// auto-fades, and hides itself automatically during `Page.captureScreenshot`.
async fn show_agent_cursor(
    paths: &Paths,
    bench_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    mission_name: &str,
    action_label: &str,
    coords: Option<(f64, f64)>,
    ripple: bool,
) {
    let actor = crate::control::infer_owner();
    let (mode, _) = crate::control::mode_of(paths, bench_name);
    // Keep single active window visible in `agente` mode; when 2+ missions are tiled side-by-side
    // in non-overlapping slots, skip `Page.bringToFront` so agents never steal focus or cover each other!
    if mode == crate::control::ControlMode::Agente
        && stage_slot_count(paths, bench_name) <= 1
        && (coords.is_some() || action_label == "abriu página" || action_label == "navegou")
    {
        let _ = cdp.call("Page.bringToFront", json!({}), Some(sid)).await;
    }
    let mode_text = match mode {
        crate::control::ControlMode::Coop => "🤝 Coop · seu mouse liberado",
        crate::control::ControlMode::Humano => "⏸ Pausado · controle seu",
        crate::control::ControlMode::Agente => "🤖 Agente",
    };
    let key = format!("{actor}:{mission_name}");
    let mut hash: u32 = 2166136261;
    for b in key.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    let palette = ["#0ea5e9", "#8b5cf6", "#f97316", "#10b981", "#ec4899", "#eab308"];
    let color = palette[(hash as usize) % palette.len()];
    let slug: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(32)
        .collect();
    let label = format!("{actor} · {mission_name}");
    let payload = json!({
        "slug": slug,
        "label": label,
        "action": action_label,
        "color": color,
        "bench": bench_name,
        "mode": mode_text,
        "hasCoords": coords.is_some(),
        "x": coords.map(|(x, _)| x).unwrap_or(0.0),
        "y": coords.map(|(_, y)| y).unwrap_or(0.0),
        "ripple": ripple,
    });
    let js = format!(
        r##"((p) => {{
            if (!document.documentElement) return;
            let hud = document.getElementById('__agent_bench_hud__');
            if (!hud) {{
                hud = document.createElement('div');
                hud.id = '__agent_bench_hud__';
                hud.style.cssText = 'position:fixed;inset:0;pointer-events:none !important;user-select:none;z-index:2147483646;overflow:hidden;';
                document.documentElement.appendChild(hud);
            }}
            let badge = document.getElementById('__ab_mode_pill__');
            if (!badge) {{
                badge = document.createElement('div');
                badge.id = '__ab_mode_pill__';
                badge.style.cssText = 'position:fixed;top:10px;right:12px;pointer-events:none;background:rgba(15,23,42,0.88);color:#f8fafc;border:1px solid rgba(148,163,184,0.35);font:600 11px/15px system-ui,-apple-system,sans-serif;padding:4px 10px;border-radius:999px;box-shadow:0 4px 14px rgba(0,0,0,0.35);transition:opacity 400ms ease;backdrop-filter:blur(6px);';
                hud.appendChild(badge);
            }}
            badge.textContent = p.mode + ' · ' + p.label + ' (' + p.action + ')';
            badge.style.borderColor = p.color;
            badge.style.opacity = '0.96';
            clearTimeout(badge.__fade1);
            badge.__fade1 = setTimeout(() => {{ badge.style.opacity = '0.45'; }}, 6000);

            if (p.hasCoords) {{
                const cid = '__ab_cur_' + p.slug;
                let cur = document.getElementById(cid);
                if (!cur) {{
                    cur = document.createElement('div');
                    cur.id = cid;
                    cur.style.cssText = 'position:fixed;left:0;top:0;pointer-events:none;transition:transform 210ms cubic-bezier(0.22,1,0.36,1),opacity 450ms ease;will-change:transform;';
                    const ns = 'http://www.w3.org/2000/svg';
                    const svg = document.createElementNS(ns, 'svg');
                    svg.setAttribute('width', '22');
                    svg.setAttribute('height', '22');
                    svg.setAttribute('viewBox', '0 0 24 24');
                    svg.style.cssText = 'display:block;filter:drop-shadow(0 2px 4px rgba(0,0,0,0.55));';
                    const path = document.createElementNS(ns, 'path');
                    path.setAttribute('d', 'M3 2l7.2 19.2 2.8-6.4 6.4-2.8L3 2z');
                    path.setAttribute('fill', p.color);
                    path.setAttribute('stroke', '#0f172a');
                    path.setAttribute('stroke-width', '1.8');
                    path.setAttribute('stroke-linejoin', 'round');
                    svg.appendChild(path);
                    const tag = document.createElement('div');
                    tag.className = '__ab_tag__';
                    tag.style.cssText = 'position:absolute;left:18px;top:14px;white-space:nowrap;color:#fff;font:700 11px/14px system-ui,-apple-system,sans-serif;padding:3px 9px;border-radius:999px;box-shadow:0 3px 10px rgba(0,0,0,0.45);border:1px solid rgba(255,255,255,0.28);';
                    tag.style.background = p.color;
                    cur.appendChild(svg);
                    cur.appendChild(tag);
                    hud.appendChild(cur);
                }}
                const tag = cur.querySelector('.__ab_tag__');
                if (tag) tag.textContent = p.label + ' · ' + p.action;
                cur.style.opacity = '1';
                cur.style.transform = `translate3d(${{Math.round(p.x)}}px, ${{Math.round(p.y)}}px, 0)`;
                clearTimeout(cur.__fade1);
                clearTimeout(cur.__fade2);
                cur.__fade1 = setTimeout(() => {{ cur.style.opacity = '0.45'; }}, 6000);
                cur.__fade2 = setTimeout(() => {{ cur.style.opacity = '0'; }}, 20000);

                if (p.ripple) {{
                    const ring = document.createElement('div');
                    ring.style.cssText = `position:fixed;left:${{Math.round(p.x - 16)}}px;top:${{Math.round(p.y - 16)}}px;width:32px;height:32px;border-radius:50%;border:2.5px solid ${{p.color}};background:transparent;pointer-events:none;transform:scale(0.35);opacity:0.95;transition:transform 420ms ease-out,opacity 420ms ease-out;`;
                    hud.appendChild(ring);
                    requestAnimationFrame(() => {{ ring.style.transform = 'scale(1.65)'; ring.style.opacity = '0'; }});
                    setTimeout(() => ring.remove(), 480);
                }}
            }}
        }})({})"##,
        payload
    );
    let _ = cdp
        .call("Runtime.evaluate", json!({ "expression": js }), Some(sid))
        .await;
}

async fn dispatch_mouse_click(cdp: &mut CdpClient, sid: &str, x: f64, y: f64) -> Result<()> {
    cdp.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseMoved", "x": x, "y": y }),
        Some(sid),
    )
    .await?;
    cdp.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        Some(sid),
    )
    .await?;
    cdp.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
        Some(sid),
    )
    .await?;
    Ok(())
}

async fn smart_fill(
    paths: &Paths,
    bench_name: &str,
    mission_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    state: &mut MissionState,
    tab: &str,
    args: &Value,
) -> Result<Value> {
    let ref_id = args
        .get("ref")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("stale_ref: informe --ref"))?;
    let text = args
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("text_required"))?;
    let info = state
        .tabs
        .get(tab)
        .and_then(|r| r.refs.get(ref_id))
        .cloned()
        .ok_or_else(|| anyhow!("stale_ref: observe de novo antes de preencher"))?;
    let backend = info
        .backend
        .ok_or_else(|| anyhow!("not_editable: ref sem nó DOM"))?;

    let resolved = cdp
        .call("DOM.resolveNode", json!({ "backendNodeId": backend }), Some(sid))
        .await?;
    let obj_id = resolved
        .pointer("/object/objectId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("node_unavailable"))?
        .to_string();

    // Fused focus + select-all + bounding rect in 1 CDP round-trip (eliminates DOM.focus + Ctrl+A keys!).
    let prep = cdp
        .call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": obj_id,
                "functionDeclaration": r#"function(){
                    if (!this.isConnected || this.disabled) return { ok: false };
                    this.focus();
                    if (typeof this.select === 'function') {
                        this.select();
                    } else if (this.isContentEditable) {
                        const sel = window.getSelection();
                        const range = document.createRange();
                        range.selectNodeContents(this);
                        sel.removeAllRanges();
                        sel.addRange(range);
                    }
                    const r = this.getBoundingClientRect();
                    return { ok: true, x: r.left + r.width / 2, y: r.top + r.height / 2, hadValue: !!(this.isContentEditable ? this.innerText : this.value) };
                }"#,
                "returnByValue": true
            }),
            Some(sid),
        )
        .await?;
    let pv = prep.pointer("/result/value").cloned().unwrap_or_default();
    if pv.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let _ = cdp.call("Runtime.releaseObject", json!({ "objectId": obj_id }), Some(sid)).await;
        bail!("node_unavailable: campo desconectado ou desabilitado");
    }
    if let (Some(cx), Some(cy)) = (
        pv.get("x").and_then(|v| v.as_f64()),
        pv.get("y").and_then(|v| v.as_f64()),
    ) {
        show_agent_cursor(paths, bench_name, cdp, sid, mission_name, "preenchendo", Some((cx, cy)), true).await;
    }
    if pv.get("hadValue").and_then(|v| v.as_bool()) == Some(true) {
        send_key(cdp, sid, "Backspace").await?;
    }
    cdp.call("Input.insertText", json!({ "text": text }), Some(sid))
        .await?;

    let verify = cdp
        .call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": obj_id,
                "functionDeclaration": "function(s){return (this.isContentEditable ? this.innerText : this.value) === s}",
                "arguments": [{ "value": text }],
                "returnByValue": true
            }),
            Some(sid),
        )
        .await?;
    cdp.fire_and_forget("Runtime.releaseObject", json!({ "objectId": obj_id }), Some(sid))
        .await;
    let matches = verify
        .pointer("/result/value")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    Ok(json!({
        "tab": tab,
        "effect": if matches { "verified" } else { "unconfirmed" },
        "value_matches": matches,
        "next": "observe",
    }))
}

pub(crate) fn validate_secret_origin(page_url: &str, expected_host: &str) -> Result<String> {
    let parsed = url::Url::parse(page_url).map_err(|_| anyhow!("origin_invalid: URL inválida"))?;
    let raw_expected = expected_host.trim().to_ascii_lowercase();
    if raw_expected.is_empty() {
        bail!("origin_required: informe --origin com o domínio exato (ex.: memed.com.br)");
    }
    let expected = if raw_expected.contains("://") {
        let ep = url::Url::parse(&raw_expected)
            .map_err(|_| anyhow!("origin_invalid: --origin malformado"))?;
        let ehost = ep
            .host_str()
            .map(|h| h.to_ascii_lowercase())
            .ok_or_else(|| anyhow!("origin_invalid: --origin sem host"))?;
        let elocal = matches!(ehost.as_str(), "127.0.0.1" | "localhost");
        if !elocal && ep.scheme() != "https" {
            bail!("origin_insecure: fill-secret exige HTTPS em --origin");
        }
        ehost
    } else {
        raw_expected
    };
    let host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .ok_or_else(|| anyhow!("origin_invalid: página sem host"))?;
    if host != expected {
        bail!("origin_mismatch: página está em {host}, mas --origin exigiu {expected}");
    }
    let local_ok = matches!(expected.as_str(), "127.0.0.1" | "localhost");
    if !local_ok && parsed.scheme() != "https" {
        bail!("origin_insecure: fill-secret exige HTTPS (esquema atual: {})", parsed.scheme());
    }
    Ok(host)
}

/// Native zero-leak password fill: reads secret directly from `cofre <profile> pega <item> [field]`
/// in memory inside Rust, verifies exact HTTPS origin and a single visible `input[type=password]`,
/// inserts via CDP `Input.insertText`, and returns ONLY boolean length verification (never the secret!).
async fn smart_fill_secret(
    paths: &Paths,
    bench_name: &str,
    mission_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    state: &mut MissionState,
    tab: &str,
    args: &Value,
) -> Result<Value> {
    let vault_item = args
        .get("vault_item")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("vault_item_required: informe --vault-item com o nome exato do item no cofre"))?;
    let expected_origin = args
        .get("origin")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("origin_required: informe --origin com o host exato"))?;
    let vault_profile = args
        .get("vault_profile")
        .and_then(|v| v.as_str())
        .filter(|s| matches!(*s, "pessoal" | "teiax"))
        .unwrap_or("pessoal");
    let field = args
        .get("field")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // 1. Verify exact page origin BEFORE reading any secret from the vault!
    let href_eval = cdp
        .call(
            "Runtime.evaluate",
            json!({ "expression": "location.href", "returnByValue": true }),
            Some(sid),
        )
        .await?;
    let page_url = href_eval
        .pointer("/result/value")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let verified_host = validate_secret_origin(page_url, expected_origin)?;

    // 2. Locate and focus the password field (either explicit --ref verified as password, or single visible input[type=password]).
    let (cx, cy, had_value) = if let Some(ref_id) = args.get("ref").and_then(|v| v.as_str()) {
        let info = state
            .tabs
            .get(tab)
            .and_then(|r| r.refs.get(ref_id))
            .cloned()
            .ok_or_else(|| anyhow!("stale_ref: observe de novo antes de fill-secret"))?;
        let backend = info
            .backend
            .ok_or_else(|| anyhow!("not_editable: ref sem nó DOM"))?;
        let resolved = cdp
            .call("DOM.resolveNode", json!({ "backendNodeId": backend }), Some(sid))
            .await?;
        let obj_id = resolved
            .pointer("/object/objectId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("node_unavailable"))?
            .to_string();
        let prep = cdp
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": obj_id,
                    "functionDeclaration": r#"function(){
                        if (!this.isConnected || this.disabled || this.tagName !== 'INPUT' || this.type !== 'password') return { ok: false };
                        this.focus();
                        this.select();
                        const r = this.getBoundingClientRect();
                        return { ok: true, x: r.left + r.width / 2, y: r.top + r.height / 2, hadValue: !!this.value };
                    }"#,
                    "returnByValue": true
                }),
                Some(sid),
            )
            .await?;
        let _ = cdp.call("Runtime.releaseObject", json!({ "objectId": obj_id }), Some(sid)).await;
        let pv = prep.pointer("/result/value").cloned().unwrap_or_default();
        if pv.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            bail!("not_password_field: o --ref informado não é um input[type=password] visível");
        }
        (
            pv.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
            pv.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
            pv.get("hadValue").and_then(|v| v.as_bool()).unwrap_or(false),
        )
    } else {
        let prep = cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": r#"(() => {
                        const ins = [...document.querySelectorAll('input[type="password"]')].filter(i => !i.disabled && i.offsetParent !== null);
                        if (ins.length !== 1) return { ok: false, count: ins.length };
                        const el = ins[0];
                        el.focus();
                        el.select();
                        const r = el.getBoundingClientRect();
                        return { ok: true, x: r.left + r.width / 2, y: r.top + r.height / 2, hadValue: !!el.value };
                    })()"#,
                    "returnByValue": true
                }),
                Some(sid),
            )
            .await?;
        let pv = prep.pointer("/result/value").cloned().unwrap_or_default();
        if pv.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let cnt = pv.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
            bail!("password_field_ambiguous: encontrados {cnt} campos input[type=password] visíveis (exigido 1 ou informe --ref)");
        }
        (
            pv.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
            pv.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
            pv.get("hadValue").and_then(|v| v.as_bool()).unwrap_or(false),
        )
    };

    // 3. Read secret strictly in memory via `cofre` CLI (never logged, echoed, or stored).
    //    A remote bench gets it from the machine that proxies the call, through SSH stdin.
    let secret = if let Some(s) = crate::remote::SECRET_FROM_STDIN.get() {
        s.trim_end_matches(['\r', '\n']).to_string()
    } else {
        let mut cmd = std::process::Command::new("cofre");
        cmd.args([vault_profile, "pega", vault_item]);
        if let Some(f) = field {
            cmd.arg(f);
        }
        let output = cmd
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map_err(|e| anyhow!("cofre_exec_failed: {e}"))?;
        if !output.status.success() {
            bail!("cofre_fetch_failed: cofre {vault_profile} pega falhou (exit {})", output.status);
        }
        String::from_utf8(output.stdout)
            .map_err(|_| anyhow!("cofre_utf8_invalid"))?
            .trim_end_matches(['\r', '\n'])
            .to_string()
    };
    if secret.is_empty() {
        bail!("cofre_empty_secret: item sem valor");
    }
    let expected_len = secret.chars().count();

    show_agent_cursor(paths, bench_name, cdp, sid, mission_name, "preenchendo senha 🔒", Some((cx, cy)), true).await;
    if had_value {
        send_key(cdp, sid, "Backspace").await?;
    }
    cdp.call("Input.insertText", json!({ "text": secret }), Some(sid))
        .await?;
    drop(secret);

    // 4. Verify length equality only (never return field value!).
    let len_eval = cdp
        .call(
            "Runtime.evaluate",
            json!({
                "expression": "document.activeElement && document.activeElement.type === 'password' ? [...document.activeElement.value].length : -1",
                "returnByValue": true
            }),
            Some(sid),
        )
        .await?;
    let actual_len = len_eval
        .pointer("/result/value")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    let length_matches = actual_len == Some(expected_len);

    Ok(json!({
        "tab": tab,
        "origin": verified_host,
        "vault_item": vault_item,
        "effect": if length_matches { "verified" } else { "unconfirmed" },
        "length_matches": length_matches,
        "next": "observe",
    }))
}

async fn upload_files(
    cdp: &mut CdpClient,
    sid: &str,
    state: &mut MissionState,
    tab: &str,
    args: &Value,
) -> Result<Value> {
    let ref_id = args
        .get("ref")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("stale_ref: informe --ref"))?;
    let files: Vec<String> = args
        .get("files")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if files.is_empty() {
        bail!("files_invalid: informe ao menos um caminho absoluto");
    }
    for f in &files {
        let p = Path::new(f);
        if !p.is_absolute() || !p.is_file() {
            bail!("file_unavailable: {f} deve ser um arquivo regular absoluto");
        }
    }
    let info = state
        .tabs
        .get(tab)
        .and_then(|r| r.refs.get(ref_id))
        .cloned()
        .ok_or_else(|| anyhow!("stale_ref"))?;
    let backend = info.backend.ok_or_else(|| anyhow!("not_file_input"))?;
    cdp.call(
        "DOM.setFileInputFiles",
        json!({ "files": files, "backendNodeId": backend }),
        Some(sid),
    )
    .await?;
    Ok(json!({
        "tab": tab,
        "effect": "selection_verified",
        "selection_verified": true,
        "transfer_verified": false,
        "next": "observe",
    }))
}

fn operate_popups(
    state: &mut MissionState,
    live_pages: &HashMap<String, Value>,
    opener: &str,
    action: &str,
    args: &Value,
) -> Result<Value> {
    if action == "popups" {
        let token = format!("{:016x}", rand::random::<u64>());
        let mut cands = HashMap::new();
        let mut out = Vec::new();
        for (tid, info) in live_pages {
            if state.tabs.contains_key(tid) {
                continue;
            }
            if info.get("openerId").and_then(|v| v.as_str()) != Some(opener) {
                continue;
            }
            let pref = format!("{token}:{}", cands.len() + 1);
            cands.insert(pref.clone(), json!({ "target": tid, "opener": opener }));
            out.push(json!({
                "popup": pref,
                "tab": tid,
                "opener": opener,
                "url": info.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                "title": info.get("title").and_then(|v| v.as_str()).unwrap_or(""),
            }));
        }
        if let Some(rec) = state.tabs.get_mut(opener) {
            rec.popup_candidates = cands;
        }
        return Ok(json!({ "tab": opener, "popups": out }));
    }

    let pref = args
        .get("popup")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("popup_not_discovered"))?;
    let target = state
        .tabs
        .get_mut(opener)
        .and_then(|r| r.popup_candidates.remove(pref))
        .and_then(|v| v.get("target").and_then(|t| t.as_str()).map(str::to_string))
        .ok_or_else(|| anyhow!("popup_not_discovered"))?;
    if !live_pages.contains_key(&target) {
        bail!("popup_unavailable");
    }
    state.tabs.insert(
        target.clone(),
        TabRecord {
            opened_by: Some(opener.to_string()),
            ..Default::default()
        },
    );
    Ok(json!({ "tab": target, "opened_by": opener, "effect": "registered", "next": "observe" }))
}

async fn send_key(cdp: &mut CdpClient, sid: &str, key: &str) -> Result<()> {
    let (k, code, vk) = match key {
        "Enter" => ("Enter", "Enter", 13),
        "Tab" => ("Tab", "Tab", 9),
        "Escape" => ("Escape", "Escape", 27),
        "Backspace" => ("Backspace", "Backspace", 8),
        "Delete" => ("Delete", "Delete", 46),
        "ArrowDown" => ("ArrowDown", "ArrowDown", 40),
        "ArrowUp" => ("ArrowUp", "ArrowUp", 38),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37),
        "ArrowRight" => ("ArrowRight", "ArrowRight", 39),
        "Home" => ("Home", "Home", 36),
        "End" => ("End", "End", 35),
        "Space" => (" ", "Space", 32),
        _ => bail!("key_invalid: {key}"),
    };
    cdp.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "rawKeyDown", "key": k, "code": code, "windowsVirtualKeyCode": vk }),
        Some(sid),
    )
    .await?;
    cdp.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "keyUp", "key": k, "code": code, "windowsVirtualKeyCode": vk }),
        Some(sid),
    )
    .await?;
    Ok(())
}

fn require_url(raw: &str) -> Result<String> {
    if raw == "about:blank" {
        return Ok(raw.to_string());
    }
    let parsed = url::Url::parse(raw).map_err(|_| anyhow!("url_invalid: use http/https ou about:blank"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        bail!("url_invalid: use http/https ou about:blank");
    }
    Ok(raw.to_string())
}

fn same_page(requested: &str, existing: &str) -> bool {
    if requested == WHATSAPP_URL {
        return existing.starts_with(WHATSAPP_URL);
    }
    requested == existing
}

fn page_hash(url_str: &str) -> Option<String> {
    let parsed = url::Url::parse(url_str).ok()?;
    let key = format!("{}://{}{}", parsed.scheme(), parsed.host_str()?, parsed.path());
    let mut h = Sha256::new();
    h.update(key.as_bytes());
    Some(format!("{:x}", h.finalize()))
}

fn check_sent_here(paths: &Paths, bench_name: &str, url_str: &str) -> bool {
    let Some(hash) = page_hash(url_str) else {
        return false;
    };
    let path = paths.bench_state(bench_name).join("sent-hashes.json");
    let Ok(map) = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<HashMap<String, f64>>(&s).ok())
        .ok_or(())
    else {
        return false;
    };
    let now = unix_now();
    map.get(&hash).is_some_and(|&ts| now - ts <= SENT_HERE_TTL_SECS)
}

async fn maybe_track_send_control(
    paths: &Paths,
    bench_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    tab_url: Option<&str>,
    label: &str,
) -> bool {
    let lower = label.to_lowercase();
    let looks_like_send = ["enviar", "send", "publicar", "publish", "pagar", "pay", "confirmar", "submit", "postar"]
        .iter()
        .any(|w| lower.contains(w));
    if !looks_like_send {
        return false;
    }
    record_send_marker(paths, bench_name, cdp, sid, tab_url).await
}

async fn record_send_marker(
    paths: &Paths,
    bench_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    tab_url: Option<&str>,
) -> bool {
    let url_str = match tab_url.filter(|u| !u.is_empty() && *u != "about:blank") {
        Some(u) => u.to_string(),
        None => cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": "location.href", "returnByValue": true }),
                Some(sid),
            )
            .await
            .ok()
            .and_then(|v| v.pointer("/result/value").and_then(|s| s.as_str()).map(str::to_string))
            .unwrap_or_default(),
    };
    let Some(hash) = page_hash(&url_str) else {
        return false;
    };
    let path = paths.bench_state(bench_name).join("sent-hashes.json");
    let mut map: HashMap<String, f64> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let now = unix_now();
    map.retain(|_, ts| now - *ts <= SENT_HERE_TTL_SECS);
    let already = map.contains_key(&hash);
    map.insert(hash, now);
    if let Ok(bytes) = serde_json::to_vec(&map) {
        let _ = atomic_write_private(&path, &bytes);
    }
    already
}

fn resolve_screenshot_path(
    paths: &Paths,
    bench_name: &str,
    mission_name: &str,
    raw: Option<&str>,
) -> Result<PathBuf> {
    let stamp = now_brt_stamp();
    let default_name = format!("{mission_name}-{stamp}.png");
    let raw = raw.unwrap_or("").trim();
    if raw.is_empty() {
        let dir = paths.bench_state(bench_name).join("capturas");
        ensure_private_dir(&dir)?;
        // Prune shots older than 7 days
        let cutoff = unix_now() - SHOT_RETENTION_DAYS * 86_400.0;
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                if let Some(mt) = crate::control::mtime_secs(&e.path())
                    && mt < cutoff
                {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        return Ok(dir.join(default_name));
    }
    let mut p = PathBuf::from(raw);
    if !p.is_absolute() {
        p = std::env::current_dir()?.join(p);
    }
    if raw.ends_with('/') || p.is_dir() {
        p = p.join(default_name);
    } else if p.extension().and_then(|e| e.to_str()).map(str::to_lowercase).as_deref() != Some("png") {
        let mut s = p.into_os_string();
        s.push(".png");
        p = PathBuf::from(s);
    }
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(p)
}

fn write_unique_file(base: &Path, data: &[u8]) -> Result<PathBuf> {
    let mut candidate = base.to_path_buf();
    let mut n = 2u32;
    loop {
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(mut f) => {
                f.write_all(data)?;
                let _ = fs::set_permissions(&candidate, fs::Permissions::from_mode(0o600));
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("shot");
                let ext = base.extension().and_then(|s| s.to_str()).unwrap_or("png");
                candidate = base.with_file_name(format!("{stem}-{n}.{ext}"));
                n += 1;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Private lifecycle audit log (NEVER stores URLs, page text, uploads or credentials!).
fn audit_event(
    paths: &Paths,
    bench_name: &str,
    mission: &str,
    action: &str,
    outcome: &str,
    tab: Option<&str>,
    error_code: Option<&str>,
) {
    let path = paths.bench_state(bench_name).join("web-events.ndjson");
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() >= 2_000_000
    {
        let _ = fs::rename(&path, path.with_file_name("web-events.ndjson.1"));
    }
    let row = json!({
        "at": now_brt_iso(),
        "mission": mission,
        "pid": std::process::id(),
        "action": action,
        "outcome": outcome,
        "tab": tab,
        "error_code": error_code,
    });
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        let _ = writeln!(f, "{}", row);
    }
}

pub fn web_tool_schema() -> Value {
    json!({
        "name": "bench_web",
        "description": "Browser by mission inside an agent bench (v2 Rust). Supports auto-wait, smart SPA click, zero-leak fill-secret from cofre, OOPIF iframes, Set-of-Marks (screenshot with marks:true -> click with mark), batch steps, and resilient checkpoints across browser restarts.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "bench": { "type": "string" },
                "mission": { "type": "string" },
                "action": {
                    "type": "string",
                    "enum": ["open", "tabs", "popups", "adopt", "frames", "observe", "read", "click", "fill", "fill-secret", "upload", "key", "scroll", "navigate", "screenshot", "wait", "batch", "close", "hygiene", "finish", "whatsapp-state"]
                },
                "tab": { "type": "string" },
                "url": { "type": "string" },
                "ref": { "type": "string" },
                "mark": { "type": "string", "description": "Set-of-Marks badge number from screenshot(marks:true)." },
                "marks": { "type": "boolean", "description": "Overlay numbered Set-of-Marks badges on screenshot." },
                "text": { "type": "string" },
                "key": { "type": "string" },
                "query": { "type": "string" },
                "since": { "type": "string" },
                "snapshot": { "type": "string" },
                "frame": { "type": "string" },
                "popup": { "type": "string" },
                "files": { "type": "array", "items": { "type": "string" } },
                "keep_tabs": { "type": "array", "items": { "type": "string" } },
                "reason": { "type": "string" },
                "next_step": { "type": "string" },
                "output": { "type": "string" },
                "timeout_ms": { "type": "integer" },
                "steps": { "type": "array", "items": { "type": "object" }, "description": "Steps for action=batch." },
                "offset": { "type": "integer" },
                "limit": { "type": "integer" },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "dx": { "type": "number" },
                "dy": { "type": "number" },
                "vault_item": { "type": "string", "description": "Exact item name in cofre for action=fill-secret." },
                "vault_profile": { "type": "string", "enum": ["pessoal", "teiax"], "description": "Cofre profile (default: pessoal)." },
                "origin": { "type": "string", "description": "Exact required HTTPS host for action=fill-secret (e.g. memed.com.br)." },
                "field": { "type": "string", "description": "Optional vault field name for action=fill-secret." }
            },
            "required": ["bench", "mission", "action"]
        }
    })
}

/// Expose profile catalog helper for MCP callers.
pub fn list_profiles_json(paths: &Paths, query: Option<&str>) -> Value {
    let catalog = ProfileCatalog::load(paths);
    json!({ "profiles": catalog.search(query) })
}

#[allow(dead_code)]
pub fn validate_mission_name(raw: &str) -> Result<String> {
    validate_name(raw)
}
