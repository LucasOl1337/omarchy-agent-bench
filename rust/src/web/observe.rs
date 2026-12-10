use crate::config::{Paths, ensure_private_dir, now_brt_stamp, unix_now};
use crate::web::cdp::CdpClient;
use crate::web::state::{
    ActionCtx, FrameRefInfo, MAX_SNAPSHOT_NODES, MarkInfo, MissionState, RefInfo,
    SHOT_RETENTION_DAYS, SNAPSHOT_HISTORY, StoredSnapshot, check_sent_here,
};
use anyhow::{Result, anyhow, bail};
use base64::Engine;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[inline]
fn is_action_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "combobox"
            | "checkbox"
            | "radio"
            | "switch"
            | "menuitem"
            | "tab"
            | "slider"
            | "spinbutton"
            | "option"
            | "treeitem"
    )
}

#[inline]
fn is_region_role(role: &str) -> bool {
    matches!(
        role,
        "RootWebArea"
            | "main"
            | "navigation"
            | "region"
            | "article"
            | "complementary"
            | "form"
            | "dialog"
            | "banner"
            | "contentinfo"
            | "list"
            | "group"
    )
}

/// Case-insensitive substring check against an already-lowercased `needle_lower`.
/// Zero heap allocations: ASCII fast path compares bytes directly; Unicode uses `scratch`.
fn contains_lowercased(haystack: &str, needle_lower: &str, scratch: &mut String) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.len() < needle_lower.len() && haystack.is_ascii() {
        return false;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let nb = needle_lower.as_bytes();
        let first = nb[0];
        let hb = haystack.as_bytes();
        let n = nb.len();
        if n > hb.len() {
            return false;
        }
        let end = hb.len() - n;
        let mut i = 0;
        while i <= end {
            if hb[i].to_ascii_lowercase() == first && hb[i..i + n].eq_ignore_ascii_case(nb) {
                return true;
            }
            i += 1;
        }
        return false;
    }
    scratch.clear();
    for ch in haystack.chars() {
        for lc in ch.to_lowercase() {
            scratch.push(lc);
        }
    }
    scratch.contains(needle_lower)
}

fn value_fields_match(val: &Value, needle_lower: &str, scratch: &mut String) -> bool {
    match val {
        Value::String(s) => contains_lowercased(s, needle_lower, scratch),
        Value::Bool(b) => (if *b { "true" } else { "false" }).contains(needle_lower),
        Value::Null => "null".contains(needle_lower),
        Value::Number(num) => {
            scratch.clear();
            let _ = write!(scratch, "{num}");
            scratch.contains(needle_lower)
        }
        Value::Array(arr) => arr.iter().any(|v| value_fields_match(v, needle_lower, scratch)),
        Value::Object(map) => map.iter().any(|(k, v)| {
            contains_lowercased(k, needle_lower, scratch)
                || value_fields_match(v, needle_lower, scratch)
        }),
    }
}

/// Check whether a JSON item matches `query_lower` with the same semantics as
/// `item.to_string().to_lowercase().contains(query_lower)`, without per-item JSON serialization.
pub(crate) fn item_matches_query(
    item: &Value,
    query_lower: &str,
    scratch: &mut String,
    json_buf: &mut String,
) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let needs_raw_json = query_lower
        .bytes()
        .any(|b| matches!(b, b'"' | b':' | b'{' | b'}' | b'[' | b']' | b',' | b'\\'));
    if !needs_raw_json {
        return value_fields_match(item, query_lower, scratch);
    }
    json_buf.clear();
    let _ = write!(json_buf, "{item}");
    contains_lowercased(json_buf, query_lower, scratch)
}

/// Filter and paginate AX items in a single pass, cloning ONLY the `<= limit` returned items.
pub(crate) fn filter_and_paginate_items(
    items: &[Value],
    query_lower: &str,
    offset: usize,
    limit: usize,
) -> (usize, Vec<Value>, Option<usize>) {
    if query_lower.is_empty() {
        let total = items.len();
        let slice = items.iter().skip(offset).take(limit).cloned().collect();
        let next_offset = if offset.saturating_add(limit) < total {
            Some(offset + limit)
        } else {
            None
        };
        return (total, slice, next_offset);
    }
    let mut total = 0usize;
    let mut slice = Vec::with_capacity(limit.min(items.len()));
    let mut scratch = String::with_capacity(128);
    let mut json_buf = String::new();
    for item in items {
        if item_matches_query(item, query_lower, &mut scratch, &mut json_buf) {
            if total >= offset && slice.len() < limit {
                slice.push(item.clone());
            }
            total += 1;
        }
    }
    let next_offset = if offset.saturating_add(limit) < total {
        Some(offset + limit)
    } else {
        None
    };
    (total, slice, next_offset)
}

pub(crate) async fn discover_frames(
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

pub(crate) fn parse_ax_nodes(
    nodes: &[Value],
    token: &str,
) -> (Vec<Value>, HashMap<String, RefInfo>) {
    let est = nodes.len() / 2;
    let mut items = Vec::with_capacity(est);
    let mut refs = HashMap::with_capacity(est);

    for n in nodes {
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
        let is_std_action = is_action_role(role);
        let is_region = is_region_role(role);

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

    (items, refs)
}

pub(crate) async fn observe_page(
    ctx: ActionCtx<'_>,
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
        let mut ax = cdp
            .call("Accessibility.getFullAXTree", ax_params.clone(), Some(sid))
            .await?;
        nodes = ax
            .get_mut("nodes")
            .and_then(|v| v.as_array_mut())
            .map(std::mem::take)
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
    let cur_frame_id = frame_id.map(str::to_string).unwrap_or_else(|| {
        tree.pointer("/frame/id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    });

    let token = format!("{:016x}", rand::random::<u64>());
    let (items, refs) = parse_ax_nodes(&nodes, &token);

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

    let (filtered_total, page_slice, next_offset) =
        filter_and_paginate_items(&items, &query, offset, limit);
    let snapshot_total = items.len();

    let sent_here = check_sent_here(ctx.paths, ctx.bench_name, &url);

    let snapshot = StoredSnapshot {
        token: token.clone(),
        url: url.clone(),
        frame_id: cur_frame_id.clone(),
        items,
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
        "total": filtered_total,
        "snapshot_total": snapshot_total,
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

pub(crate) fn diff_snapshots(
    prev: &StoredSnapshot,
    curr: &StoredSnapshot,
    query: &str,
) -> (Vec<Value>, Value) {
    let mut scratch = String::with_capacity(128);
    let mut json_buf = String::new();
    let mut old: HashMap<&str, &Value> = HashMap::with_capacity(prev.items.len());
    for item in &prev.items {
        if item_matches_query(item, query, &mut scratch, &mut json_buf)
            && let Some(id) = item.get("id").and_then(|v| v.as_str())
        {
            old.insert(id, item);
        }
    }
    let mut new: HashMap<&str, &Value> = HashMap::with_capacity(curr.items.len());
    for item in &curr.items {
        if item_matches_query(item, query, &mut scratch, &mut json_buf)
            && let Some(id) = item.get("id").and_then(|v| v.as_str())
        {
            new.insert(id, item);
        }
    }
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

pub(crate) fn read_stored_snapshot(state: &MissionState, tab: &str, args: &Value) -> Result<Value> {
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

    let (total, slice, next_offset) =
        filter_and_paginate_items(&snap.items, &query, offset, limit);
    Ok(json!({
        "tab": tab,
        "url": snap.url,
        "snapshot": snap.token,
        "source": "stored",
        "mode": "full",
        "total": total,
        "snapshot_total": snap.items.len(),
        "items": slice,
        "next_offset": next_offset,
    }))
}

/// Set-of-Marks screenshot (`--marks`): overlays temporary numbered badges `[1] [2] ...`
/// on every visible interactive element, captures PNG, and cleans up immediately!
pub(crate) async fn take_screenshot(
    ctx: ActionCtx<'_>,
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

    let cap = cap_res?;
    let img_b64 = cap
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("screenshot_failed: sem dados PNG"))?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(img_b64)?;
    let out_path = resolve_screenshot_path(
        ctx.paths,
        ctx.bench_name,
        ctx.mission_name,
        args.get("output").and_then(|v| v.as_str()),
    )?;
    let final_path = write_unique_file(&out_path, &bytes)?;

    let mut resp = json!({ "tab": tab, "path": final_path.to_string_lossy() });
    if with_marks {
        resp["marks"] = Value::Object(marks_out);
    }
    Ok(resp)
}

pub(crate) fn resolve_screenshot_path(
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
    } else if p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .as_deref()
        != Some("png")
    {
        let mut s = p.into_os_string();
        s.push(".png");
        p = PathBuf::from(s);
    }
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(p)
}

pub(crate) fn write_unique_file(base: &Path, data: &[u8]) -> Result<PathBuf> {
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
