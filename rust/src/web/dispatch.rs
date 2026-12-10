use crate::bench;
use crate::config::{MAX_AGENT_TABS, MAX_MISSION_TABS, unix_now};
use crate::web::cdp::CdpClient;
use crate::web::interact::{
    action_key, action_scroll, action_wait, action_whatsapp_state, operate_popups,
    return_tab_to_standby, smart_click, smart_fill, smart_fill_secret, upload_files,
    wait_page_ready,
};
use crate::web::observe::{discover_frames, observe_page, read_stored_snapshot, take_screenshot};
use crate::web::overlay::show_agent_cursor;
use crate::web::state::{
    ActionCtx, CheckpointData, MissionState, TabRecord, other_mission_tabs, require_url,
    resolve_mission_tab, same_page,
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct BatchCache {
    pub(crate) tab: Option<String>,
    pub(crate) sid: Option<String>,
    pub(crate) tab_url: Option<String>,
}

impl BatchCache {
    pub(crate) fn reusable(
        &self,
        needs_target_scan: bool,
        requested_tab: Option<&str>,
    ) -> Option<(String, String, Option<String>)> {
        if needs_target_scan {
            return None;
        }
        let tab = self.tab.as_deref()?;
        let sid = self.sid.as_deref()?;
        if requested_tab.is_none() || requested_tab == Some(tab) {
            Some((tab.to_string(), sid.to_string(), self.tab_url.clone()))
        } else {
            None
        }
    }
}

/// Execute multiple web actions on ONE warm CDP WebSocket connection in a single turn!
/// Reuses the attached CDP target session across consecutive same-tab steps.
pub(crate) async fn execute_batch(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    state: &mut MissionState,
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
            obj.insert("bench".into(), json!(ctx.bench_name));
            obj.insert("mission".into(), json!(ctx.mission_name));
            if !obj.contains_key("tab")
                && let Some(ref t) = current_tab
            {
                obj.insert("tab".into(), json!(t));
            }
        }
        match execute_single(ctx, cdp, state, &step_args, Some(&mut cache)).await {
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

struct AttachedTab {
    tab: String,
    sid: String,
    tab_url: Option<String>,
    live_all: HashMap<String, Value>,
}

enum SessionResolution {
    EarlyReturn(Value),
    Attached(AttachedTab),
}

pub(crate) async fn execute_single(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    state: &mut MissionState,
    args: &Value,
    mut batch_cache: Option<&mut BatchCache>,
) -> Result<Value> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("action_invalid"))?;

    let attached = match resolve_or_run_tab_action(
        ctx,
        cdp,
        state,
        action,
        args,
        batch_cache.as_deref_mut(),
    )
    .await?
    {
        SessionResolution::EarlyReturn(val) => return Ok(val),
        SessionResolution::Attached(a) => a,
    };

    let tab = attached.tab;
    let mut sid = attached.sid;
    let tab_url = attached.tab_url;
    let live_all = attached.live_all;

    match action {
        "whatsapp-state" => return action_whatsapp_state(cdp, &sid, &tab).await,
        "navigate" => return handle_navigate(ctx, cdp, state, &sid, &tab, args, batch_cache).await,
        "wait" => return action_wait(cdp, &sid, &tab, args).await,
        "frames" => return discover_frames(cdp, &sid, &live_all, state, &tab).await,
        _ => {}
    }

    let selected_frame_id = resolve_frame_session(cdp, state, &tab, args, &mut sid).await?;

    match action {
        "observe" => {
            observe_page(
                ctx,
                cdp,
                &sid,
                state,
                &tab,
                selected_frame_id.as_deref(),
                args,
            )
            .await
        }
        "read" => read_stored_snapshot(state, &tab, args),
        "screenshot" => take_screenshot(ctx, cdp, &sid, state, &tab, args).await,
        "click" => smart_click(ctx, cdp, &sid, state, &tab, tab_url.as_deref(), args).await,
        "fill" => smart_fill(ctx, cdp, &sid, state, &tab, args).await,
        "fill-secret" => smart_fill_secret(ctx, cdp, &sid, state, &tab, args).await,
        "upload" => upload_files(cdp, &sid, state, &tab, args).await,
        "key" => action_key(ctx, cdp, &sid, &tab, tab_url.as_deref(), args).await,
        "scroll" => action_scroll(ctx, cdp, &sid, &tab, args).await,
        other => bail!("action_invalid: {other}"),
    }
}

async fn resolve_or_run_tab_action(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    state: &mut MissionState,
    action: &str,
    args: &Value,
    mut batch_cache: Option<&mut BatchCache>,
) -> Result<SessionResolution> {
    let needs_target_scan = matches!(
        action,
        "tabs" | "hygiene" | "finish" | "open" | "close" | "popups" | "adopt" | "frames"
    );
    let requested_tab = args.get("tab").and_then(|v| v.as_str());

    if let Some((tab, sid, tab_url)) = batch_cache
        .as_deref()
        .and_then(|c| c.reusable(needs_target_scan, requested_tab))
    {
        return Ok(SessionResolution::Attached(AttachedTab {
            tab,
            sid,
            tab_url,
            live_all: HashMap::new(),
        }));
    }

    if let Some(c) = batch_cache.as_deref_mut()
        && needs_target_scan
    {
        *c = BatchCache::default();
    }

    let (live_all, live_pages) = scan_live_targets(cdp).await?;

    match action {
        "tabs" => return Ok(SessionResolution::EarlyReturn(handle_tabs(state, &live_pages))),
        "hygiene" => return Ok(SessionResolution::EarlyReturn(handle_hygiene(state, &live_pages))),
        "finish" => {
            let val = handle_finish(ctx, cdp, state, &live_pages, args).await?;
            return Ok(SessionResolution::EarlyReturn(val));
        }
        "open" => {
            let val = handle_open(ctx, cdp, state, &live_pages, args, batch_cache).await?;
            return Ok(SessionResolution::EarlyReturn(val));
        }
        _ => {}
    }

    // Resolve tab (auto-select if mission owns exactly 1 live tab).
    let tab = resolve_mission_tab(state, &live_pages, requested_tab)?;

    if action == "close" {
        let val = handle_close(ctx, cdp, state, &live_pages, &tab).await?;
        return Ok(SessionResolution::EarlyReturn(val));
    }

    if action == "popups" || action == "adopt" {
        let val = operate_popups(state, &live_pages, &tab, action, args)?;
        return Ok(SessionResolution::EarlyReturn(val));
    }

    let sid = cdp.attach(&tab).await?;
    let tab_url = live_pages
        .get(&tab)
        .and_then(|info| info.get("url"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    if let Some(c) = batch_cache {
        c.tab = Some(tab.clone());
        c.sid = Some(sid.clone());
        c.tab_url = tab_url.clone();
    }
    Ok(SessionResolution::Attached(AttachedTab {
        tab,
        sid,
        tab_url,
        live_all,
    }))
}

async fn scan_live_targets(
    cdp: &mut CdpClient,
) -> Result<(HashMap<String, Value>, HashMap<String, Value>)> {
    let targets_raw = cdp
        .call("Target.getTargets", json!({}), None)
        .await?
        .get("targetInfos")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut live_all: HashMap<String, Value> = HashMap::with_capacity(targets_raw.len());
    let mut live_pages: HashMap<String, Value> = HashMap::new();
    for info in targets_raw {
        if let Some(tid) = info.get("targetId").and_then(|v| v.as_str()) {
            let tid_owned = tid.to_string();
            if info.get("type").and_then(|v| v.as_str()) == Some("page") {
                live_pages.insert(tid_owned.clone(), info.clone());
            }
            live_all.insert(tid_owned, info);
        }
    }
    Ok((live_all, live_pages))
}

fn handle_tabs(state: &mut MissionState, live_pages: &HashMap<String, Value>) -> Value {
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
    json!({ "tabs": tabs, "closed": closed })
}

fn handle_hygiene(state: &MissionState, live_pages: &HashMap<String, Value>) -> Value {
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
    json!({
        "pages": live_pages.len(),
        "blank": blank,
        "own_tabs": own,
        "mission_limit": MAX_MISSION_TABS,
        "browser_limit": MAX_AGENT_TABS,
    })
}

async fn handle_finish(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    state: &mut MissionState,
    live_pages: &HashMap<String, Value>,
    args: &Value,
) -> Result<Value> {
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
                return_tab_to_standby(ctx.paths, ctx.bench_name, cdp, &tab).await;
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
    let other_owned = other_mission_tabs(ctx.paths, ctx.bench_name, ctx.mission_name);
    let mut converted_one_standby = false;
    for (tid, info) in live_pages {
        if closed.contains(tid) || keep.contains(tid) || other_owned.contains(tid) {
            continue;
        }
        let u = info.get("url").and_then(|v| v.as_str()).unwrap_or("");
        if u == "about:blank" {
            if !converted_one_standby && remaining_live <= 1 {
                return_tab_to_standby(ctx.paths, ctx.bench_name, cdp, tid).await;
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
    Ok(json!({
        "closed": closed,
        "kept": kept_vec,
        "complete": kept_vec.is_empty(),
    }))
}

async fn handle_open(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    state: &mut MissionState,
    live_pages: &HashMap<String, Value>,
    args: &Value,
    batch_cache: Option<&mut BatchCache>,
) -> Result<Value> {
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
    let other_owned = other_mission_tabs(ctx.paths, ctx.bench_name, ctx.mission_name);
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
    show_agent_cursor(ctx, cdp, &sid, "abriu página", None, false).await;
    if let Some(c) = batch_cache {
        c.tab = Some(tab.clone());
        c.sid = Some(sid);
        c.tab_url = Some(url);
    }
    Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }))
}

async fn handle_close(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    state: &mut MissionState,
    live_pages: &HashMap<String, Value>,
    tab: &str,
) -> Result<Value> {
    if live_pages.len() <= 1 {
        return_tab_to_standby(ctx.paths, ctx.bench_name, cdp, tab).await;
    } else {
        let _ = cdp
            .call("Target.closeTarget", json!({ "targetId": tab }), None)
            .await;
    }
    state.tabs.remove(tab);
    Ok(json!({ "tab": tab, "closed": true }))
}

async fn handle_navigate(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    state: &mut MissionState,
    sid: &str,
    tab: &str,
    args: &Value,
    batch_cache: Option<&mut BatchCache>,
) -> Result<Value> {
    let url = require_url(args.get("url").and_then(|v| v.as_str()).unwrap_or(""))?;
    if let Some(rec) = state.tabs.get_mut(tab) {
        rec.refs.clear();
        rec.marks.clear();
        rec.used_backends.clear();
    }
    let nav = cdp
        .call("Page.navigate", json!({ "url": url }), Some(sid))
        .await?;
    if let Some(err) = nav.get("errorText").and_then(|v| v.as_str()) {
        bail!("navigation_failed: {err}");
    }
    wait_page_ready(cdp, sid, Duration::from_millis(1200), Some(&url)).await;
    show_agent_cursor(ctx, cdp, sid, "navegou", None, false).await;
    if let Some(c) = batch_cache {
        c.tab_url = Some(url);
    }
    Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }))
}

async fn resolve_frame_session(
    cdp: &mut CdpClient,
    state: &MissionState,
    tab: &str,
    args: &Value,
    sid: &mut String,
) -> Result<Option<String>> {
    let Some(fref) = args.get("frame").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    let info = state
        .tabs
        .get(tab)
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
        *sid = cdp.attach(oopif_tid).await?;
        Ok(None)
    } else {
        Ok(Some(info.frame_id))
    }
}
