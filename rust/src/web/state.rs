use crate::bench;
use crate::config::{Paths, atomic_write_private, normalize_name, now_brt_iso, unix_now};
use crate::web::cdp::CdpClient;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

pub(crate) const SNAPSHOT_HISTORY: usize = 3;
pub(crate) const MAX_SNAPSHOT_NODES: usize = 50_000;
pub(crate) const PENDING_TTL_SECS: f64 = 24.0 * 3600.0;
pub(crate) const SENT_HERE_TTL_SECS: f64 = 2.0 * 3600.0;
pub(crate) const SHOT_RETENTION_DAYS: f64 = 7.0;
pub(crate) const WHATSAPP_URL: &str = "https://web.whatsapp.com/";

#[derive(Debug, Clone, Copy)]
pub(crate) struct ActionCtx<'a> {
    pub(crate) paths: &'a Paths,
    pub(crate) bench_name: &'a str,
    pub(crate) mission_name: &'a str,
}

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
pub(crate) struct MissionState {
    #[serde(default)]
    pub(crate) browser: String,
    #[serde(default)]
    pub(crate) tabs: BTreeMap<String, TabRecord>,
    /// Preserved across Chromium crashes/restarts so 24h `keep-tab` checkpoints are NEVER silently wiped!
    #[serde(default)]
    pub(crate) preserved_checkpoints: Vec<PendingCheckpoint>,
    #[serde(default)]
    pub(crate) last_action: Option<String>,
    #[serde(default)]
    pub(crate) last_updated: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct TabRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) opened_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) checkpoint: Option<CheckpointData>,
    #[serde(default)]
    pub(crate) frame: Vec<Value>,
    #[serde(default)]
    pub(crate) refs: HashMap<String, RefInfo>,
    #[serde(default)]
    pub(crate) snapshots: Vec<StoredSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) latest_snapshot: Option<String>,
    #[serde(default)]
    pub(crate) marks: HashMap<String, MarkInfo>,
    #[serde(default)]
    pub(crate) frame_refs: HashMap<String, FrameRefInfo>,
    #[serde(default)]
    pub(crate) popup_candidates: HashMap<String, Value>,
    #[serde(default)]
    pub(crate) used_backends: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CheckpointData {
    pub(crate) reason: String,
    pub(crate) next_step: String,
    pub(crate) at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RefInfo {
    pub(crate) backend: Option<i64>,
    pub(crate) role: String,
    pub(crate) node: String,
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) actionable: bool,
    #[serde(default)]
    pub(crate) name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MarkInfo {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) role: String,
    pub(crate) name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct FrameRefInfo {
    pub(crate) frame_id: String,
    pub(crate) availability: String,
    pub(crate) kind: String, // "local" | "oopif"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) oopif_target_id: Option<String>,
    pub(crate) url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredSnapshot {
    pub(crate) token: String,
    pub(crate) url: String,
    pub(crate) frame_id: String,
    pub(crate) items: Vec<Value>,
    pub(crate) refs: HashMap<String, RefInfo>,
}

/// Preserve valid 24h pending checkpoints whenever Chromium restarts with a new WebSocket URL.
pub(crate) fn reconcile_browser_restart(
    state: &mut MissionState,
    mission_name: &str,
    ws_url: &str,
    now: f64,
) -> bool {
    if !state.browser.is_empty() && state.browser != ws_url {
        for (tab, rec) in &state.tabs {
            if let Some(cp) = &rec.checkpoint
                && now - cp.at <= PENDING_TTL_SECS
            {
                state.preserved_checkpoints.push(PendingCheckpoint {
                    mission: mission_name.to_string(),
                    tab: tab.clone(),
                    reason: cp.reason.clone(),
                    next_step: cp.next_step.clone(),
                    at: cp.at,
                });
            }
        }
        state.tabs.clear();
        state.browser = ws_url.to_string();
        true
    } else {
        if state.browser.is_empty() {
            state.browser = ws_url.to_string();
        }
        false
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct MissionHeader {
    #[serde(default)]
    pub(crate) browser: String,
    #[serde(default)]
    pub(crate) tabs: BTreeMap<String, TabHeader>,
    #[serde(default)]
    pub(crate) preserved_checkpoints: Vec<PendingCheckpoint>,
    #[serde(default)]
    pub(crate) last_action: Option<String>,
    #[serde(default)]
    pub(crate) last_updated: f64,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct TabHeader {
    #[serde(default)]
    pub(crate) checkpoint: Option<CheckpointData>,
}

/// Parse only the lightweight mission header from a mission JSON file, letting `serde_json`
/// skip large stored AX snapshots/refs in-place without allocating them.
pub(crate) fn read_mission_header(path: &std::path::Path) -> Option<MissionHeader> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice::<MissionHeader>(&bytes).ok()
}

fn sort_checkpoints(checkpoints: &mut [PendingCheckpoint]) {
    checkpoints.sort_by(|a, b| {
        a.mission
            .cmp(&b.mission)
            .then_with(|| a.tab.cmp(&b.tab))
            .then_with(|| a.at.total_cmp(&b.at))
    });
}

/// Single-pass mission directory scan returning both active mission summaries and valid
/// 24h pending checkpoints while skipping snapshot bodies.
pub fn bench_mission_snapshot(
    paths: &Paths,
    bench_name: &str,
) -> (Vec<MissionSummary>, Vec<PendingCheckpoint>) {
    let dir = paths.bench_state(bench_name).join("web-missions");
    let Ok(rd) = fs::read_dir(&dir) else {
        return (Vec::new(), Vec::new());
    };
    let snap = bench::browser_snapshot(paths, bench_name);
    let current_browser = snap.ws_url.unwrap_or_default();
    let now = unix_now();
    let mut summaries = Vec::new();
    let mut checkpoints = Vec::new();

    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(mission) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(st) = read_mission_header(&p) else {
            continue;
        };
        let has_live_tabs =
            !current_browser.is_empty() && st.browser == current_browser && !st.tabs.is_empty();
        let mut has_pending = false;

        for (tab, rec) in &st.tabs {
            if let Some(cp) = &rec.checkpoint
                && now - cp.at <= PENDING_TTL_SECS
            {
                has_pending = true;
                checkpoints.push(PendingCheckpoint {
                    mission: mission.to_string(),
                    tab: tab.clone(),
                    reason: cp.reason.clone(),
                    next_step: cp.next_step.clone(),
                    at: cp.at,
                });
            }
        }
        for cp in &st.preserved_checkpoints {
            if now - cp.at <= PENDING_TTL_SECS {
                has_pending = true;
                checkpoints.push(cp.clone());
            }
        }

        if has_live_tabs || has_pending {
            summaries.push(MissionSummary {
                mission: mission.to_string(),
                tabs: if has_live_tabs { st.tabs.len() } else { 0 },
                has_pending,
                last_action: st.last_action,
            });
        }
    }
    summaries.sort_by(|a, b| a.mission.cmp(&b.mission));
    sort_checkpoints(&mut checkpoints);
    (summaries, checkpoints)
}

/// Summarize active missions for `bar.json` and `agent-bench list` (privacy-safe: NO URLs or titles).
pub fn live_mission_summaries(paths: &Paths, bench_name: &str) -> Vec<MissionSummary> {
    bench_mission_snapshot(paths, bench_name).0
}

pub fn pending_checkpoints(paths: &Paths, bench_name: &str) -> Vec<PendingCheckpoint> {
    let dir = paths.bench_state(bench_name).join("web-missions");
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let now = unix_now();
    let mut found = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(mission) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(st) = read_mission_header(&p) else {
            continue;
        };
        for (tab, rec) in &st.tabs {
            if let Some(cp) = &rec.checkpoint
                && now - cp.at <= PENDING_TTL_SECS
            {
                found.push(PendingCheckpoint {
                    mission: mission.to_string(),
                    tab: tab.clone(),
                    reason: cp.reason.clone(),
                    next_step: cp.next_step.clone(),
                    at: cp.at,
                });
            }
        }
        for cp in &st.preserved_checkpoints {
            if now - cp.at <= PENDING_TTL_SECS {
                found.push(cp.clone());
            }
        }
    }
    sort_checkpoints(&mut found);
    found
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
        let Some(st) = read_mission_header(&path) else {
            continue;
        };
        if let Some(tab) = st.tabs.keys().next() {
            return Ok((b, tab.clone()));
        }
    }
    bail!("Missão '{mission}' não tem aba ativa em nenhuma bancada aberta.")
}

pub(crate) fn other_mission_tabs(
    paths: &Paths,
    bench_name: &str,
    current_mission: &str,
) -> HashSet<String> {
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
        if let Some(st) = read_mission_header(&p) {
            for tid in st.tabs.keys() {
                owned.insert(tid.clone());
            }
        }
    }
    owned
}

pub(crate) fn resolve_mission_tab(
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
    bail!(
        "tab_required: informe --tab (missão tem {} abas vivas)",
        own_live.len()
    )
}

pub(crate) fn require_url(raw: &str) -> Result<String> {
    if raw == "about:blank" {
        return Ok(raw.to_string());
    }
    let parsed =
        url::Url::parse(raw).map_err(|_| anyhow!("url_invalid: use http/https ou about:blank"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        bail!("url_invalid: use http/https ou about:blank");
    }
    Ok(raw.to_string())
}

pub(crate) fn same_page(requested: &str, existing: &str) -> bool {
    if requested == WHATSAPP_URL {
        return existing.starts_with(WHATSAPP_URL);
    }
    requested == existing
}

pub(crate) fn page_hash(url_str: &str) -> Option<String> {
    let parsed = url::Url::parse(url_str).ok()?;
    let key = format!("{}://{}{}", parsed.scheme(), parsed.host_str()?, parsed.path());
    let mut h = Sha256::new();
    h.update(key.as_bytes());
    Some(format!("{:x}", h.finalize()))
}

pub(crate) fn check_sent_here(paths: &Paths, bench_name: &str, url_str: &str) -> bool {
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

pub(crate) async fn maybe_track_send_control(
    paths: &Paths,
    bench_name: &str,
    cdp: &mut CdpClient,
    sid: &str,
    tab_url: Option<&str>,
    label: &str,
) -> bool {
    let lower = label.to_lowercase();
    let looks_like_send = [
        "enviar",
        "send",
        "publicar",
        "publish",
        "pagar",
        "pay",
        "confirmar",
        "submit",
        "postar",
    ]
    .iter()
    .any(|w| lower.contains(w));
    if !looks_like_send {
        return false;
    }
    record_send_marker(paths, bench_name, cdp, sid, tab_url).await
}

pub(crate) async fn record_send_marker(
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
            .and_then(|v| {
                v.pointer("/result/value")
                    .and_then(|s| s.as_str())
                    .map(str::to_string)
            })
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

/// Private lifecycle audit log (NEVER stores URLs, page text, uploads or credentials!).
pub(crate) fn audit_event(
    ctx: ActionCtx<'_>,
    action: &str,
    outcome: &str,
    tab: Option<&str>,
    error_code: Option<&str>,
) {
    let path = ctx.paths.bench_state(ctx.bench_name).join("web-events.ndjson");
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() >= 2_000_000
    {
        let _ = fs::rename(&path, path.with_file_name("web-events.ndjson.1"));
    }
    let row = json!({
        "at": now_brt_iso(),
        "mission": ctx.mission_name,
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
