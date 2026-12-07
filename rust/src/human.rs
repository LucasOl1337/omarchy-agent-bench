use crate::bench;
use crate::config::{BenchConfig, Paths, resolve_layout, resolve_layout_for_bench};
use crate::control::views_rpc;
use crate::hypr;
use crate::profiles::ProfileCatalog;
use anyhow::Result;
use serde_json::{Value, json};
use std::process::{Command, Stdio};

pub fn notify_sync(title: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args([
            "-t",
            "1800",
            "-h",
            "string:x-canonical-private-synchronous:agent-bench-control",
            "-a",
            "Bancada",
            title,
            body,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Visit the agents' Station (all 3 monitors at once!) or a specific bench / workspace slot.
pub fn visit(paths: &Paths, cfg: &BenchConfig, target: Option<&str>) -> Result<Value> {
    let live_mons: Vec<(String, u32, u32, String)> = hypr::monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.name, m.width, m.height, m.description))
        .collect();
    let layout = resolve_layout(paths, cfg, &live_mons);

    // Default (`agent-bench visit` with no target): jump straight to Station 8 (all 3 monitors).
    let Some(raw) = target.filter(|s| !s.is_empty() && *s != "station") else {
        if let Some(st) = layout.station {
            hypr::switch_station(st, &layout.workspaces)?;
            return Ok(json!({ "visited": true, "station": st, "workspaces": layout.workspaces }));
        }
        hypr::focus_workspace(layout.vault_workspace)?;
        return Ok(json!({ "visited": true, "workspace": layout.vault_workspace }));
    };

    // Numeric target: workspace id or slot
    if let Ok(num) = raw.parse::<i32>() {
        if let Some(st) = layout.station
            && num == st as i32
        {
            hypr::switch_station(st, &layout.workspaces)?;
            return Ok(json!({ "visited": true, "station": st, "workspaces": layout.workspaces }));
        }
        hypr::focus_workspace(num)?;
        return Ok(json!({ "visited": true, "workspace": num }));
    }

    // Named bench target: ensure viewer, switch to its Station/workspace, focus its window & enable coop.
    let view = views_rpc(paths, "ensure", raw)?;
    let bench_layout = resolve_layout_for_bench(paths, cfg, raw, &layout, &live_mons);
    if let Some(st) = bench_layout.station {
        hypr::switch_station(st, &bench_layout.workspaces)?;
    } else if let Some(ws) = view.get("workspace").and_then(|v| v.as_i64()) {
        hypr::focus_workspace(ws as i32)?;
    }
    if let Some(pid) = view.get("viewer_pid").and_then(|v| v.as_i64())
        && let Ok(all) = hypr::clients()
        && let Some(win) = all.into_iter().find(|c| c.pid == pid as i32 && c.class == "Vncviewer")
    {
        let _ = hypr::focus_window(&win.address);
    }
    let coop = views_rpc(paths, "coop", raw)?;
    Ok(json!({ "visited": true, "bench": raw, "view": coop }))
}

/// Toggle `Super+Alt+A` between `humano` (agent paused) and `coop` (human + agent together)
/// with instant synchronous desktop notification.
pub fn toggle_control(paths: &Paths, target: &str) -> Result<Value> {
    let reply = views_rpc(paths, "toggle-control", target)?;
    let name = reply.get("name").and_then(|v| v.as_str()).unwrap_or(target);
    let mode = reply.get("mode").and_then(|v| v.as_str()).unwrap_or("coop");
    if mode == "humano" {
        notify_sync(
            &format!("Bancada {name} · Pausada"),
            "Controle só com você. Super+Alt+A volta para coop; sair da Station devolve ao agente.",
        );
    } else {
        notify_sync(
            &format!("Bancada {name} · Coop"),
            "Você e o agente mexem juntos. Super+Alt+A pausa o agente.",
        );
    }
    Ok(reply)
}

/// Focus an exact mission tab inside `cofre` (or another bench) via CDP `Page.bringToFront`,
/// then bring the user straight to its viewer — zero blind Alt+Tab!
pub async fn focus_mission(
    paths: &Paths,
    cfg: &BenchConfig,
    mission: &str,
    bench_opt: Option<&str>,
) -> Result<Value> {
    let (bench_name, tab_id) = crate::web::find_mission_tab(paths, mission, bench_opt)?;
    crate::web::bring_tab_to_front(paths, &bench_name, &tab_id).await?;
    let visited = visit(paths, cfg, Some(&bench_name))?;
    notify_sync(
        &format!("Missão {mission}"),
        &format!("Janela trazida para frente em {bench_name} (coop ativo)."),
    );
    Ok(json!({
        "focused": true,
        "bench": bench_name,
        "mission": mission,
        "tab": tab_id,
        "visit": visited,
    }))
}

/// Pull a bench viewer temporarily to the user's current Station (`peek`) or send it back to Station 8.
pub fn peek(paths: &Paths, bench_name: &str) -> Result<Value> {
    let reply = views_rpc(paths, "peek", bench_name)?;
    let peeked = reply.get("peeked").and_then(|v| v.as_bool()).unwrap_or(false);
    if peeked {
        notify_sync(
            &format!("Espiando {bench_name}"),
            "Janela trazida para sua Station atual. Rode peek de novo para devolver.",
        );
    } else {
        notify_sync(
            &format!("Bancada {bench_name} devolvida"),
            "Viewer retornou para a Station dos agentes.",
        );
    }
    Ok(reply)
}

/// Smart `Super+W` (`close-here`):
/// - On a regular human window: closes that window normally.
/// - On a disposable bench viewer: stops the bench (and cleans ephemeral profile).
/// - On a persistent profile (`cofre` or catalog profile): closes only the viewer/browser safely without losing logins.
pub fn close_here(paths: &Paths) -> Result<Value> {
    let win = hypr::active_window().unwrap_or_default();
    if win.class == "Vncviewer"
        && let Some(name) = win
            .title
            .strip_prefix("Bancada dos agentes — ")
            .and_then(|s| s.strip_suffix(" - TigerVNC"))
    {
        let catalog = ProfileCatalog::load(paths);
        if catalog.is_persistent(name) {
            if name != crate::config::VAULT {
                let _ = bench::close_browser(paths, name);
            }
            let _ = hypr::close_active_window();
            return Ok(json!({ "released": name, "profile_preserved": true }));
        }
        bench::stop(paths, name, false)?;
        return Ok(json!({ "stopped": name }));
    }
    hypr::close_active_window()?;
    Ok(json!({ "closed": "window" }))
}
