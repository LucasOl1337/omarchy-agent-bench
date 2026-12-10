use crate::bench;
use crate::config::{Paths, validate_name};
use crate::control::{bench_rpc, proc_start_ticks};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

pub const READY_MARKER: &str =
    "CUA_UINPUT_GUARD_READY version=1 abi=linux-x86_64 ioctl=0x5501 mask=0xffffffff verified=1";

pub const BROWSER_UNBOUND_TOOLS: &[&str] = &[
    "page",
    "get_browser_state",
    "browser_prepare",
    "browser_navigate",
    "browser_click",
    "browser_type",
    "browser_dialog",
    "browser_set_input_files",
    "browser_download",
    "browser_pointer",
];

pub const NATIVE_UNSUPPORTED_TOOLS: &[&str] = &[
    "page",
    "get_browser_state",
    "browser_prepare",
    "browser_navigate",
    "browser_click",
    "browser_type",
    "browser_dialog",
    "browser_set_input_files",
    "browser_download",
    "browser_pointer",
    "get_accessibility_tree",
    "replay_trajectory",
    "set_config",
    "launch_app",
    "install_extension",
];

pub const FOREGROUND_DEFAULT_TOOLS: &[&str] = &[
    "click",
    "double_click",
    "right_click",
    "drag",
    "type_text",
    "press_key",
    "hotkey",
    "scroll",
];

/// Install a strict Linux x86_64 BPF seccomp filter blocking `ioctl(..., UI_DEV_CREATE=0x5501, ...)`
/// with `EPERM` (including 64-bit high-bit aliases) — ZERO external `libseccomp.so` dependency!
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn install_uinput_seccomp_filter() -> Result<()> {
    #[repr(C)]
    struct SockFilter {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }
    #[repr(C)]
    struct SockFprog {
        len: u16,
        filter: *const SockFilter,
    }

    const BPF_LD: u16 = 0x00;
    const BPF_W: u16 = 0x00;
    const BPF_ABS: u16 = 0x20;
    const BPF_JMP: u16 = 0x05;
    const BPF_JEQ: u16 = 0x10;
    const BPF_K: u16 = 0x00;
    const BPF_RET: u16 = 0x06;

    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
    const SYS_IOCTL_X86_64: u32 = 16;
    const UI_DEV_CREATE: u32 = 0x5501;

    // Offsets into struct seccomp_data:
    // nr = 0, arch = 4, args[1] low 32 bits (little-endian) = 16 + 8 = 24
    let mut filter = [
        // 0: load arch
        SockFilter { code: BPF_LD | BPF_W | BPF_ABS, jt: 0, jf: 0, k: 4 },
        // 1: if arch == x86_64 goto 2 else deny
        SockFilter { code: BPF_JMP | BPF_JEQ | BPF_K, jt: 1, jf: 0, k: AUDIT_ARCH_X86_64 },
        // 2: allow other arch? No, fail closed on arch mismatch
        SockFilter { code: BPF_RET | BPF_K, jt: 0, jf: 0, k: SECCOMP_RET_ERRNO | (libc::EPERM as u32) },
        // 3: load syscall nr
        SockFilter { code: BPF_LD | BPF_W | BPF_ABS, jt: 0, jf: 0, k: 0 },
        // 4: if nr == SYS_ioctl (16) goto 5 else goto 7 (allow)
        SockFilter { code: BPF_JMP | BPF_JEQ | BPF_K, jt: 0, jf: 2, k: SYS_IOCTL_X86_64 },
        // 5: load low 32 bits of arg1 (ioctl request cmd) at offset 24
        SockFilter { code: BPF_LD | BPF_W | BPF_ABS, jt: 0, jf: 0, k: 24 },
        // 6: if cmd == UI_DEV_CREATE (0x5501) goto 8 (EPERM) else goto 7 (allow)
        SockFilter { code: BPF_JMP | BPF_JEQ | BPF_K, jt: 1, jf: 0, k: UI_DEV_CREATE },
        // 7: allow
        SockFilter { code: BPF_RET | BPF_K, jt: 0, jf: 0, k: SECCOMP_RET_ALLOW },
        // 8: return EPERM
        SockFilter { code: BPF_RET | BPF_K, jt: 0, jf: 0, k: SECCOMP_RET_ERRNO | (libc::EPERM as u32) },
    ];

    let rc_nnp = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    if rc_nnp != 0 {
        bail!("prctl(PR_SET_NO_NEW_PRIVS) falhou");
    }
    let prog = SockFprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    let rc_seccomp = unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            &prog as *const SockFprog,
        )
    };
    if rc_seccomp != 0 {
        bail!("prctl(PR_SET_SECCOMP) falhou: {}", std::io::Error::last_os_error());
    }

    // Self-verify: ioctl(-1, UI_DEV_CREATE) and high-bit alias MUST fail with EPERM (not EBADF).
    for cmd in [UI_DEV_CREATE as u64, (UI_DEV_CREATE as u64) | (1u64 << 32)] {
        let r = unsafe { libc::syscall(libc::SYS_ioctl, -1i64, cmd, 0u64) };
        let err = std::io::Error::last_os_error().raw_os_error();
        if r != -1 || err != Some(libc::EPERM) {
            bail!("autoverificação seccomp UI_DEV_CREATE falhou (rc={r}, errno={err:?})");
        }
    }
    Ok(())
}

/// Subcommand `agent-bench _uinput-guard -- /abs/path/to/cua-driver ...`:
/// installs seccomp UI_DEV_CREATE block, prints READY_MARKER to stderr, and execs target.
pub fn run_uinput_guard_exec(argv: &[String]) -> Result<()> {
    if argv.is_empty() || !Path::new(&argv[0]).is_absolute() {
        bail!("informe executável absoluto seguido de seus argumentos");
    }
    install_uinput_seccomp_filter()?;
    eprintln!("{READY_MARKER}");
    let err = Command::new(&argv[0]).args(&argv[1..]).exec();
    Err(anyhow!("exec {} falhou: {err}", argv[0]))
}

pub fn normalize_cua_request(mut msg: Value) -> Value {
    if msg.get("method").and_then(|v| v.as_str()) != Some("tools/call") {
        return msg;
    }
    let tool = msg
        .pointer("/params/name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !FOREGROUND_DEFAULT_TOOLS.contains(&tool) {
        return msg;
    }
    if let Some(args) = msg.pointer_mut("/params/arguments").and_then(|v| v.as_object_mut())
        && !args.contains_key("delivery_mode")
    {
        args.insert("delivery_mode".into(), json!("foreground"));
    }
    msg
}

pub fn filter_cua_catalog(tools: Vec<Value>) -> Vec<Value> {
    tools
        .into_iter()
        .filter(|t| {
            t.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| !NATIVE_UNSUPPORTED_TOOLS.contains(&n))
        })
        .map(|mut t| {
            let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if FOREGROUND_DEFAULT_TOOLS.contains(&name.as_str())
                && let Some(dm) = t.pointer_mut("/inputSchema/properties/delivery_mode").and_then(|v| v.as_object_mut())
            {
                dm.insert("default".into(), json!("foreground"));
            }
            t
        })
        .collect()
}

#[derive(Debug)]
pub struct NativeGuard {
    pub bench: String,
    pub cgroup_root: String,
    pub server_pid: i32,
    pub server_start: u64,
}

impl NativeGuard {
    pub fn for_bench(paths: &Paths, bench_name: &str) -> Result<Self> {
        let bench = validate_name(bench_name)?;
        let info = bench_rpc(paths, &bench, &json!({ "action": "status" }), 2)?;
        let server_pid = info
            .get("server_pid")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow!("NATIVE_BENCH_UNCERTAIN: sem server_pid"))? as i32;
        let (cg, start) = proc_cgroup_and_start(server_pid)?;
        let svc = bench::bench_service(&bench)?;
        let idx = cg
            .find(&svc)
            .ok_or_else(|| anyhow!("NATIVE_BENCH_UNCERTAIN: Xvnc fora de {svc}"))?;
        let root = cg[..idx + svc.len()].to_string();
        Ok(Self {
            bench,
            cgroup_root: root,
            server_pid,
            server_start: start,
        })
    }

    pub fn allows(&self, pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        let Ok((cg, _)) = proc_cgroup_and_start(pid) else {
            return false;
        };
        if cg == self.cgroup_root || cg.starts_with(&format!("{}/", self.cgroup_root)) {
            return true;
        }
        // Allow auxiliary CUA unit bound explicitly to this bench (`agent-bench-cua-NAME-...service`).
        cg.contains(&format!("agent-bench-cua-{}-", self.bench))
    }

    pub fn verify_server_unchanged(&self) -> Result<()> {
        let (cg, start) = proc_cgroup_and_start(self.server_pid)?;
        if start != self.server_start || !cg.starts_with(&self.cgroup_root) {
            bail!("NATIVE_BENCH_UNCERTAIN: servidor da bancada mudou antes do envio");
        }
        Ok(())
    }
}

fn proc_cgroup_and_start(pid: i32) -> Result<(String, u64)> {
    let cg_raw = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
    let cg = cg_raw
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .ok_or_else(|| anyhow!("NATIVE_PID_UNCERTAIN: sem cgroup v2"))?
        .to_string();
    let start = proc_start_ticks(pid)
        .ok_or_else(|| anyhow!("NATIVE_PID_UNCERTAIN: sem starttime"))?;
    Ok((cg, start))
}

pub fn guard_cua_request(paths: &Paths, bench_name: &str, msg: &Value) -> Result<Option<NativeGuard>> {
    if msg.get("method").and_then(|v| v.as_str()) != Some("tools/call") {
        return Ok(None);
    }
    let tool = msg
        .pointer("/params/name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if tool == "launch_app" {
        bail!("NATIVE_LAUNCH_TRANSIENT: use bench_launch ou agent-bench launch NOME -- APP");
    }
    if tool == "set_config" {
        bail!("NATIVE_CONFIG_GLOBAL: set_config recusado para proteger HOME compartilhado");
    }
    if tool == "install_extension" {
        bail!("NATIVE_EXTENSION_GLOBAL: install_extension recusado");
    }
    if BROWSER_UNBOUND_TOOLS.contains(&tool) {
        bail!("NATIVE_BROWSER_UNBOUND: use bench_web ou bench_cdp");
    }
    if tool == "replay_trajectory" {
        bail!("NATIVE_REPLAY_UNBOUND: execute ações individuais sob o gate da bancada");
    }
    if tool == "get_accessibility_tree" {
        bail!("NATIVE_DISCOVERY_UNSUPPORTED: use list_windows e get_window_state");
    }

    let args = msg.pointer("/params/arguments").cloned().unwrap_or_else(|| json!({}));
    let mut pids = HashSet::new();
    if let Some(p) = args.get("pid").and_then(|v| v.as_i64()) {
        if p <= 0 {
            bail!("NATIVE_PID_INVALID");
        }
        pids.insert(p as i32);
    }
    if let Some(p) = args.pointer("/target/pid").and_then(|v| v.as_i64()) {
        if p <= 0 {
            bail!("NATIVE_PID_INVALID");
        }
        pids.insert(p as i32);
    }
    if pids.len() > 1 {
        bail!("NATIVE_PID_AMBIGUOUS: pid e target.pid divergem");
    }
    if tool == "kill_app" && pids.is_empty() {
        bail!("NATIVE_PID_INVALID: kill_app exige PID positivo explícito");
    }
    if pids.is_empty() && !matches!(tool, "list_apps" | "list_windows") {
        return Ok(None);
    }
    let guard = NativeGuard::for_bench(paths, bench_name)?;
    for pid in pids {
        if !guard.allows(pid) {
            bail!("NATIVE_PID_OUTSIDE: PID {pid} não pertence à bancada {bench_name}");
        }
    }
    Ok(Some(guard))
}

pub fn filter_cua_response(guard: Option<&NativeGuard>, msg: &Value, reply: Value) -> Value {
    let tool = msg
        .pointer("/params/name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !matches!(tool, "list_apps" | "list_windows") {
        return reply;
    }
    let Some(g) = guard else {
        return reply;
    };
    let key = if tool == "list_apps" { "apps" } else { "windows" };
    let payload = reply
        .pointer("/result/structuredContent")
        .cloned()
        .or_else(|| {
            reply
                .pointer("/result/content/0/text")
                .and_then(|v| v.as_str())
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
        });
    let Some(mut obj) = payload.and_then(|v| v.as_object().cloned()) else {
        return reply;
    };
    if let Some(rows) = obj.get(key).and_then(|v| v.as_array()) {
        let kept: Vec<Value> = rows
            .iter()
            .filter(|row| {
                let pid = row.get("pid").and_then(|v| v.as_i64()).unwrap_or(-1);
                let uninstalled = tool == "list_apps"
                    && pid == 0
                    && row.get("running").and_then(|v| v.as_bool()) == Some(false);
                uninstalled || g.allows(pid as i32)
            })
            .cloned()
            .collect();
        obj.insert(key.into(), Value::Array(kept));
        let filtered = Value::Object(obj);
        let mut out = reply;
        out["result"] = json!({
            "structuredContent": filtered,
            "content": [{ "type": "text", "text": serde_json::to_string(&filtered).unwrap_or_default() }],
        });
        return out;
    }
    reply
}
