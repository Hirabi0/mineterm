//! Dossiers du launcher et instances (une instance = une version + ses mods + ses mondes).
use crate::http::write_atomic;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub fn root() -> PathBuf {
    if let Some(p) = std::env::var_os("MINETERM_HOME") {
        return p.into();
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".local/share"));
    base.join("mineterm")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Loader {
    Fabric,
    LegacyFabric,
}

impl Loader {
    pub fn label(self) -> &'static str {
        match self {
            Loader::Fabric => "Fabric",
            Loader::LegacyFabric => "Legacy Fabric",
        }
    }
    /// Identifiant du loader sur Modrinth.
    pub fn slug(self) -> &'static str {
        match self {
            Loader::Fabric => "fabric",
            Loader::LegacyFabric => "legacy-fabric",
        }
    }
    pub fn meta_url(self) -> &'static str {
        match self {
            Loader::Fabric => "https://meta.fabricmc.net/v2/versions",
            Loader::LegacyFabric => "https://meta.legacyfabric.net/v2/versions",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstalledMod {
    pub project_id: String,
    pub version_id: String,
    pub title: String,
    pub version: String,
    pub filename: String,
    /// Choisi par l'utilisateur (sinon : installé comme dépendance).
    pub explicit: bool,
    #[serde(default)]
    pub requires: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Instance {
    pub name: String,
    pub minecraft: String,
    pub loader: Loader,
    pub loader_version: String,
    pub ram_mb: u32,
    #[serde(default)]
    pub mods: Vec<InstalledMod>,
}

impl Instance {
    pub fn dir(&self) -> PathBuf {
        instances_dir().join(&self.name)
    }
    pub fn game_dir(&self) -> PathBuf {
        self.dir().join("minecraft")
    }
    pub fn mods_dir(&self) -> PathBuf {
        self.game_dir().join("mods")
    }
    pub fn save(&self) -> Result<()> {
        write_atomic(&self.dir().join("instance.json"), &serde_json::to_vec_pretty(self)?)
    }
    pub fn has(&self, project_id: &str) -> bool {
        self.mods.iter().any(|m| m.project_id == project_id)
    }
}

fn instances_dir() -> PathBuf {
    root().join("instances")
}

pub fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 60
        && !name.starts_with(['.', ' '])
        && !name.ends_with(['.', ' '])
        && name.chars().all(|c| c.is_alphanumeric() || " ._-+".contains(c));
    if !ok {
        bail!("nom invalide : utilise des lettres, chiffres, espaces, points ou tirets");
    }
    if instances_dir().join(name).exists() {
        bail!("une instance porte déjà ce nom");
    }
    Ok(())
}

pub fn list() -> Vec<Instance> {
    let Ok(dir) = fs::read_dir(instances_dir()) else { return vec![] };
    let mut out = vec![];
    for entry in dir.flatten() {
        let file = entry.path().join("instance.json");
        match fs::read(&file).map(|d| serde_json::from_slice::<Instance>(&d)) {
            Ok(Ok(mut i)) => {
                // Le dossier fait foi : `name` sert à construire des chemins.
                i.name = entry.file_name().to_string_lossy().into_owned();
                out.push(i);
            }
            Ok(Err(e)) => eprintln!("⚠ {} illisible : {e}", file.display()),
            Err(_) => {}
        }
    }
    out.sort_by_key(|i| i.name.to_lowercase());
    out
}

pub fn find(name: &str) -> Result<Instance> {
    list()
        .into_iter()
        .find(|i| i.name.eq_ignore_ascii_case(name))
        .with_context(|| format!("aucune instance nommée « {name} » (voir : mineterm list)"))
}

/// 4 Go (2 Go pour les vieilles versions), sans dépasser la moitié de la mémoire.
pub fn default_ram(loader: Loader) -> u32 {
    let want = if loader == Loader::Fabric { 4096 } else { 2048 };
    match total_ram_mb() {
        Some(total) => want.min(total / 2).max(1024),
        None => want,
    }
}

pub fn total_ram_mb() -> Option<u32> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find(|l| l.starts_with("MemTotal:"))?;
    line.split_whitespace().nth(1)?.parse::<u32>().ok().map(|kb| kb / 1024)
}
