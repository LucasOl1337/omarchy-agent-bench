use crate::web::cdp::CdpClient;
use crate::web::state::ActionCtx;
use crate::web::tiling::stage_slot_count;
use serde_json::json;

/// Live multiplayer-style agent cursor + name/origin pill + bench mode badge inside Chromium.
/// Pure `pointer-events: none` DOM overlay built exclusively with `createElementNS`/`createElement`
/// (zero `innerHTML`, so it works even on strict Trusted Types sites like Google/Gmail!),
/// auto-fades, and hides itself automatically during `Page.captureScreenshot`.
pub(crate) async fn show_agent_cursor(
    ctx: ActionCtx<'_>,
    cdp: &mut CdpClient,
    sid: &str,
    action_label: &str,
    coords: Option<(f64, f64)>,
    ripple: bool,
) {
    let actor = crate::control::infer_owner();
    let (mode, _) = crate::control::mode_of(ctx.paths, ctx.bench_name);
    // Keep single active window visible in `agente` mode; when 2+ missions are tiled side-by-side
    // in non-overlapping slots, skip `Page.bringToFront` so agents never steal focus or cover each other!
    if mode == crate::control::ControlMode::Agente
        && stage_slot_count(ctx.paths, ctx.bench_name) <= 1
        && (coords.is_some() || action_label == "abriu página" || action_label == "navegou")
    {
        let _ = cdp.call("Page.bringToFront", json!({}), Some(sid)).await;
    }
    let mode_text = match mode {
        crate::control::ControlMode::Coop => "🤝 Coop · seu mouse liberado",
        crate::control::ControlMode::Humano => "⏸ Pausado · controle seu",
        crate::control::ControlMode::Agente => "🤖 Agente",
    };
    let key = format!("{actor}:{}", ctx.mission_name);
    let mut hash: u32 = 2166136261;
    for b in key.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    let palette = [
        "#0ea5e9", "#8b5cf6", "#f97316", "#10b981", "#ec4899", "#eab308",
    ];
    let color = palette[(hash as usize) % palette.len()];
    let slug: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(32)
        .collect();
    let label = format!("{actor} · {}", ctx.mission_name);
    let payload = json!({
        "slug": slug,
        "label": label,
        "action": action_label,
        "color": color,
        "bench": ctx.bench_name,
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
