mod bench;
mod config;
mod control;
mod cua;
mod display;
mod fila;
mod gpu;
mod human;
mod hypr;
mod profiles;
mod remote;
mod rescue;
mod shared;
mod views;
mod web;

#[cfg(test)]
mod tests;

use crate::config::{DEFAULT_GC_DAYS, Paths, VAULT, normalize_name, validate_name};
use crate::control::{acquire_control, bench_rpc, views_rpc};
use crate::profiles::{ProfileCatalog, gc_sessions};
use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::env;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

#[derive(Parser)]
#[command(name = "agent-bench", version = bench::ENGINE_VERSION, about = "Omarchy Agent Bench v2 (Rust)")]
struct Cli {
    #[arg(long, global = true)]
    here: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start or ensure a bench (with viewer in Station)
    Ensure {
        #[arg(default_value = VAULT)]
        name: String,
        #[arg(long)]
        browser: bool,
        #[arg(long)]
        url: Option<String>,
    },
    Start {
        #[arg(default_value = VAULT)]
        name: String,
    },
    Stop {
        #[arg(default_value = VAULT)]
        name: String,
        #[arg(long)]
        preserve_profile: bool,
    },
    Status {
        #[arg(default_value = VAULT)]
        name: String,
    },
    List,
    Cdp {
        #[arg(default_value = VAULT)]
        name: String,
        url: Option<String>,
    },
    Browser {
        #[arg(default_value = VAULT)]
        name: String,
        urls: Vec<String>,
    },
    BrowserStatus {
        #[arg(default_value = VAULT)]
        name: String,
    },
    Exec {
        name: String,
        #[arg(trailing_var_arg = true, required = true)]
        argv: Vec<String>,
    },
    Launch {
        name: String,
        #[arg(trailing_var_arg = true, required = true)]
        argv: Vec<String>,
    },
    Screenshot {
        name: String,
        output: String,
    },
    Clipboard {
        name: String,
        #[arg(long)]
        set: bool,
    },
    Doctor {
        #[arg(default_value = VAULT)]
        name: String,
    },
    /// Show (or with --apply run) the idle reaper decision for each live bench
    Reap {
        #[arg(long)]
        apply: bool,
    },
    Gc {
        #[arg(long)]
        apply: bool,
        #[arg(long, default_value_t = DEFAULT_GC_DAYS)]
        days: u64,
        #[arg(long)]
        ephemeral_only: bool,
    },
    /// Legacy alias: register a persistent profile in the reusable catalog
    Keep {
        name: String,
        #[arg(trailing_var_arg = true)]
        reason: Vec<String>,
    },
    /// List or search saved reusable login profiles
    Profiles {
        #[arg(long)]
        query: Option<String>,
    },
    /// Save a bench as a named reusable login profile (e.g. cofre-yt-x, cofre-prospeccao)
    ProfileSave {
        name: String,
        description: String,
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    /// Remove a profile from the reusable catalog (never removes `cofre`)
    ProfileRm { name: String },
    /// Jump to Station 8 (all 3 monitors) or to a specific bench
    Visit { target: Option<String> },
    /// Focus an exact mission tab inside `cofre` (or another bench) without blind Alt+Tab
    FocusMission {
        mission: String,
        #[arg(long)]
        bench: Option<String>,
    },
    /// Toggle focused bench between `humano` (paused) and `coop` with toast notification
    ToggleControl { target: Option<String> },
    /// Pull a bench temporarily into your current Station (`peek`) or send it back
    Peek { name: String },
    Collaborate { target: Option<String> },
    Coop { target: Option<String> },
    Resume { target: Option<String> },
    Dock { name: String },
    /// Tile active mission windows side-by-side inside a bench without overlap
    Tile {
        #[arg(default_value = VAULT)]
        name: String,
    },
    /// Resize a bench's Xvnc viewport live (e.g. 2732x1110) and re-tile its Chromium windows
    Resize {
        #[arg(default_value = VAULT)]
        name: String,
        geometry: String,
    },
    /// Rebalance viewers across each Station's monitors and fit Xvnc viewports
    Rebalance,
    CloseHere,
    /// Heavy GPU/3D queue (protects human games on RTX 4070)
    Fila {
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
    },
    /// Run event-driven Hyprland/Station views supervisor
    Views,
    /// Run stdio MCP server (multiplexed bench_* + cua-driver)
    Mcp {
        #[arg(long, num_args = 1..)]
        tools: Option<Vec<String>>,
    },
    /// Semantic browser control (`agent-bench-web`)
    Web {
        #[arg(long)]
        bench: String,
        #[arg(long)]
        mission: String,
        action: String,
        #[arg(long)]
        tab: Option<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        r#ref: Option<String>,
        #[arg(long)]
        mark: Option<String>,
        #[arg(long)]
        marks: bool,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        snapshot: Option<String>,
        #[arg(long)]
        frame: Option<String>,
        #[arg(long)]
        popup: Option<String>,
        #[arg(long)]
        output: Option<String>,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        next_step: Option<String>,
        #[arg(long = "keep-tab")]
        keep_tabs: Vec<String>,
        #[arg(long = "file")]
        files: Vec<String>,
        #[arg(long)]
        steps_json: Option<String>,
        #[arg(long)]
        timeout_ms: Option<u64>,
        #[arg(long)]
        offset: Option<u64>,
        #[arg(long)]
        limit: Option<u64>,
        #[arg(long)]
        x: Option<f64>,
        #[arg(long)]
        y: Option<f64>,
        #[arg(long)]
        dx: Option<f64>,
        #[arg(long)]
        dy: Option<f64>,
        #[arg(long)]
        vault_item: Option<String>,
        #[arg(long)]
        vault_profile: Option<String>,
        #[arg(long)]
        origin: Option<String>,
        #[arg(long)]
        field: Option<String>,
        /// fill-secret: read the secret from stdin (remote bench proxied by another machine)
        #[arg(long, hide = true)]
        secret_stdin: bool,
    },
    /// Show installed engine version, GPU target, and Station layout
    Versao,
    #[command(name = "_boot", hide = true)]
    Boot { name: String },
    #[command(name = "_serve", hide = true)]
    Serve { name: String },
    #[command(name = "_close-browser", hide = true)]
    CloseBrowser { name: String },
    /// Persistent SSH tunnel of a remote bench (run by agent-bench-tunnel@NAME.service)
    #[command(name = "_tunnel", hide = true)]
    Tunnel { name: String },
    #[command(name = "_uinput-guard", hide = true)]
    UinputGuard {
        #[arg(trailing_var_arg = true, required = true)]
        argv: Vec<String>,
    },
}

fn print_json(val: &Value) {
    println!("{}", serde_json::to_string_pretty(val).unwrap_or_else(|_| "{}".into()));
}

#[tokio::main]
async fn main() {
    let paths = Paths::discover();
    let cfg = paths.load_config();

    // Multicall dispatch based on argv[0] so one single Rust binary serves all entrypoints!
    let raw_args: Vec<String> = env::args().collect();
    let bin_name = raw_args
        .first()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("agent-bench");

    let adjusted_args: Vec<String> = match bin_name {
        "agent-bench-web" => {
            let mut v = vec!["agent-bench".to_string(), "web".to_string()];
            v.extend(raw_args.into_iter().skip(1));
            v
        }
        "agent-bench-mcp" => {
            let mut v = vec!["agent-bench".to_string(), "mcp".to_string()];
            v.extend(raw_args.into_iter().skip(1));
            v
        }
        "fila-promotor" => {
            if let Err(e) = run_fila_promotor(&paths, &cfg).await {
                eprintln!("fila-promotor: {e}");
                std::process::exit(1);
            }
            return;
        }
        _ => raw_args,
    };

    let cli = Cli::parse_from(adjusted_args);
    let here_flag = cli.here;

    let res = dispatch_cli(&paths, &cfg, here_flag, cli.cmd).await;
    match res {
        Ok(code) => {
            if code != 0 {
                std::process::exit(code);
            }
        }
        Err(err) => {
            eprintln!("agent-bench: {err}");
            std::process::exit(1);
        }
    }
}

async fn run_fila_promotor(paths: &Paths, cfg: &config::BenchConfig) -> Result<()> {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
    loop {
        tick.tick().await;
        let _ = fila::promote(paths, cfg);
    }
}

/// Commands for a bench listed in `[remote_benches]` run on that host (see `remote.rs`).
/// Returns `None` for local benches and commands that stay local.
async fn dispatch_remote(paths: &Paths, cfg: &config::BenchConfig, cmd: &Cmd) -> Result<Option<i32>> {
    let host_of = |n: &str| -> Result<Option<(String, String)>> {
        let n = normalize_name(n)?;
        Ok(remote::remote_host(cfg, &n).map(|h| (n, h)))
    };
    let strip = |argv: &[String]| -> Vec<String> {
        if argv.first().map(String::as_str) == Some("--") { argv[1..].to_vec() } else { argv.to_vec() }
    };
    match cmd {
        Cmd::Ensure { name, browser, url } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            print_json(&remote::ensure(paths, &n, &h, *browser, url.as_deref())?);
            Ok(Some(0))
        }
        Cmd::Start { name } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            print_json(&remote::ensure(paths, &n, &h, false, None)?);
            Ok(Some(0))
        }
        Cmd::Cdp { name, url } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            let info = remote::ensure(paths, &n, &h, true, url.as_deref())?;
            let cdp = info.get("cdp").cloned().unwrap_or_else(|| json!({}));
            print_json(&cdp);
            Ok(Some(if cdp.get("status").and_then(|v| v.as_str()) == Some("conectado") { 0 } else { 1 }))
        }
        Cmd::Browser { name, urls } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            let info = remote::ensure(paths, &n, &h, true, urls.first().map(String::as_str))?;
            let cdp = info.get("cdp").cloned().unwrap_or_else(|| json!({}));
            print_json(&cdp);
            Ok(Some(if cdp.get("status").and_then(|v| v.as_str()) == Some("conectado") { 0 } else { 1 }))
        }
        Cmd::BrowserStatus { name } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            let snap = remote::browser_status(paths, &n, &h)?;
            print_json(&snap);
            Ok(Some(if snap.get("status").and_then(|v| v.as_str()) == Some("conectado") { 0 } else { 1 }))
        }
        Cmd::Stop { name, preserve_profile } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            Ok(Some(remote::stop(paths, &n, &h, *preserve_profile)?))
        }
        Cmd::Status { name } | Cmd::Doctor { name } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            let sub = if matches!(cmd, Cmd::Status { .. }) { "status" } else { "doctor" };
            Ok(Some(remote::passthrough(paths, &n, &h, &[sub.into(), n.clone()], None)?))
        }
        Cmd::Exec { name, argv } | Cmd::Launch { name, argv } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            let sub = if matches!(cmd, Cmd::Exec { .. }) { "exec" } else { "launch" };
            let mut a = vec![sub.to_string(), n.clone(), "--".into()];
            a.extend(strip(argv));
            Ok(Some(remote::passthrough(paths, &n, &h, &a, None)?))
        }
        Cmd::Clipboard { name, set } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            if *set {
                let mut buf = Vec::new();
                std::io::stdin().read_to_end(&mut buf)?;
                Ok(Some(remote::passthrough(paths, &n, &h, &["clipboard".into(), n.clone(), "--set".into()], Some(&buf))?))
            } else {
                Ok(Some(remote::passthrough(paths, &n, &h, &["clipboard".into(), n.clone()], None)?))
            }
        }
        Cmd::Screenshot { name, output } => {
            let Some((n, h)) = host_of(name)? else { return Ok(None) };
            let abs = if Path::new(output).is_absolute() {
                output.clone()
            } else {
                env::current_dir()?.join(output).to_string_lossy().into_owned()
            };
            remote::desktop_screenshot(paths, &n, &h, Path::new(&abs))?;
            print_json(&json!({ "path": abs, "remote": h }));
            Ok(Some(0))
        }
        _ => Ok(None),
    }
}

async fn dispatch_cli(paths: &Paths, cfg: &config::BenchConfig, here: bool, cmd: Cmd) -> Result<i32> {
    if let Some(code) = dispatch_remote(paths, cfg, &cmd).await? {
        return Ok(code);
    }
    match cmd {
        Cmd::Tunnel { name } => {
            let name = normalize_name(&name)?;
            remote::exec_tunnel(paths, &name)?;
            Ok(0)
        }
        Cmd::Boot { name } => {
            bench::boot(paths, cfg, &name)?;
            Ok(0)
        }
        Cmd::Serve { name } => {
            bench::serve(paths, cfg, &name).await?;
            Ok(0)
        }
        Cmd::CloseBrowser { name } => {
            print_json(&bench::close_browser(paths, &name)?);
            Ok(0)
        }
        Cmd::UinputGuard { argv } => {
            let clean = if argv.first().map(String::as_str) == Some("--") {
                &argv[1..]
            } else {
                &argv[..]
            };
            cua::guard::run_uinput_guard_exec(clean)?;
            Ok(0)
        }
        Cmd::Views => {
            views::run_supervisor(paths, cfg).await?;
            Ok(0)
        }
        Cmd::Mcp { tools } => {
            cua::run_mcp_server(paths, cfg, tools).await?;
            Ok(0)
        }
        Cmd::Versao => {
            let gpu = gpu::detect_integrated_gpu();
            let live_mons: Vec<(String, u32, u32, String)> = hypr::monitors()
                .unwrap_or_default()
                .into_iter()
                .map(|m| (m.name, m.width, m.height, m.description))
                .collect();
            let layout = config::resolve_layout(paths, cfg, &live_mons);
            print_json(&json!({
                "engine": "rust",
                "version": bench::ENGINE_VERSION,
                "commit": bench::ENGINE_COMMIT,
                "render_node": gpu.render_node,
                "render_driver": gpu.driver,
                "layout": layout,
                "active_benches": bench::list_benches(paths),
            }));
            Ok(0)
        }
        Cmd::Ensure { name, browser, url } => {
            let name = normalize_name(&name)?;
            print_json(&bench::ensure(paths, &name, None, browser, url.as_deref())?);
            Ok(0)
        }
        Cmd::Start { name } => {
            let name = normalize_name(&name)?;
            print_json(&bench::ensure(paths, &name, None, false, None)?);
            Ok(0)
        }
        Cmd::Stop { name, preserve_profile } => {
            let name = normalize_name(&name)?;
            bench::stop(paths, &name, preserve_profile)?;
            Ok(0)
        }
        Cmd::Status { name } => {
            let name = normalize_name(&name)?;
            let mut info = bench_rpc(paths, &name, &json!({ "action": "status" }), 2)?;
            if let Ok(view) = views_rpc(paths, "status", &name)
                && let (Some(im), Some(vm)) = (info.as_object_mut(), view.as_object())
            {
                for (k, v) in vm {
                    im.insert(k.clone(), v.clone());
                }
                im.remove("env");
            }
            print_json(&info);
            Ok(0)
        }
        Cmd::List => {
            print_json(&Value::Array(bench::list_benches(paths)));
            Ok(0)
        }
        Cmd::Cdp { name, url } => {
            let name = normalize_name(&name)?;
            let info = bench::ensure(paths, &name, None, true, url.as_deref())?;
            let cdp = info.get("cdp").cloned().unwrap_or_else(|| json!({}));
            print_json(&cdp);
            Ok(if cdp.get("status").and_then(|v| v.as_str()) == Some("conectado") { 0 } else { 1 })
        }
        Cmd::Browser { name, urls } => {
            let name = normalize_name(&name)?;
            let info = bench::start(paths, &name, None)?;
            let snap = bench::open_browser(paths, &name, &info, &urls)?;
            let _ = views_rpc(paths, "sync", &name);
            print_json(&serde_json::to_value(&snap)?);
            Ok(if snap.status == "conectado" { 0 } else { 1 })
        }
        Cmd::BrowserStatus { name } => {
            let name = normalize_name(&name)?;
            let snap = bench::browser_snapshot(paths, &name);
            print_json(&serde_json::to_value(&snap)?);
            Ok(if snap.status == "conectado" { 0 } else { 1 })
        }
        Cmd::Exec { name, argv } => {
            let name = normalize_name(&name)?;
            let clean: Vec<String> = if argv.first().map(String::as_str) == Some("--") {
                argv[1..].to_vec()
            } else {
                argv
            };
            shared::refuse_program(&name, &clean)?;
            if shared::changes_screen(&clean) {
                shared::take_turn(paths, &name, &clean.join(" "))?;
            }
            let _ctrl = acquire_control(paths, &name)?;
            let res = bench_rpc(
                paths,
                &name,
                &json!({
                    "action": "exec",
                    "argv": clean,
                    "cwd": env::current_dir().unwrap_or_default().to_string_lossy()
                }),
                310,
            )?;
            print!("{}", res.get("stdout").and_then(|v| v.as_str()).unwrap_or(""));
            eprint!("{}", res.get("stderr").and_then(|v| v.as_str()).unwrap_or(""));
            Ok(res.get("returncode").and_then(|v| v.as_i64()).unwrap_or(1) as i32)
        }
        Cmd::Launch { name, argv } => {
            let name = normalize_name(&name)?;
            let clean: Vec<String> = if argv.first().map(String::as_str) == Some("--") {
                argv[1..].to_vec()
            } else {
                argv
            };
            shared::refuse_program(&name, &clean)?;
            if shared::changes_screen(&clean) {
                shared::take_turn(paths, &name, &clean.join(" "))?;
            }
            let _ctrl = acquire_control(paths, &name)?;
            let res = bench_rpc(
                paths,
                &name,
                &json!({
                    "action": "launch",
                    "argv": clean,
                    "cwd": env::current_dir().unwrap_or_default().to_string_lossy()
                }),
                30,
            )?;
            let _ = views_rpc(paths, "sync", &name);
            print_json(&res);
            Ok(0)
        }
        Cmd::Screenshot { name, output } => {
            let name = normalize_name(&name)?;
            let abs = if Path::new(&output).is_absolute() {
                output
            } else {
                env::current_dir()?.join(output).to_string_lossy().into_owned()
            };
            let res = bench_rpc(paths, &name, &json!({ "action": "screenshot", "output": abs }), 20)?;
            if res.get("returncode").and_then(|v| v.as_i64()) != Some(0) {
                bail!("{}", res.get("stderr").and_then(|v| v.as_str()).unwrap_or("screenshot falhou"));
            }
            print_json(&json!({ "path": abs }));
            Ok(0)
        }
        Cmd::Clipboard { name, set } => {
            let name = normalize_name(&name)?;
            if set {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                shared::take_turn(paths, &name, "área de transferência")?;
                let _ctrl = acquire_control(paths, &name)?;
                let res = bench_rpc(paths, &name, &json!({ "action": "clipboard-set", "input": buf }), 10)?;
                Ok(res.get("returncode").and_then(|v| v.as_i64()).unwrap_or(1) as i32)
            } else {
                let res = bench_rpc(paths, &name, &json!({ "action": "clipboard-get" }), 10)?;
                print!("{}", res.get("stdout").and_then(|v| v.as_str()).unwrap_or(""));
                Ok(res.get("returncode").and_then(|v| v.as_i64()).unwrap_or(1) as i32)
            }
        }
        Cmd::Doctor { name } => {
            let name = normalize_name(&name)?;
            print_json(&bench::doctor(paths, cfg, &name)?);
            Ok(0)
        }
        Cmd::Reap { apply } => {
            let cfg = paths.load_config();
            let open = read_open_viewers(paths);
            let report = bench::reap_report(paths, &cfg, &open);
            let mut done = if apply { bench::reap_idle(paths, &cfg, &open) } else { Vec::new() };
            if apply {
                done.extend(shared::keep_house(paths));
            }
            print_json(&json!({
                "stop_idle_seconds": cfg.stop_idle_seconds,
                "idle_seconds": cfg.idle_seconds,
                "never_stop": cfg.never_stop,
                "always_open": cfg.always_open,
                "browser_recycle_mib": cfg.browser_recycle_mib,
                "benches": report,
                "applied": done,
            }));
            Ok(0)
        }
        Cmd::Gc { apply, days, ephemeral_only } => {
            print_json(&serde_json::to_value(gc_sessions(paths, days, apply, ephemeral_only))?);
            Ok(0)
        }
        Cmd::Keep { name, reason } => {
            let name = normalize_name(&name)?;
            let desc = if reason.is_empty() {
                "missão recorrente com login".to_string()
            } else {
                reason.join(" ")
            };
            let mut cat = ProfileCatalog::load(paths);
            let entry = cat.register(paths, &name, &desc, vec![])?;
            print_json(&serde_json::to_value(entry)?);
            Ok(0)
        }
        Cmd::Profiles { query } => {
            print_json(&web::list_profiles_json(paths, query.as_deref()));
            Ok(0)
        }
        Cmd::ProfileSave { name, description, tags } => {
            let name = normalize_name(&name)?;
            let mut cat = ProfileCatalog::load(paths);
            let entry = cat.register(paths, &name, &description, tags)?;
            print_json(&serde_json::to_value(entry)?);
            Ok(0)
        }
        Cmd::ProfileRm { name } => {
            let name = validate_name(&name)?;
            let mut cat = ProfileCatalog::load(paths);
            let removed = cat.remove(paths, &name)?;
            print_json(&json!({ "name": name, "removed": removed }));
            Ok(0)
        }
        Cmd::Visit { target } => {
            print_json(&human::visit(paths, cfg, target.as_deref())?);
            Ok(0)
        }
        Cmd::FocusMission { mission, bench } => {
            print_json(&human::focus_mission(paths, cfg, &mission, bench.as_deref()).await?);
            Ok(0)
        }
        Cmd::ToggleControl { target } => {
            let t = if here || target.is_none() { "--here" } else { target.as_deref().unwrap() };
            print_json(&human::toggle_control(paths, t)?);
            Ok(0)
        }
        Cmd::Peek { name } => {
            let name = normalize_name(&name)?;
            print_json(&human::peek(paths, &name)?);
            Ok(0)
        }
        Cmd::Collaborate { target } => {
            let t = if here || target.is_none() { "--here" } else { target.as_deref().unwrap() };
            print_json(&views_rpc(paths, "collaborate", t)?);
            Ok(0)
        }
        Cmd::Coop { target } => {
            let t = if here || target.is_none() { "--here" } else { target.as_deref().unwrap() };
            print_json(&views_rpc(paths, "coop", t)?);
            Ok(0)
        }
        Cmd::Resume { target } => {
            let t = if here || target.is_none() { "--here" } else { target.as_deref().unwrap() };
            print_json(&views_rpc(paths, "resume", t)?);
            Ok(0)
        }
        Cmd::Dock { name } => {
            let name = normalize_name(&name)?;
            print_json(&views_rpc(paths, "dock", &name)?);
            Ok(0)
        }
        Cmd::Tile { name } => {
            let name = normalize_name(&name)?;
            let res = web::tile_bench(paths, &name, true).await?;
            print_json(&res);
            Ok(0)
        }
        Cmd::Resize { name, geometry } => {
            let name = normalize_name(&name)?;
            let (w, h) = crate::config::parse_geometry(&geometry)
                .ok_or_else(|| anyhow::anyhow!("Geometria inválida '{geometry}'; use LARGURAxALTURA"))?;
            shared::take_turn(paths, &name, "tamanho da tela")?;
            let res = bench::resize_bench(paths, &name, w as i32, h as i32)?;
            let tile = web::tile_bench(paths, &name, true).await.ok();
            print_json(&json!({ "resize": res, "tile": tile }));
            Ok(0)
        }
        Cmd::Rebalance => {
            print_json(&views_rpc(paths, "rebalance", "")?);
            Ok(0)
        }
        Cmd::CloseHere => {
            print_json(&human::close_here(paths)?);
            Ok(0)
        }
        Cmd::Fila { args } => {
            if args.is_empty() || args[0] == "status" {
                print_json(&serde_json::to_value(fila::status(paths, cfg)?)?);
                return Ok(0);
            }
            let bench_name = normalize_name(&args[0])?;
            let sub = args.get(1).map(String::as_str).unwrap_or("entrar");
            match sub {
                "status" => {
                    print_json(&serde_json::to_value(fila::status(paths, cfg)?)?);
                    Ok(0)
                }
                "entrar" => {
                    let motivo = args.get(2..).map(|s| s.join(" ")).unwrap_or_default();
                    print_json(&fila::entrar(paths, cfg, &bench_name, &motivo, None)?);
                    Ok(0)
                }
                "sair" => {
                    print_json(&fila::sair(paths, cfg, &bench_name)?);
                    Ok(0)
                }
                "rodar" => {
                    let rest = args.get(2..).unwrap_or(&[]);
                    let clean = if rest.first().map(String::as_str) == Some("--") {
                        &rest[1..]
                    } else {
                        rest
                    };
                    fila::rodar(paths, cfg, &bench_name, clean)
                }
                other => bail!("Subcomando fila desconhecido: {other}"),
            }
        }
        Cmd::Web {
            bench,
            mission,
            action,
            tab,
            url,
            r#ref,
            mark,
            marks,
            text,
            key,
            query,
            since,
            snapshot,
            frame,
            popup,
            output,
            reason,
            next_step,
            keep_tabs,
            files,
            steps_json,
            timeout_ms,
            offset,
            limit,
            x,
            y,
            dx,
            dy,
            vault_item,
            vault_profile,
            origin,
            field,
            secret_stdin,
        } => {
            let started = Instant::now();
            if secret_stdin {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                let _ = remote::SECRET_FROM_STDIN.set(buf);
            }
            let mut map = serde_json::Map::new();
            map.insert("bench".into(), json!(bench));
            map.insert("mission".into(), json!(mission));
            map.insert("action".into(), json!(action));
            if let Some(v) = tab { map.insert("tab".into(), json!(v)); }
            if let Some(v) = url { map.insert("url".into(), json!(v)); }
            if let Some(v) = r#ref { map.insert("ref".into(), json!(v)); }
            if let Some(v) = mark { map.insert("mark".into(), json!(v)); }
            if marks { map.insert("marks".into(), json!(true)); }
            if let Some(v) = text { map.insert("text".into(), json!(v)); }
            if let Some(v) = key { map.insert("key".into(), json!(v)); }
            if let Some(v) = query { map.insert("query".into(), json!(v)); }
            if let Some(v) = since { map.insert("since".into(), json!(v)); }
            if let Some(v) = snapshot { map.insert("snapshot".into(), json!(v)); }
            if let Some(v) = frame { map.insert("frame".into(), json!(v)); }
            if let Some(v) = popup { map.insert("popup".into(), json!(v)); }
            if let Some(v) = output { map.insert("output".into(), json!(v)); }
            if let Some(v) = reason { map.insert("reason".into(), json!(v)); }
            if let Some(v) = next_step { map.insert("next_step".into(), json!(v)); }
            if !keep_tabs.is_empty() { map.insert("keep_tabs".into(), json!(keep_tabs)); }
            if !files.is_empty() { map.insert("files".into(), json!(files)); }
            if let Some(s) = steps_json {
                let parsed: Value = serde_json::from_str(&s)?;
                map.insert("steps".into(), parsed);
            }
            if let Some(v) = timeout_ms { map.insert("timeout_ms".into(), json!(v)); }
            if let Some(v) = offset { map.insert("offset".into(), json!(v)); }
            if let Some(v) = limit { map.insert("limit".into(), json!(v)); }
            if let Some(v) = x { map.insert("x".into(), json!(v)); }
            if let Some(v) = y { map.insert("y".into(), json!(v)); }
            if let Some(v) = dx { map.insert("dx".into(), json!(v)); }
            if let Some(v) = dy { map.insert("dy".into(), json!(v)); }
            if let Some(v) = vault_item { map.insert("vault_item".into(), json!(v)); }
            if let Some(v) = vault_profile { map.insert("vault_profile".into(), json!(v)); }
            if let Some(v) = origin { map.insert("origin".into(), json!(v)); }
            if let Some(v) = field { map.insert("field".into(), json!(v)); }

            match web::run(paths, Value::Object(map)).await {
                Ok(mut val) => {
                    if let Some(o) = val.as_object_mut() {
                        o.insert("elapsed_ms".into(), json!(started.elapsed().as_millis() as u64));
                    }
                    println!("{}", serde_json::to_string(&val)?);
                    Ok(0)
                }
                Err(err) => {
                    println!(
                        "{}",
                        json!({
                            "error": err.to_string(),
                            "retry_mutation": false,
                            "elapsed_ms": started.elapsed().as_millis() as u64,
                        })
                    );
                    Ok(1)
                }
            }
        }
    }
}

/// Viewers currently shown, from the supervisor's `views.json` registry.
fn read_open_viewers(paths: &Paths) -> Vec<String> {
    std::fs::read_to_string(paths.views_json())
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|m| {
            m.into_iter()
                .filter(|(_, e)| {
                    e.get("viewer_pid").is_some_and(|p| !p.is_null())
                        && !e.get("parked").and_then(|p| p.as_bool()).unwrap_or(false)
                })
                .map(|(n, _)| n)
                .collect()
        })
        .unwrap_or_default()
}
