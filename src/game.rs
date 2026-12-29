//! Fichiers du jeu : versions, bibliothèques, ressources et Java.
use crate::http::{Download, cached_json, download_all, get_json, safe_join};
use crate::instance::{Instance, Loader, root};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const JAVA_ALL: &str = "https://piston-meta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

#[derive(Clone, Debug)]
pub struct GameVersion {
    pub id: String,
    pub loader: Loader,
    pub stable: bool,
}

/// Toutes les versions jouables, de la plus récente à la plus ancienne.
pub fn versions() -> Result<Vec<GameVersion>> {
    let (fabric, legacy) = std::thread::scope(|s| {
        let l = s.spawn(|| loader_games(Loader::LegacyFabric));
        (loader_games(Loader::Fabric), l.join().unwrap())
    });
    let mut out = fabric?;
    match legacy {
        Ok(l) => {
            let known: HashSet<String> = out.iter().map(|v| v.id.clone()).collect();
            out.extend(l.into_iter().filter(|v| !known.contains(&v.id)));
        }
        Err(e) => eprintln!("⚠ Legacy Fabric indisponible : {e:#}"),
    }
    Ok(out)
}

fn loader_games(loader: Loader) -> Result<Vec<GameVersion>> {
    let v = get_json(&format!("{}/game", loader.meta_url()))?;
    Ok(v.as_array()
        .context("liste de versions invalide")?
        .iter()
        .filter_map(|g| {
            Some(GameVersion {
                id: g["version"].as_str()?.to_string(),
                loader,
                stable: g["stable"].as_bool().unwrap_or(false),
            })
        })
        .collect())
}

pub fn latest_loader(loader: Loader) -> Result<String> {
    let v = get_json(&format!("{}/loader", loader.meta_url()))?;
    let all = v.as_array().context("liste de loaders invalide")?;
    all.iter()
        .find(|l| l["stable"] == true)
        .or(all.first())
        .and_then(|l| l["version"].as_str())
        .map(str::to_string)
        .context("aucune version du loader")
}

/// Tout ce qu'il faut pour construire la commande de lancement.
pub struct Prepared {
    pub vanilla: Value,
    pub profile: Value,
    pub classpath: Vec<PathBuf>,
    pub natives: PathBuf,
    pub game_assets: PathBuf,
    pub log_config: Option<PathBuf>,
    pub java: PathBuf,
}

pub fn prepare(inst: &Instance) -> Result<Prepared> {
    let mc = &inst.minecraft;
    let meta = root().join("meta");
    let vanilla_file = safe_join(&meta, &format!("{mc}.json"))?;
    let vanilla = if vanilla_file.exists() {
        cached_json("", &vanilla_file)?
    } else {
        let manifest = get_json(MANIFEST)?;
        let url = manifest["versions"]
            .as_array()
            .and_then(|v| v.iter().find(|x| x["id"] == mc.as_str()))
            .and_then(|x| x["url"].as_str())
            .with_context(|| format!("Mojang ne propose pas la version {mc}"))?;
        cached_json(url, &vanilla_file)?
    };
    let lv = &inst.loader_version;
    let profile = cached_json(
        &format!("{}/loader/{mc}/{lv}/profile/json", inst.loader.meta_url()),
        &safe_join(&meta, &format!("{}-{lv}-{mc}.json", inst.loader.slug()))?,
    )?;

    let mut files = vec![];
    let (classpath, native_jars) = libraries(&vanilla, &profile, &mut files)?;
    let mut classpath = classpath;
    let client = safe_join(&root().join("versions"), &format!("{mc}.jar"))?;
    files.push(artifact(&vanilla["downloads"]["client"], client.clone())?);
    classpath.push(client);

    let log = &vanilla["logging"]["client"]["file"];
    let log_config = match log["id"].as_str() {
        Some(id) => {
            let p = safe_join(&root().join("assets/log_configs"), id)?;
            files.push(artifact(log, p.clone())?);
            Some(p)
        }
        None => None,
    };
    download_all("Minecraft", files)?;

    let natives = inst.dir().join("natives");
    fs::create_dir_all(&natives)?;
    for jar in native_jars {
        extract_natives(&jar, &natives)?;
    }
    let game_assets = assets(&vanilla, inst)?;
    let java = java(&vanilla)?;
    Ok(Prepared { vanilla, profile, classpath, natives, game_assets, log_config, java })
}

fn artifact(v: &Value, path: PathBuf) -> Result<Download> {
    Ok(Download {
        url: v["url"].as_str().context("fichier sans adresse")?.to_string(),
        path,
        sha1: v["sha1"].as_str().map(str::to_string),
        size: v["size"].as_u64(),
        executable: false,
    })
}

/// Renvoie le classpath et les archives de bibliothèques natives à extraire.
fn libraries(
    vanilla: &Value,
    profile: &Value,
    files: &mut Vec<Download>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let dir = root().join("libraries");
    let empty = vec![];
    let list = |v: &Value| v["libraries"].as_array().unwrap_or(&empty).clone();
    let mut cp = vec![];
    let mut natives = vec![];
    let mut add = |p: PathBuf| {
        if !cp.contains(&p) {
            cp.push(p);
        }
    };

    // Les bibliothèques du loader remplacent celles de Mojang (ASM par exemple).
    let mut overridden = HashSet::new();
    for lib in list(profile) {
        let name = lib["name"].as_str().context("bibliothèque sans nom")?;
        overridden.insert(maven_key(name));
        let rel = maven_path(name)?;
        let base = lib["url"].as_str().unwrap_or("https://libraries.minecraft.net/");
        let path = safe_join(&dir, &rel)?;
        files.push(Download {
            url: format!("{}/{rel}", base.trim_end_matches('/')),
            path: path.clone(),
            sha1: lib["sha1"].as_str().map(str::to_string),
            size: lib["size"].as_u64(),
            executable: false,
        });
        add(path);
    }
    for lib in list(vanilla) {
        let name = lib["name"].as_str().context("bibliothèque sans nom")?;
        // `asm-all` (vieilles versions) contient les mêmes classes que l'ASM du loader.
        if !rules_allow(&lib["rules"], false)
            || overridden.contains(&maven_key(name))
            || name.starts_with("org.ow2.asm:asm-all:")
        {
            continue;
        }
        let dl = &lib["downloads"];
        if let Some(rel) = dl["artifact"]["path"].as_str() {
            let path = safe_join(&dir, rel)?;
            files.push(artifact(&dl["artifact"], path.clone())?);
            add(path);
        }
        if let Some(cls) = lib["natives"][os_name()].as_str() {
            let art = &dl["classifiers"][cls.replace("${arch}", "64")];
            if let Some(rel) = art["path"].as_str() {
                let path = safe_join(&dir, rel)?;
                files.push(artifact(art, path.clone())?);
                natives.push(path);
            }
        }
    }
    Ok((cp, natives))
}

/// `groupe:nom:version[:classifier]` sans la version.
fn maven_key(name: &str) -> String {
    let p: Vec<&str> = name.split(':').collect();
    format!("{}:{}:{}", p[0], p.get(1).unwrap_or(&""), p.get(3).unwrap_or(&""))
}

fn maven_path(name: &str) -> Result<String> {
    let p: Vec<&str> = name.split(':').collect();
    if p.len() < 3 {
        bail!("bibliothèque invalide : {name}");
    }
    let cls = p.get(3).map(|c| format!("-{c}")).unwrap_or_default();
    Ok(format!("{}/{}/{}/{}-{}{cls}.jar", p[0].replace('.', "/"), p[1], p[2], p[1], p[2]))
}

pub fn os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "osx",
        other => other,
    }
}

/// Règles Mojang : la dernière règle qui correspond l'emporte.
pub fn rules_allow(rules: &Value, demo: bool) -> bool {
    let Some(rules) = rules.as_array() else { return true };
    let mut allowed = false;
    for r in rules {
        let os = &r["os"];
        let os_ok = os["name"].as_str().is_none_or(|n| n == os_name())
            && os["arch"].as_str().is_none_or(|a| a == "x86" && cfg!(target_arch = "x86"));
        let features_ok = r["features"].as_object().is_none_or(|f| {
            f.iter().all(|(k, v)| v.as_bool() == Some(k == "is_demo_user" && demo))
        });
        if os_ok && features_ok {
            allowed = r["action"] == "allow";
        }
    }
    allowed
}

fn extract_natives(jar: &Path, dest: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(fs::File::open(jar)?)
        .with_context(|| format!("archive abîmée : {}", jar.display()))?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        let name = f.name()?.into_owned();
        if f.is_dir() || name.starts_with("META-INF/") {
            continue;
        }
        let out = safe_join(dest, &name)?;
        if fs::metadata(&out).is_ok_and(|m| m.len() == f.size()) {
            continue;
        }
        fs::create_dir_all(out.parent().unwrap())?;
        std::io::copy(&mut f, &mut fs::File::create(&out)?)?;
    }
    Ok(())
}

fn assets(vanilla: &Value, inst: &Instance) -> Result<PathBuf> {
    let dir = root().join("assets");
    let idx = &vanilla["assetIndex"];
    let id = idx["id"].as_str().context("version sans ressources")?;
    let index_file = safe_join(&dir.join("indexes"), &format!("{id}.json"))?;
    download_all("Index", vec![artifact(idx, index_file.clone())?])?;
    let index: Value = serde_json::from_slice(&fs::read(&index_file)?)?;
    let objects = index["objects"].as_object().context("index de ressources invalide")?;

    let mut files = vec![];
    let mut named = vec![];
    for (name, o) in objects {
        let hash = o["hash"].as_str().context("ressource sans empreinte")?;
        let rel = format!("{}/{hash}", hash.get(..2).context("empreinte invalide")?);
        let path = safe_join(&dir.join("objects"), &rel)?;
        files.push(Download {
            url: format!("https://resources.download.minecraft.net/{rel}"),
            path: path.clone(),
            sha1: Some(hash.to_string()),
            size: o["size"].as_u64(),
            executable: false,
        });
        named.push((name, path));
    }
    download_all("Ressources", files)?;

    // Les très vieilles versions lisent les ressources sous leur vrai nom.
    let target = if index["map_to_resources"] == true {
        inst.game_dir().join("resources")
    } else if index["virtual"] == true {
        dir.join("virtual").join(id)
    } else {
        return Ok(dir);
    };
    for (name, src) in named {
        let out = safe_join(&target, name)?;
        if !out.exists() {
            fs::create_dir_all(out.parent().unwrap())?;
            fs::copy(src, out)?;
        }
    }
    Ok(target)
}

/// Installe la version de Java demandée par Mojang pour cette version du jeu.
fn java(vanilla: &Value) -> Result<PathBuf> {
    let component = vanilla["javaVersion"]["component"].as_str().unwrap_or("jre-legacy");
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux",
        ("windows", "x86_64") => "windows-x64",
        ("windows", "aarch64") => "windows-arm64",
        ("macos", "aarch64") => "mac-os-arm64",
        ("macos", _) => "mac-os",
        _ => {
            eprintln!("⚠ Mojang ne fournit pas Java pour ce système : j'utilise celui du système.");
            return Ok("java".into());
        }
    };
    let dir = safe_join(&root().join("java"), component)?;
    let manifest_file = root().join("java").join(format!("{component}.json"));
    let manifest = if manifest_file.exists() {
        cached_json("", &manifest_file)?
    } else {
        let all = get_json(JAVA_ALL)?;
        let url = all[platform][component][0]["manifest"]["url"]
            .as_str()
            .with_context(|| format!("Java « {component} » indisponible pour ce système"))?;
        cached_json(url, &manifest_file)?
    };
    let mut files = vec![];
    let mut links = vec![];
    for (name, f) in manifest["files"].as_object().context("liste Java invalide")? {
        let path = safe_join(&dir, name)?;
        match f["type"].as_str() {
            Some("file") => {
                let mut d = artifact(&f["downloads"]["raw"], path)?;
                d.executable = f["executable"] == true;
                files.push(d);
            }
            Some("link") => links.push((path, f["target"].as_str().unwrap_or("").to_string())),
            _ => {}
        }
    }
    download_all("Java", files)?;
    #[cfg(unix)]
    for (path, target) in links {
        if fs::symlink_metadata(&path).is_err() {
            fs::create_dir_all(path.parent().unwrap())?;
            std::os::unix::fs::symlink(target, path)?;
        }
    }
    #[cfg(not(unix))]
    drop(links);
    Ok(dir.join(match std::env::consts::OS {
        "windows" => "bin/java.exe",
        "macos" => "jre.bundle/Contents/Home/bin/java",
        _ => "bin/java",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chemins_maven() {
        assert_eq!(maven_path("a.b:c:1.0").unwrap(), "a/b/c/1.0/c-1.0.jar");
        assert_eq!(maven_path("a:c:1:linux").unwrap(), "a/c/1/c-1-linux.jar");
        assert!(maven_path("a:b").is_err());
        assert_eq!(maven_key("a:c:1"), maven_key("a:c:2"));
        assert_ne!(maven_key("a:c:1"), maven_key("a:c:1:linux"));
    }

    #[test]
    fn regles_mojang() {
        assert!(rules_allow(&Value::Null, false));
        let not_here = json!([{"action":"allow"},{"action":"disallow","os":{"name":os_name()}}]);
        assert!(!rules_allow(&not_here, false));
        let demo = json!([{"action":"allow","features":{"is_demo_user":true}}]);
        assert!(rules_allow(&demo, true));
        assert!(!rules_allow(&demo, false));
        let res = json!([{"action":"allow","features":{"has_custom_resolution":true}}]);
        assert!(!rules_allow(&res, true));
    }
}
