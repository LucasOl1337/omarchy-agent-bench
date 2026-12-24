use crate::config::{
    BenchConfig, CDP_PORT_BASE, EPHEMERAL_MARK, Paths, VAULT, atomic_write_private,
    ensure_private_dir, now_brt_iso, unix_now, validate_name,
};
use crate::control::{
    FileLock, acquire_control, bench_rpc, claim_owner, last_activity, load_owner, mode_of,
    systemd_env, touch_activity, views_rpc,
};
use crate::fila;
use crate::gpu::{NVIDIA_ENV_KEYS, chromium_gpu_env, detect_integrated_gpu};
use crate::hypr;
use crate::profiles::{ProfileCatalog, provide_bench_profile};
use anyhow::{Context, Result, anyhow, bail};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader};
use tokio::net::UnixListener;

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const ENGINE_COMMIT: &str = env!("AGENT_BENCH_COMMIT");

const DROP_ENV: &[&str] = &[
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "XAUTHORITY",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "DBUS_SESSION_BUS_ADDRESS",
    "DBUS_STARTER_ADDRESS",
    "DBUS_STARTER_BUS_TYPE",
    "AT_SPI_BUS_ADDRESS",
    "SESSION_MANAGER",
    "XDG_SESSION_ID",
    "DESKTOP_STARTUP_ID",
];

const BENCH_ENV_KEYS: &[&str] = &[
    "AGENT_BENCH_NAME",
    "DISPLAY",
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "GDK_BACKEND",
    "QT_QPA_PLATFORM",
    "GTK_USE_PORTAL",
    "LIBGL_ALWAYS_SOFTWARE",
];

const LOG_ROTATE_BYTES: u64 = 2_000_000;

pub fn bench_service(name: &str) -> Result<String> {
    Ok(format!("agent-bench@{}.service", validate_name(name)?))
}

fn rotate_log_if_large(path: &Path) {
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= LOG_ROTATE_BYTES
    {
        let backup = path.with_file_name(format!(
            "{}.1",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("log")
        ));
        let _ = fs::rename(path, backup);
    }
}

/// Entry point of `agent-bench@.service`: prepares isolated XDG dirs, detects integrated GPU,
/// strips host Wayland/NVIDIA env vars, and execs `dbus-run-session -- agent-bench _serve NAME`.
pub fn boot(paths: &Paths, cfg: &BenchConfig, name: &str) -> Result<()> {
    let name = validate_name(name)?;
    let rt = paths.bench_runtime(&name);
    let st = paths.bench_state(&name);
    for dir in [
        rt.clone(),
        st.clone(),
        rt.join("run"),
        st.join("config"),
        st.join("cache"),
        st.join("data"),
        st.join("state"),
    ] {
        ensure_private_dir(&dir)?;
    }

    let render = detect_integrated_gpu();
    let live_monitors: Vec<(String, u32, u32, String)> = hypr::monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.name, m.width, m.height, m.description))
        .collect();
    let layout = crate::config::resolve_layout(paths, cfg, &live_monitors);
    let scale = hypr::browser_scale(&layout.workspaces);

    let exe = env::current_exe().context("localizando binário agent-bench")?;
    let mut cmd = Command::new("/usr/bin/dbus-run-session");
    cmd.arg("--").arg(&exe).arg("_serve").arg(&name);
    for key in DROP_ENV {
        cmd.env_remove(key);
    }
    for key in NVIDIA_ENV_KEYS {
        cmd.env_remove(key);
    }
    cmd.envs(chromium_gpu_env(&render));
    if let Some(sc) = scale {
        cmd.env("AGENT_BENCH_BROWSER_SCALE", sc.to_string());
    }
    cmd.env("AGENT_BENCH_NAME", &name)
        .env("AGENT_BENCH_RENDER_NODE", &render.render_node)
        .env("AGENT_BENCH_RENDER_DRIVER", &render.driver)
        .env("XDG_RUNTIME_DIR", rt.join("run"))
        .env("XDG_CONFIG_HOME", st.join("config"))
        .env("XDG_CACHE_HOME", st.join("cache"))
        .env("XDG_DATA_HOME", st.join("data"))
        .env("XDG_STATE_HOME", st.join("state"))
        .env("XDG_SESSION_TYPE", "x11")
        .env("XDG_CURRENT_DESKTOP", "Openbox")
        .env("GDK_BACKEND", "x11")
        .env("QT_QPA_PLATFORM", "xcb")
        .env("GTK_USE_PORTAL", "0")
        .env(
            "LIBGL_ALWAYS_SOFTWARE",
            if render.render_node.is_empty() { "1" } else { "0" },
        )
        .env("ATSPI_DBUS_IMPLEMENTATION", "dbus-daemon");

    let err = cmd.exec();
    Err(anyhow!("exec dbus-run-session falhou: {err}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CgroupTasks {
    pub current: u64,
    pub max: Option<u64>,
}

pub fn cgroup_tasks_self() -> Option<CgroupTasks> {
    let raw = fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = raw
        .lines()
        .find_map(|l| l.strip_prefix("0::"))?
        .trim_start_matches('/');
    let base = Path::new("/sys/fs/cgroup").join(rel);
    let current = fs::read_to_string(base.join("pids.current"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let max_raw = fs::read_to_string(base.join("pids.max")).ok()?;
    let max = if max_raw.trim() == "max" {
        None
    } else {
        max_raw.trim().parse().ok()
    };
    Some(CgroupTasks { current, max })
}

struct ServeState {
    name: String,
    display: String,
    geometry: String,
    server_pid: u32,
    viewer_socket: PathBuf,
    state_dir: PathBuf,
    browser_scale: Option<String>,
    render_driver: String,
    env_map: BTreeMap<String, String>,
    human_input_enabled: bool,
    human_input_confirmed: bool,
}

/// Long-running bench controller inside `agent-bench@NAME.service`:
/// spawns Xvnc + Openbox, serves Unix RPC `control.sock` with zero `xdotool` polling on heartbeats.
pub async fn serve(paths: &Paths, cfg: &BenchConfig, name: &str) -> Result<()> {
    let name = validate_name(name)?;
    let rt = paths.bench_runtime(&name);
    let st = paths.bench_state(&name);
    ensure_private_dir(&rt)?;
    ensure_private_dir(&st)?;

    let log_path = st.join("session.log");
    rotate_log_if_large(&log_path);
    let log_file = OpenOptions::new().create(true).append(true).open(&log_path)?;

    // Allocate free X display :80..:199 under display lock.
    let (display, view_sock, mut xvnc) = {
        let _dlock = FileLock::exclusive(&paths.runtime_dir.join(".display-lock"))?;
        let full = rt.join("display-full");
        let _ = fs::remove_file(&full);
        let Some(display) = crate::display::allocate() else {
            // Capacity is not a crash. Report it to start() without triggering
            // the service manager's Restart=on-failure loop.
            let _ = fs::write(full, b"");
            eprintln!("{}", crate::display::full_message(&name));
            return Ok(());
        };

        let auth = rt.join("Xauthority");
        fs::write(&auth, b"")?;
        fs::set_permissions(&auth, fs::Permissions::from_mode(0o600))?;
        let mut cookie = [0u8; 16];
        rand::rng().fill_bytes(&mut cookie);
        let hex_cookie: String = cookie.iter().map(|b| format!("{b:02x}")).collect();
        let mut xauth = Command::new("xauth")
            .args(["-f", &auth.to_string_lossy()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_file.try_clone()?))
            .spawn()
            .context("executando xauth")?;
        if let Some(mut stdin) = xauth.stdin.take() {
            writeln!(stdin, "add {display} MIT-MAGIC-COOKIE-1 {hex_cookie}")?;
        }
        let status = xauth.wait()?;
        if !status.success() {
            bail!("xauth falhou ao configurar {display}");
        }

        // SAFETY: single-threaded during startup before tokio spawns worker tasks.
        unsafe {
            env::set_var("DISPLAY", &display);
            env::set_var("XAUTHORITY", &auth);
        }

        let view_sock = rt.join("view.sock");
        let _ = fs::remove_file(&view_sock);
        let render_node = env::var("AGENT_BENCH_RENDER_NODE").unwrap_or_default();
        let geometry = cfg.geometry.clone();
        let accept_resize = if cfg.remote_resize { "1" } else { "0" };

        let mut xvnc_cmd = Command::new("Xvnc");
        xvnc_cmd
            .args([
                display.as_str(),
                "-auth",
                &auth.to_string_lossy(),
                "-geometry",
                &geometry,
                "-depth",
                "24",
                "-nolisten",
                "tcp",
                "-rfbport",
                "-1",
                "-rfbunixpath",
                &view_sock.to_string_lossy(),
                "-rfbunixmode",
                "384",
                "-SecurityTypes",
                "None",
                "-AlwaysShared",
                "-AcceptCutText=0",
                "-SendCutText=0",
                "-SendPrimary=0",
                "-SetPrimary=0",
                "-AcceptKeyEvents=0",
                "-AcceptPointerEvents=0",
                &format!("-AcceptSetDesktopSize={accept_resize}"),
                "-AllowOverride",
                "AcceptKeyEvents,AcceptPointerEvents",
                "-desktop",
                &format!("Bancada dos agentes — {name}"),
            ])
            .stdout(Stdio::from(log_file.try_clone()?))
            .stderr(Stdio::from(log_file.try_clone()?));
        if !render_node.is_empty() {
            xvnc_cmd.args(["-rendernode", &render_node]);
        }
        let mut xvnc = crate::display::Server(xvnc_cmd.spawn().context("iniciando Xvnc")?);

        // Wait for Xvnc Unix socket to accept connections (~20-80ms instead of polling xdotool!).
        let x_num = display.trim_start_matches(':');
        let x_sock = PathBuf::from(format!("/tmp/.X11-unix/X{x_num}"));
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ready = false;
        while Instant::now() < deadline {
            if let Some(code) = xvnc.0.try_wait()? {
                bail!("Xvnc encerrou ({code}); consulte {}", log_path.display());
            }
            if x_sock.exists() && std::os::unix::net::UnixStream::connect(&x_sock).is_ok() {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !ready {
            bail!("Xvnc não ficou pronto em 15s");
        }

        let _ = Command::new("dbus-update-activation-environment")
            .args([
                "DISPLAY",
                "XAUTHORITY",
                "XDG_RUNTIME_DIR",
                "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_TYPE",
            ])
            .stdout(Stdio::from(log_file.try_clone()?))
            .stderr(Stdio::from(log_file.try_clone()?))
            .status();

        (display, view_sock, xvnc)
    };

    // Start Openbox window manager (generate minimal config if none installed).
    let ob_cfg = ensure_openbox_config(paths)?;
    let mut wm = Command::new("openbox")
        .args(["--config-file", &ob_cfg.to_string_lossy()])
        .stdout(Stdio::from(log_file.try_clone()?))
        .stderr(Stdio::from(log_file.try_clone()?))
        .spawn()
        .context("iniciando openbox")?;
    let _ = Command::new("xsetroot")
        .args(["-solid", "#101b29"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let mut env_map = BTreeMap::new();
    for &k in BENCH_ENV_KEYS {
        if let Ok(v) = env::var(k) {
            env_map.insert(k.to_string(), v);
        }
    }
    let owner = load_owner(paths, &name)
        .map(|o| o.owner)
        .unwrap_or_else(|| {
            claim_owner(paths, &name, Some("systemd"))
                .map(|o| o.owner)
                .unwrap_or_else(|_| "systemd".into())
        });

    let render_driver = env::var("AGENT_BENCH_RENDER_DRIVER").unwrap_or_else(|_| "software".into());
    let browser_scale = env::var("AGENT_BENCH_BROWSER_SCALE").ok();

    let session_json = json!({
        "name": name,
        "protocol_version": 2,
        "engine": "rust",
        "engine_version": ENGINE_VERSION,
        "display": display,
        "geometry": cfg.geometry,
        "server_pid": xvnc.0.id(),
        "browser_scale": browser_scale,
        "render_driver": render_driver,
        "viewer_socket": view_sock.to_string_lossy(),
        "clipboard_bridge": false,
        "physical_input": false,
        "state": st.to_string_lossy(),
        "env": env_map,
        "owner": owner,
    });
    atomic_write_private(
        &rt.join("session.json"),
        serde_json::to_string_pretty(&session_json)?.as_bytes(),
    )?;
    touch_activity(paths, &name);

    let shared = Arc::new(Mutex::new(ServeState {
        name: name.clone(),
        display,
        geometry: cfg.geometry.clone(),
        server_pid: xvnc.0.id(),
        viewer_socket: view_sock,
        state_dir: st.clone(),
        browser_scale,
        render_driver,
        env_map,
        human_input_enabled: false,
        human_input_confirmed: true,
    }));

    let control_sock = rt.join("control.sock");
    let _ = fs::remove_file(&control_sock);
    let listener = UnixListener::bind(&control_sock)?;
    fs::set_permissions(&control_sock, fs::Permissions::from_mode(0o600))?;

    let action_lock = Arc::new(tokio::sync::Mutex::new(()));
    let paths_arc = Arc::new(paths.clone());
    let log_path_arc = Arc::new(log_path);

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut health = tokio::time::interval(Duration::from_secs(2));

    loop {
        tokio::select! {
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
            _ = health.tick() => {
                if xvnc.0.try_wait()?.is_some() || wm.try_wait()?.is_some() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let shared_c = Arc::clone(&shared);
                let action_lock_c = Arc::clone(&action_lock);
                let paths_c = Arc::clone(&paths_arc);
                let log_c = Arc::clone(&log_path_arc);
                tokio::spawn(async move {
                    handle_serve_client(stream, shared_c, action_lock_c, paths_c, log_c).await;
                });
            }
        }
    }

    let _ = fs::remove_file(&control_sock);
    let _ = fs::remove_file(rt.join("session.json"));
    let _ = wm.kill();
    let _ = wm.wait();
    Ok(())
}

async fn handle_serve_client(
    stream: tokio::net::UnixStream,
    shared: Arc<Mutex<ServeState>>,
    action_lock: Arc<tokio::sync::Mutex<()>>,
    paths: Arc<Paths>,
    log_path: Arc<PathBuf>,
) {
    let (reader, mut writer) = stream.into_split();
    let mut buf_reader = AsyncBufReader::new(reader);
    let mut line = String::new();
    if buf_reader.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let reply = match serde_json::from_str::<Value>(&line) {
        Ok(req) => process_serve_req(req, shared, action_lock, paths, log_path).await,
        Err(e) => json!({ "error": format!("JSON inválido: {e}") }),
    };
    let mut out = serde_json::to_vec(&reply).unwrap_or_else(|_| b"{}".to_vec());
    out.push(b'\n');
    let _ = writer.write_all(&out).await;
    let _ = writer.flush().await;
}

async fn process_serve_req(
    req: Value,
    shared: Arc<Mutex<ServeState>>,
    action_lock: Arc<tokio::sync::Mutex<()>>,
    paths: Arc<Paths>,
    log_path: Arc<PathBuf>,
) -> Value {
    let action = req.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let bench_name = shared.lock().unwrap().name.clone();
    // Internal supervisor housekeeping (viewport resize, auto-resume disabling human input)
    // must never reset a bench's idle timer.
    let is_housekeeping = matches!(action, "status" | "ping" | "resize")
        || (action == "human-input"
            && !req.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false));
    if !is_housekeeping {
        touch_activity(&paths, &bench_name);
    }

    match action {
        "ping" => json!({ "ok": true, "name": bench_name, "protocol_version": 2 }),
        "status" => {
            // Fast status without spawning `xdotool getdisplaygeometry` on every heartbeat!
            // Only query xdotool if caller explicitly asks `refresh_geometry: true`.
            let refresh_geom = req
                .get("refresh_geometry")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if refresh_geom
                && let Ok(out) = Command::new("xdotool").arg("getdisplaygeometry").output()
                && out.status.success()
            {
                let parts: Vec<&str> = std::str::from_utf8(&out.stdout)
                    .unwrap_or("")
                    .split_whitespace()
                    .collect();
                if parts.len() == 2 {
                    shared.lock().unwrap().geometry = format!("{}x{}", parts[0], parts[1]);
                }
            }
            let st = shared.lock().unwrap();
            let (mode, _) = mode_of(&paths, &st.name);
            let owner = load_owner(&paths, &st.name).map(|o| o.owner);
            json!({
                "name": st.name,
                "protocol_version": 2,
                "engine": "rust",
                "engine_version": ENGINE_VERSION,
                "display": st.display,
                "geometry": st.geometry,
                "server_pid": st.server_pid,
                "browser_scale": st.browser_scale,
                "render_driver": st.render_driver,
                "viewer_socket": st.viewer_socket.to_string_lossy(),
                "clipboard_bridge": false,
                "physical_input": false,
                "state": st.state_dir.to_string_lossy(),
                "env": st.env_map,
                "control_mode": if mode == crate::control::ControlMode::Humano { "humano" } else { "agente" },
                "mode": mode.as_str(),
                "coop": mode == crate::control::ControlMode::Coop,
                "owner": owner,
                "human_input": {
                    "enabled": st.human_input_enabled,
                    "confirmed": st.human_input_confirmed,
                },
                "tasks": cgroup_tasks_self(),
            })
        }
        "human-input" => {
            let _guard = action_lock.lock().await;
            let enabled = req.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
            let val = if enabled { "1" } else { "0" };
            let res = tokio::task::spawn_blocking(move || -> Result<()> {
                let status = Command::new("vncconfig")
                    .args([
                        "-set",
                        &format!("AcceptKeyEvents={val}"),
                        &format!("AcceptPointerEvents={val}"),
                    ])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .context("vncconfig não iniciou")?;
                if !status.success() {
                    bail!("vncconfig retornou {status}");
                }
                for param in ["AcceptKeyEvents", "AcceptPointerEvents"] {
                    let out = Command::new("vncconfig")
                        .args(["-get", param])
                        .output()
                        .context("vncconfig -get falhou")?;
                    let got = String::from_utf8_lossy(&out.stdout).trim().to_lowercase();
                    let ok = if enabled {
                        matches!(got.as_str(), "1" | "true" | "on")
                    } else {
                        matches!(got.as_str(), "0" | "false" | "off")
                    };
                    if !ok {
                        bail!("Servidor não confirmou a mudança de controle ({param}={got})");
                    }
                }
                Ok(())
            })
            .await;

            match res {
                Ok(Ok(())) => {
                    let mut st = shared.lock().unwrap();
                    st.human_input_enabled = enabled;
                    st.human_input_confirmed = true;
                    json!({ "human_input": enabled })
                }
                Ok(Err(e)) => {
                    shared.lock().unwrap().human_input_confirmed = false;
                    json!({ "error": e.to_string() })
                }
                Err(e) => json!({ "error": e.to_string() }),
            }
        }
        "resize" => {
            let _guard = action_lock.lock().await;
            let req_w = req.get("width").and_then(|v| v.as_i64()).unwrap_or(1600) as i32;
            let req_h = req.get("height").and_then(|v| v.as_i64()).unwrap_or(1000) as i32;
            let (tw, th) = crate::config::clamp_viewport(req_w, req_h);
            let target_geom = format!("{tw}x{th}");
            {
                let st = shared.lock().unwrap();
                if st.geometry == target_geom {
                    return json!({ "ok": true, "geometry": target_geom, "changed": false });
                }
            }
            let disp = shared.lock().unwrap().display.clone();
            let auth = paths.bench_runtime(&bench_name).join("Xauthority");
            let res = tokio::task::spawn_blocking(move || apply_xvnc_randr_resize(&disp, &auth, tw, th))
                .await;
            match res {
                Ok(Ok(())) => {
                    shared.lock().unwrap().geometry = target_geom.clone();
                    update_session_geometry(&paths, &bench_name, &target_geom);
                    json!({ "ok": true, "geometry": target_geom, "changed": true })
                }
                Ok(Err(e)) => json!({ "error": e.to_string() }),
                Err(e) => json!({ "error": e.to_string() }),
            }
        }
        "clipboard-set" => {
            let _guard = action_lock.lock().await;
            let text = req
                .get("input")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let res = tokio::task::spawn_blocking(move || -> Result<i32> {
                let mut child = Command::new("xclip")
                    .args(["-selection", "clipboard", "-in"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(text.as_bytes())?;
                }
                Ok(child.wait()?.code().unwrap_or(1))
            })
            .await;
            match res {
                Ok(Ok(rc)) => json!({ "returncode": rc, "stdout": "", "stderr": "" }),
                Ok(Err(e)) => json!({ "error": e.to_string() }),
                Err(e) => json!({ "error": e.to_string() }),
            }
        }
        "clipboard-get" => {
            let res = tokio::task::spawn_blocking(|| {
                Command::new("xclip")
                    .args(["-selection", "clipboard", "-out"])
                    .output()
            })
            .await;
            match res {
                Ok(Ok(out)) => json!({
                    "returncode": out.status.code().unwrap_or(1),
                    "stdout": String::from_utf8_lossy(&out.stdout),
                    "stderr": String::from_utf8_lossy(&out.stderr),
                }),
                Ok(Err(e)) => json!({ "error": e.to_string() }),
                Err(e) => json!({ "error": e.to_string() }),
            }
        }
        "screenshot" => {
            let output = req
                .get("output")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if output.is_empty() {
                return json!({ "error": "Informe output para screenshot" });
            }
            let res = tokio::task::spawn_blocking(move || {
                Command::new("import")
                    .args(["-window", "root", &output])
                    .output()
            })
            .await;
            match res {
                Ok(Ok(out)) => json!({
                    "returncode": out.status.code().unwrap_or(1),
                    "stdout": String::from_utf8_lossy(&out.stdout),
                    "stderr": String::from_utf8_lossy(&out.stderr),
                }),
                Ok(Err(e)) => json!({ "error": e.to_string() }),
                Err(e) => json!({ "error": e.to_string() }),
            }
        }
        "launch" => {
            let _guard = action_lock.lock().await;
            let argv: Vec<String> = req
                .get("argv")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if argv.is_empty() {
                return json!({ "error": "argv inválido" });
            }
            let profile = shared.lock().unwrap().state_dir.join("chromium");
            if !crate::shared::is_own_browser(&argv, &profile)
                && let Err(e) = crate::shared::refuse_program(&bench_name, &argv)
            {
                return json!({ "error": e.to_string() });
            }
            let cwd = req
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(PathBuf::from)
                .unwrap_or_else(|| shared.lock().unwrap().state_dir.clone());
            let extra_env: BTreeMap<String, String> = req
                .get("env")
                .and_then(|v| v.as_object())
                .map(|o| {
                    o.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let display = shared.lock().unwrap().display.clone();
            let log_f = OpenOptions::new().create(true).append(true).open(&*log_path);
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..]).current_dir(&cwd).stdin(Stdio::null());
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            if let Ok(lf) = log_f {
                if let Ok(lf2) = lf.try_clone() {
                    cmd.stdout(Stdio::from(lf)).stderr(Stdio::from(lf2));
                }
            }
            match cmd.spawn() {
                Ok(child) => json!({
                    "pid": child.id(),
                    "display": display,
                    "name": bench_name,
                }),
                Err(e) => json!({ "error": format!("falha ao lançar {}: {e}", argv[0]) }),
            }
        }
        "exec" => {
            let _guard = action_lock.lock().await;
            let argv: Vec<String> = req
                .get("argv")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if argv.is_empty() {
                return json!({ "error": "argv inválido" });
            }
            if let Err(e) = crate::shared::refuse_program(&bench_name, &argv) {
                return json!({ "error": e.to_string() });
            }
            let cwd = req
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(PathBuf::from)
                .unwrap_or_else(|| shared.lock().unwrap().state_dir.clone());
            let timeout = req
                .get("timeout")
                .and_then(|v| v.as_f64())
                .unwrap_or(60.0)
                .clamp(1.0, 300.0);
            let stdin_data = req
                .get("input")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let mut cmd = tokio::process::Command::new(&argv[0]);
            cmd.args(&argv[1..])
                .current_dir(&cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            match cmd.spawn() {
                Ok(mut child) => {
                    if !stdin_data.is_empty()
                        && let Some(mut sin) = child.stdin.take()
                    {
                        let _ = sin.write_all(stdin_data.as_bytes()).await;
                    }
                    match tokio::time::timeout(
                        Duration::from_secs_f64(timeout),
                        child.wait_with_output(),
                    )
                    .await
                    {
                        Ok(Ok(out)) => {
                            let mut stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                            let mut stderr = String::from_utf8_lossy(&out.stderr).into_owned();
                            stdout.truncate(500_000);
                            stderr.truncate(500_000);
                            json!({
                                "returncode": out.status.code().unwrap_or(1),
                                "stdout": stdout,
                                "stderr": stderr,
                            })
                        }
                        Ok(Err(e)) => json!({ "error": e.to_string() }),
                        Err(_) => json!({
                            "error": "Comando excedeu o tempo; processo encerrado dentro da bancada"
                        }),
                    }
                }
                Err(e) => json!({ "error": format!("falha ao executar {}: {e}", argv[0]) }),
            }
        }
        other => json!({ "error": format!("Ação desconhecida: {other}") }),
    }
}

fn ensure_openbox_config(paths: &Paths) -> Result<PathBuf> {
    let target = if paths.openbox_xml.exists() {
        paths.openbox_xml.clone()
    } else {
        paths.config_dir.join("openbox.xml")
    };
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <resistance><strength>10</strength><screen_edge_strength>20</screen_edge_strength></resistance>
  <focus><focusNew>yes</focusNew><followMouse>no</followMouse></focus>
  <desktops><number>1</number><firstdesk>1</firstdesk><names><name>Bancada</name></names></desktops>
  <placement><policy>Smart</policy><center>yes</center></placement>
  <keyboard>
    <keybind key="W-Return"><action name="Execute"><command>xterm -fa monospace -fs 12 -bg '#101b29' -fg '#e8f0f8'</command></action></keybind>
    <keybind key="A-Tab"><action name="NextWindow"/></keybind>
    <keybind key="A-F4"><action name="Close"/></keybind>
  </keyboard>
  <applications>
    <application class="Chromium" type="normal"><decor>yes</decor></application>
  </applications>
</openbox_config>
"#;
    if !target.exists() {
        atomic_write_private(&target, xml.as_bytes())?;
    } else if let Ok(cur) = fs::read_to_string(&target)
        && (cur.contains("<maximized>true</maximized>") || cur.contains("<maximized>yes</maximized>"))
    {
        // Strip legacy forced-maximize so Chromium mission windows can auto-tile side-by-side!
        let patched = cur
            .replace("<maximized>true</maximized>", "<decor>yes</decor>")
            .replace("<maximized>yes</maximized>", "<decor>yes</decor>");
        let _ = atomic_write_private(&target, patched.as_bytes());
    }
    Ok(target)
}

/// Strip `<maximized>true|yes</maximized>` from a live bench's openbox.xml and ask Openbox to reload
/// without restarting the bench or losing any open Chromium session.
pub fn sync_openbox_no_maximize(paths: &Paths, name: &str) {
    let ob_path = paths
        .bench_state(name)
        .join("config/agent-bench/openbox.xml");
    let mut changed = false;
    for candidate in [ob_path, paths.openbox_xml.clone()] {
        if let Ok(cur) = fs::read_to_string(&candidate)
            && (cur.contains("<maximized>true</maximized>") || cur.contains("<maximized>yes</maximized>"))
        {
            let patched = cur
                .replace("<maximized>true</maximized>", "<decor>yes</decor>")
                .replace("<maximized>yes</maximized>", "<decor>yes</decor>");
            if atomic_write_private(&candidate, patched.as_bytes()).is_ok() {
                changed = true;
            }
        }
    }
    if changed
        && let Ok(sess) = read_session_json(paths, name)
        && let Some(disp) = sess.get("display").and_then(|v| v.as_str())
    {
        let auth = paths.bench_runtime(name).join("Xauthority");
        let _ = Command::new("openbox")
            .arg("--reconfigure")
            .env("DISPLAY", disp)
            .env("XAUTHORITY", &auth)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Resize a running Xvnc display live via RandR (`VNC-0`) without restarting Xvnc or Chromium.
pub fn apply_xvnc_randr_resize(display: &str, xauth: &Path, width: u32, height: u32) -> Result<()> {
    let mode_name = format!("ab_{width}x{height}");
    let q = Command::new("xrandr")
        .arg("-q")
        .env("DISPLAY", display)
        .env("XAUTHORITY", xauth)
        .output()
        .context("xrandr -q falhou")?;
    let q_text = String::from_utf8_lossy(&q.stdout);
    let output_name = q_text
        .lines()
        .find(|l| l.contains(" connected"))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or("VNC-0")
        .to_string();

    // If the exact mode name isn't registered yet, create a clean 60Hz synthetic RandR modeline.
    if !q_text.contains(&mode_name) {
        let h_sync_start = width + 8;
        let h_sync_end = width + 16;
        let h_total = width + 24;
        let v_sync_start = height + 1;
        let v_sync_end = height + 3;
        let v_total = height + 6;
        let px_mhz = (h_total as f64 * v_total as f64 * 60.0) / 1_000_000.0;
        let new_out = Command::new("xrandr")
            .args([
                "--newmode",
                &mode_name,
                &format!("{px_mhz:.2}"),
                &width.to_string(),
                &h_sync_start.to_string(),
                &h_sync_end.to_string(),
                &h_total.to_string(),
                &height.to_string(),
                &v_sync_start.to_string(),
                &v_sync_end.to_string(),
                &v_total.to_string(),
                "-hsync",
                "+vsync",
            ])
            .env("DISPLAY", display)
            .env("XAUTHORITY", xauth)
            .output()
            .context("xrandr --newmode falhou")?;
        if !new_out.status.success() {
            let err = String::from_utf8_lossy(&new_out.stderr);
            if !err.contains("BadName") {
                bail!("xrandr --newmode falhou: {}", err.trim());
            }
        }
    }

    let _ = Command::new("xrandr")
        .args(["--addmode", &output_name, &mode_name])
        .env("DISPLAY", display)
        .env("XAUTHORITY", xauth)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let set_out = Command::new("xrandr")
        .args(["--output", &output_name, "--mode", &mode_name])
        .env("DISPLAY", display)
        .env("XAUTHORITY", xauth)
        .output()
        .context("xrandr --output --mode falhou")?;
    if !set_out.status.success() {
        bail!(
            "xrandr --output {output_name} --mode {mode_name} falhou: {}",
            String::from_utf8_lossy(&set_out.stderr).trim()
        );
    }
    // Repaint dark background to match new dimensions cleanly.
    let _ = Command::new("xsetroot")
        .args(["-solid", "#101b29"])
        .env("DISPLAY", display)
        .env("XAUTHORITY", xauth)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(())
}

fn update_session_geometry(paths: &Paths, name: &str, geom: &str) {
    let p = paths.bench_runtime(name).join("session.json");
    if let Ok(text) = fs::read_to_string(&p)
        && let Ok(mut val) = serde_json::from_str::<Value>(&text)
    {
        val["geometry"] = json!(geom);
        if let Ok(bytes) = serde_json::to_vec_pretty(&val) {
            let _ = atomic_write_private(&p, &bytes);
        }
    }
}

fn read_session_json(paths: &Paths, name: &str) -> Result<Value> {
    let p = paths.bench_runtime(name).join("session.json");
    let text = fs::read_to_string(&p)?;
    Ok(serde_json::from_str(&text)?)
}

/// Read the live `(width, height)` of a running bench (fast path from `session.json`).
pub fn current_geometry(paths: &Paths, name: &str) -> (u32, u32) {
    if let Ok(sess) = read_session_json(paths, name)
        && let Some(g) = sess.get("geometry").and_then(|v| v.as_str())
        && let Some(dims) = crate::config::parse_geometry(g)
    {
        return dims;
    }
    (1600, 1000)
}

/// Read the Chromium `--force-device-scale-factor` for a running bench (default `1.0`).
/// CDP `Browser.setWindowBounds` operates in DIPs, so X11 pixels must be divided by this scale.
pub fn current_browser_scale(paths: &Paths, name: &str) -> f64 {
    if let Ok(sess) = read_session_json(paths, name)
        && let Some(s) = sess.get("browser_scale").and_then(|v| v.as_str())
        && let Ok(val) = s.trim().parse::<f64>()
        && val.is_finite()
        && val > 0.25
        && val <= 4.0
    {
        return val;
    }
    1.0
}

/// Resize a running bench live to `(width, height)` (clamped to safe bounds).
/// Works both with v2.1+ `serve` RPC and transparently falls back to direct `xrandr`
/// on already-running older `serve` instances so live benches never need a restart!
pub fn resize_bench(paths: &Paths, name: &str, width: i32, height: i32) -> Result<Value> {
    let name = validate_name(name)?;
    let (tw, th) = crate::config::clamp_viewport(width, height);
    let target_geom = format!("{tw}x{th}");
    sync_openbox_no_maximize(paths, &name);

    match bench_rpc(
        paths,
        &name,
        &json!({ "action": "resize", "width": tw, "height": th }),
        4,
    ) {
        Ok(v) => Ok(v),
        Err(err) if err.to_string().contains("Ação desconhecida") => {
            let cur = current_geometry(paths, &name);
            if cur == (tw, th) {
                return Ok(json!({ "ok": true, "geometry": target_geom, "changed": false }));
            }
            let sess = read_session_json(paths, &name)?;
            let disp = sess
                .get("display")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("session.json sem display"))?;
            let auth = paths.bench_runtime(&name).join("Xauthority");
            apply_xvnc_randr_resize(disp, &auth, tw, th)?;
            update_session_geometry(paths, &name, &target_geom);
            Ok(json!({ "ok": true, "geometry": target_geom, "changed": true, "fallback": "xrandr" }))
        }
        Err(e) => Err(e),
    }
}

pub fn start(paths: &Paths, name: &str, owner: Option<&str>) -> Result<Value> {
    let name = validate_name(name)?;
    let _ = claim_owner(paths, &name, owner);
    if let Ok(info) = bench_rpc(paths, &name, &json!({ "action": "status" }), 2) {
        touch_activity(paths, &name);
        return Ok(info);
    }
    crate::shared::wait_for_memory(&name)?;
    let env_vars = systemd_env()?;
    let service = bench_service(&name)?;
    let full = paths.bench_runtime(&name).join("display-full");
    let _ = fs::remove_file(&full);
    let status = Command::new("systemctl")
        .args(["--user", "start", &service])
        .env_clear()
        .envs(env_vars)
        .status()
        .context("executando systemctl --user start")?;
    if !status.success() {
        bail!("Falha ao iniciar {service} (verifique journalctl --user -u {service})");
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(info) = bench_rpc(paths, &name, &json!({ "action": "status" }), 1) {
            touch_activity(paths, &name);
            return Ok(info);
        }
        if full.exists() {
            bail!("{}", crate::display::full_message(&name));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!("Bancada {name} não iniciou em 20s. Consulte agent-bench doctor {name} e journalctl --user -u {service}")
}

pub fn stop(paths: &Paths, name: &str, preserve_profile: bool) -> Result<()> {
    stop_inner(paths, name, preserve_profile, true)
}

/// `notify_views = false` when called from inside the views supervisor itself: its own RPC
/// socket is served by the same loop, so a refresh request would only block until timeout.
fn stop_inner(paths: &Paths, name: &str, preserve_profile: bool, notify_views: bool) -> Result<()> {
    let name = validate_name(name)?;
    let rt = paths.bench_runtime(&name);
    let marker = rt.join("preserve-profile-on-stop");
    if preserve_profile && rt.exists() {
        let _ = fs::write(&marker, b"");
    }
    let env_vars = systemd_env()?;
    let service = bench_service(&name)?;
    let res = Command::new("systemctl")
        .args(["--user", "stop", &service])
        .env_clear()
        .envs(env_vars)
        .status();
    if preserve_profile {
        let _ = fs::remove_file(&marker);
    }
    let status = res?;
    if !status.success() {
        bail!("systemctl stop {service} falhou ({status})");
    }
    if notify_views {
        let _ = views_rpc(paths, "refresh", "");
    }
    Ok(())
}

/// Fast, single-pass browser validation via `SingletonLock` -> PID -> cgroup v2 -> HTTP `/json/version`.
/// Avoids scanning all 500+ `/proc` PIDs multiple times per command!
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserSnapshot {
    pub status: String,
    pub profile: String,
    pub user_data_dir: String,
    pub prepared: bool,
    pub lives_in: Option<String>,
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(rename = "webSocketDebuggerUrl", skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// A PID from the previous boot may already belong to a non-browser
// process. Leave cleanup to Chromium and never remove a profile lock here.
fn lock_predates_boot(lock: &Path, stat: &str) -> bool {
    let boot = stat
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|s| s.trim().parse::<u64>().ok());
    let modified = fs::symlink_metadata(lock)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    matches!((modified, boot), (Some(m), Some(b)) if m.as_secs() < b)
}

#[test]
fn stale_profile_lock_with_reused_pid() {
    let path = Path::new(file!());
    let t = fs::metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(lock_predates_boot(
        path,
        &format!("cpu 1 2\nbtime {}", t + 1)
    ));
    assert!(!lock_predates_boot(path, &format!("btime {t}")));
    assert!(!lock_predates_boot(path, "btime invalid"));
    assert!(!lock_predates_boot(path, ""));
}

pub fn profile_owner_process(profile: &Path) -> Result<Option<(u32, Option<String>)>> {
    let lock = profile.join("SingletonLock");
    let Ok(target) = fs::read_link(&lock) else {
        return Ok(None);
    };
    let target_str = target.to_string_lossy();
    let Some((host, pid_str)) = target_str.rsplit_once('-') else {
        bail!("CHROMIUM_LOCALIZACAO_INDETERMINADA: SingletonLock malformado");
    };
    let my_host = gethostname();
    if host != my_host {
        bail!("CHROMIUM_LOCALIZACAO_INDETERMINADA: lock de outro host ({host})");
    }
    let pid: u32 = pid_str
        .parse()
        .map_err(|_| anyhow!("CHROMIUM_LOCALIZACAO_INDETERMINADA: PID inválido"))?;
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        return Ok(None); // Stale lock after reboot/crash; Chromium cleans it on launch.
    }
    // A crashed Chromium may remain briefly as a zombie child. Its /proc entry
    // still exists, but cmdline is empty; treat it like the stale lock above so
    // Chromium can clean its own singleton files when the profile is reopened.
    if let Ok(stat) = fs::read_to_string(proc_dir.join("stat"))
        && let Some((_, fields)) = stat.rsplit_once(") ")
        && fields.split_whitespace().next() == Some("Z")
    {
        return Ok(None);
    }
    let cmd = fs::read(proc_dir.join("cmdline"))?;
    let first_arg = cmd
        .split(|&b| b == 0 || b == b' ')
        .next()
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .unwrap_or_default();
    let exe_name = Path::new(&first_arg)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if exe_name != "chromium" && exe_name != "chrome" {
        if matches!(profile.join("SingletonSocket").try_exists(), Ok(false))
            && let Ok(stat) = fs::read_to_string("/proc/stat")
            && lock_predates_boot(&lock, &stat)
        {
            return Ok(None);
        }
        bail!("CHROMIUM_LOCALIZACAO_INDETERMINADA: PID do lock não é Chromium");
    }
    let cgroup = fs::read_to_string(proc_dir.join("cgroup"))?;
    let bench = extract_bench_from_cgroup(&cgroup);
    Ok(Some((pid, bench)))
}

pub fn extract_bench_from_cgroup(cgroup_text: &str) -> Option<String> {
    let marker = "agent-bench@";
    let start = cgroup_text.find(marker)? + marker.len();
    let rest = &cgroup_text[start..];
    let end = rest.find(".service")?;
    let candidate = &rest[..end];
    if validate_name(candidate).is_ok() {
        Some(candidate.to_string())
    } else {
        None
    }
}

fn gethostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

pub fn http_local_get_json(port: u16, path: &str, method: &str) -> Result<Value> {
    let mut stream = TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(2),
    )?;
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;

    // Read status line + headers and exact Content-Length / chunked body (never hang on keep-alive!).
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader.read_line(&mut status_line)?;
    if n == 0 {
        bail!("HTTP {method} {path} devolveu resposta vazia");
    }
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        bail!("HTTP {method} {path} falhou: {}", status_line.trim());
    }

    let mut content_len: Option<usize> = None;
    let mut chunked = false;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                if let Ok(len) = val.parse::<usize>() {
                    content_len = Some(len);
                }
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }
    let body = if let Some(len) = content_len {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        String::from_utf8(buf)?
    } else if chunked {
        let mut out = Vec::new();
        loop {
            let mut size_line = String::new();
            if reader.read_line(&mut size_line)? == 0 {
                break;
            }
            let size_hex = size_line.split(';').next().unwrap_or("").trim();
            let chunk_size = usize::from_str_radix(size_hex, 16).unwrap_or(0);
            if chunk_size == 0 {
                break;
            }
            let mut chunk = vec![0u8; chunk_size];
            reader.read_exact(&mut chunk)?;
            out.extend_from_slice(&chunk);
            let mut crlf = String::new();
            let _ = reader.read_line(&mut crlf);
        }
        String::from_utf8(out)?
    } else {
        let mut raw = String::new();
        let _ = reader.read_to_string(&mut raw);
        raw
    };
    Ok(serde_json::from_str(body.trim())?)
}

/// Websocket URL of the browser running in the bench, read from its profile without asking it.
pub fn browser_identity(paths: &Paths, name: &str) -> Option<String> {
    let profile = paths.bench_state(name).join("chromium");
    let (_, lives_in) = profile_owner_process(&profile).ok()??;
    if lives_in.as_deref() != Some(name) {
        return None;
    }
    endpoint_ws_url(&fs::read_to_string(profile.join("DevToolsActivePort")).ok()?)
}

/// `DevToolsActivePort` holds the port on its first line and the browser path on the second.
pub(crate) fn endpoint_ws_url(text: &str) -> Option<String> {
    let mut lines = text.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    path.starts_with("/devtools/browser/").then(|| format!("ws://127.0.0.1:{port}{path}"))
}

pub fn browser_snapshot(paths: &Paths, name: &str) -> BrowserSnapshot {
    let st = paths.bench_state(name);
    let profile = st.join("chromium");
    let mut snap = BrowserSnapshot {
        status: "fechado".into(),
        profile: "bancada".into(),
        user_data_dir: profile.to_string_lossy().into_owned(),
        prepared: profile.join("Default").is_dir(),
        lives_in: None,
        pid: None,
        port: None,
        version: None,
        ws_url: None,
        browser_url: None,
        error: None,
    };

    let owner = match profile_owner_process(&profile) {
        Ok(o) => o,
        Err(e) => {
            snap.status = "bloqueado".into();
            snap.error = Some(e.to_string());
            return snap;
        }
    };
    let Some((pid, lives_in_opt)) = owner else {
        return snap;
    };
    let location = lives_in_opt.unwrap_or_else(|| "desktop".into());
    snap.pid = Some(pid);
    snap.lives_in = Some(location.clone());
    if location != name {
        snap.status = "bloqueado".into();
        snap.error = Some(format!(
            "CHROMIUM_FORA_DA_BANCADA: perfil pertence a {location}; solicitado {name}."
        ));
        return snap;
    }

    let endpoint_path = profile.join("DevToolsActivePort");
    let Ok(text) = fs::read_to_string(&endpoint_path) else {
        snap.status = "endpoint sem conexão; abra o navegador da bancada".into();
        return snap;
    };
    let mut lines = text.lines();
    let Some(port) = lines.next().and_then(|l| l.trim().parse::<u16>().ok()) else {
        snap.status = "endpoint sem conexão; abra o navegador da bancada".into();
        return snap;
    };
    let ws_path = lines.next().unwrap_or("").trim();
    if !ws_path.starts_with("/devtools/browser/") {
        snap.status = "endpoint sem conexão; abra o navegador da bancada".into();
        return snap;
    }
    let Ok(version_json) = http_local_get_json(port, "/json/version", "GET") else {
        snap.status = "endpoint sem conexão; abra o navegador da bancada".into();
        return snap;
    };
    let ws_url = version_json
        .get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if !ws_url.ends_with(ws_path) {
        snap.status = "endpoint sem conexão; abra o navegador da bancada".into();
        return snap;
    }
    snap.status = "conectado".into();
    snap.port = Some(port);
    snap.version = version_json
        .get("Browser")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    snap.ws_url = Some(ws_url);
    snap.browser_url = Some(format!("http://127.0.0.1:{port}"));
    snap
}

/// `--remote-allow-origins=` for explicit http(s)://127.0.0.1|localhost:PORT origins only.
pub fn cdp_allow_origins_arg(origins: &[String]) -> Option<String> {
    let ok: Vec<&str> = origins
        .iter()
        .map(|o| o.trim())
        .filter(|o| {
            url::Url::parse(o).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && matches!(u.host_str(), Some("127.0.0.1" | "localhost"))
                    && u.port().is_some()
                    && u.path() == "/"
                    && !o.ends_with('/')
            })
        })
        .collect();
    (!ok.is_empty()).then(|| format!("--remote-allow-origins={}", ok.join(",")))
}

pub fn cdp_port_from_info(info: &Value) -> Result<u16> {
    let display = info
        .get("display")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let num: u16 = display
        .strip_prefix(':')
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("CDP_PORTA_INDEFINIDA: bancada sem display conhecido"))?;
    Ok(CDP_PORT_BASE + num)
}

fn publish_endpoint(state: &Path, port: u16) -> Result<bool> {
    let profile = state.join("chromium");
    let version = http_local_get_json(port, "/json/version", "GET")?;
    let ws_url = version
        .get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let parsed = url::Url::parse(ws_url)?;
    let path = parsed.path();
    if !path.starts_with("/devtools/browser/") {
        return Ok(false);
    }
    atomic_write_private(
        &profile.join("DevToolsActivePort"),
        format!("{port}\n{path}\n").as_bytes(),
    )?;
    Ok(true)
}

/// Returns true when a Chromium tab URL is an idle/blank placeholder that can be reused by a new mission.
pub fn is_idle_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty()
        || trimmed == "about:blank"
        || trimmed == "chrome://newtab/"
        || trimmed == "chrome://newtab"
        || (trimmed.starts_with("file://") && trimmed.ends_with("/standby.html"))
}

/// Returns true if a CDP `/json/list` JSON array contains at least one real (non-idle) page tab.
pub fn cdp_targets_have_active_page(targets: &Value) -> bool {
    targets
        .as_array()
        .is_some_and(|arr| {
            arr.iter().any(|t| {
                t.get("type").and_then(|v| v.as_str()) == Some("page")
                    && t.get("url")
                        .and_then(|v| v.as_str())
                        .is_some_and(|u| !is_idle_url(u))
            })
        })
}

/// Parse hex window IDs from `xprop -root _NET_CLIENT_LIST`.
pub fn parse_xprop_client_list(output: &str) -> Vec<String> {
    let Some((_, rhs)) = output.split_once('#') else {
        return Vec::new();
    };
    rhs.split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|tok| {
            tok.starts_with("0x")
                && u64::from_str_radix(tok.trim_start_matches("0x"), 16)
                    .is_ok_and(|id| id != 0)
        })
        .map(str::to_string)
        .collect()
}

/// Returns true if `xprop` output for a window belongs to Chromium/Chrome.
pub fn is_chromium_wm_class(xprop_output: &str) -> bool {
    xprop_output.lines().any(|line| {
        if !line.starts_with("WM_CLASS(") {
            return false;
        }
        let lower = line.to_ascii_lowercase();
        lower.contains("\"chromium")
            || lower.contains("chromium\"")
            || lower.contains("\"google-chrome")
            || lower.contains("\"brave-browser")
    })
}

/// Extract `_NET_WM_NAME` (or fallback `WM_NAME`) from `xprop -id` output.
pub fn extract_xprop_title(xprop_output: &str) -> Option<String> {
    for prefix in ["_NET_WM_NAME(", "WM_NAME("] {
        for line in xprop_output.lines() {
            if !line.starts_with(prefix) {
                continue;
            }
            if let Some((_, rhs)) = line.split_once(" = ") {
                let trimmed = rhs.trim();
                let unquoted = trimmed
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(trimmed);
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

/// Returns true if a Chromium window title represents the idle/standby placeholder screen.
pub fn is_standby_window_title(title: &str) -> bool {
    let t = title.trim();
    t.is_empty()
        || t.starts_with("Bancada · ")
        || t.starts_with("Bancada \\302\\267 ")
        || matches!(
            t,
            "Chromium"
                | "about:blank"
                | "about:blank - Chromium"
                | "New Tab - Chromium"
                | "Nova guia - Chromium"
                | "Untitled - Chromium"
        )
}

/// How long the supervisor leaves a mute CDP port alone. Each unanswered read costs 3s
/// with the supervisor locked, which used to stall every other bench.
const MUTE_PORT_PAUSE: Duration = Duration::from_secs(15);

/// `/json/list` for the supervisor, skipping a port that just timed out.
pub(crate) fn cdp_targets_unless_mute(port: u16) -> Option<Value> {
    static MUTE: Mutex<BTreeMap<u16, Instant>> = Mutex::new(BTreeMap::new());
    if MUTE.lock().unwrap().get(&port).is_some_and(|t| t.elapsed() < MUTE_PORT_PAUSE) {
        return None;
    }
    match http_local_get_json(port, "/json/list", "GET") {
        Ok(targets) => {
            MUTE.lock().unwrap().remove(&port);
            Some(targets)
        }
        Err(e) => {
            let timed_out = e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
            });
            if timed_out {
                MUTE.lock().unwrap().insert(port, Instant::now());
            }
            None
        }
    }
}

/// Run a short query and give up after `limit`. `None` means no answer in time or no start.
/// Only for small outputs: the pipe is read after the command ends.
pub(crate) fn output_within(cmd: &mut Command, limit: Duration) -> Option<std::process::Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Whether anything real is shown on the bench's screen, keeping the last answer while its X
/// server does not reply (e.g. throttled by the bench memory limit). The views supervisor asks
/// under its lock, so one frozen bench must not hold up requests about the others.
pub fn has_visible_work(paths: &Paths, name: &str) -> bool {
    static SEEN: Mutex<BTreeMap<String, (bool, Option<Instant>)>> = Mutex::new(BTreeMap::new());
    let (last, frozen_at) = SEEN.lock().unwrap().get(name).copied().unwrap_or_default();
    if frozen_at.is_some_and(|at| at.elapsed() < Duration::from_secs(15)) {
        return last;
    }
    let seen = match visible_work(paths, name) {
        Some(now) => (now, None),
        None => (last, Some(Instant::now())),
    };
    SEEN.lock().unwrap().insert(name.to_string(), seen);
    seen.0
}

/// Inspect the bench's actual X11 + Chromium surface to determine whether anything real
/// (a non-standby web page or a non-Chromium GUI app/game) is currently shown on screen.
/// `false` for empty blue Openbox desktops and Chromium sitting only on `standby.html`;
/// `None` when the X server did not answer in time.
fn visible_work(paths: &Paths, name: &str) -> Option<bool> {
    const X_REPLY: Duration = Duration::from_millis(400);
    let Ok(sess) = read_session_json(paths, name) else {
        return Some(false);
    };

    // Fast path: check Chromium CDP `/json/list` over loopback (~0.3ms).
    let mut cdp_all_idle = false;
    if let Ok(port) = cdp_port_from_info(&sess)
        && let Some(targets) = cdp_targets_unless_mute(port)
    {
        if cdp_targets_have_active_page(&targets) {
            return Some(true);
        }
        cdp_all_idle = true;
    }

    // Check X11 top-level windows inside the bench's Xvnc display.
    let Some(disp) = sess.get("display").and_then(|v| v.as_str()) else {
        return Some(false);
    };
    let auth = paths.bench_runtime(name).join("Xauthority");
    let xprop = |args: &[&str]| {
        let mut cmd = Command::new("xprop");
        cmd.args(args).env("DISPLAY", disp).env("XAUTHORITY", &auth);
        output_within(&mut cmd, X_REPLY)
    };
    let root_out = xprop(&["-root", "_NET_CLIENT_LIST"])?;
    if !root_out.status.success() {
        return Some(false);
    }
    let window_ids = parse_xprop_client_list(&String::from_utf8_lossy(&root_out.stdout));
    if window_ids.is_empty() {
        return Some(false);
    }

    for wid in window_ids {
        let out = xprop(&["-id", &wid, "WM_CLASS", "_NET_WM_NAME", "WM_NAME"])?;
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        if !is_chromium_wm_class(&text) {
            // Non-Chromium app (game, Electron, Tauri, terminal, native GUI) is on screen!
            return Some(true);
        }
        if !cdp_all_idle
            && extract_xprop_title(&text).is_some_and(|title| !is_standby_window_title(&title))
        {
            return Some(true);
        }
    }

    Some(false)
}

/// Generate a calm dark standby HTML page for a bench (matching Openbox `#101b29` / Omarchy dark theme)
/// so idle benches never blind the user with a bright white `about:blank` window.
pub fn ensure_standby_page(paths: &Paths, name: &str) -> Result<String> {
    let st = paths.bench_state(name);
    ensure_private_dir(&st)?;
    let path = st.join("standby.html");
    let escaped_name = name
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let html = format!(
        r#"<!doctype html>
<html lang="pt-BR" translate="no">
<head>
<meta charset="utf-8">
<meta name="google" content="notranslate">
<title>Bancada · {escaped_name}</title>
<style>
  :root {{ color-scheme: dark; }}
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}
  html, body {{
    width: 100%; height: 100%;
    background: radial-gradient(circle at 50% 35%, #162338 0%, #0d1522 70%);
    color: #e2e8f0;
    font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
    display: flex; align-items: center; justify-content: center;
    user-select: none; overflow: hidden;
  }}
  .card {{
    text-align: center;
    padding: 36px 44px;
    border-radius: 20px;
    background: rgba(15, 23, 42, 0.72);
    border: 1px solid rgba(148, 163, 184, 0.16);
    box-shadow: 0 20px 50px rgba(0, 0, 0, 0.42);
    max-width: 520px;
  }}
  .pill {{
    display: inline-flex; align-items: center; gap: 10px;
    padding: 6px 14px; border-radius: 999px;
    background: rgba(14, 165, 233, 0.12);
    border: 1px solid rgba(56, 189, 248, 0.28);
    color: #7dd3fc; font-size: 13px; font-weight: 600;
    letter-spacing: 0.02em; margin-bottom: 18px;
  }}
  .dot {{
    width: 8px; height: 8px; border-radius: 50%;
    background: #38bdf8; box-shadow: 0 0 10px #38bdf8;
  }}
  h1 {{ font-size: 26px; font-weight: 700; color: #f8fafc; margin-bottom: 8px; }}
  p {{ font-size: 14px; color: #94a3b8; line-height: 1.5; margin-bottom: 22px; }}
  .hints {{ display: flex; flex-wrap: wrap; gap: 8px; justify-content: center; }}
  .hint {{
    font-size: 12px; color: #cbd5e1;
    background: rgba(30, 41, 59, 0.85);
    border: 1px solid rgba(148, 163, 184, 0.18);
    padding: 5px 10px; border-radius: 8px;
  }}
  .hint b {{ color: #f8fafc; font-weight: 600; }}
</style>
</head>
<body>
  <main class="card">
    <div class="pill"><span class="dot"></span>agent-bench v2</div>
    <h1>{escaped_name}</h1>
    <p>Bancada pronta e isolada · aguardando missão de agente.</p>
    <div class="hints">
      <span class="hint"><b>Focar</b> · Coop (mouse livre)</span>
      <span class="hint"><b>Super+Alt+A</b> · Pausar/Retomar</span>
      <span class="hint"><b>Super+Alt+P</b> · Espiar cofre</span>
    </div>
  </main>
</body>
</html>
"#
    );
    atomic_write_private(&path, html.as_bytes())?;
    let file_url = url::Url::from_file_path(&path)
        .map_err(|_| anyhow!("falha ao montar URL file:// para standby.html"))?;
    Ok(file_url.to_string())
}

fn extension_args(paths: &Paths, state: &Path) -> Vec<String> {
    let per_bench = state.join("extensoes");
    let text = fs::read_to_string(&per_bench)
        .or_else(|_| fs::read_to_string(paths.config_dir.join("extensoes-padrao")))
        .or_else(|_| fs::read_to_string(paths.home.join(".agents/desktop/extensoes-padrao")))
        .unwrap_or_default();
    let dirs: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.contains(','))
        .filter(|d| Path::new(d).join("manifest.json").is_file())
        .map(str::to_string)
        .collect();
    if dirs.is_empty() {
        return Vec::new();
    }
    vec![
        "--disable-features=DisableLoadExtensionCommandLineSwitch".into(),
        format!("--load-extension={}", dirs.join(",")),
    ]
}

pub(crate) fn chromium_base_flags(port: u16) -> Vec<String> {
    vec![
        "chromium".into(),
        "--ozone-platform=x11".into(),
        "--ozone-platform-hint=x11".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        format!("--remote-debugging-port={port}"),
        "--renderer-process-limit=8".into(),
        "--hide-crash-restore-bubble".into(),
        "--disable-background-networking".into(),
        "--disable-component-update".into(),
        "--disable-sync".into(),
        "--metrics-recording-only".into(),
        "--no-pings".into(),
        "--disable-default-apps".into(),
        "--disk-cache-size=67108864".into(),
        "--js-flags=--max-old-space-size=1024".into(),
    ]
}

pub fn open_browser(
    paths: &Paths,
    name: &str,
    info: &Value,
    urls: &[String],
) -> Result<BrowserSnapshot> {
    let _ctrl = acquire_control(paths, name)?;
    let st = paths.bench_state(name);
    let _block = FileLock::exclusive(&st.join("browser.lock"))?;
    let profile = provide_bench_profile(paths, name)?;

    let mut snap = browser_snapshot(paths, name);
    if snap.status == "bloqueado" {
        bail!("{}", snap.error.unwrap_or_else(|| "browser bloqueado".into()));
    }
    let port = cdp_port_from_info(info)?;
    if snap.status != "conectado" && snap.pid.is_some() {
        if publish_endpoint(&st, port).unwrap_or(false) {
            snap = browser_snapshot(paths, name);
        }
    }
    if snap.status != "conectado" {
        let mut catalog = ProfileCatalog::load(paths);
        catalog.touch_used(paths, name);
        if snap.pid.is_some() {
            bail!("Chromium da bancada está aberto sem CDP. Preserve a sessão.");
        }
        let _ = fs::remove_file(profile.join("DevToolsActivePort"));
        let mut argv: Vec<String> = chromium_base_flags(port);
        if let Some(scale) = info.get("browser_scale").and_then(|v| v.as_str()) {
            argv.push(format!("--force-device-scale-factor={scale}"));
        }
        let origins = cdp_allow_origins_arg(&paths.load_config().cdp_allow_origins);
        if let Some(arg) = origins {
            argv.push(arg);
        }
        argv.extend(extension_args(paths, &st));
        let standby_url =
            ensure_standby_page(paths, name).unwrap_or_else(|_| "about:blank".into());
        argv.extend([
            "--password-store=basic".into(),
            "--profile-directory=Default".into(),
            format!("--user-data-dir={}", profile.to_string_lossy()),
            standby_url,
        ]);
        argv.extend(crate::shared::pinned(paths, name));

        let render = detect_integrated_gpu();
        let gpu_env = chromium_gpu_env(&render);
        bench_rpc(
            paths,
            name,
            &json!({
                "action": "launch",
                "argv": argv,
                "cwd": env::current_dir().unwrap_or_else(|_| st.clone()).to_string_lossy(),
                "env": gpu_env,
            }),
            15,
        )?;

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let _ = publish_endpoint(&st, port);
            snap = browser_snapshot(paths, name);
            if snap.status == "bloqueado" {
                bail!("{}", snap.error.unwrap_or_else(|| "browser bloqueado".into()));
            }
            if snap.status == "conectado" {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }
    if snap.status != "conectado" {
        bail!("Chromium não expôs CDP dentro da bancada em 30s.");
    }
    if urls.is_empty() {
        return Ok(snap);
    }
    for url in urls {
        let encoded = url::form_urlencoded::byte_serialize(url.as_bytes()).collect::<String>();
        let _ = http_local_get_json(port, &format!("/json/new?{encoded}"), "PUT");
    }
    Ok(snap)
}

/// Unit `ExecStop`: cleanly SIGTERM Chromium so cookies flush before Xvnc dies,
/// and delete disposable `.efemero` profiles automatically unless preserved.
pub fn close_browser(paths: &Paths, name: &str) -> Result<Value> {
    let name = validate_name(name)?;
    let st = paths.bench_state(&name);
    let rt = paths.bench_runtime(&name);
    let profile = st.join("chromium");
    let mut closed = false;
    if let Ok(Some((pid, Some(owner_bench)))) = profile_owner_process(&profile)
        && owner_bench == name
    {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        closed = true;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            if stat.is_empty()
                || stat
                    .rsplit_once(')')
                    .and_then(|(_, r)| r.split_whitespace().next())
                    == Some("Z")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }
    let catalog = ProfileCatalog::load(paths);
    let preserve = catalog.is_persistent(&name)
        || st.join(".keep").exists()
        || rt.join("preserve-profile-on-stop").exists();
    let mut removed = false;
    if !preserve && profile.join(EPHEMERAL_MARK).exists() {
        let _ = fs::remove_dir_all(&profile);
        removed = true;
    }
    Ok(json!({ "closed": closed, "profile_removed": removed }))
}

pub fn ensure(
    paths: &Paths,
    name: &str,
    owner: Option<&str>,
    with_browser: bool,
    url: Option<&str>,
) -> Result<Value> {
    // MCP `bench_ensure`/`bench_cdp`/`bench_browser` of a bench hosted on another machine.
    if let Some(host) = crate::remote::remote_host(&paths.load_config(), name) {
        return crate::remote::ensure(paths, name, &host, with_browser, url);
    }
    let info = start(paths, name, owner)?;
    let cdp = if with_browser || url.is_some() {
        let urls: Vec<String> = url.into_iter().map(str::to_string).collect();
        open_browser(paths, name, &info, &urls)?
    } else {
        browser_snapshot(paths, name)
    };
    let view = views_rpc(paths, "sync", name).unwrap_or_else(|_| json!({}));
    let owner_rec = load_owner(paths, name);
    let mut out = info.as_object().cloned().unwrap_or_default();
    if let Some(vmap) = view.as_object() {
        for (k, v) in vmap {
            out.insert(k.clone(), v.clone());
        }
    }
    out.remove("env");
    out.insert("cdp".into(), serde_json::to_value(cdp)?);
    out.insert(
        "owner".into(),
        json!(owner_rec.map(|o| o.owner).unwrap_or_else(|| "unknown".into())),
    );
    Ok(Value::Object(out))
}

pub fn list_benches(paths: &Paths) -> Vec<Value> {
    let mut found = Vec::new();
    let Ok(rd) = fs::read_dir(&paths.runtime_dir) else {
        return found;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().join("control.sock").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    let catalog = ProfileCatalog::load(paths);
    for name in names {
        let Ok(status) = bench_rpc(paths, &name, &json!({ "action": "status" }), 1) else {
            continue;
        };
        let view = views_rpc(paths, "status", &name).unwrap_or_else(|_| json!({}));
        let owner = load_owner(paths, &name);
        let missions = crate::web::live_mission_summaries(paths, &name);
        found.push(json!({
            "name": name,
            "display": status.get("display"),
            "geometry": status.get("geometry"),
            "mode": status.get("mode").or_else(|| status.get("control_mode")),
            "control_mode": status.get("control_mode"),
            "workspace": view.get("workspace"),
            "monitor": view.get("monitor"),
            "viewer_pid": view.get("viewer_pid"),
            "owner": owner.as_ref().map(|o| &o.owner),
            "last_actor": owner.as_ref().map(|o| &o.last_actor),
            "persistent": catalog.is_persistent(&name),
            "missions": missions,
            "engine": status.get("engine").and_then(|v| v.as_str()).unwrap_or("python-legacy"),
        }));
    }
    found
}

fn bin_in_path(name: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if let Ok(meta) = fs::metadata(&candidate)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111 != 0)
        {
            return true;
        }
    }
    false
}

// The views supervisor publishes its default layout. Apply the same per-bench
// selection used to place the viewer before evaluating workspace_reserved.
pub(crate) fn doctor_layout(
    paths: &Paths,
    cfg: &BenchConfig,
    name: &str,
    supervisor: Option<Value>,
    monitors: &[(String, u32, u32, String)],
) -> crate::config::WorkspaceLayout {
    let default = supervisor
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_else(|| crate::config::resolve_layout(paths, cfg, monitors));
    crate::config::resolve_layout_for_bench(paths, cfg, name, &default, monitors)
}

/// Sanitized diagnostic report for a bench and host stack (never leaks page URLs or credentials).
pub fn doctor(paths: &Paths, cfg: &BenchConfig, name: &str) -> Result<Value> {
    let name = validate_name(name)?;
    let views_layout = views_rpc(paths, "layout", "").ok();
    let views_alive = views_layout.is_some();
    let monitors: Vec<_> = hypr::monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.name, m.width, m.height, m.description))
        .collect();
    let layout = doctor_layout(paths, cfg, &name, views_layout, &monitors);
    let render = detect_integrated_gpu();
    let bins = ["Xvnc", "openbox", "chromium", "vncviewer", "xdotool", "xclip"];
    let missing_bins: Vec<&str> = bins.iter().copied().filter(|b| !bin_in_path(b)).collect();
    let catalog = ProfileCatalog::load(paths);

    let info = bench_rpc(paths, &name, &json!({ "action": "status" }), 2).ok();
    let running = info.is_some();
    let view = views_rpc(paths, "status", &name).unwrap_or_else(|_| json!({}));
    let ws = view.get("workspace").and_then(|v| v.as_i64()).map(|v| v as i32);
    let browser = browser_snapshot(paths, &name);
    let recent_errors = recent_sanitized_errors(paths, &name, 5);
    let pending = crate::web::pending_checkpoints(paths, &name);
    let fila_waiting = fila::waiting_reason_for(paths, cfg, &name);
    let slots = crate::display::capacity();
    let blocked = !running && slots.exhausted();
    let ok = missing_bins.is_empty() && views_alive && !blocked;

    Ok(json!({
        "ok": ok,
        "running": running,
        "name": name,
        "at": now_brt_iso(),
        "engine": info.as_ref().and_then(|i| i.get("engine")).cloned().unwrap_or_else(|| json!("rust")),
        "engine_version": info.as_ref().and_then(|i| i.get("engine_version")).cloned().unwrap_or_else(|| json!(env!("CARGO_PKG_VERSION"))),
        "views_supervisor": views_alive,
        "missing_bins": missing_bins,
        "render_driver": render.driver,
        "render_node": render.render_node,
        "display": info.as_ref().and_then(|i| i.get("display")),
        "geometry": info.as_ref().and_then(|i| i.get("geometry")),
        "layout": layout,
        "workspace": ws,
        "workspace_reserved": ws.is_some_and(|w| layout.contains(w)),
        "viewer_running": view.get("viewer_pid").and_then(|v| v.as_u64()).is_some(),
        "mode": info.as_ref().and_then(|i| i.get("mode")),
        "tasks": info.as_ref().and_then(|i| i.get("tasks")),
        "persistent_profile": catalog.is_persistent(&name),
        "browser": browser,
        "missions": crate::web::live_mission_summaries(paths, &name),
        "pending_checkpoints": pending,
        "display_slots": slots,
        "display_advice": blocked.then(|| crate::display::full_message(&name)),
        "fila_waiting": fila_waiting,
        "recent_errors": recent_errors,
    }))
}

fn recent_sanitized_errors(paths: &Paths, name: &str, max: usize) -> Vec<Value> {
    let path = paths.bench_state(name).join("web-events.ndjson");
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    // Tail-only scan (last 64 KiB): O(1) even when web-events.ndjson approaches 2 MiB rotation limit!
    let mut skip_first = false;
    if let Ok(meta) = file.metadata()
        && meta.len() > 65_536
        && file.seek(SeekFrom::Start(meta.len() - 65_536)).is_ok()
    {
        skip_first = true;
    }
    let mut reader = BufReader::new(file);
    if skip_first {
        let mut discard = String::new();
        let _ = reader.read_line(&mut discard);
    }
    let mut errs = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        if !line.contains("error_reconcile") {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<Value>(&line)
            && row.get("outcome").and_then(|v| v.as_str()) == Some("error_reconcile")
        {
            errs.push(json!({
                "at": row.get("at"),
                "mission": row.get("mission"),
                "action": row.get("action"),
                "error_code": row.get("error_code"),
            }));
        }
    }
    if errs.len() > max {
        errs.split_off(errs.len() - max)
    } else {
        errs
    }
}

/// Benches whose whole session may stop for inactivity: never `cofre`, `always_open` or `never_stop`.
pub fn may_stop_when_idle(cfg: &BenchConfig, name: &str) -> bool {
    name != VAULT
        && name != "padrao"
        && !cfg.always_open.iter().any(|n| n == name)
        && !cfg.never_stop.iter().any(|n| n == name)
}

/// Established TCP connections to the bench's CDP port (a Playwright/CDP client still attached).
/// Reads `/proc/net/tcp{,6}` directly; returns 0 when the port is unknown.
pub fn cdp_clients(paths: &Paths, name: &str) -> usize {
    let Some(port) = fs::read_to_string(paths.bench_runtime(name).join("session.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| cdp_port_from_info(&v).ok())
    else {
        return 0;
    };
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|p| fs::read_to_string(p).ok())
        .map(|text| count_established_to(&text, port))
        .sum()
}

/// Count ESTABLISHED (`01`) rows whose remote port is `port` in a `/proc/net/tcp` table.
pub fn count_established_to(table: &str, port: u16) -> usize {
    table
        .lines()
        .skip(1)
        .filter(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            cols.len() > 3
                && cols[3] == "01"
                && cols[2]
                    .rsplit_once(':')
                    .and_then(|(_, p)| u16::from_str_radix(p, 16).ok())
                    == Some(port)
        })
        .count()
}

/// Anonymous memory (MiB) of the bench's systemd unit, read from cgroup v2.
fn bench_anon_mib(name: &str) -> Option<u64> {
    let cg = fs::read_to_string("/proc/self/cgroup").ok()?;
    let own = cg.lines().find_map(|l| l.strip_prefix("0::"))?;
    // The supervisor lives in .../app.slice/agent-bench-views.service; benches are siblings in the slice.
    let app = own.rsplit_once("/app.slice/")?.0;
    let unit = format!(
        "/sys/fs/cgroup{app}/app.slice/app-agent\\x2dbench.slice/{}/memory.stat",
        bench_service(name).ok()?
    );
    let stat = fs::read_to_string(unit).ok()?;
    stat.lines()
        .find_map(|l| l.strip_prefix("anon "))
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|b| b / 1_048_576)
}

pub fn should_reap(paths: &Paths, cfg: &BenchConfig, name: &str) -> bool {
    if name == VAULT || cfg.always_open.iter().any(|n| n == name) {
        return false;
    }
    idle_and_free(paths, name, cfg.idle_seconds)
}

/// Whole-session stop (Xvnc + service) for a persistent bench idle beyond `stop_idle_seconds`.
/// `viewer_open` means a Station viewer is still shown (focused or human mode): never stop then.
pub fn should_stop_idle(paths: &Paths, cfg: &BenchConfig, name: &str, viewer_open: bool) -> bool {
    let Some(limit) = cfg.stop_idle_seconds else {
        return false;
    };
    may_stop_when_idle(cfg, name) && !viewer_open && idle_and_free(paths, name, limit.max(cfg.idle_seconds))
}

/// Shared idle gate: no human control/coop, no input lease, no recent action, no pending
/// checkpoint, no heavy-queue slot and no CDP client attached.
fn idle_and_free(paths: &Paths, name: &str, idle_secs: u64) -> bool {
    let rt = paths.bench_runtime(name);
    if rt.join("human-control").exists() || rt.join("human-coop").exists() {
        return false;
    }
    if let Ok(None) = FileLock::try_exclusive(&rt.join("input.lock")) {
        return false;
    }
    let Some(seen) = last_activity(paths, name) else {
        return false;
    };
    if unix_now() - seen < idle_secs as f64 {
        return false;
    }
    if !crate::web::pending_checkpoints(paths, name).is_empty() {
        return false;
    }
    if fila::is_heavy_active(paths, name) {
        return false;
    }
    cdp_clients(paths, name) == 0
}

/// Seconds a bench must be quiet before a leaking Chromium is recycled.
pub const RECYCLE_QUIET_SECS: u64 = 120;

/// Reaper run by `agent-bench views` every minute (and `agent-bench reap`).
/// `open_viewers` lists benches whose Station viewer is currently shown.
pub fn reap_idle(paths: &Paths, cfg: &BenchConfig, open_viewers: &[String]) -> Vec<String> {
    let mut stopped = Vec::new();
    let Ok(rd) = fs::read_dir(&paths.runtime_dir) else {
        return stopped;
    };
    let catalog = ProfileCatalog::load(paths);
    for entry in rd.flatten() {
        if !entry.path().join("control.sock").exists() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if validate_name(&name).is_err() {
            continue;
        }
        let viewer_open = open_viewers.iter().any(|n| n == &name);
        if catalog.is_persistent(&name) && should_stop_idle(paths, cfg, &name, viewer_open) {
            // Profile stays on disk; `ensure`, `cdp` and `agent-bench-web` start it again.
            if stop_inner(paths, &name, true, false).is_ok() {
                stopped.push(format!("{name}(parada)"));
            }
            continue;
        }
        if !should_reap(paths, cfg, &name) {
            if let Some(limit) = cfg.browser_recycle_mib
                && may_stop_when_idle(cfg, &name)
                && bench_anon_mib(&name).is_some_and(|mib| mib >= limit)
                && idle_and_free(paths, &name, RECYCLE_QUIET_SECS)
                && let Ok(res) = close_browser(paths, &name)
                && res.get("closed").and_then(|v| v.as_bool()).unwrap_or(false)
            {
                stopped.push(format!("{name}(chromium>{limit}MiB)"));
            }
            continue;
        }
        // Persistent profiles only close Chromium and stay ready; disposable benches stop completely.
        if catalog.is_persistent(&name) {
            if let Ok(res) = close_browser(paths, &name)
                && res.get("closed").and_then(|v| v.as_bool()).unwrap_or(false)
            {
                stopped.push(format!("{name}(chromium)"));
            }
        } else if stop_inner(paths, &name, false, false).is_ok() {
            stopped.push(name);
        }
    }
    stopped
}

/// Read-only view of the reaper's decision for each live bench (`agent-bench reap`).
pub fn reap_report(paths: &Paths, cfg: &BenchConfig, open_viewers: &[String]) -> Vec<Value> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(&paths.runtime_dir) else {
        return out;
    };
    let catalog = ProfileCatalog::load(paths);
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().join("control.sock").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| validate_name(n).is_ok())
        .collect();
    names.sort();
    for name in names {
        let viewer_open = open_viewers.iter().any(|n| n == &name);
        let idle = last_activity(paths, &name).map(|ts| (unix_now() - ts).max(0.0) as u64);
        let decision = if catalog.is_persistent(&name) && should_stop_idle(paths, cfg, &name, viewer_open) {
            "parar"
        } else if should_reap(paths, cfg, &name) {
            if catalog.is_persistent(&name) { "fechar_chromium" } else { "parar" }
        } else {
            "manter"
        };
        out.push(json!({
            "name": name,
            "decision": decision,
            "idle_seconds": idle,
            "may_stop": may_stop_when_idle(cfg, &name),
            "viewer_open": viewer_open,
            "cdp_clients": cdp_clients(paths, &name),
            "pending": crate::web::pending_checkpoints(paths, &name).len(),
            "anon_mib": bench_anon_mib(&name),
        }));
    }
    out
}
