mod auth;
mod game;
mod http;
mod instance;
mod launch;
mod modrinth;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use game::GameVersion;
use inquire::{Confirm, InquireError, MultiSelect, Select, Text};
use instance::Instance;
use std::fmt;

/// Launcher Minecraft en terminal : Fabric, Legacy Fabric et mods Modrinth.
/// Sans commande, ouvre le menu interactif.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Crée une instance (Fabric ou Legacy Fabric selon la version)
    New {
        /// Version de Minecraft, par exemple 1.21.1 ou 1.8.9
        version: String,
        #[arg(long)]
        name: Option<String>,
        /// Installe aussi les mods de performance recommandés
        #[arg(long)]
        perf: bool,
    },
    /// Liste les instances
    List,
    /// Cherche des mods compatibles avec une instance
    Search { instance: String, query: Vec<String> },
    /// Installe des mods Modrinth par leur identifiant (ex. sodium)
    Add {
        instance: String,
        #[arg(required = true)]
        mods: Vec<String>,
    },
    /// Met à jour tous les mods d'une instance
    Update { instance: String },
    /// Lance une instance
    Play {
        instance: String,
        /// Mode démo officiel, sans compte
        #[arg(long)]
        demo: bool,
    },
    /// Connecte un compte Microsoft
    Login,
}

fn main() {
    let res = match Cli::parse().command {
        Some(c) => command(c),
        None => main_menu(),
    };
    if let Err(e) = res {
        if matches!(e.downcast_ref(), Some(InquireError::OperationInterrupted)) {
            std::process::exit(130);
        }
        eprintln!("✗ {e:#}");
        std::process::exit(1);
    }
}

fn command(c: Cmd) -> Result<()> {
    match c {
        Cmd::New { version, name, perf } => {
            let v = game::versions()?
                .into_iter()
                .find(|v| v.id == version)
                .with_context(|| format!("version {version} introuvable chez Fabric et Legacy Fabric"))?;
            let name = name.unwrap_or_else(|| default_name(&v));
            let mut inst = create(&v, &name)?;
            if perf {
                let mods: Vec<String> = modrinth::performance(&inst)?
                    .iter()
                    .filter(|m| m.default)
                    .map(|m| m.slug.to_string())
                    .collect();
                if mods.is_empty() {
                    println!("  Aucun mod de performance connu pour cette version.");
                } else {
                    modrinth::install(&mut inst, &mods)?;
                }
            }
            Ok(())
        }
        Cmd::List => {
            for i in instance::list() {
                println!("{}", Titled(i));
            }
            Ok(())
        }
        Cmd::Search { instance, query } => {
            let inst = instance::find(&instance)?;
            for h in modrinth::search(&inst, &query.join(" "))? {
                println!("{}  {}  [{}]", h.id, Row::new(&inst, h.title.clone(), &h), h.description);
            }
            Ok(())
        }
        Cmd::Add { instance, mods } => modrinth::install(&mut instance::find(&instance)?, &mods),
        Cmd::Update { instance } => modrinth::update_all(&mut instance::find(&instance)?),
        Cmd::Play { instance, demo } => {
            let inst = instance::find(&instance)?;
            if demo {
                return launch::play(&inst, None);
            }
            match auth::session()? {
                Some(a) => launch::play(&inst, Some(&a)),
                None => bail!("connecte-toi avec « mineterm login », ou ajoute --demo"),
            }
        }
        Cmd::Login => login(),
    }
}

// ---------- Outils pour les menus ----------

/// Échap renvoie `None` (retour), Ctrl+C quitte.
fn select<T: fmt::Display>(title: &str, options: Vec<T>) -> Result<Option<T>> {
    Ok(Select::new(title, options)
        .with_page_size(15)
        .with_help_message("↑↓ choisir · Entrée valider · taper pour filtrer · Échap retour")
        .prompt_skippable()?)
}

fn confirm(question: &str, default: bool) -> Result<bool> {
    Ok(Confirm::new(question)
        .with_default(default)
        .with_help_message("o = oui, n = non")
        .with_parser(&|s| match s.to_lowercase().as_str() {
            "o" | "oui" | "y" | "yes" => Ok(true),
            "n" | "non" | "no" => Ok(false),
            _ => Err(()),
        })
        .with_formatter(&|b| if b { "oui".into() } else { "non".into() })
        .with_default_value_formatter(&|b| if b { "O/n".into() } else { "o/N".into() })
        .prompt_skippable()?
        .unwrap_or(false))
}

/// Affiche une erreur sans quitter le menu, sauf Ctrl+C.
fn show(res: Result<()>) -> Result<()> {
    match res {
        Err(e) if !matches!(e.downcast_ref(), Some(InquireError::OperationInterrupted)) => {
            println!("  ✗ {e:#}\n");
            Ok(())
        }
        other => other,
    }
}

struct Titled(Instance);
impl fmt::Display for Titled {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let i = &self.0;
        write!(f, "{}  ({} {}, {} mods)", i.name, i.loader.label(), i.minecraft, i.mods.len())
    }
}

/// Une ligne de résultat de recherche.
struct Row {
    id: String,
    text: String,
}
impl Row {
    fn new(inst: &Instance, title: String, h: &modrinth::Hit) -> Self {
        let mark = if inst.has(&h.id) { "✓ " } else { "" };
        let dl = match h.downloads {
            n if n >= 1_000_000 => format!("{:.1} M", n as f64 / 1e6),
            n if n >= 1_000 => format!("{} k", n / 1000),
            n => n.to_string(),
        };
        Row { id: h.id.clone(), text: format!("{mark}{title}  ({dl} téléch.)") }
    }
}
impl fmt::Display for Row {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.text)
    }
}

fn shorten(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max { s } else { s.chars().take(max - 1).collect::<String>() + "…" }
}

// ---------- Menus ----------

enum Main {
    Open(Box<Instance>),
    New,
    Account,
    Quit,
}
impl fmt::Display for Main {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Main::Open(i) => write!(f, "▶ {}", Titled((**i).clone())),
            Main::New => f.write_str("+ Nouvelle instance"),
            Main::Account => match auth::saved() {
                Some(a) => write!(f, "Compte : {}", a.name),
                None => f.write_str("Compte : non connecté"),
            },
            Main::Quit => f.write_str("Quitter"),
        }
    }
}

fn main_menu() -> Result<()> {
    println!("\n  ⛏  MINETERM · Minecraft avec Fabric et Legacy Fabric\n");
    loop {
        let mut items: Vec<Main> =
            instance::list().into_iter().map(|i| Main::Open(Box::new(i))).collect();
        items.extend([Main::New, Main::Account, Main::Quit]);
        match select("Menu principal", items)? {
            Some(Main::Open(i)) => instance_menu(*i)?,
            Some(Main::New) => show(new_instance())?,
            Some(Main::Account) => show(account_menu())?,
            Some(Main::Quit) | None => return Ok(()),
        }
    }
}

struct VersionRow(GameVersion);
impl fmt::Display for VersionRow {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}  ·  {}", self.0.id, self.0.loader.label())
    }
}

/// « 1.8 » doit proposer 1.8 puis 1.8.9 avant 1.18.
fn version_score(input: &str, id: &str, label: &str, index: usize) -> Option<i64> {
    let input = input.trim().to_lowercase();
    let base = if input.is_empty() || id == input {
        3
    } else if id.starts_with(&input) {
        2
    } else if label.to_lowercase().contains(&input) {
        1
    } else {
        return None;
    };
    Some(base * 1_000_000 - index as i64)
}

fn choose_version() -> Result<Option<GameVersion>> {
    println!("  Récupération des versions...");
    let all = game::versions()?;
    let choice = |list: Vec<VersionRow>| {
        Select::new("Version de Minecraft :", list)
            .with_page_size(15)
            .with_help_message("tape un numéro (ex. 1.21.1 ou 1.8.9) · Entrée valider · Échap retour")
            .with_scorer(&|input, v: &VersionRow, s, i| version_score(input, &v.0.id, s, i))
            .prompt_skippable()
    };
    let snapshots = confirm("Afficher aussi les snapshots (versions de test) ?", false)?;
    let list = all.into_iter().filter(|v| snapshots || v.stable).map(VersionRow).collect();
    Ok(choice(list)?.map(|v| v.0))
}

fn default_name(v: &GameVersion) -> String {
    let base = format!("{} {}", v.loader.label(), v.id);
    (1..)
        .map(|n| if n == 1 { base.clone() } else { format!("{base} ({n})").replace(['(', ')'], "") })
        .find(|n| instance::check_name(n).is_ok())
        .unwrap()
}

/// Télécharge le jeu et le loader, puis enregistre l'instance.
fn create(v: &GameVersion, name: &str) -> Result<Instance> {
    instance::check_name(name)?;
    let inst = Instance {
        name: name.to_string(),
        minecraft: v.id.clone(),
        loader: v.loader,
        loader_version: game::latest_loader(v.loader)?,
        ram_mb: instance::default_ram(v.loader),
        mods: vec![],
    };
    println!("  Installation de {} {} :", v.loader.label(), v.id);
    inst.save()?;
    std::fs::create_dir_all(inst.mods_dir())?;
    if let Err(e) = game::prepare(&inst) {
        println!("  L'instance est gardée : « Jouer » reprendra le téléchargement.");
        return Err(e);
    }
    println!("  ✓ « {name} » est prête ({} {})", v.loader.label(), inst.loader_version);
    Ok(inst)
}

fn new_instance() -> Result<()> {
    let Some(v) = choose_version()? else { return Ok(()) };
    let suggested = default_name(&v);
    let Some(name) = Text::new("Nom de l'instance :")
        .with_default(&suggested)
        .with_validator(|s: &str| {
            Ok(match instance::check_name(s.trim()) {
                Ok(()) => inquire::validator::Validation::Valid,
                Err(e) => inquire::validator::Validation::Invalid(e.to_string().into()),
            })
        })
        .prompt_skippable()?
    else {
        return Ok(());
    };
    if !confirm(&format!("Télécharger Minecraft {} avec {} ?", v.id, v.loader.label()), true)? {
        return Ok(());
    }
    let mut inst = create(&v, name.trim())?;
    if confirm("Installer des mods de performance ?", true)? {
        show(performance_menu(&mut inst))?;
    }
    instance_menu(inst)
}

fn instance_menu(mut inst: Instance) -> Result<()> {
    loop {
        println!();
        let items = vec![
            "Jouer",
            "Rechercher des mods (Modrinth)",
            "Mods de performance",
            "Mods installés",
            "Mettre à jour les mods",
            "Mettre à jour le loader",
            "Mémoire (RAM)",
            "Afficher le dossier",
            "Supprimer l'instance",
            "← Retour",
        ];
        let title = Titled(inst.clone()).to_string();
        let res = match select(&title, items)? {
            Some("Jouer") => play(&inst),
            Some("Rechercher des mods (Modrinth)") => search_menu(&mut inst),
            Some("Mods de performance") => performance_menu(&mut inst),
            Some("Mods installés") => installed_menu(&mut inst),
            Some("Mettre à jour les mods") => modrinth::update_all(&mut inst),
            Some("Mettre à jour le loader") => update_loader(&mut inst),
            Some("Mémoire (RAM)") => ram_menu(&mut inst),
            Some("Afficher le dossier") => {
                println!("  {}", inst.game_dir().display());
                Ok(())
            }
            Some("Supprimer l'instance") => match delete(&inst) {
                Ok(true) => return Ok(()),
                other => other.map(|_| ()),
            },
            _ => return Ok(()),
        };
        show(res)?;
    }
}

fn play(inst: &Instance) -> Result<()> {
    if let Some(a) = auth::session()? {
        return launch::play(inst, Some(&a));
    }
    match select("Tu n'es pas connecté", vec!["Se connecter avec Microsoft", "Essayer en mode démo"])? {
        Some("Essayer en mode démo") => launch::play(inst, None),
        Some(_) => {
            login()?;
            match auth::saved() {
                Some(a) => launch::play(inst, Some(&a)),
                None => Ok(()),
            }
        }
        None => Ok(()),
    }
}

fn search_menu(inst: &mut Instance) -> Result<()> {
    loop {
        let Some(query) = Text::new("Rechercher un mod :")
            .with_help_message("vide = les plus populaires · Échap retour")
            .prompt_skippable()?
        else {
            return Ok(());
        };
        let hits = modrinth::search(inst, query.trim())?;
        if hits.is_empty() {
            println!("  Aucun mod trouvé pour {} {}.", inst.loader.label(), inst.minecraft);
            continue;
        }
        loop {
            let rows = hits
                .iter()
                .map(|h| {
                    let mut r = Row::new(inst, h.title.clone(), h);
                    r.text = shorten(&format!("{} · {}", r.text, h.description), 110);
                    r
                })
                .collect();
            let Some(row) = select("Résultats (✓ = installé)", rows)? else { break };
            let h = hits.iter().find(|h| h.id == row.id).unwrap();
            println!("\n  {}\n  {}\n  https://modrinth.com/mod/{}\n", h.title, h.description, h.id);
            if inst.has(&h.id) {
                println!("  Déjà installé.");
            } else if confirm(&format!("Installer {} ?", h.title), true)? {
                show(modrinth::install(inst, std::slice::from_ref(&h.id)))?;
            }
        }
    }
}

fn performance_menu(inst: &mut Instance) -> Result<()> {
    println!("  Vérification des mods compatibles avec {}...", inst.minecraft);
    let list = modrinth::performance(inst)?;
    if list.is_empty() {
        println!("  Aucun mod de performance connu pour cette version.");
        println!("  Essaie la recherche Modrinth avec « optimization ».");
        return Ok(());
    }
    let defaults: Vec<usize> =
        list.iter().enumerate().filter(|(_, m)| m.default).map(|(i, _)| i).collect();
    let labels = list.iter().map(|m| format!("{} : {}", m.slug, m.description)).collect();
    let Some(picked) = MultiSelect::new("Mods de performance :", labels)
        .with_default(&defaults)
        .with_page_size(15)
        .with_formatter(&|l| format!("{} mods", l.len()))
        .with_help_message("Espace cocher · → tout · ← rien · Entrée installer · Échap retour")
        .raw_prompt_skippable()?
    else {
        return Ok(());
    };
    let slugs: Vec<String> = picked.iter().map(|o| list[o.index].slug.to_string()).collect();
    if slugs.is_empty() { Ok(()) } else { modrinth::install(inst, &slugs) }
}

fn installed_menu(inst: &mut Instance) -> Result<()> {
    if inst.mods.is_empty() {
        println!("  Aucun mod installé.");
        return Ok(());
    }
    let labels = inst
        .mods
        .iter()
        .map(|m| {
            format!("{} {}{}", m.title, m.version, if m.explicit { "" } else { " (dépendance)" })
        })
        .collect();
    let Some(picked) = MultiSelect::new("Mods installés, coche ceux à supprimer :", labels)
        .with_page_size(15)
        .with_formatter(&|l| format!("{} à supprimer", l.len()))
        .with_help_message("Espace cocher · Entrée valider · Échap retour")
        .raw_prompt_skippable()?
    else {
        return Ok(());
    };
    let ids: Vec<String> = picked.iter().map(|o| inst.mods[o.index].project_id.clone()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    for m in &inst.mods {
        if !ids.contains(&m.project_id) && m.requires.iter().any(|r| ids.contains(r)) {
            println!("  ⚠ {} a besoin d'un des mods cochés et ne marchera plus.", m.title);
        }
    }
    if confirm(&format!("Supprimer {} mod(s) ?", ids.len()), false)? {
        modrinth::remove(inst, &ids)?;
    }
    Ok(())
}

fn update_loader(inst: &mut Instance) -> Result<()> {
    let latest = game::latest_loader(inst.loader)?;
    if latest == inst.loader_version {
        println!("  {} {latest} est déjà la dernière version.", inst.loader.label());
        return Ok(());
    }
    let mut next = inst.clone();
    next.loader_version = latest;
    game::prepare(&next)?;
    next.save()?;
    println!("  ✓ {} {} → {}", inst.loader.label(), inst.loader_version, next.loader_version);
    *inst = next;
    Ok(())
}

fn ram_menu(inst: &mut Instance) -> Result<()> {
    let max = instance::total_ram_mb().unwrap_or(65536);
    let current = format!("{}", inst.ram_mb as f32 / 1024.0);
    let Some(text) = Text::new("Mémoire maximale en Go :")
        .with_default(&current)
        .with_help_message(&format!("ta machine a {:.0} Go", max as f32 / 1024.0))
        .prompt_skippable()?
    else {
        return Ok(());
    };
    let gb: f32 = text.trim().replace(',', ".").parse().context("nombre invalide")?;
    let mb = (gb * 1024.0) as u32;
    if mb < 512 || mb > max {
        bail!("choisis entre 0,5 et {:.0} Go", max as f32 / 1024.0);
    }
    inst.ram_mb = mb;
    inst.save()?;
    println!("  ✓ {gb} Go");
    Ok(())
}

fn delete(inst: &Instance) -> Result<bool> {
    println!("  ⚠ Supprime définitivement les mods, réglages et MONDES de cette instance :");
    println!("  {}", inst.dir().display());
    let typed = Text::new("Tape le nom de l'instance pour confirmer :").prompt_skippable()?;
    if typed.as_deref().map(str::trim) != Some(inst.name.as_str()) {
        println!("  Annulé.");
        return Ok(false);
    }
    std::fs::remove_dir_all(inst.dir())?;
    println!("  ✓ Instance supprimée");
    Ok(true)
}

fn account_menu() -> Result<()> {
    let Some(a) = auth::saved() else { return login() };
    match select(&format!("Connecté : {}", a.name), vec!["Changer de compte", "Se déconnecter"])? {
        Some("Changer de compte") => login(),
        Some(_) => auth::logout(),
        None => Ok(()),
    }
}

fn login() -> Result<()> {
    if auth::client_id().is_none() {
        println!("\n  Il faut un identifiant d'application Microsoft (gratuit), une seule fois.");
        println!("  Les étapes sont dans le README, partie « Connexion Microsoft ».\n");
        let Some(id) = Text::new("Identifiant (client ID) :")
            .with_help_message("Échap pour le faire plus tard")
            .prompt_skippable()?
        else {
            return Ok(());
        };
        auth::set_client_id(&id)?;
    }
    let a = auth::login()?;
    println!("  ✓ Connecté : {}", a.name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recherche_de_version() {
        let score = |id| version_score("1.8", id, id, 0);
        assert!(score("1.8") > score("1.8.9"));
        assert!(score("1.8.9") > score("21.8"));
        assert_eq!(score("1.18"), None);
    }

    #[test]
    fn textes_courts() {
        assert_eq!(shorten("été  chaud", 20), "été chaud");
        assert_eq!(shorten("éééééé", 4), "ééé…");
    }
}
