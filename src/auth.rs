//! Connexion Microsoft par code, puis Xbox Live, puis Minecraft.
use crate::http::{RAW_AGENT, write_atomic};
use crate::instance::root;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const OAUTH: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
const SCOPE: &str = "XboxLive.signin offline_access";

#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub name: String,
    pub uuid: String,
    pub access_token: String,
    refresh_token: String,
    expires_at: u64,
}

fn account_file() -> PathBuf {
    root().join("account.json")
}

fn config_file() -> PathBuf {
    root().join("config.json")
}

pub fn client_id() -> Option<String> {
    if let Ok(id) = std::env::var("MINETERM_CLIENT_ID") {
        return Some(id);
    }
    let v: Value = serde_json::from_slice(&fs::read(config_file()).ok()?).ok()?;
    v["client_id"].as_str().map(str::to_string)
}

pub fn set_client_id(id: &str) -> Result<()> {
    let id = id.trim();
    if id.len() != 36 || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        bail!("un identifiant ressemble à 12345678-abcd-1234-abcd-1234567890ab");
    }
    write_atomic(&config_file(), &serde_json::to_vec_pretty(&json!({"client_id": id}))?)
}

pub fn saved() -> Option<Account> {
    serde_json::from_slice(&fs::read(account_file()).ok()?).ok()
}

pub fn logout() -> Result<()> {
    Ok(fs::remove_file(account_file())?)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn save(a: &Account) -> Result<()> {
    let path = account_file();
    fs::create_dir_all(root())?;
    // Contient les jetons de connexion : lisible par l'utilisateur seulement, dès la création.
    let tmp = path.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    std::io::Write::write_all(&mut opts.open(&tmp)?, &serde_json::to_vec_pretty(a)?)?;
    Ok(fs::rename(tmp, path)?)
}

fn form(url: &str, fields: &[(&str, &str)]) -> Result<(u16, Value)> {
    let mut r = RAW_AGENT.post(url).send_form(fields.iter().copied())?;
    Ok((r.status().as_u16(), r.body_mut().read_json().unwrap_or_default()))
}

fn post(url: &str, body: Value) -> Result<(u16, Value)> {
    let mut r = RAW_AGENT.post(url).header("Accept", "application/json").send_json(body)?;
    Ok((r.status().as_u16(), r.body_mut().read_json().unwrap_or_default()))
}

fn oauth_error(v: &Value) -> anyhow::Error {
    let text = v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("réponse vide");
    anyhow!("Microsoft a refusé la connexion : {}", text.lines().next().unwrap_or(""))
}

pub fn login() -> Result<Account> {
    let id = client_id().context("aucun identifiant d'application Microsoft configuré")?;
    let (status, d) =
        form(&format!("{OAUTH}/devicecode"), &[("client_id", &id), ("scope", SCOPE)])?;
    if status != 200 {
        return Err(oauth_error(&d));
    }
    let text = |k: &str| d[k].as_str().with_context(|| format!("réponse sans {k}"));
    println!("\n  1. Ouvre   {}", text("verification_uri")?);
    println!("  2. Entre le code   {}\n", text("user_code")?);
    println!("  En attente de la connexion... (Ctrl+C pour abandonner)");
    let device_code = text("device_code")?;
    let mut wait = d["interval"].as_u64().unwrap_or(5);
    let end = now() + d["expires_in"].as_u64().unwrap_or(900);
    while now() < end {
        std::thread::sleep(Duration::from_secs(wait));
        let (status, t) = form(
            &format!("{OAUTH}/token"),
            &[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", &id),
                ("device_code", device_code),
            ],
        )?;
        if status == 200 {
            return minecraft(&t);
        }
        match t["error"].as_str() {
            Some("authorization_pending") => {}
            Some("slow_down") => wait += 5,
            _ => return Err(oauth_error(&t)),
        }
    }
    bail!("le code a expiré, recommence")
}

/// Compte prêt à jouer, renouvelé si besoin. Hors ligne, garde le dernier compte connu.
pub fn session() -> Result<Option<Account>> {
    let Some(acc) = saved() else { return Ok(None) };
    if acc.expires_at > now() + 300 {
        return Ok(Some(acc));
    }
    let id = client_id().context("aucun identifiant d'application Microsoft configuré")?;
    let res = form(
        &format!("{OAUTH}/token"),
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &id),
            ("refresh_token", &acc.refresh_token),
            ("scope", SCOPE),
        ],
    );
    match res {
        Ok((200, t)) => minecraft(&t).map(Some),
        Ok((_, t)) => Err(oauth_error(&t).context("session expirée, reconnecte-toi")),
        Err(_) => {
            println!("  ⚠ Pas de réseau : les serveurs en ligne ne seront pas accessibles.");
            Ok(Some(acc))
        }
    }
}

fn minecraft(ms: &Value) -> Result<Account> {
    let ms_token = ms["access_token"].as_str().context("jeton Microsoft manquant")?;
    let (status, xbl) = post(
        "https://user.auth.xboxlive.com/user/authenticate",
        json!({
            "Properties": {
                "AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={ms_token}"),
            },
            "RelyingParty": "http://auth.xboxlive.com", "TokenType": "JWT",
        }),
    )?;
    if status != 200 {
        bail!("Xbox Live a refusé la connexion (code {status})");
    }
    let (status, xsts) = post(
        "https://xsts.auth.xboxlive.com/xsts/authorize",
        json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl["Token"]] },
            "RelyingParty": "rp://api.minecraftservices.com/", "TokenType": "JWT",
        }),
    )?;
    if status != 200 {
        match xsts["XErr"].as_u64() {
            Some(2148916233) => bail!("ce compte n'a pas de profil Xbox : crée-le sur xbox.com"),
            Some(2148916235) => bail!("Xbox Live n'est pas disponible dans ce pays"),
            Some(2148916238) => bail!("compte enfant : un adulte doit l'ajouter à une famille Microsoft"),
            _ => bail!("Xbox Live a refusé l'accès (code {status})"),
        }
    }
    let hash = xsts["DisplayClaims"]["xui"][0]["uhs"].as_str().context("réponse Xbox invalide")?;
    let token = xsts["Token"].as_str().context("réponse Xbox invalide")?;
    let (status, mc) = post(
        "https://api.minecraftservices.com/authentication/login_with_xbox",
        json!({ "identityToken": format!("XBL3.0 x={hash};{token}") }),
    )?;
    if status == 403 {
        bail!(
            "Mojang n'a pas encore autorisé ton identifiant d'application.\n  \
             Fais la demande ici : https://aka.ms/mce-reviewappid"
        );
    }
    if status != 200 {
        bail!("Minecraft a refusé la connexion (code {status})");
    }
    let access = mc["access_token"].as_str().context("jeton Minecraft manquant")?;
    let mut r = RAW_AGENT
        .get("https://api.minecraftservices.com/minecraft/profile")
        .header("Authorization", format!("Bearer {access}"))
        .call()?;
    if r.status().as_u16() == 404 {
        bail!("ce compte ne possède pas Minecraft Java (ou n'a pas encore choisi de pseudo)");
    }
    let p: Value = r.body_mut().read_json().unwrap_or_default();
    let acc = Account {
        name: p["name"].as_str().context("profil Minecraft illisible")?.to_string(),
        uuid: p["id"].as_str().context("profil Minecraft illisible")?.to_string(),
        access_token: access.to_string(),
        refresh_token: ms["refresh_token"].as_str().unwrap_or("").to_string(),
        expires_at: now() + mc["expires_in"].as_u64().unwrap_or(3600),
    };
    save(&acc)?;
    Ok(acc)
}
