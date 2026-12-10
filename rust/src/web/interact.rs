use crate::bench;
use crate::config::Paths;
use crate::web::cdp::CdpClient;
use crate::web::overlay::show_agent_cursor;
use crate::web::state::{
    ActionCtx, MissionState, TabRecord, maybe_track_send_control, record_send_marker,
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

pub(crate) async fn return_tab_to_standby(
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

pub(crate) async fn wait_page_ready(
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

pub(crate) async fn action_whatsapp_state(
    cdp: &mut CdpClient,
    sid: &str,
    tab: &str,
) -> Result<Value> {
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
        .call(
            "Runtime.evaluate",
            json!({ "expression": expr, "returnByValue": true }),
            Some(sid),
        )
        .await?;
    let st = eval
        .pointer("/result/value")
        .and_then(|v| v.as_str())
        .unwrap_or("loading");
    Ok(json!({ "tab": tab, "state": st }))
}

pub(crate) async fn action_wait(
    cdp: &mut CdpClient,
    sid: &str,
    tab: &str,
    args: &Value,
) -> Result<Value> {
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
                    Some(sid),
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
                    Some(sid),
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
    Ok(json!({ "tab": tab, "matched": matched, "waited": true }))
}

pub(crate) async fn action_key(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    sid: &str,
    tab: &str,
    tab_url: Option<&str>,
    args: &Value,
) -> Result<Value> {
    let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("");
    show_agent_cursor(ctx, cdp, sid, &format!("tecla {key}"), None, false).await;
    send_key(cdp, sid, key).await?;
    if key == "Enter" {
        record_send_marker(ctx.paths, ctx.bench_name, cdp, sid, tab_url).await;
    }
    Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }))
}

pub(crate) async fn action_scroll(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    sid: &str,
    tab: &str,
    args: &Value,
) -> Result<Value> {
    let metrics = cdp
        .call("Page.getLayoutMetrics", json!({}), Some(sid))
        .await?;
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
    show_agent_cursor(ctx, cdp, sid, "rolando", Some((x, y)), false).await;
    cdp.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy }),
        Some(sid),
    )
    .await?;
    Ok(json!({ "tab": tab, "effect": "dispatched", "next": "observe" }))
}

/// Smart click:
/// 1) Supports Set-of-Marks `--mark N` directly;
/// 2) Accepts DOM-backed SPA clickable elements (not just 12 rigid ARIA roles);
/// 3) Multi-point hit-test across the element box if center pixel is obscured by SVG/overlay!
pub(crate) async fn smart_click(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    sid: &str,
    state: &mut MissionState,
    tab: &str,
    tab_url: Option<&str>,
    args: &Value,
) -> Result<Value> {
    // Route 1: Click by Set-of-Marks number (`--mark 14`)
    if let Some(mark_key) = args.get("mark").and_then(|v| {
        v.as_str()
            .map(str::to_string)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    }) {
        let mark = state
            .tabs
            .get(tab)
            .and_then(|r| r.marks.get(&mark_key))
            .cloned()
            .ok_or_else(|| {
                anyhow!("stale_mark: tire screenshot --marks antes de clicar na marca {mark_key}")
            })?;
        show_agent_cursor(ctx, cdp, sid, "clicando", Some((mark.x, mark.y)), true).await;
        dispatch_mouse_click(cdp, sid, mark.x, mark.y).await?;
        let repeat_send = maybe_track_send_control(
            ctx.paths,
            ctx.bench_name,
            cdp,
            sid,
            tab_url,
            &mark.name,
        )
        .await;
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
    cdp.fire_and_forget(
        "Runtime.releaseObject",
        json!({ "objectId": obj_id }),
        Some(sid),
    )
    .await;

    let pv = probe.pointer("/result/value").cloned().unwrap_or_default();
    if pv.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        bail!("node_unavailable: elemento desconectado ou desabilitado; rode observe");
    }
    if !info.actionable && pv.get("clickable").and_then(|v| v.as_bool()) != Some(true) {
        bail!(
            "not_actionable: este elemento parece apenas texto; escolha o controle clicável ou use screenshot --marks"
        );
    }
    if pv.get("visible").and_then(|v| v.as_bool()) != Some(true) {
        bail!("not_visible: elemento fora da área visível");
    }
    if pv.get("hit").and_then(|v| v.as_bool()) != Some(true) {
        bail!("target_obscured: elemento coberto por sobreposição/modal; faça screenshot --marks");
    }
    let x = pv.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let y = pv.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);

    show_agent_cursor(ctx, cdp, sid, "clicando", Some((x, y)), true).await;
    dispatch_mouse_click(cdp, sid, x, y).await?;
    if let Some(rec) = state.tabs.get_mut(tab) {
        rec.used_backends.push(backend);
    }
    let repeat_send = maybe_track_send_control(
        ctx.paths,
        ctx.bench_name,
        cdp,
        sid,
        tab_url,
        &info.name,
    )
    .await;

    Ok(json!({
        "tab": tab,
        "effect": "dispatched",
        "repeat_send": repeat_send,
        "next": "observe",
    }))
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

pub(crate) async fn smart_fill(
    ctx: ActionCtx<'_>,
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
        let _ = cdp
            .call("Runtime.releaseObject", json!({ "objectId": obj_id }), Some(sid))
            .await;
        bail!("node_unavailable: campo desconectado ou desabilitado");
    }
    if let (Some(cx), Some(cy)) = (
        pv.get("x").and_then(|v| v.as_f64()),
        pv.get("y").and_then(|v| v.as_f64()),
    ) {
        show_agent_cursor(ctx, cdp, sid, "preenchendo", Some((cx, cy)), true).await;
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
    cdp.fire_and_forget(
        "Runtime.releaseObject",
        json!({ "objectId": obj_id }),
        Some(sid),
    )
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
        bail!(
            "origin_insecure: fill-secret exige HTTPS (esquema atual: {})",
            parsed.scheme()
        );
    }
    Ok(host)
}

/// Native zero-leak password fill: reads secret directly from `cofre <profile> pega <item> [field]`
/// in memory inside Rust, verifies exact HTTPS origin and a single visible `input[type=password]`,
/// inserts via CDP `Input.insertText`, and returns ONLY boolean length verification (never the secret!).
pub(crate) async fn smart_fill_secret(
    ctx: ActionCtx<'_>,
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
        .ok_or_else(|| {
            anyhow!("vault_item_required: informe --vault-item com o nome exato do item no cofre")
        })?;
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
        let _ = cdp
            .call("Runtime.releaseObject", json!({ "objectId": obj_id }), Some(sid))
            .await;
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
            bail!(
                "password_field_ambiguous: encontrados {cnt} campos input[type=password] visíveis (exigido 1 ou informe --ref)"
            );
        }
        (
            pv.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
            pv.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
            pv.get("hadValue").and_then(|v| v.as_bool()).unwrap_or(false),
        )
    };

    // 3. Read secret strictly in memory via `cofre` CLI (never logged, echoed, or stored).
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
        bail!(
            "cofre_fetch_failed: cofre {vault_profile} pega falhou (exit {})",
            output.status
        );
    }
    let secret = String::from_utf8(output.stdout)
        .map_err(|_| anyhow!("cofre_utf8_invalid"))?
        .trim_end_matches(['\r', '\n'])
        .to_string();
    if secret.is_empty() {
        bail!("cofre_empty_secret: item sem valor");
    }
    let expected_len = secret.chars().count();

    show_agent_cursor(ctx, cdp, sid, "preenchendo senha 🔒", Some((cx, cy)), true).await;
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

pub(crate) async fn upload_files(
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

pub(crate) fn operate_popups(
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

pub(crate) fn key_spec(key: &str) -> Result<(&'static str, &'static str, i32)> {
    let spec = match key {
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
    Ok(spec)
}

pub(crate) async fn send_key(cdp: &mut CdpClient, sid: &str, key: &str) -> Result<()> {
    let (k, code, vk) = key_spec(key)?;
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
