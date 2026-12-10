mod bench;
mod config;
mod control;
mod cua;
mod fila;
mod gpu;
mod human;
mod hypr;
mod profiles;
mod sync_util;
mod views;
mod web;

#[cfg(test)]
mod tests;

use crate::config::{DEFAULT_GC_DAYS, Paths, VAULT, normalize_name, validate_name};
use crate::control::{acquire_control, bench_rpc, views_rpc};
use crate::profiles::{ProfileCatalog, gc_sessions};
use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::env;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

#[derive(Parser)]
#[command(name = "agent-bench", version = bench::ENGINE_VERSION, about = "Omarchy Agent Bench v2 (Rust)")]
pub(crate) struct Cli {
    #[arg(long, global = true)]
    pub(crate) here: bool,
    #[command(subcommand)]
    pub(crate) cmd: Cmd,
}

#[derive(Args)]
pub(crate) struct WebArgs {
    #[arg(long)]
    pub(crate) bench: String,
    #[arg(long)]
    pub(crate) mission: String,
    pub(crate) action: String,
    #[arg(long)]
    pub(crate) tab: Option<String>,
    #[arg(long)]
    pub(crate) url: Option<String>,
    #[arg(long)]
    pub(crate) r#ref: Option<String>,
    #[arg(long)]
    pub(crate) mark: Option<String>,
    #[arg(long)]
    pub(crate) marks: bool,
    #[arg(long)]
    pub(crate) text: Option<String>,
    #[arg(long)]
    pub(crate) key: Option<String>,
    #[arg(long)]
    pub(crate) query: Option<String>,
    #[arg(long)]
    pub(crate) since: Option<String>,
    #[arg(long)]
    pub(crate) snapshot: Option<String>,
    #[arg(long)]
    pub(crate) frame: Option<String>,
    #[arg(long)]
    pub(crate) popup: Option<String>,
    #[arg(long)]
    pub(crate) output: Option<String>,
    #[arg(long)]
    pub(crate) reason: Option<String>,
    #[arg(long)]
    pub(crate) next_step: Option<String>,
    #[arg(long = "keep-tab")]
    pub(crate) keep_tabs: Vec<String>,
    #[arg(long = "file")]
    pub(crate) files: Vec<String>,
    #[arg(long)]
    pub(crate) steps_json: Option<String>,
    #[arg(long)]
    pub(crate) timeout_ms: Option<u64>,
    #[arg(long)]
    pub(crate) offset: Option<u64>,
    #[arg(long)]
    pub(crate) limit: Option<u64>,
    #[arg(long)]
    pub(crate) x: Option<f64>,
    #[arg(long)]
    pub(crate) y: Option<f64>,
    #[arg(long)]
    pub(crate) dx: Option<f64>,
    #[arg(long)]
    pub(crate) dy: Option<f64>,
    #[arg(long)]
    pub(crate) vault_item: Option<String>,
    #[arg(long)]
    pub(crate) vault_profile: Option<String>,
    #[arg(long)]
    pub(crate) origin: Option<String>,
    #[arg(long)]
    pub(crate) field: Option<String>,
}

impl WebArgs {
    pub(crate) fn into_json_map(self) -> Result<serde_json::Map<String, Value>> {
        let mut map = serde_json::Map::new();
        map.insert("bench".into(), json!(self.bench));
        map.insert("mission".into(), json!(self.mission));
        map.insert("action".into(), json!(self.action));
        if let Some(v) = self.tab { map.insert("tab".into(), json!(v)); }
        if let Some(v) = self.url { map.insert("url".into(), json!(v)); }
        if let Some(v) = self.r#ref { map.insert("ref".into(), json!(v)); }
        if let Some(v) = self.mark { map.insert("mark".into(), json!(v)); }
        if self.marks { map.insert("marks".into(), json!(true)); }
        if let Some(v) = self.text { map.insert("text".into(), json!(v)); }
        if let Some(v) = self.key { map.insert("key".into(), json!(v)); }
        if let Some(v) = self.query { map.insert("query".into(), json!(v)); }
        if let Some(v) = self.since { map.insert("since".into(), json!(v)); }
        if let Some(v) = self.snapshot { map.insert("snapshot".into(), json!(v)); }
        if let Some(v) = self.frame { map.insert("frame".into(), json!(v)); }
        if let Some(v) = self.popup { map.insert("popup".into(), json!(v)); }
        if let Some(v) = self.output { map.insert("output".into(), json!(v)); }
        if let Some(v) = self.reason { map.insert("reason".into(), json!(v)); }
        if let Some(v) = self.next_step { map.insert("next_step".into(), json!(v)); }
        if !self.keep_tabs.is_empty() { map.insert("keep_tabs".into(), json!(self.keep_tabs)); }
        if !self.files.is_empty() { map.insert("files".into(), json!(self.files)); }
        if let Some(s) = self.steps_json {
            let parsed: Value = serde_json::from_str(&s)?;
            map.insert("steps".into(), parsed);
        }
        if let Some(v) = self.timeout_ms { map.insert("timeout_ms".into(), json!(v)); }
        if let Some(v) = self.offset { map.insert("offset".into(), json!(v)); }
        if let Some(v) = self.limit { map.insert("limit".into(), json!(v)); }
        if let Some(v) = self.x { map.insert("x".into(), json!(v)); }
        if let Some(v) = self.y { map.insert("y".into(), json!(v)); }
        if let Some(v) = self.dx { map.insert("dx".into(), json!(v)); }
        if let Some(v) = self.dy { map.insert("dy".into(), json!(v)); }
        if let Some(v) = self.vault_item { map.insert("vault_item".into(), json!(v)); }
        if let Some(v) = self.vault_profile { map.insert("vault_profile".into(), json!(v)); }
        if let Some(v) = self.origin { map.insert("origin".into(), json!(v)); }
        if let Some(v) = self.field { map.insert("field".into(), json!(v)); }
        Ok(map)
    }
}

#[derive(Subcommand)]
pub(crate) enum Cmd {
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
    Web(Box<WebArgs>),
    /// Show installed engine version, GPU target, and Station layout
    Versao,
    #[command(name = "_boot", hide = true)]
    Boot { name: String },
    #[command(name = "_serve", hide = true)]
    Serve { name: String },
    #[command(name = "_close-browser", hide = true)]
    CloseBrowser { name: String },
    #[command(name = "_uinput-guard", hide = true)]
    UinputGuard {
        #[arg(trailing_var_arg = true, required = true)]
        argv: Vec<String>,
    },
}

fn print_json(val: &Value) {
    println!("{}", serde_json::to_string_pretty(val).unwrap_or_else(|_| "{}".into()));
}

pub(crate) fn resolve_here_target(here: bool, target: Option<&str>) -> &str {
    if here {
        "--here"
    } else {
        target.unwrap_or("--here")
    }
}

pub(crate) fn rewrite_multicall_argv(raw_args: Vec<String>) -> Vec<String> {
    let bin_name = raw_args
        .first()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("agent-bench");
    match bin_name {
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
        _ => raw_args,
    }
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
    if bin_name == "fila-promotor" {
        if let Err(e) = run_fila_promotor(&paths, &cfg).await {
            eprintln!("fila-promotor: {e}");
            std::process::exit(1);
        }
        return;
    }

    let adjusted_args = rewrite_multicall_argv(raw_args);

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

async fn dispatch_cli(paths: &Paths, cfg: &config::BenchConfig, here: bool, cmd: Cmd) -> Result<i32> {
    match cmd {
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
            let t = resolve_here_target(here, target.as_deref());
            print_json(&human::toggle_control(paths, t)?);
            Ok(0)
        }
        Cmd::Peek { name } => {
            let name = normalize_name(&name)?;
            print_json(&human::peek(paths, &name)?);
            Ok(0)
        }
        Cmd::Collaborate { target } => {
            let t = resolve_here_target(here, target.as_deref());
            print_json(&views_rpc(paths, "collaborate", t)?);
            Ok(0)
        }
        Cmd::Coop { target } => {
            let t = resolve_here_target(here, target.as_deref());
            print_json(&views_rpc(paths, "coop", t)?);
            Ok(0)
        }
        Cmd::Resume { target } => {
            let t = resolve_here_target(here, target.as_deref());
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
        Cmd::Web(web_args) => {
            let started = Instant::now();
            let map = web_args.into_json_map()?;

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
