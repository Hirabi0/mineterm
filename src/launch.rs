//! Construction de la commande Java et lancement du jeu.
use crate::auth::{Account, client_id};
use crate::game::{Prepared, prepare, rules_allow};
use crate::instance::{Instance, Loader, root};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::process::{Command, Stdio};

/// `account` absent = mode démo officiel de Minecraft.
pub fn play(inst: &Instance, account: Option<&Account>) -> Result<()> {
    let p = prepare(inst)?;
    let game_dir = inst.game_dir();
    fs::create_dir_all(inst.mods_dir())?;
    if inst.loader == Loader::LegacyFabric
        && cfg!(target_os = "linux")
        && Command::new("xrandr").stdout(Stdio::null()).stderr(Stdio::null()).status().is_err()
    {
        println!("  ⚠ Les vieilles versions ont besoin de « xrandr » (paquet xorg-xrandr).");
    }
    let args = arguments(inst, &p, account)?;
    let log_path = inst.dir().join("mineterm.log");
    let log = fs::File::create(&log_path)?;
    // Les vieilles versions y écrivent le jeton de session.
    #[cfg(unix)]
    fs::set_permissions(&log_path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    println!("\n  ▶ Minecraft {} démarre. Ferme le jeu pour revenir ici.", inst.minecraft);
    let status = Command::new(&p.java)
        .args(args)
        .current_dir(&game_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .status()
        .with_context(|| format!("impossible de lancer Java ({})", p.java.display()))?;
    if status.success() {
        println!("  Jeu fermé.");
        return Ok(());
    }
    let text = String::from_utf8_lossy(&fs::read(&log_path)?).into_owned();
    let lines: Vec<&str> = text.lines().filter_map(readable).collect();
    println!("\n  Dernières lignes du journal :");
    for l in &lines[lines.len().saturating_sub(20)..] {
        match account {
            Some(a) => println!("  │ {}", l.replace(&a.access_token, "***")),
            None => println!("  │ {l}"),
        }
    }
    bail!("le jeu s'est arrêté avec une erreur ({status}). Journal : {}", log_path.display())
}

/// Le journal de Minecraft est en XML : ne garde que les messages.
fn readable(line: &str) -> Option<&str> {
    let l = line.trim_end();
    let t = l.trim_start();
    if t.is_empty() || t.starts_with("<log4j:Event") || t.starts_with("</log4j:Event") {
        return None;
    }
    let l = ["<log4j:Message><![CDATA[", "<log4j:Throwable><![CDATA["]
        .iter()
        .find_map(|p| t.strip_prefix(p))
        .unwrap_or(l);
    let l = l.strip_suffix("]]></log4j:Message>").unwrap_or(l);
    Some(l.strip_suffix("]]></log4j:Throwable>").unwrap_or(l))
}

fn arguments(inst: &Instance, p: &Prepared, account: Option<&Account>) -> Result<Vec<String>> {
    let demo = account.is_none();
    let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
    let (name, uuid, token) = match account {
        Some(a) => (a.name.clone(), a.uuid.clone(), a.access_token.clone()),
        None => ("Player".into(), "0".repeat(32), "0".into()),
    };
    let sep = if cfg!(windows) { ";" } else { ":" };
    let vars: HashMap<&str, String> = HashMap::from([
        ("auth_session", format!("token:{token}:{uuid}")),
        ("auth_player_name", name),
        ("auth_uuid", uuid),
        ("auth_access_token", token),
        ("auth_xuid", "0".into()),
        ("clientid", client_id().unwrap_or_else(|| "0".into())),
        ("user_type", "msa".into()),
        ("user_properties", "{}".into()),
        ("version_name", inst.minecraft.clone()),
        ("version_type", "mineterm".into()),
        ("game_directory", path(&inst.game_dir())),
        ("assets_root", path(&root().join("assets"))),
        ("game_assets", path(&p.game_assets)),
        ("assets_index_name", p.vanilla["assetIndex"]["id"].as_str().unwrap_or("").into()),
        ("natives_directory", path(&p.natives)),
        ("launcher_name", "mineterm".into()),
        ("launcher_version", env!("CARGO_PKG_VERSION").into()),
        ("classpath", p.classpath.iter().map(|c| path(c)).collect::<Vec<_>>().join(sep)),
    ]);
    let args = &p.vanilla["arguments"];

    let mut out = expand(&args["default-user-jvm"], demo, &vars);
    out.push(format!("-Xmx{}M", inst.ram_mb));
    if args["jvm"].is_array() {
        out.extend(expand(&args["jvm"], demo, &vars));
    } else {
        out.push(format!("-Djava.library.path={}", vars["natives_directory"]));
        out.extend(["-cp".into(), vars["classpath"].clone()]);
    }
    if let (Some(cfg), Some(arg)) =
        (&p.log_config, p.vanilla["logging"]["client"]["argument"].as_str())
    {
        out.push(arg.replace("${path}", &path(cfg)));
    }
    out.extend(expand(&p.profile["arguments"]["jvm"], demo, &vars));
    out.push(p.profile["mainClass"].as_str().context("profil sans classe principale")?.into());
    match p.vanilla["minecraftArguments"].as_str() {
        Some(old) => {
            out.extend(old.split_whitespace().map(|a| substitute(a, &vars)));
            if demo {
                out.push("--demo".into());
            }
        }
        None => out.extend(expand(&args["game"], demo, &vars)),
    }
    out.extend(expand(&p.profile["arguments"]["game"], demo, &vars));
    Ok(out)
}

fn expand(list: &Value, demo: bool, vars: &HashMap<&str, String>) -> Vec<String> {
    let mut out = vec![];
    for a in list.as_array().into_iter().flatten() {
        let value = if a.is_string() {
            a
        } else if rules_allow(&a["rules"], demo) {
            &a["value"]
        } else {
            continue;
        };
        match value {
            Value::String(s) => out.push(substitute(s, vars)),
            Value::Array(l) => {
                out.extend(l.iter().filter_map(|s| s.as_str()).map(|s| substitute(s, vars)))
            }
            _ => {}
        }
    }
    out
}

/// Remplace les `${variables}` en un seul passage.
fn substitute(s: &str, vars: &HashMap<&str, String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find('}') else { break };
        match vars.get(&rest[2..end]) {
            Some(v) => out.push_str(v),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn journal_lisible() {
        assert_eq!(readable("<log4j:Event logger=\"x\">"), None);
        assert_eq!(readable("  <log4j:Message><![CDATA[Salut]]></log4j:Message>"), Some("Salut"));
        assert_eq!(readable("\tat a.b.C"), Some("\tat a.b.C"));
    }

    #[test]
    fn arguments_du_jeu() {
        let vars = HashMap::from([("nom", "Alex".to_string())]);
        assert_eq!(substitute("--user=${nom} ${inconnu}", &vars), "--user=Alex ${inconnu}");
        let args = json!(["--u", "${nom}",
            {"rules":[{"action":"allow","features":{"is_demo_user":true}}],"value":"--demo"}]);
        assert_eq!(expand(&args, false, &vars), ["--u", "Alex"]);
        assert_eq!(expand(&args, true, &vars), ["--u", "Alex", "--demo"]);
    }
}
