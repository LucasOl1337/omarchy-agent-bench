pub mod guard;

use crate::bench;
use crate::config::{BenchConfig, Paths, VAULT, validate_name};
use crate::control::{acquire_control, bench_rpc, infer_owner, systemd_env};
use crate::cua::guard::{
    filter_cua_catalog, filter_cua_response, guard_cua_request, normalize_cua_request,
};
use crate::fila;
use crate::profiles::{ProfileCatalog, gc_sessions};
use crate::web;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const READ_ONLY_TOOLS: &[&str] = &[
    "list_apps",
    "list_windows",
    "get_window_state",
    "verify_state",
    "clipboard_read",
    "get_screen_size",
    "get_desktop_state",
    "get_cursor_position",
    "get_agent_cursor_state",
    "check_permissions",
    "health_report",
    "get_config",
    "bench_list",
    "bench_doctor",
    "bench_cdp",
    "bench_clipboard_get",
    "bench_gc",
    "bench_profiles",
    "bench_fila",
];

pub const CORE_TOOLS: &[&str] = &[
    "bench_ensure",
    "bench_list",
    "bench_stop",
    "bench_cdp",
    "bench_browser",
    "bench_web",
    "bench_exec",
    "bench_launch",
    "bench_screenshot",
    "bench_clipboard_get",
    "bench_clipboard_set",
    "bench_profiles",
    "bench_profile_save",
    "bench_fila",
    "get_desktop_state",
    "get_window_state",
    "list_windows",
    "click",
    "type_text",
    "press_key",
    "hotkey",
    "scroll",
    "drag",
];

fn hub_tools() -> Vec<Value> {
    vec![
        web::web_tool_schema(),
        json!({
            "name": "bench_ensure",
            "description": "Garante a bancada agent-bench (sobe se preciso, posiciona na Station dos agentes, opcionalmente abre Chromium).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bench": { "type": "string" },
                    "browser": { "type": "boolean" },
                    "url": { "type": "string" }
                },
                "required": ["bench"]
            }
        }),
        json!({
            "name": "bench_list",
            "description": "Lista bancadas ativas, workspaces/monitores, modos de controle, missões vivas e perfis.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "bench_profiles",
            "description": "Lista ou busca perfis de login reutilizáveis salvos no catálogo (ex.: cofre, cofre-yt-x, cofre-prospeccao).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Filtro opcional por nome, descrição ou tag." }
                }
            }
        }),
        json!({
            "name": "bench_profile_save",
            "description": "Salva uma bancada como perfil reutilizável no catálogo com nome claro e descrição do login/finalidade.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["name", "description"]
            }
        }),
        json!({
            "name": "bench_fila",
            "description": "Consulta ou gerencia a fila pesada de GPU/3D (status, entrar, sair).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "entrar", "sair"] },
                    "bench": { "type": "string" },
                    "motivo": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "bench_doctor",
            "description": "Diagnóstico sanitizado da bancada: display, Station/workspace, GPU, CDP, missões, pendências e erros recentes.",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" } }, "required": ["bench"] }
        }),
        json!({
            "name": "bench_cdp",
            "description": "Retorna o endpoint CDP exclusivo da bancada.",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" }, "url": { "type": "string" } }, "required": ["bench"] }
        }),
        json!({
            "name": "bench_browser",
            "description": "Abre o Chromium da bancada (GPU integrada, perfil isolado).",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" }, "url": { "type": "string" } }, "required": ["bench"] }
        }),
        json!({
            "name": "bench_screenshot",
            "description": "Captura a tela X11 da bancada para PNG.",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" }, "path": { "type": "string" } }, "required": ["bench", "path"] }
        }),
        json!({
            "name": "bench_clipboard_get",
            "description": "Lê o clipboard isolado da bancada.",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" } }, "required": ["bench"] }
        }),
        json!({
            "name": "bench_clipboard_set",
            "description": "Escreve no clipboard isolado da bancada (preserva Unicode/acentos).",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" }, "text": { "type": "string" } }, "required": ["bench", "text"] }
        }),
        json!({
            "name": "bench_exec",
            "description": "Executa um comando curto dentro do DISPLAY exclusivo da bancada.",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" }, "argv": { "type": "array", "items": { "type": "string" } } }, "required": ["bench", "argv"] }
        }),
        json!({
            "name": "bench_launch",
            "description": "Inicia aplicativo duradouro dentro da bancada.",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" }, "argv": { "type": "array", "items": { "type": "string" } } }, "required": ["bench", "argv"] }
        }),
        json!({
            "name": "bench_stop",
            "description": "Encerra a bancada (perfis descartáveis são limpos; cofre nunca é apagado).",
            "inputSchema": { "type": "object", "properties": { "bench": { "type": "string" } }, "required": ["bench"] }
        }),
        json!({
            "name": "bench_gc",
            "description": "Lista ou limpa sessões expiradas respeitando o catálogo de perfis persistentes.",
            "inputSchema": { "type": "object", "properties": { "apply": { "type": "boolean" }, "days": { "type": "integer" } } }
        }),
    ]
}

fn find_cua_binary() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join("cua-driver");
            if cand.is_file() {
                return fs::canonicalize(cand).ok();
            }
        }
    }
    let home = env::var_os("HOME").map(PathBuf::from)?;
    let fallback = home.join(".local/bin/cua-driver");
    fallback.exists().then(|| fs::canonicalize(&fallback).unwrap_or(fallback))
}

use std::fs;

fn load_cua_static_tools() -> Vec<Value> {
    let Some(bin) = find_cua_binary() else {
        return Vec::new();
    };
    let Ok(out) = std::process::Command::new(&bin)
        .args(["dump-docs", "--type", "mcp"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(doc) = serde_json::from_slice::<Value>(&out.stdout) else {
        return Vec::new();
    };
    let Some(raw_tools) = doc.get("tools").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let normalized: Vec<Value> = raw_tools
        .iter()
        .filter_map(|t| {
            let name = t.get("name")?.as_str()?;
            let desc = t.get("description")?.as_str()?;
            let mut schema = t.get("input_schema").or_else(|| t.get("inputSchema"))?.clone();
            if let Some(props) = schema.get_mut("properties").and_then(|v| v.as_object_mut())
                && !props.contains_key("bench")
            {
                props.insert(
                    "bench".into(),
                    json!({ "type": "string", "description": "Nome da bancada (ex.: cofre ou bancada dedicada)." }),
                );
            }
            Some(json!({
                "name": name,
                "description": desc,
                "inputSchema": schema,
            }))
        })
        .collect();
    filter_cua_catalog(normalized)
}

struct CuaDriverProc {
    unit: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl CuaDriverProc {
    async fn spawn(paths: &Paths, bench_name: &str) -> Result<Self> {
        let bin = find_cua_binary().ok_or_else(|| anyhow!("cua-driver não encontrado no PATH"))?;
        let self_exe = env::current_exe()?;
        let info = bench::start(paths, bench_name, None)?;
        let env_obj = info
            .get("env")
            .and_then(|v| v.as_object())
            .ok_or_else(|| anyhow!("bancada sem env para iniciar cua-driver"))?;
        let service = bench::bench_service(bench_name)?;
        let unit = format!("agent-bench-cua-{bench_name}-{:016x}.service", rand::random::<u64>());
        let sys_env = systemd_env()?;

        let mut cmd = Command::new("systemd-run");
        cmd.args([
            "--user",
            "--quiet",
            "--pipe",
            "--wait",
            "--collect",
            "--service-type=exec",
            "--expand-environment=no",
            &format!("--unit={unit}"),
            &format!("--property=BindsTo={service}"),
            &format!("--property=After={service}"),
            "--property=TimeoutStopSec=3s",
            "--property=KillMode=control-group",
            "--",
            "/usr/bin/env",
            "-i",
        ]);
        for (k, v) in env_obj {
            if let Some(s) = v.as_str() {
                cmd.arg(format!("{k}={s}"));
            }
        }
        if let Ok(home) = env::var("HOME") {
            cmd.arg(format!("HOME={home}"));
        }
        if let Ok(path_v) = env::var("PATH") {
            cmd.arg(format!("PATH={path_v}"));
        }
        cmd.arg(&self_exe)
            .arg("_uinput-guard")
            .arg("--")
            .arg(&bin)
            .args(["mcp", "--direct", "--no-overlay"])
            .env_clear()
            .envs(sys_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("sem stdin CUA"))?;
        let stdout = BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("sem stdout CUA"))?);

        let mut proc = Self {
            unit,
            child,
            stdin,
            stdout,
        };
        // MCP initialize handshake with cua-driver
        let init_id = format!("init-{bench_name}");
        proc.send_and_recv(
            &json!({
                "jsonrpc": "2.0",
                "id": init_id,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "agent-bench-mcp", "version": "2" }
                }
            }),
            &json!(init_id),
            Duration::from_secs(15),
        )
        .await?;
        let mut notif = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))?;
        notif.push(b'\n');
        proc.stdin.write_all(&notif).await?;
        proc.stdin.flush().await?;
        Ok(proc)
    }

    async fn send_and_recv(&mut self, msg: &Value, expected_id: &Value, timeout: Duration) -> Result<Value> {
        let mut bytes = serde_json::to_vec(msg)?;
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await?;
        self.stdin.flush().await?;

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                bail!("CUA_TIMEOUT: resposta do driver excedeu prazo");
            }
            let mut line = String::new();
            let n = tokio::time::timeout(rem, self.stdout.read_line(&mut line))
                .await
                .map_err(|_| anyhow!("CUA_TIMEOUT"))??;
            if n == 0 {
                bail!("CUA_TRANSPORTE_FALHOU: pipe fechado pelo driver");
            }
            let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if reply.get("id") == Some(expected_id)
                && (reply.get("result").is_some() || reply.get("error").is_some())
            {
                return Ok(reply);
            }
        }
    }

    async fn stop(mut self) {
        if let Ok(env_vars) = systemd_env() {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", &self.unit])
                .env_clear()
                .envs(env_vars)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        let _ = self.child.kill().await;
    }
}

/// Run stdio JSON-RPC 2.0 multiplexed MCP server (`agent-bench-mcp`).
pub async fn run_mcp_server(paths: &Paths, cfg: &BenchConfig, tools_filter: Option<Vec<String>>) -> Result<()> {
    let hub = hub_tools();
    let hub_names: HashSet<String> = hub
        .iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    let allowed: Option<HashSet<String>> = match tools_filter {
        Some(list) if list == ["all"] => None,
        Some(list) => Some(list.into_iter().collect()),
        None => Some(CORE_TOOLS.iter().map(|s| s.to_string()).collect()),
    };

    let mut cua_pool: HashMap<String, CuaDriverProc> = HashMap::new();
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = tokio::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                let err = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "JSON inválido" } });
                write_json_line(&mut stdout, &err).await?;
                continue;
            }
        };
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let id = msg.get("id").cloned();

        let reply: Option<Value> = match method {
            "initialize" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": msg.pointer("/params/protocolVersion").and_then(|v| v.as_str()).unwrap_or("2024-11-05"),
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "agent-bench", "version": bench::ENGINE_VERSION }
                }
            })),
            "notifications/initialized" | "" => None,
            "tools/list" => {
                let mut catalog = hub.clone();
                let need_cua = allowed
                    .as_ref()
                    .is_none_or(|set| set.iter().any(|n| !hub_names.contains(n)));
                if need_cua {
                    catalog.extend(load_cua_static_tools());
                }
                if let Some(ref set) = allowed {
                    catalog.retain(|t| {
                        t.get("name")
                            .and_then(|v| v.as_str())
                            .is_some_and(|n| set.contains(n))
                    });
                }
                Some(json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": catalog } }))
            }
            "tools/call" => {
                let tool = msg
                    .pointer("/params/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let mut arguments = msg
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                let res = if let Some(ref set) = allowed
                    && !set.contains(tool)
                {
                    Err(anyhow!("TOOL_NOT_ALLOWED: {tool} fora da lista --tools"))
                } else if hub_names.contains(tool) {
                    handle_hub_tool(paths, cfg, tool, arguments).await.map(|payload| {
                        let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
                        json!({ "content": [{ "type": "text", "text": text }] })
                    })
                } else {
                    // Forward to cua-driver with NativeGuard + human control gate!
                    let bench_name = arguments
                        .as_object_mut()
                        .and_then(|o| o.remove("bench"))
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_else(|| VAULT.to_string());
                    let bench_name = validate_name(&bench_name).unwrap_or_else(|_| VAULT.to_string());
                    let mut fwd = json!({
                        "jsonrpc": "2.0",
                        "id": id.clone().unwrap_or(json!(1)),
                        "method": "tools/call",
                        "params": { "name": tool, "arguments": arguments }
                    });
                    fwd = normalize_cua_request(fwd);

                    let call_res: Result<Value> = async {
                        let _ = bench::ensure(paths, &bench_name, Some(&infer_owner()), false, None)?;
                        let guard = guard_cua_request(paths, &bench_name, &fwd)?;
                        if crate::shared::is_input_tool(tool) {
                            crate::shared::take_turn(paths, &bench_name, tool)?;
                        }
                        let _ctrl = if !READ_ONLY_TOOLS.contains(&tool) {
                            Some(acquire_control(paths, &bench_name)?)
                        } else {
                            None
                        };
                        if let Some(ref g) = guard {
                            g.verify_server_unchanged()?;
                        }
                        if !cua_pool.contains_key(&bench_name) {
                            let proc = CuaDriverProc::spawn(paths, &bench_name).await?;
                            cua_pool.insert(bench_name.clone(), proc);
                        }
                        let driver = cua_pool.get_mut(&bench_name).unwrap();
                        let exp_id = fwd["id"].clone();
                        match driver.send_and_recv(&fwd, &exp_id, Duration::from_secs(60)).await {
                            Ok(rep) => {
                                let filtered = filter_cua_response(guard.as_ref(), &fwd, rep);
                                Ok(filtered.get("result").cloned().unwrap_or_else(|| json!({})))
                            }
                            Err(err) => {
                                if let Some(dead) = cua_pool.remove(&bench_name) {
                                    dead.stop().await;
                                }
                                Err(err)
                            }
                        }
                    }
                    .await;
                    call_res
                };

                match res {
                    Ok(result) => Some(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
                    Err(e) => Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "isError": true, "content": [{ "type": "text", "text": e.to_string() }] }
                    })),
                }
            }
            _ => id.map(|req_id| {
                json!({ "jsonrpc": "2.0", "id": req_id, "error": { "code": -32601, "message": "Method not found" } })
            }),
        };

        if let Some(rep) = reply {
            write_json_line(&mut stdout, &rep).await?;
        }
    }

    for (_, proc) in cua_pool {
        proc.stop().await;
    }
    Ok(())
}

async fn handle_hub_tool(paths: &Paths, cfg: &BenchConfig, tool: &str, args: Value) -> Result<Value> {
    if tool == "bench_web" {
        return web::run(paths, args).await;
    }
    if tool == "bench_list" {
        return Ok(Value::Array(bench::list_benches(paths)));
    }
    if tool == "bench_profiles" {
        return Ok(web::list_profiles_json(
            paths,
            args.get("query").and_then(|v| v.as_str()),
        ));
    }
    if tool == "bench_profile_save" {
        let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let desc = args.get("description").and_then(|v| v.as_str()).unwrap_or("");
        let tags: Vec<String> = args
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let mut cat = ProfileCatalog::load(paths);
        let entry = cat.register(paths, name, desc, tags)?;
        return Ok(serde_json::to_value(entry)?);
    }
    if tool == "bench_fila" {
        let sub = args.get("action").and_then(|v| v.as_str()).unwrap_or("status");
        let b = args.get("bench").and_then(|v| v.as_str()).unwrap_or("");
        return match sub {
            "entrar" => fila::entrar(paths, cfg, b, args.get("motivo").and_then(|v| v.as_str()).unwrap_or(""), Some(0.0)),
            "sair" => fila::sair(paths, cfg, b),
            _ => Ok(serde_json::to_value(fila::status(paths, cfg)?)?),
        };
    }
    if tool == "bench_gc" {
        let days = args
            .get("days")
            .and_then(|v| v.as_u64())
            .unwrap_or(crate::config::DEFAULT_GC_DAYS);
        let apply = args.get("apply").and_then(|v| v.as_bool()).unwrap_or(false);
        return Ok(serde_json::to_value(gc_sessions(paths, days, apply, false))?);
    }

    let b = args.get("bench").and_then(|v| v.as_str()).unwrap_or(VAULT);
    let owner = infer_owner();
    match tool {
        "bench_ensure" => bench::ensure(
            paths,
            b,
            Some(&owner),
            args.get("browser").and_then(|v| v.as_bool()).unwrap_or(false)
                || args.get("url").is_some(),
            args.get("url").and_then(|v| v.as_str()),
        ),
        "bench_doctor" => {
            let _ = bench::ensure(paths, b, Some(&owner), false, None)?;
            bench::doctor(paths, cfg, b)
        }
        "bench_cdp" => {
            let info = bench::ensure(paths, b, Some(&owner), true, args.get("url").and_then(|v| v.as_str()))?;
            Ok(info.get("cdp").cloned().unwrap_or_else(|| json!({})))
        }
        "bench_browser" => bench::ensure(paths, b, Some(&owner), true, args.get("url").and_then(|v| v.as_str())),
        "bench_screenshot" => {
            let _ = bench::ensure(paths, b, Some(&owner), false, None)?;
            let out = Path::new(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
            let _ctrl = acquire_control(paths, b)?;
            let res = bench_rpc(paths, b, &json!({ "action": "screenshot", "output": out.to_string_lossy() }), 20)?;
            if res.get("returncode").and_then(|v| v.as_i64()) != Some(0) {
                bail!("{}", res.get("stderr").and_then(|v| v.as_str()).unwrap_or("screenshot falhou"));
            }
            Ok(json!({ "path": out.to_string_lossy() }))
        }
        "bench_clipboard_get" => {
            let _ = bench::ensure(paths, b, Some(&owner), false, None)?;
            let res = bench_rpc(paths, b, &json!({ "action": "clipboard-get" }), 10)?;
            Ok(json!({ "text": res.get("stdout").and_then(|v| v.as_str()).unwrap_or("") }))
        }
        "bench_clipboard_set" => {
            let _ = bench::ensure(paths, b, Some(&owner), false, None)?;
            crate::shared::take_turn(paths, b, "área de transferência")?;
            let _ctrl = acquire_control(paths, b)?;
            let _ = bench_rpc(
                paths,
                b,
                &json!({ "action": "clipboard-set", "input": args.get("text").and_then(|v| v.as_str()).unwrap_or("") }),
                10,
            )?;
            Ok(json!({ "ok": true }))
        }
        "bench_exec" | "bench_launch" => {
            let _ = bench::ensure(paths, b, Some(&owner), false, None)?;
            let argv = args
                .get("argv")
                .cloned()
                .ok_or_else(|| anyhow!("argv inválido"))?;
            let words: Vec<String> = serde_json::from_value(argv.clone())?;
            crate::shared::refuse_program(b, &words)?;
            if crate::shared::changes_screen(&words) {
                crate::shared::take_turn(paths, b, &words.join(" "))?;
            }
            let _ctrl = acquire_control(paths, b)?;
            let act = if tool == "bench_launch" { "launch" } else { "exec" };
            bench_rpc(
                paths,
                b,
                &json!({
                    "action": act,
                    "argv": argv,
                    "cwd": env::current_dir().unwrap_or_default().to_string_lossy()
                }),
                310,
            )
        }
        "bench_stop" => {
            if b == VAULT {
                bail!("cofre é o perfil principal; não encerre sem pedido explícito.");
            }
            bench::stop(paths, b, false)?;
            Ok(json!({ "stopped": b }))
        }
        other => bail!("Ferramenta desconhecida: {other}"),
    }
}

async fn write_json_line(stdout: &mut tokio::io::Stdout, val: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(val)?;
    bytes.push(b'\n');
    stdout.write_all(&bytes).await?;
    stdout.flush().await?;
    Ok(())
}
