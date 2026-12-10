use crate::bench;
use crate::config::{Paths, atomic_write_private, normalize_name, unix_now};
use crate::web::cdp::CdpClient;
use crate::web::state::MissionState;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::time::Duration;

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
pub(crate) struct StageSlot {
    mission: String,
    tab: String,
    window_id: i64,
    rect: TileRect,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct StageLayoutCache {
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
                    TileRect {
                        left: 0,
                        top: 0,
                        width: w0,
                        height: h,
                    },
                    TileRect {
                        left: w0 + gap,
                        top: 0,
                        width: w1,
                        height: h,
                    },
                ]
            } else {
                let h0 = (h - gap) / 2;
                let h1 = h - gap - h0;
                vec![
                    TileRect {
                        left: 0,
                        top: 0,
                        width: w,
                        height: h0,
                    },
                    TileRect {
                        left: 0,
                        top: h0 + gap,
                        width: w,
                        height: h1,
                    },
                ]
            }
        }
        3 => {
            if w >= 2200 {
                let w0 = (w - 2 * gap) / 3;
                let w1 = w0;
                let w2 = w - 2 * gap - w0 - w1;
                vec![
                    TileRect {
                        left: 0,
                        top: 0,
                        width: w0,
                        height: h,
                    },
                    TileRect {
                        left: w0 + gap,
                        top: 0,
                        width: w1,
                        height: h,
                    },
                    TileRect {
                        left: w0 + w1 + 2 * gap,
                        top: 0,
                        width: w2,
                        height: h,
                    },
                ]
            } else {
                let w0 = (w - gap) / 2;
                let w1 = w - gap - w0;
                let h0 = (h - gap) / 2;
                let h1 = h - gap - h0;
                vec![
                    TileRect {
                        left: 0,
                        top: 0,
                        width: w0,
                        height: h0,
                    },
                    TileRect {
                        left: w0 + gap,
                        top: 0,
                        width: w1,
                        height: h0,
                    },
                    TileRect {
                        left: 0,
                        top: h0 + gap,
                        width: w,
                        height: h1,
                    },
                ]
            }
        }
        _ => {
            let w0 = (w - gap) / 2;
            let w1 = w - gap - w0;
            let h0 = (h - gap) / 2;
            let h1 = h - gap - h0;
            vec![
                TileRect {
                    left: 0,
                    top: 0,
                    width: w0,
                    height: h0,
                },
                TileRect {
                    left: w0 + gap,
                    top: 0,
                    width: w1,
                    height: h0,
                },
                TileRect {
                    left: 0,
                    top: h0 + gap,
                    width: w0,
                    height: h1,
                },
                TileRect {
                    left: w0 + gap,
                    top: h0 + gap,
                    width: w1,
                    height: h1,
                },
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

pub(crate) fn stage_slot_count(paths: &Paths, bench_name: &str) -> usize {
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
pub(crate) async fn sync_stage_layout(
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
                    && (current_browser.is_empty()
                        || st.browser.is_empty()
                        || st.browser == current_browser)
                    && let Some(live_tid) = st.tabs.keys().rev().find(|t| live_page_ids.contains(*t))
                    && fallback_mission
                        .as_ref()
                        .is_none_or(|(ts, _, _)| st.last_updated > *ts)
                {
                    fallback_mission =
                        Some((st.last_updated, m_name.to_string(), live_tid.clone()));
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

    for ((mission, tid, wid, _), rect) in stage_entries.into_iter().zip(rects) {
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
    let changed =
        sync_stage_layout(paths, &bench_name, &ws_url, &mut cdp, None, None, force).await?;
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
