//! Requêtes JSON et téléchargements parallèles vérifiés.
use anyhow::{Context, Result, bail};
use indicatif::{ProgressBar, ProgressStyle};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const WORKERS: usize = 16;

/// Les erreurs HTTP (4xx/5xx) deviennent des `Err`.
pub static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| agent(true));
/// Les erreurs HTTP sont renvoyées telles quelles, pour lire leur contenu.
pub static RAW_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| agent(false));

fn agent(status_as_error: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("mineterm/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(600)))
        .http_status_as_error(status_as_error)
        .build()
        .into()
}

pub fn get_json(url: &str) -> Result<Value> {
    get_json_query(url, &[])
}

pub fn get_json_query(url: &str, query: &[(&str, &str)]) -> Result<Value> {
    let mut last = None;
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500 * attempt));
        }
        let mut req = AGENT.get(url);
        for (k, v) in query {
            req = req.query(k, v);
        }
        match req.call().and_then(|mut r| {
            r.body_mut().with_config().limit(64 << 20).read_json::<Value>()
        }) {
            Ok(v) => return Ok(v),
            Err(e @ ureq::Error::StatusCode(400..=428)) => {
                return Err(e).with_context(|| format!("requête refusée : {url}"));
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap()).with_context(|| format!("échec de la requête : {url}"))
}

/// Lit un JSON en cache sur le disque, ou le télécharge une seule fois.
pub fn cached_json(url: &str, path: &Path) -> Result<Value> {
    if let Ok(data) = fs::read(path)
        && let Ok(v) = serde_json::from_slice(&data)
    {
        return Ok(v);
    }
    let v = get_json(url)?;
    write_atomic(path, &serde_json::to_vec(&v)?)?;
    Ok(v)
}

pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let tmp = part_path(path);
    fs::write(&tmp, data).with_context(|| format!("écriture de {}", tmp.display()))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn part_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    // Le PID évite que deux launchers ouverts écrivent dans le même fichier.
    s.push(format!(".{}.part", std::process::id()));
    s.into()
}

/// Joint un chemin venu du réseau en refusant toute sortie du dossier.
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf> {
    let rel = Path::new(rel);
    if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        bail!("chemin suspect refusé : {}", rel.display());
    }
    Ok(base.join(rel))
}

#[derive(Clone, Debug)]
pub struct Download {
    pub url: String,
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    pub executable: bool,
}

impl Download {
    /// Les fichiers sont vérifiés puis renommés à la fin : s'il existe à la bonne taille, il est bon.
    fn is_done(&self) -> bool {
        fs::metadata(&self.path).is_ok_and(|m| self.size.is_none_or(|s| s == m.len()))
    }

    fn run(&self) -> Result<()> {
        fs::create_dir_all(self.path.parent().context("chemin sans dossier")?)?;
        let tmp = part_path(&self.path);
        let mut body = AGENT.get(&self.url).call()?.into_body().into_reader();
        let mut file = fs::File::create(&tmp)?;
        let mut hash = Sha1::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = body.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            file.write_all(&buf[..n])?;
        }
        drop(file);
        if let Some(want) = &self.sha1 {
            let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
            if !got.eq_ignore_ascii_case(want) {
                let _ = fs::remove_file(&tmp);
                bail!("somme de contrôle incorrecte");
            }
        }
        #[cfg(unix)]
        if self.executable {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// Télécharge ce qui manque, en parallèle, avec une barre de progression.
pub fn download_all(label: &str, mut items: Vec<Download>) -> Result<()> {
    items.sort_by(|a, b| a.path.cmp(&b.path));
    items.dedup_by(|a, b| a.path == b.path);
    items.retain(|d| !d.is_done());
    if items.is_empty() {
        return Ok(());
    }
    let bar = ProgressBar::new(items.len() as u64).with_style(
        ProgressStyle::with_template("  {msg:<14} [{bar:30.green}] {pos}/{len} fichiers ({eta})")?
            .progress_chars("█▉ "),
    );
    bar.set_message(label.to_string());
    let next = AtomicUsize::new(0);
    let error = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..WORKERS.min(items.len()) {
            s.spawn(|| {
                while error.lock().unwrap().is_none() {
                    let Some(d) = items.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                    let mut res = d.run();
                    for attempt in 1..4 {
                        if res.is_ok() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(500 * attempt));
                        res = d.run();
                    }
                    match res {
                        Ok(()) => bar.inc(1),
                        Err(e) => {
                            *error.lock().unwrap() =
                                Some(e.context(format!("téléchargement de {}", d.url)));
                        }
                    }
                }
            });
        }
    });
    bar.finish_and_clear();
    match error.into_inner().unwrap() {
        Some(e) => Err(e),
        None => {
            println!("  ✓ {label} ({} fichiers)", items.len());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_refuse_les_sorties() {
        let b = Path::new("/base");
        assert!(safe_join(b, "../x").is_err());
        assert!(safe_join(b, "/etc/passwd").is_err());
        assert!(safe_join(b, "a/../../x").is_err());
        assert!(safe_join(b, "").is_err());
        assert_eq!(safe_join(b, "a/b.jar").unwrap(), Path::new("/base/a/b.jar"));
    }
}
