# Mineterm

Launcher Minecraft en terminal, sans le launcher officiel : Fabric (1.14 et plus),
Legacy Fabric (1.3.1 à 1.13.2) et mods Modrinth.

> **In English:** Mineterm is a personal, non-commercial terminal launcher for Minecraft: Java
> Edition on Linux. It downloads the game from Mojang's official servers, installs Fabric or
> Legacy Fabric, and installs mods from Modrinth. Players sign in with their own Microsoft
> account; accounts without a Minecraft: Java Edition profile are refused. Tokens stay on the
> player's computer. Without an account, only the game's official demo mode can be started.

**NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.**

## Installer

Il faut Linux et [Rust](https://rustup.rs).

```bash
cargo build --release
```

```bash
install -Dm755 target/release/mineterm ~/.local/bin/mineterm
```

## Utiliser

`mineterm` ouvre le menu. Tout est aussi disponible en commandes directes :

| Commande | Effet |
|---|---|
| `mineterm new 1.21.1 --name survie --perf` | crée une instance avec les mods de performance |
| `mineterm new 1.8.9` | crée une instance Legacy Fabric |
| `mineterm search survie minimap` | cherche des mods compatibles |
| `mineterm add survie sodium iris` | installe des mods et leurs dépendances |
| `mineterm update survie` | met à jour les mods |
| `mineterm play survie` | lance le jeu (`--demo` : sans compte) |
| `mineterm list` | liste les instances |
| `mineterm login` | connecte un compte Microsoft |

La bonne version de Java est téléchargée automatiquement. Les versions antérieures à 1.13
ont besoin de `xrandr` sous Linux (paquet `xorg-xrandr` sur Arch).

Tout est rangé dans `~/.local/share/mineterm` (modifiable avec `MINETERM_HOME`).
Chaque instance a ses propres mods, réglages et mondes.

## Connexion Microsoft

Microsoft demande à chaque launcher son propre identifiant. C'est gratuit et à faire une fois :

1. Sur <https://entra.microsoft.com>, ouvre **App registrations** puis **New registration**.
   Un compte Azure gratuit peut être demandé, avec une carte bancaire pour vérifier l'identité.
2. Comme type de compte, choisis **Personal Microsoft accounts only**.
3. Dans **Authentication**, active **Allow public client flows**.
4. Copie l'**Application (client) ID** : `mineterm login` le demandera.
5. Demande à Mojang de l'autoriser : <https://aka.ms/mce-reviewappid>.
   Avant leur accord, la connexion échoue à la dernière étape.

L'identifiant peut aussi être donné par la variable `MINETERM_CLIENT_ID`.
Les jetons de connexion restent dans `account.json`, lisible par toi seul.

## Licence

[MIT](LICENSE). Minecraft appartient à Mojang et n'est pas distribué avec ce projet.
