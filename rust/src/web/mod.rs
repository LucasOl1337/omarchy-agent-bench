pub mod cdp;

use crate::bench;
use crate::config::{
    MAX_AGENT_TABS, MAX_MISSION_TABS, Paths, atomic_write_private, ensure_private_dir,
    normalize_name, now_brt_iso, now_brt_stamp, unix_now, validate_name,
};
use crate::control::{FileLock, acquire_control, views_rpc};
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
    let dir = paths.bench_state(bench_name).join("web-missions");
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let snap = bench::browser_snapshot(paths, bench_name);
    let current_browser = snap.ws_url.unwrap_or_default();
    let now = unix_now();
    let mut out = Vec::new();

    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(mission) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(st) = serde_json::from_str::<MissionState>(&text) else {
            continue;
        };
        let has_live_tabs = !current_browser.is_empty() && st.browser == current_browser && !st.tabs.is_empty();
        let has_pending = st.tabs.values().any(|t| {
            t.checkpoint
                .as_ref()
                .is_some_and(|c| now - c.at <= PENDING_TTL_SECS)
        }) || st
            .preserved_checkpoints
            .iter()
            .any(|c| now - c.at <= PENDING_TTL_SECS);
        if has_live_tabs || has_pending {
            out.push(MissionSummary {
                mission: mission.to_string(),
                tabs: if has_live_tabs { st.tabs.len() } else { 0 },
                has_pending,
                last_action: st.last_action,
            });
        }
    }
    out.sort_by(|a, b| a.mission.cmp(&b.mission));
    out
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
        let Ok(st) = fs::read_to_string(&p)
            .ok()
            .and_then(|s| serde_json::from_str::<MissionState>(&s).ok())
            .ok_or(())
        else {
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
    let sid = cdp.attach(tab_id).await?;
    let _ = cdp.call("Page.bringToFront", json!({}), Some(&sid)).await;
    cdp.close().await;
    Ok(())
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
    let _ = views_rpc(paths, "status", &bench_name);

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
        state.tabs.clear();
        state.browser = ws_url.clone();
        browser_restarted = true;
    } else if state.browser.is_empty() {
        state.browser = ws_url.clone();
    }

    let mut cdp = CdpClient::connect(&ws_url).await?;
    let tab_arg = args.get("tab").and_then(|v| v.as_str()).map(str::to_string);
    audit_event(paths, &bench_name, &mission_name, &raw_action, "requested", tab_arg.as_deref(), None);

    let op_res = if raw_action == "batch" {
        execute_batch(paths, &mut cdp, &mut state, &bench_name, &mission_name, &args).await
    } else {
        execute_single(paths, &mut cdp, &mut state, &bench_name, &mission_name, &args).await
    };

    state.last_action = Some(raw_action.clone());
    state.last_updated = unix_now();
    let _ = atomic_write_private(&state_path, &serde_json::to_vec(&state)?);
    if matches!(raw_action.as_str(), "open" | "close" | "finish") {
        let _ = crate::control::views_rpc(paths, "refresh", "");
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
            Err(err)
        }
    }
}

/// Execute multiple web actions on ONE warm CDP WebSocket connection in a single turn!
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
        match execute_single(paths, cdp, state, bench_name, mission_name, &step_args).await {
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
) -> Result<Value> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("action_invalid"))?;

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
                .filter(|v| v.get("url").and_then(|u| u.as_str()) == Some("about:blank"))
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
                    let _ = cdp
                        .call("Target.closeTarget", json!({ "targetId": tab }), None)
                        .await;
                }
                state.tabs.remove(&tab);
                closed.push(tab);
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
            if live_pages.len() >= MAX_AGENT_TABS {
                bail!(
                    "tab_quota: {} pages already live in this browser (limit {})",
                    live_pages.len(),
                    MAX_AGENT_TABS
                );
            }
            let created = cdp
                .call(
                    "Target.createTarget",
                    json!({ "url": "about:blank", "newWindow": true }),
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
            let nav = cdp
                .call("Page.navigate", json!({ "url": url }), Some(&sid))
                .await?;
            if let Some(err) = nav.get("errorText").and_then(|v| v.as_str()) {
                bail!("navigation_failed: {err}");
            }
            // Brief auto-settle so immediate `observe` rarely hits blank/loading frames!
            wait_page_ready(cdp, &sid, Duration::from_millis(1200)).await;
            show_agent_cursor(paths, bench_name, cdp, &sid, mission_name, "abriu página", None, false).await;
            return Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }));
        }
        _ => {}
    }

    // Resolve tab (auto-select if mission owns exactly 1 live tab).
    let tab = resolve_mission_tab(state, &live_pages, args.get("tab").and_then(|v| v.as_str()))?;

    if action == "close" {
        let _ = cdp
            .call("Target.closeTarget", json!({ "targetId": tab }), None)
            .await;
        state.tabs.remove(&tab);
        return Ok(json!({ "tab": tab, "closed": true }));
    }

    if action == "popups" || action == "adopt" {
        return operate_popups(state, &live_pages, &tab, action, args);
    }

    let mut sid = cdp.attach(&tab).await?;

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
        wait_page_ready(cdp, &sid, Duration::from_millis(1200)).await;
        show_agent_cursor(paths, bench_name, cdp, &sid, mission_name, "navegou", None, false).await;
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
            tokio::time::sleep(Duration::from_millis(150)).await;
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
            show_agent_cursor(paths, bench_name, cdp, &sid, mission_name, "observando", None, false).await;
            observe_page(paths, bench_name, cdp, &sid, state, &tab, selected_frame_id.as_deref(), args).await
        }
        "read" => read_stored_snapshot(state, &tab, args),
        "screenshot" => take_screenshot(paths, bench_name, mission_name, cdp, &sid, state, &tab, args).await,
        "click" => smart_click(paths, bench_name, mission_name, cdp, &sid, state, &tab, args).await,
        "fill" => smart_fill(paths, bench_name, mission_name, cdp, &sid, state, &tab, args).await,
        "upload" => upload_files(cdp, &sid, state, &tab, args).await,
        "key" => {
            let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("");
            show_agent_cursor(paths, bench_name, cdp, &sid, mission_name, &format!("tecla {key}"), None, false).await;
            send_key(cdp, &sid, key).await?;
            if key == "Enter" {
                record_send_marker(paths, bench_name, cdp, &sid).await;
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

async fn wait_page_ready(cdp: &mut CdpClient, sid: &str, max_wait: Duration) {
    let deadline = tokio::time::Instant::now() + max_wait;
    while tokio::time::Instant::now() < deadline {
        if let Ok(res) = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": "document.readyState", "returnByValue": true }),
                Some(sid),
            )
            .await
            && matches!(
                res.pointer("/result/value").and_then(|v| v.as_str()),
                Some("interactive" | "complete")
            )
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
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
        let repeat_send = maybe_track_send_control(paths, bench_name, cdp, sid, &mark.name).await;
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

    // Check connected & clickable (auto-promotes StaticText nodes to parentElement and accepts SPA clickables!).
    let check = cdp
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
                    return { ok: true, clickable, rect: { x: r.left, y: r.top, w: r.width, h: r.height } };
                }"#,
                "returnByValue": true
            }),
            Some(sid),
        )
        .await?;
    let check_val = check.pointer("/result/value").cloned().unwrap_or_default();
    if check_val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        bail!("node_unavailable: elemento desconectado ou desabilitado; rode observe");
    }
    if !info.actionable && check_val.get("clickable").and_then(|v| v.as_bool()) != Some(true) {
        bail!("not_actionable: este elemento parece apenas texto; escolha o controle clicável ou use screenshot --marks");
    }

    let _ = cdp
        .call("DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": backend }), Some(sid))
        .await;

    let (min_x, max_x, min_y, max_y) = match cdp
        .call("DOM.getContentQuads", json!({ "backendNodeId": backend }), Some(sid))
        .await
        .ok()
        .and_then(|v| v.get("quads")?.as_array()?.first()?.as_array().cloned())
        .filter(|q| q.len() >= 8)
    {
        Some(first_quad) => {
            let xs = [0, 2, 4, 6].map(|i| first_quad[i].as_f64().unwrap_or(0.0));
            let ys = [1, 3, 5, 7].map(|i| first_quad[i].as_f64().unwrap_or(0.0));
            (
                xs.into_iter().fold(f64::INFINITY, f64::min),
                xs.into_iter().fold(f64::NEG_INFINITY, f64::max),
                ys.into_iter().fold(f64::INFINITY, f64::min),
                ys.into_iter().fold(f64::NEG_INFINITY, f64::max),
            )
        }
        None => {
            let rx = check_val.pointer("/rect/x").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let ry = check_val.pointer("/rect/y").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let rw = check_val.pointer("/rect/w").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let rh = check_val.pointer("/rect/h").and_then(|v| v.as_f64()).unwrap_or(0.0);
            if rw <= 0.0 || rh <= 0.0 {
                bail!("not_visible: elemento fora da área visível");
            }
            (rx, rx + rw, ry, ry + rh)
        }
    };

    // Multi-point probing (center first, then 4 interior quadrants) fixes false `target_obscured`!
    let w = max_x - min_x;
    let h = max_y - min_y;
    let candidates = [
        (min_x + w * 0.50, min_y + h * 0.50),
        (min_x + w * 0.25, min_y + h * 0.50),
        (min_x + w * 0.75, min_y + h * 0.50),
        (min_x + w * 0.50, min_y + h * 0.25),
        (min_x + w * 0.50, min_y + h * 0.75),
    ];

    let mut chosen: Option<(f64, f64)> = None;
    for (cx, cy) in candidates {
        let hit = cdp
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": obj_id,
                    "functionDeclaration": "function(x,y){const el=this.nodeType===1?this:this.parentElement; const e=this.ownerDocument.elementFromPoint(x,y); return !!e && !!el && (e===el || el.contains(e) || e.contains(el));}",
                    "arguments": [{ "value": cx }, { "value": cy }],
                    "returnByValue": true
                }),
                Some(sid),
            )
            .await?;
        if hit.pointer("/result/value").and_then(|v| v.as_bool()) == Some(true) {
            chosen = Some((cx, cy));
            break;
        }
    }
    let _ = cdp
        .call("Runtime.releaseObject", json!({ "objectId": obj_id }), Some(sid))
        .await;

    let Some((x, y)) = chosen else {
        bail!("target_obscured: elemento coberto por sobreposição/modal; faça screenshot --marks");
    };

    show_agent_cursor(paths, bench_name, cdp, sid, mission_name, "clicando", Some((x, y)), true).await;
    dispatch_mouse_click(cdp, sid, x, y).await?;
    if let Some(rec) = state.tabs.get_mut(tab) {
        rec.used_backends.push(backend);
    }
    let repeat_send = maybe_track_send_control(paths, bench_name, cdp, sid, &info.name).await;

    Ok(json!({
        "tab": tab,
        "effect": "dispatched",
        "repeat_send": repeat_send,
        "next": "observe",
    }))
}

/// Live multiplayer-style agent cursor + name/origin pill + bench mode badge inside Chromium.
/// Pure `pointer-events: none` DOM overlay: never blocks clicks or `elementFromPoint`, auto-fades,
/// and hides itself automatically during `Page.captureScreenshot`.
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
    // Keep the active agent window on top inside Openbox when observing in `agente` mode
    // so a second Chromium window never works invisibly behind an older tab!
    if mode == crate::control::ControlMode::Agente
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
                    cur.innerHTML = `<svg width="22" height="22" viewBox="0 0 24 24" style="display:block;filter:drop-shadow(0 2px 4px rgba(0,0,0,0.55));"><path d="M3 2l7.2 19.2 2.8-6.4 6.4-2.8L3 2z" fill="${{p.color}}" stroke="#0f172a" stroke-width="1.8" stroke-linejoin="round"/></svg><div class="__ab_tag__" style="position:absolute;left:18px;top:14px;white-space:nowrap;background:${{p.color}};color:#fff;font:700 11px/14px system-ui,-apple-system,sans-serif;padding:3px 9px;border-radius:999px;box-shadow:0 3px 10px rgba(0,0,0,0.45);border:1px solid rgba(255,255,255,0.28);"></div>`;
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

    // Glide the live agent cursor to the field being filled!
    if let Ok(rect_res) = cdp
        .call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": obj_id,
                "functionDeclaration": "function(){const r=this.getBoundingClientRect(); return {x:r.left+r.width/2, y:r.top+r.height/2};}",
                "returnByValue": true
            }),
            Some(sid),
        )
        .await
        && let (Some(cx), Some(cy)) = (
            rect_res.pointer("/result/value/x").and_then(|v| v.as_f64()),
            rect_res.pointer("/result/value/y").and_then(|v| v.as_f64()),
        )
    {
        show_agent_cursor(paths, bench_name, cdp, sid, mission_name, "preenchendo", Some((cx, cy)), true).await;
    }

    cdp.call("DOM.focus", json!({ "backendNodeId": backend }), Some(sid))
        .await?;
    // Select all + Backspace + insertText (preserves full UTF-8/Portuguese accents!)
    let sel = json!({ "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65, "modifiers": 2 });
    let mut down = sel.clone();
    down["type"] = json!("rawKeyDown");
    let mut up = sel;
    up["type"] = json!("keyUp");
    let _ = cdp.call("Input.dispatchKeyEvent", down, Some(sid)).await;
    let _ = cdp.call("Input.dispatchKeyEvent", up, Some(sid)).await;
    send_key(cdp, sid, "Backspace").await?;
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
    let _ = cdp
        .call("Runtime.releaseObject", json!({ "objectId": obj_id }), Some(sid))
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
    label: &str,
) -> bool {
    let lower = label.to_lowercase();
    let looks_like_send = ["enviar", "send", "publicar", "publish", "pagar", "pay", "confirmar", "submit", "postar"]
        .iter()
        .any(|w| lower.contains(w));
    if !looks_like_send {
        return false;
    }
    record_send_marker(paths, bench_name, cdp, sid).await
}

async fn record_send_marker(paths: &Paths, bench_name: &str, cdp: &mut CdpClient, sid: &str) -> bool {
    let url_str = cdp
        .call("Runtime.evaluate", json!({ "expression": "location.href", "returnByValue": true }), Some(sid))
        .await
        .ok()
        .and_then(|v| v.pointer("/result/value").and_then(|s| s.as_str()).map(str::to_string))
        .unwrap_or_default();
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
        "description": "Browser by mission inside an agent bench (v2 Rust). Supports auto-wait, smart SPA click, OOPIF iframes, Set-of-Marks (screenshot with marks:true -> click with mark), batch steps, and resilient checkpoints across browser restarts.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "bench": { "type": "string" },
                "mission": { "type": "string" },
                "action": {
                    "type": "string",
                    "enum": ["open", "tabs", "popups", "adopt", "frames", "observe", "read", "click", "fill", "upload", "key", "scroll", "navigate", "screenshot", "wait", "batch", "close", "hygiene", "finish", "whatsapp-state"]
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
                "dy": { "type": "number" }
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
