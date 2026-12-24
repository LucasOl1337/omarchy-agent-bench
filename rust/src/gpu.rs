use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Integrated GPUs (AMD APU carve-out <= 4 GiB, Intel iGPU) are used for Xvnc & Chromium,
/// leaving the discrete RTX 4070 Ti SUPER 100% free for gaming and heavy-queue workloads.
const INTEGRATED_VRAM_MAX: u64 = 4 << 30;

const GLVND_MESA: &str = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";
const VULKAN_ICD_DIR: &str = "/usr/share/vulkan/icd.d";

/// Host session variables that force NVIDIA for every process in the bench.
pub const NVIDIA_ENV_KEYS: &[&str] = &[
    "NVD_BACKEND",
    "LIBVA_DRIVER_NAME",
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_LOADER_DRIVERS_DISABLE",
    "__GL_SHADER_DISK_CACHE",
    "__GL_SHADER_DISK_CACHE_SKIP_CLEANUP",
    "__GL_SHADER_DISK_CACHE_SIZE",
    "__NV_PRIME_RENDER_OFFLOAD",
    "__GLX_VENDOR_LIBRARY_NAME",
];

#[derive(Debug, Clone)]
pub struct RenderTarget {
    /// `/dev/dri/renderD...` or empty string for software rendering.
    pub render_node: String,
    /// Driver name (`amdgpu`, `i915`, `xe`, `software`).
    pub driver: String,
}

pub fn detect_integrated_gpu() -> RenderTarget {
    if let Ok(chosen) = env::var("AGENT_BENCH_RENDER_NODE") {
        let trimmed = chosen.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("software") {
            return RenderTarget {
                render_node: String::new(),
                driver: "software".to_string(),
            };
        }
        let drv = driver_for_node(Path::new(trimmed)).unwrap_or_else(|| "custom".to_string());
        return RenderTarget {
            render_node: trimmed.to_string(),
            driver: drv,
        };
    }

    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return RenderTarget {
            render_node: String::new(),
            driver: "software".to_string(),
        };
    };

    let mut nodes: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("renderD"))
        })
        .collect();
    nodes.sort();

    for sys_node in nodes {
        let Some(name) = sys_node.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let drv = fs::read_link(sys_node.join("device/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        if drv == "amdgpu" {
            let vram = fs::read_to_string(sys_node.join("device/mem_info_vram_total"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(u64::MAX);
            if vram <= INTEGRATED_VRAM_MAX {
                return RenderTarget {
                    render_node: format!("/dev/dri/{name}"),
                    driver: drv,
                };
            }
        } else if drv == "i915" || drv == "xe" {
            return RenderTarget {
                render_node: format!("/dev/dri/{name}"),
                driver: drv,
            };
        }
    }

    RenderTarget {
        render_node: String::new(),
        driver: "software".to_string(),
    }
}

fn driver_for_node(dev_node: &Path) -> Option<String> {
    let name = dev_node.file_name()?.to_str()?;
    let link = fs::read_link(Path::new("/sys/class/drm").join(name).join("device/driver")).ok()?;
    Some(link.file_name()?.to_string_lossy().into_owned())
}

/// Integrated GPU environment for everything that draws in a bench. Xvnc draws on the integrated GPU
/// and aborts when a client hands it a buffer from another card, taking the whole bench down.
pub fn chromium_gpu_env(target: &RenderTarget) -> BTreeMap<String, String> {
    let mut env_map = BTreeMap::new();
    if target.render_node.is_empty() {
        env_map.insert("LIBGL_ALWAYS_SOFTWARE".into(), "1".into());
        return env_map;
    }
    env_map.insert("LIBGL_ALWAYS_SOFTWARE".into(), "0".into());
    if Path::new(GLVND_MESA).exists() {
        env_map.insert("__EGL_VENDOR_LIBRARY_FILENAMES".into(), GLVND_MESA.into());
    }
    if target.driver == "amdgpu" {
        env_map.insert("LIBVA_DRIVER_NAME".into(), "radeonsi".into());
        if let Some(icd) = find_vulkan_icd("radeon_icd") {
            env_map.insert("VK_DRIVER_FILES".into(), icd);
        }
    } else if target.driver == "i915" || target.driver == "xe" {
        env_map.insert("LIBVA_DRIVER_NAME".into(), "iHD".into());
        if let Some(icd) = find_vulkan_icd("intel_icd") {
            env_map.insert("VK_DRIVER_FILES".into(), icd);
        }
    }
    env_map
}

fn find_vulkan_icd(prefix: &str) -> Option<String> {
    let entries = fs::read_dir(VULKAN_ICD_DIR).ok()?;
    let names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    pick_vulkan_icd(&names, prefix).map(|n| format!("{VULKAN_ICD_DIR}/{n}"))
}

/// Mesa ships `radeon_icd.json`; older packages ship `radeon_icd.x86_64.json` beside the 32-bit one.
fn pick_vulkan_icd<'a>(names: &'a [String], prefix: &str) -> Option<&'a String> {
    let plain = format!("{prefix}.json");
    names
        .iter()
        .find(|n| n.starts_with(prefix) && n.ends_with(".json") && n.contains("x86_64"))
        .or_else(|| names.iter().find(|n| **n == plain))
}

/// Free VRAM in MiB: checks NVIDIA discrete GPU first (`nvidia-smi`), then falls back to AMD sysfs.
pub fn free_vram_mib() -> Option<u64> {
    if let Ok(output) = Command::new("nvidia-smi")
        .args(["--query-gpu=memory.free", "--format=csv,noheader,nounits"])
        .output()
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        if let Some(first) = text.split_whitespace().next()
            && let Ok(val) = first.parse::<u64>()
        {
            return Some(val);
        }
    }
    // Fallback: AMD sysfs total - used
    let entries = fs::read_dir("/sys/class/drm").ok()?;
    for entry in entries.flatten() {
        let dev = entry.path().join("device");
        let total = fs::read_to_string(dev.join("mem_info_vram_total"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok());
        let used = fs::read_to_string(dev.join("mem_info_vram_used"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok());
        if let (Some(t), Some(u)) = (total, used)
            && t > 0
        {
            return Some(t.saturating_sub(u) / (1024 * 1024));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vulkan_icd_accepts_both_mesa_names() {
        let new = vec!["nvidia_icd.json".to_string(), "radeon_icd.json".to_string()];
        assert_eq!(pick_vulkan_icd(&new, "radeon_icd").unwrap(), "radeon_icd.json");
        let old = vec!["radeon_icd.i686.json".to_string(), "radeon_icd.x86_64.json".to_string()];
        assert_eq!(pick_vulkan_icd(&old, "radeon_icd").unwrap(), "radeon_icd.x86_64.json");
        assert!(pick_vulkan_icd(&new, "intel_icd").is_none());
    }

    #[test]
    fn bench_drops_the_host_choice_of_card() {
        for key in ["VK_DRIVER_FILES", "VK_ICD_FILENAMES", "LIBVA_DRIVER_NAME"] {
            assert!(NVIDIA_ENV_KEYS.contains(&key));
        }
    }
}
