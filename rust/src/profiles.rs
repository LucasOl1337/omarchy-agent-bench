use crate::config::{
    EPHEMERAL_AUTO_CLEAN_HOURS, EPHEMERAL_MARK, Paths, VAULT, atomic_write_private,
    ensure_private_dir, now_brt_iso, validate_name,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Reusable named browser profile entry (never stores secrets or cookies — only metadata).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileEntry {
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub created_at: String,
    pub last_used_at: String,
    /// Permanent profiles are never deleted by auto-cleanup or GC.
    pub persistent: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileCatalog {
    pub version: u32,
    pub profiles: BTreeMap<String, ProfileEntry>,
}

impl ProfileCatalog {
    pub fn load(paths: &Paths) -> Self {
        let mut catalog: Self = fs::read_to_string(paths.profiles_json())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Self {
                version: 1,
                profiles: BTreeMap::new(),
            });

        // Always guarantee `cofre` exists in the catalog as the primary shared login vault.
        catalog.profiles.entry(VAULT.to_string()).or_insert_with(|| {
            let now = now_brt_iso();
            ProfileEntry {
                name: VAULT.to_string(),
                description: "Cofre principal compartilhado com os logins do dia a dia".to_string(),
                tags: vec!["padrao".into(), "logins".into()],
                created_at: now.clone(),
                last_used_at: now,
                persistent: true,
            }
        });

        // Discover legacy `.keep` directories on disk only on first boot (when profiles.json does not exist yet),
        // avoiding O(N) directory scans on every hot CLI/RPC call.
        if !paths.profiles_json().exists()
            && let Ok(entries) = fs::read_dir(&paths.sessions_dir)
        {
            for entry in entries.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if validate_name(name).is_err() {
                    continue;
                }
                let keep_file = p.join(".keep");
                if keep_file.exists() && !catalog.profiles.contains_key(name) {
                    let desc = fs::read_to_string(&keep_file)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    let now = now_brt_iso();
                    catalog.profiles.insert(
                        name.to_string(),
                        ProfileEntry {
                            name: name.to_string(),
                            description: if desc.is_empty() {
                                "Perfil persistente preservado (.keep)".to_string()
                            } else {
                                desc
                            },
                            tags: vec!["legado".into()],
                            created_at: now.clone(),
                            last_used_at: now,
                            persistent: true,
                        },
                    );
                }
            }
            let _ = catalog.save(paths);
        }
        catalog
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        #[derive(Serialize)]
        struct CatalogRef<'a> {
            version: u32,
            profiles: &'a BTreeMap<String, ProfileEntry>,
        }
        let out = CatalogRef {
            version: 1,
            profiles: &self.profiles,
        };
        let data = serde_json::to_vec_pretty(&out)?;
        atomic_write_private(&paths.profiles_json(), &data)
    }

    pub fn is_persistent(&self, name: &str) -> bool {
        name == VAULT || self.profiles.get(name).is_some_and(|p| p.persistent)
    }

    /// Register or update a named reusable profile (e.g. `cofre-yt-x`, `cofre-prospeccao`).
    pub fn register(
        &mut self,
        paths: &Paths,
        name: &str,
        description: &str,
        tags: Vec<String>,
    ) -> Result<ProfileEntry> {
        let name = validate_name(name)?;
        let now = now_brt_iso();
        let entry = self
            .profiles
            .entry(name.clone())
            .and_modify(|e| {
                if !description.trim().is_empty() {
                    e.description = description.trim().to_string();
                }
                if !tags.is_empty() {
                    e.tags = tags.clone();
                }
                e.last_used_at = now.clone();
                e.persistent = true;
            })
            .or_insert_with(|| ProfileEntry {
                name: name.clone(),
                description: if description.trim().is_empty() {
                    format!("Perfil reutilizável {name}")
                } else {
                    description.trim().to_string()
                },
                tags,
                created_at: now.clone(),
                last_used_at: now,
                persistent: true,
            })
            .clone();

        // Ensure directory exists without ephemeral mark and with `.keep` compatibility marker.
        let state = paths.bench_state(&name);
        let chromium = state.join("chromium");
        ensure_private_dir(&chromium)?;
        let _ = fs::remove_file(chromium.join(EPHEMERAL_MARK));
        let _ = fs::write(state.join(".keep"), format!("{}\n", entry.description));
        self.save(paths)?;
        Ok(entry)
    }

    pub fn remove(&mut self, paths: &Paths, name: &str) -> Result<bool> {
        let name = validate_name(name)?;
        if name == VAULT {
            anyhow::bail!("O perfil principal 'cofre' não pode ser removido do catálogo.");
        }
        let removed = self.profiles.remove(&name).is_some();
        let _ = fs::remove_file(paths.bench_state(&name).join(".keep"));
        self.save(paths)?;
        Ok(removed)
    }

    pub fn touch_used(&mut self, paths: &Paths, name: &str) {
        if let Some(entry) = self.profiles.get_mut(name) {
            entry.last_used_at = now_brt_iso();
            let _ = self.save(paths);
        }
    }

    /// Search saved profiles by name, description, or tag so any agent can reuse existing logins.
    pub fn search(&self, query: Option<&str>) -> Vec<ProfileSummary> {
        let q = query.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        self.profiles
            .values()
            .filter(|entry| {
                let Some(ref needle) = q else {
                    return true;
                };
                entry.name.to_lowercase().contains(needle)
                    || entry.description.to_lowercase().contains(needle)
                    || entry.tags.iter().any(|t| t.to_lowercase().contains(needle))
            })
            .map(|entry| ProfileSummary {
                name: entry.name.clone(),
                description: entry.description.clone(),
                tags: entry.tags.clone(),
                persistent: entry.persistent,
                last_used_at: entry.last_used_at.clone(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileSummary {
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub persistent: bool,
    pub last_used_at: String,
}

/// Prepare Chromium profile dir for a bench. Persistent profiles keep their cookies;
/// disposable benches are marked `.efemero` so they clean up automatically on stop / GC.
pub fn provide_bench_profile(paths: &Paths, name: &str) -> Result<PathBuf> {
    let name = validate_name(name)?;
    let catalog = ProfileCatalog::load(paths);
    let state = paths.bench_state(&name);
    let profile = state.join("chromium");
    ensure_private_dir(&state)?;
    let existed = profile.is_dir();
    if !existed {
        ensure_private_dir(&profile)?;
        if !catalog.is_persistent(&name) {
            fs::write(
                profile.join(EPHEMERAL_MARK),
                "perfil descartável: apagado automaticamente quando a bancada encerra\n",
            )?;
        }
    }
    if catalog.is_persistent(&name) {
        let _ = fs::remove_file(profile.join(EPHEMERAL_MARK));
        let keep = state.join(".keep");
        if !keep.exists() {
            let desc = catalog
                .profiles
                .get(&name)
                .map(|p| p.description.as_str())
                .unwrap_or("perfil persistente");
            let _ = fs::write(keep, format!("{desc}\n"));
        }
    }
    Ok(profile)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcReport {
    pub apply: bool,
    pub days: u64,
    pub removed: Vec<GcEntry>,
    pub kept: Vec<GcEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcEntry {
    pub name: String,
    pub reason: String,
    pub size_bytes: u64,
}

/// Clean expired disposable profiles automatically (never touches persistent catalog profiles,
/// active benches, or benches with valid 24h pending checkpoints).
pub fn gc_sessions(paths: &Paths, days: u64, apply: bool, ephemeral_only: bool) -> GcReport {
    let catalog = ProfileCatalog::load(paths);
    let now = SystemTime::now();
    let cutoff = Duration::from_secs(days.saturating_mul(86_400));
    let ephemeral_cutoff = Duration::from_secs(EPHEMERAL_AUTO_CLEAN_HOURS * 3600);
    let mut removed = Vec::new();
    let mut kept = Vec::new();

    let Ok(entries) = fs::read_dir(&paths.sessions_dir) else {
        return GcReport {
            apply,
            days,
            removed,
            kept,
        };
    };

    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();

    for folder in dirs {
        let name = folder
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let size = dir_size(&folder);
        if validate_name(&name).is_err() {
            kept.push(GcEntry {
                name,
                reason: "nome inválido".into(),
                size_bytes: size,
            });
            continue;
        }
        if catalog.is_persistent(&name) || folder.join(".keep").exists() {
            kept.push(GcEntry {
                name,
                reason: "perfil persistente".into(),
                size_bytes: size,
            });
            continue;
        }
        if paths.bench_runtime(&name).join("control.sock").exists() {
            kept.push(GcEntry {
                name,
                reason: "bancada ativa".into(),
                size_bytes: size,
            });
            continue;
        }
        let is_ephemeral = folder.join("chromium").join(EPHEMERAL_MARK).exists()
            || !folder.join("chromium").is_dir();
        if ephemeral_only && !is_ephemeral {
            kept.push(GcEntry {
                name,
                reason: "não marcado como efêmero".into(),
                size_bytes: size,
            });
            continue;
        }
        let age = folder
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .unwrap_or(Duration::ZERO);
        let threshold = if is_ephemeral && ephemeral_only {
            ephemeral_cutoff
        } else {
            cutoff
        };
        if age < threshold {
            kept.push(GcEntry {
                name,
                reason: format!("usado recentemente ({}h)", age.as_secs() / 3600),
                size_bytes: size,
            });
            continue;
        }
        if apply {
            let _ = fs::remove_dir_all(&folder);
        }
        removed.push(GcEntry {
            name,
            reason: if is_ephemeral {
                "efêmero expirado".into()
            } else {
                "expirado".into()
            },
            size_bytes: size,
        });
    }

    GcReport {
        apply,
        days,
        removed,
        kept,
    }
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    total
}
