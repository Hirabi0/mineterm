//! Recherche et installation de mods depuis Modrinth, dépendances comprises.
use crate::http::{Download, download_all, get_json, get_json_query, safe_join};
use crate::instance::{InstalledMod, Instance, Loader};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fs;

const API: &str = "https://api.modrinth.com/v2";

pub struct Hit {
    pub id: String,
    pub title: String,
    pub description: String,
    pub downloads: u64,
}

pub fn search(inst: &Instance, query: &str) -> Result<Vec<Hit>> {
    let facets = json!([
        ["project_type:mod"],
        [format!("categories:{}", inst.loader.slug())],
        [format!("versions:{}", inst.minecraft)],
        ["client_side:required", "client_side:optional", "client_side:unknown"],
    ])
    .to_string();
    let index = if query.is_empty() { "downloads" } else { "relevance" };
    let v = get_json_query(
        &format!("{API}/search"),
        &[("query", query), ("facets", &facets), ("index", index), ("limit", "50")],
    )?;
    Ok(v["hits"]
        .as_array()
        .context("réponse Modrinth invalide")?
        .iter()
        .filter_map(|h| {
            Some(Hit {
                id: h["project_id"].as_str()?.to_string(),
                title: h["title"].as_str()?.to_string(),
                description: h["description"].as_str().unwrap_or("").to_string(),
                downloads: h["downloads"].as_u64().unwrap_or(0),
            })
        })
        .collect())
}

/// (identifiant Modrinth, description, coché d'office)
type Perf = (&'static str, &'static str, bool);

const PERF_FABRIC: &[Perf] = &[
    ("sodium", "moteur graphique bien plus rapide, le plus important", true),
    ("lithium", "accélère la logique du jeu (mobs, physique)", true),
    ("ferrite-core", "réduit la mémoire utilisée", true),
    ("entityculling", "n'affiche pas les entités cachées", true),
    ("immediatelyfast", "accélère l'interface et les entités", true),
    ("moreculling", "n'affiche pas les faces de blocs cachées", true),
    ("badoptimizations", "petites optimisations diverses", true),
    ("dynamic-fps", "économise le PC quand le jeu est en arrière-plan", true),
    ("krypton", "optimise le réseau", true),
    ("modernfix", "démarrage plus rapide, moins de mémoire", true),
    ("starlight", "moteur de lumière rapide (anciennes versions)", true),
    ("lazydfu", "démarrage plus rapide (anciennes versions)", true),
    ("c2me-fabric", "génération du monde sur plusieurs cœurs, plus risqué", false),
];
const PERF_LEGACY: &[Perf] = &[
    ("phosphor-legacy", "accélère les calculs de lumière", true),
    ("ksyxis", "chargement des mondes plus rapide", true),
    ("legacy-lazydfu", "démarrage plus rapide (1.13)", true),
];

pub struct PerfMod {
    pub slug: &'static str,
    pub description: &'static str,
    pub default: bool,
}

/// Les mods de performance qui existent vraiment pour cette version.
pub fn performance(inst: &Instance) -> Result<Vec<PerfMod>> {
    let list = match inst.loader {
        Loader::Fabric => PERF_FABRIC,
        Loader::LegacyFabric => PERF_LEGACY,
    };
    let found: Vec<Result<bool>> = std::thread::scope(|s| {
        let jobs: Vec<_> = list
            .iter()
            .map(|(slug, ..)| s.spawn(move || Ok(best_version(inst, slug)?.is_some())))
            .collect();
        jobs.into_iter().map(|j| j.join().unwrap()).collect()
    });
    let mut out = vec![];
    for (&(slug, description, default), ok) in list.iter().zip(found) {
        if ok? {
            out.push(PerfMod { slug, description, default });
        }
    }
    Ok(out)
}

/// La version la plus récente compatible, en préférant les versions stables.
fn best_version(inst: &Instance, project: &str) -> Result<Option<Value>> {
    let v = get_json_query(
        &format!("{API}/project/{project}/version"),
        &[
            ("loaders", &json!([inst.loader.slug()]).to_string()),
            ("game_versions", &json!([inst.minecraft]).to_string()),
        ],
    )?;
    Ok(pick(v.as_array().context("réponse Modrinth invalide")?))
}

fn pick(versions: &[Value]) -> Option<Value> {
    // Modrinth trie déjà de la plus récente à la plus ancienne.
    ["release", "beta", "alpha"]
        .iter()
        .find_map(|t| versions.iter().find(|v| v["version_type"] == *t))
        .cloned()
}

fn compatible(inst: &Instance, v: &Value) -> bool {
    let has = |key: &str, want: &str| v[key].as_array().is_some_and(|a| a.iter().any(|x| x == want));
    has("loaders", inst.loader.slug()) && has("game_versions", &inst.minecraft)
}

struct Want {
    project: Option<String>,
    version: Option<String>,
    explicit: bool,
}

struct Chosen {
    version: Value,
    explicit: bool,
    pinned: bool,
}

/// Installe (ou met à jour) des mods avec leurs dépendances obligatoires.
pub fn install(inst: &mut Instance, projects: &[String]) -> Result<()> {
    let mut queue: VecDeque<Want> = projects
        .iter()
        .map(|p| Want { project: Some(p.clone()), version: None, explicit: true })
        .collect();
    let mut chosen: HashMap<String, Chosen> = HashMap::new();

    while let Some(w) = queue.pop_front() {
        // Une version imposée par un autre mod passe avant « la plus récente ».
        let pinned = match &w.version {
            Some(id) => {
                Some(get_json(&format!("{API}/version/{id}"))?).filter(|v| compatible(inst, v))
            }
            None => None,
        };
        let is_pinned = pinned.is_some();
        if !is_pinned
            && let Some(p) = &w.project
            && !w.explicit
            && (chosen.contains_key(p) || inst.has(p))
        {
            continue;
        }
        let version = match (pinned, &w.project) {
            (Some(v), _) => v,
            (None, Some(p)) => match best_version(inst, p)? {
                Some(v) => v,
                None => bail!(
                    "{} n'existe pas pour {} {}",
                    project_title(p),
                    inst.loader.label(),
                    inst.minecraft
                ),
            },
            (None, None) => bail!("une dépendance n'est pas compatible avec {}", inst.minecraft),
        };
        let pid = version["project_id"].as_str().context("version sans projet")?.to_string();
        if let Some(c) = chosen.get_mut(&pid) {
            c.explicit |= w.explicit;
            if c.pinned || !is_pinned || c.version["id"] == version["id"] {
                c.pinned |= is_pinned && c.version["id"] == version["id"];
                continue;
            }
        }
        for d in version["dependencies"].as_array().into_iter().flatten() {
            if d["dependency_type"] == "required" {
                let text = |k: &str| d[k].as_str().map(str::to_string);
                let (project, version) = (text("project_id"), text("version_id"));
                if project.is_some() || version.is_some() {
                    queue.push_back(Want { project, version, explicit: false });
                }
            }
        }
        let explicit = w.explicit || chosen.get(&pid).is_some_and(|c| c.explicit);
        chosen.insert(pid, Chosen { version, explicit, pinned: is_pinned });
    }

    warn_conflicts(inst, &chosen);

    let titles = titles(chosen.keys())?;
    let mut downloads = vec![];
    let mut added = vec![];
    for (pid, c) in &chosen {
        let v = &c.version;
        let old = inst.mods.iter().find(|m| &m.project_id == pid);
        let files = v["files"].as_array().context("version sans fichier")?;
        let file = files
            .iter()
            .find(|f| f["primary"] == true)
            .or(files.first())
            .context("version sans fichier")?;
        let filename = file["filename"].as_str().context("fichier sans nom")?.to_string();
        if filename.contains(['/', '\\']) || !filename.ends_with(".jar") {
            bail!("nom de fichier refusé : {filename}");
        }
        downloads.push(Download {
            url: file["url"].as_str().context("fichier sans adresse")?.to_string(),
            path: safe_join(&inst.mods_dir(), &filename)?,
            sha1: file["hashes"]["sha1"].as_str().map(str::to_string),
            size: file["size"].as_u64(),
            executable: false,
        });
        added.push(InstalledMod {
            project_id: pid.clone(),
            version_id: v["id"].as_str().unwrap_or("").to_string(),
            title: titles.get(pid).cloned().unwrap_or_else(|| pid.clone()),
            version: v["version_number"].as_str().unwrap_or("?").to_string(),
            filename,
            explicit: c.explicit || old.is_some_and(|m| m.explicit),
            requires: v["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["dependency_type"] == "required")
                .filter_map(|d| d["project_id"].as_str().map(str::to_string))
                .collect(),
        });
    }
    download_all("Mods", downloads)?;

    // Les anciens fichiers ne partent qu'une fois les nouveaux bien arrivés.
    added.sort_by_key(|m| (!m.explicit, m.title.to_lowercase()));
    for m in added {
        let old = inst.mods.iter().position(|o| o.project_id == m.project_id);
        let mut state = "installé";
        if let Some(i) = old {
            let o = inst.mods.remove(i);
            state = if o.version_id == m.version_id { "déjà à jour" } else { "mis à jour" };
            if o.filename != m.filename {
                remove_file(inst, &o.filename)?;
            }
        }
        let dep = if m.explicit { "" } else { " (dépendance)" };
        println!("  ✓ {} {} : {state}{dep}", m.title, m.version);
        inst.mods.push(m);
    }
    inst.mods.sort_by_key(|m| m.title.to_lowercase());
    inst.save()
}

fn warn_conflicts(inst: &Instance, chosen: &HashMap<String, Chosen>) {
    for c in chosen.values() {
        for d in c.version["dependencies"].as_array().into_iter().flatten() {
            if d["dependency_type"] == "incompatible"
                && let Some(p) = d["project_id"].as_str()
                && d["version_id"].is_null()
                && (chosen.contains_key(p) || inst.has(p))
            {
                let name = c.version["name"].as_str().unwrap_or("un mod");
                println!("  ⚠ {name} se dit incompatible avec {}", project_title(p));
            }
        }
    }
}

fn titles<'a>(ids: impl Iterator<Item = &'a String>) -> Result<HashMap<String, String>> {
    let ids = json!(ids.collect::<Vec<_>>()).to_string();
    let v = get_json_query(&format!("{API}/projects"), &[("ids", &ids)])?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["id"].as_str()?.into(), p["title"].as_str()?.into())))
        .collect())
}

fn project_title(id: &str) -> String {
    get_json(&format!("{API}/project/{id}"))
        .ok()
        .and_then(|p| p["title"].as_str().map(str::to_string))
        .unwrap_or_else(|| id.to_string())
}

pub fn update_all(inst: &mut Instance) -> Result<()> {
    let ids: Vec<String> =
        inst.mods.iter().filter(|m| m.explicit).map(|m| m.project_id.clone()).collect();
    if ids.is_empty() {
        println!("  Aucun mod à mettre à jour.");
        return Ok(());
    }
    install(inst, &ids)
}

pub fn remove(inst: &mut Instance, project_ids: &[String]) -> Result<()> {
    for id in project_ids {
        if let Some(i) = inst.mods.iter().position(|m| &m.project_id == id) {
            remove_file(inst, &inst.mods[i].filename)?;
            println!("  ✓ {} supprimé", inst.mods[i].title);
            inst.mods.remove(i);
        }
    }
    inst.save()
}

fn remove_file(inst: &Instance, filename: &str) -> Result<()> {
    match fs::remove_file(safe_join(&inst.mods_dir(), filename)?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefere_la_version_stable() {
        let v = [
            json!({"id":"a","version_type":"alpha"}),
            json!({"id":"b","version_type":"release"}),
            json!({"id":"c","version_type":"release"}),
        ];
        assert_eq!(pick(&v).unwrap()["id"], "b");
        assert_eq!(pick(&v[..1]).unwrap()["id"], "a");
        assert!(pick(&[]).is_none());
    }
}
