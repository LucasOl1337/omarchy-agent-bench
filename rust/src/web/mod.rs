pub mod cdp;
pub(crate) mod dispatch;
pub(crate) mod interact;
pub(crate) mod observe;
mod overlay;
pub(crate) mod state;
pub(crate) mod tiling;

pub use state::{
    bench_mission_snapshot, find_mission_tab, live_mission_summaries, pending_checkpoints,
};
pub use tiling::tile_bench;

#[cfg(test)]
pub(crate) use interact::validate_secret_origin;
#[cfg(test)]
pub(crate) use tiling::{TileRect, compute_tile_rects};

use crate::bench;
use crate::config::{
    Paths, atomic_write_private, ensure_private_dir, normalize_name, unix_now, validate_name,
};
use crate::control::{FileLock, acquire_control};
use crate::profiles::ProfileCatalog;
use crate::web::cdp::CdpClient;
use crate::web::dispatch::{execute_batch, execute_single};
use crate::web::state::{ActionCtx, MissionState, audit_event, reconcile_browser_restart};
use crate::web::tiling::sync_stage_layout;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::fs;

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

    let missions_dir = paths.bench_state(&bench_name).join("web-missions");
    ensure_private_dir(&missions_dir)?;
    let _web_lock = FileLock::exclusive(&missions_dir.join("web.lock"))?;
    let state_path = missions_dir.join(format!("{mission_name}.json"));

    let mut state: MissionState = fs::read_to_string(&state_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    // Resilient browser restart handling: NEVER silently wipe pending checkpoints!
    let browser_restarted =
        reconcile_browser_restart(&mut state, &mission_name, &ws_url, unix_now());

    let ctx = ActionCtx {
        paths,
        bench_name: &bench_name,
        mission_name: &mission_name,
    };

    let mut cdp = CdpClient::connect(&ws_url).await?;
    let tab_arg = args.get("tab").and_then(|v| v.as_str()).map(str::to_string);
    audit_event(ctx, &raw_action, "requested", tab_arg.as_deref(), None);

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
        execute_batch(ctx, &mut cdp, &mut state, &args).await
    } else {
        execute_single(ctx, &mut cdp, &mut state, &args, None).await
    };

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
    if matches!(raw_action.as_str(), "open" | "close" | "finish") {
        let _ = crate::control::views_rpc(paths, "bar", "");
    }
    cdp.close().await;

    match op_res {
        Ok(mut val) => {
            audit_event(
                ctx,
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
                ctx,
                &raw_action,
                "error_reconcile",
                tab_arg.as_deref(),
                Some(err_code),
            );
            Err(err)
        }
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
