use crate::config::{BenchConfig, Paths, atomic_write_private, unix_now, validate_name};
use crate::control::{FileLock, systemd_env};
use crate::gpu::free_vram_mib;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

pub const SUBIDA_SECS: f64 = 150.0;
pub const TTL_SECS: f64 = 20.0 * 60.0;
pub const ESPERA_TTL_SECS: f64 = 90.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vaga {
    pub bench: String,
    pub motivo: String,
    pub desde: f64,
    pub renovado: f64,
    #[serde(default)]
    pub automatico: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Espera {
    pub bench: String,
    pub motivo: String,
    pub desde: f64,
    pub visto: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FilaState {
    #[serde(default)]
    pub vagas: Vec<Vaga>,
    #[serde(default)]
    pub espera: Vec<Espera>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bloqueio {
    pub codigo: String,
    pub texto: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vram_livre_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vram_livre_min: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilaStatus {
    pub vagas_pesadas: usize,
    pub vram_livre_mib: Option<u64>,
    pub vram_livre_min: u64,
    pub ttl_s: f64,
    pub humano_jogando: Vec<String>,
    pub vagas: Vec<Vaga>,
    pub espera: Vec<Espera>,
}

fn load_state(paths: &Paths) -> FilaState {
    fs::read_to_string(paths.fila_json())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(paths: &Paths, state: &FilaState) -> Result<()> {
    let data = serde_json::to_vec_pretty(state)?;
    atomic_write_private(&paths.fila_json(), &data)
}

fn with_state<F, T>(paths: &Paths, f: F) -> Result<T>
where
    F: FnOnce(&mut FilaState) -> Result<T>,
{
    let lock_path = paths.fila_json().with_extension("lock");
    let _lock = FileLock::exclusive(&lock_path)?;
    let mut state = load_state(paths);
    let res = f(&mut state);
    let _ = save_state(paths, &state);
    res
}

fn bench_alive(paths: &Paths, bench: &str) -> bool {
    paths.bench_runtime(bench).join("control.sock").exists()
}

/// Detect active human games via `/run/user/UID/humano-jogando/*` (PID alive check).
pub fn human_games() -> Vec<String> {
    let uid = unsafe { libc::getuid() };
    let mut dirs = vec![PathBuf::from(format!("/run/user/{uid}/humano-jogando"))];
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
        let alt = PathBuf::from(xdg).join("humano-jogando");
        if alt != dirs[0] {
            dirs.push(alt);
        }
    }
    let mut games = Vec::new();
    for dir in dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let Some(pid_str) = text.split_whitespace().next() else {
                continue;
            };
            if let Ok(pid) = pid_str.parse::<u32>()
                && PathBuf::from(format!("/proc/{pid}")).exists()
            {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !games.contains(&name) {
                    games.push(name);
                }
            }
        }
    }
    games.sort();
    games
}

fn apply_cpu_quota(bench: &str, heavy: bool, cfg: &BenchConfig) -> Result<()> {
    let value = if heavy {
        "CPUQuota=".to_string()
    } else {
        format!("CPUQuota={}", cfg.cpu_quota_normal)
    };
    let env_vars = systemd_env()?;
    let out = Command::new("systemctl")
        .args([
            "--user",
            "set-property",
            "--runtime",
            &format!("agent-bench@{bench}.service"),
            &value,
        ])
        .env_clear()
        .envs(env_vars)
        .output()?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        bail!(
            "agent-bench fila: systemctl {value} em {bench} falhou ({}): {}",
            out.status,
            msg.trim()
        );
    }
    Ok(())
}

fn restore_quota_best_effort(bench: &str, cfg: &BenchConfig) {
    if let Err(err) = apply_cpu_quota(bench, false, cfg) {
        eprintln!("{err}; bancada pode ficar sem teto de CPU");
    }
}

pub(crate) fn capacity_block_with_vram(
    state: &FilaState,
    cfg: &BenchConfig,
    now: f64,
    free_vram: Option<u64>,
) -> Option<Bloqueio> {
    if state.vagas.len() >= cfg.heavy_slots {
        return Some(Bloqueio {
            codigo: "vagas_ocupadas".into(),
            texto: format!("{} vagas pesadas ocupadas", cfg.heavy_slots),
            vram_livre_mib: None,
            vram_livre_min: None,
        });
    }
    if state.vagas.is_empty() {
        return None;
    }
    if let Some(latest) = state.vagas.iter().map(|v| v.desde).reduce(f64::max)
        && now - latest < SUBIDA_SECS
    {
        return Some(Bloqueio {
            codigo: "subida_da_ultima_vaga".into(),
            texto: "aguardando a carga da última vaga".into(),
            vram_livre_mib: None,
            vram_livre_min: None,
        });
    }
    if let Some(free) = free_vram
        && free < cfg.vram_min_free_mib
    {
        return Some(Bloqueio {
            codigo: "vram_insuficiente".into(),
            texto: format!(
                "VRAM livre {} MiB; mínimo {} MiB",
                free, cfg.vram_min_free_mib
            ),
            vram_livre_mib: Some(free),
            vram_livre_min: Some(cfg.vram_min_free_mib),
        });
    }
    None
}

fn capacity_block(state: &FilaState, cfg: &BenchConfig, now: f64) -> Option<Bloqueio> {
    capacity_block_with_vram(state, cfg, now, free_vram_mib())
}

fn cleanup(paths: &Paths, state: &mut FilaState, cfg: &BenchConfig, now: f64) {
    let mut expired = Vec::new();
    state.vagas.retain(|v| {
        let keep = now - v.renovado <= TTL_SECS && bench_alive(paths, &v.bench);
        if !keep {
            expired.push(v.bench.clone());
        }
        keep
    });
    for b in expired {
        restore_quota_best_effort(&b, cfg);
    }
    state
        .espera
        .retain(|e| now - e.visto <= ESPERA_TTL_SECS && bench_alive(paths, &e.bench));
}

pub fn promote(paths: &Paths, cfg: &BenchConfig) -> Result<Vec<String>> {
    let now = unix_now();
    with_state(paths, |st| {
        cleanup(paths, st, cfg, now);
        let mut promoted = Vec::new();
        if !st.espera.is_empty() && human_games().is_empty() && capacity_block(st, cfg, now).is_none()
        {
            let first = st.espera.remove(0);
            if let Err(err) = apply_cpu_quota(&first.bench, true, cfg) {
                st.espera.insert(0, first);
                eprintln!("{err}");
                return Ok(promoted);
            }
            promoted.push(first.bench.clone());
            st.vagas.push(Vaga {
                bench: first.bench,
                motivo: first.motivo,
                desde: now,
                renovado: now,
                automatico: false,
            });
        }
        Ok(promoted)
    })
}

pub fn status(paths: &Paths, cfg: &BenchConfig) -> Result<FilaStatus> {
    let _ = promote(paths, cfg);
    let now = unix_now();
    with_state(paths, |st| {
        cleanup(paths, st, cfg, now);
        Ok(FilaStatus {
            vagas_pesadas: cfg.heavy_slots,
            vram_livre_mib: free_vram_mib(),
            vram_livre_min: cfg.vram_min_free_mib,
            ttl_s: TTL_SECS,
            humano_jogando: human_games(),
            vagas: st.vagas.clone(),
            espera: st.espera.clone(),
        })
    })
}

pub fn is_heavy_active(paths: &Paths, bench: &str) -> bool {
    let now = unix_now();
    let st = load_state(paths);
    st.vagas
        .iter()
        .any(|v| v.bench == bench && now - v.renovado <= TTL_SECS)
        || st
            .espera
            .iter()
            .any(|e| e.bench == bench && now - e.visto <= ESPERA_TTL_SECS)
}

pub(crate) fn load_snapshot(paths: &Paths) -> FilaState {
    load_state(paths)
}

/// Returns human-readable waiting reason from a pre-loaded `FilaState` snapshot
/// (avoids re-reading `fila.json` once per bench during `publish_bar`).
pub(crate) fn waiting_reason_from_state(
    st: &FilaState,
    cfg: &BenchConfig,
    bench: &str,
    now: f64,
) -> Option<String> {
    let pos = st
        .espera
        .iter()
        .position(|e| e.bench == bench && now - e.visto <= ESPERA_TTL_SECS)?;
    let games = human_games();
    if !games.is_empty() {
        return Some(format!(
            "fila #{}: humano jogando {}",
            pos + 1,
            games.join(", ")
        ));
    }
    if let Some(block) = capacity_block(st, cfg, now) {
        return Some(format!("fila #{}: {}", pos + 1, block.texto));
    }
    Some(format!("fila #{}: aguardando vaga pesada", pos + 1))
}

/// Returns human-readable waiting reason for `bar.json` if this bench is queued in `fila`.
#[allow(dead_code)]
pub fn waiting_reason_for(paths: &Paths, cfg: &BenchConfig, bench: &str) -> Option<String> {
    let now = unix_now();
    let st = load_state(paths);
    waiting_reason_from_state(&st, cfg, bench, now)
}

pub fn entrar(
    paths: &Paths,
    cfg: &BenchConfig,
    bench: &str,
    motivo: &str,
    timeout_secs: Option<f64>,
) -> Result<serde_json::Value> {
    let bench = validate_name(bench)?;
    let started = unix_now();
    let mut last_notice: Option<(usize, String)> = None;

    loop {
        let now = unix_now();
        let attempt = with_state(paths, |st| {
            cleanup(paths, st, cfg, now);
            if let Some(v) = st.vagas.iter_mut().find(|v| v.bench == bench) {
                v.renovado = now;
                if !motivo.is_empty() {
                    v.motivo = motivo.to_string();
                }
                let snap = v.clone();
                if let Err(err) = apply_cpu_quota(&bench, true, cfg) {
                    st.vagas.retain(|x| x.bench != bench);
                    return Err(err);
                }
                return Ok(Ok(serde_json::json!({
                    "status": "com vaga",
                    "bench": snap.bench,
                    "motivo": snap.motivo,
                    "desde": snap.desde,
                    "renovado": snap.renovado,
                    "expira_em_s": TTL_SECS,
                })));
            }
            let games = human_games();
            let block = if !games.is_empty() {
                Some(Bloqueio {
                    codigo: "humano_jogando".into(),
                    texto: format!("humano jogando: {}", games.join(", ")),
                    vram_livre_mib: None,
                    vram_livre_min: None,
                })
            } else if st.espera.first().is_some_and(|e| e.bench != bench) {
                Some(Bloqueio {
                    codigo: "ordem_da_fila".into(),
                    texto: format!("aguardando a vez de {}", st.espera[0].bench),
                    vram_livre_mib: None,
                    vram_livre_min: None,
                })
            } else {
                capacity_block(st, cfg, now)
            };

            let blk = match block {
                None => {
                    st.espera.retain(|e| e.bench != bench);
                    let vaga = Vaga {
                        bench: bench.clone(),
                        motivo: motivo.to_string(),
                        desde: now,
                        renovado: now,
                        automatico: false,
                    };
                    apply_cpu_quota(&bench, true, cfg)?;
                    st.vagas.push(vaga.clone());
                    return Ok(Ok(serde_json::json!({
                        "status": "com vaga",
                        "bench": vaga.bench,
                        "motivo": vaga.motivo,
                        "desde": vaga.desde,
                        "renovado": vaga.renovado,
                        "expira_em_s": TTL_SECS,
                    })));
                }
                Some(blk) => blk,
            };

            if let Some(item) = st.espera.iter_mut().find(|e| e.bench == bench) {
                item.visto = now;
            } else {
                st.espera.push(Espera {
                    bench: bench.clone(),
                    motivo: motivo.to_string(),
                    desde: now,
                    visto: now,
                });
            }
            let pos = st
                .espera
                .iter()
                .position(|e| e.bench == bench)
                .map(|i| i + 1)
                .unwrap_or(1);
            let mut holders: Vec<String> = games
                .iter()
                .map(|g| format!("humano jogando {g}"))
                .collect();
            for v in &st.vagas {
                holders.push(format!(
                    "{} ({})",
                    v.bench,
                    if v.motivo.is_empty() {
                        "sem motivo"
                    } else {
                        &v.motivo
                    }
                ));
            }
            Ok(Err((pos, blk, holders.join(", "))))
        })?;

        match attempt {
            Ok(val) => return Ok(val),
            Err((pos, block, ocupada)) => {
                let key = (pos, block.codigo.clone());
                if last_notice.as_ref() != Some(&key) {
                    let suffix = if ocupada.is_empty() {
                        String::new()
                    } else {
                        format!("; vaga com {ocupada}")
                    };
                    eprintln!(
                        "agent-bench fila: {bench} esperando, posição {pos}; {}{suffix}",
                        block.texto
                    );
                    last_notice = Some(key);
                }
                if let Some(t) = timeout_secs
                    && now - started >= t
                {
                    return Ok(serde_json::json!({
                        "status": "esperando",
                        "posicao": pos,
                        "vaga_com": ocupada,
                        "bloqueio": block,
                    }));
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

pub fn sair(paths: &Paths, cfg: &BenchConfig, bench: &str) -> Result<serde_json::Value> {
    let bench = validate_name(bench)?;
    let had = with_state(paths, |st| {
        let had = st.vagas.iter().any(|v| v.bench == bench);
        st.vagas.retain(|v| v.bench != bench);
        st.espera.retain(|e| e.bench != bench);
        Ok(had)
    })?;
    restore_quota_best_effort(&bench, cfg);
    let _ = promote(paths, cfg);
    Ok(serde_json::json!({
        "status": if had { "liberada" } else { "não tinha vaga" },
        "bench": bench,
    }))
}

pub fn rodar(paths: &Paths, cfg: &BenchConfig, bench: &str, argv: &[String]) -> Result<i32> {
    if argv.is_empty() {
        bail!("Use: agent-bench fila NOME rodar -- COMANDO");
    }
    let motivo: String = argv.join(" ").chars().take(80).collect();
    let _ = entrar(paths, cfg, bench, &motivo, None)?;
    let mut child = Command::new(&argv[0]).args(&argv[1..]).spawn()?;
    let mut last_renew = unix_now();
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code().unwrap_or(1);
        }
        if unix_now() - last_renew >= 60.0 {
            let _ = entrar(paths, cfg, bench, &motivo, Some(0.0));
            last_renew = unix_now();
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    let _ = sair(paths, cfg, bench);
    Ok(code)
}
