<div align="center">

<img width="960" height="540" alt="image" src="https://github.com/user-attachments/assets/ce1aa8bb-4f84-4167-aacf-ce65a3e0c44c" />

# Peebify Launcher Lite

**One launcher for all your favorite gacha games.**<br>
Install, update, repair, mod and pre-compile shaders, without ever opening an official launcher.

[![Release](https://img.shields.io/github/v/release/Peebify-Launcher/peebify-launcher-lite?style=flat-square&color=8a5cf6&label=release)](https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/Peebify-Launcher/peebify-launcher-lite/total?style=flat-square&color=22c55e)](https://github.com/Peebify-Launcher/peebify-launcher-lite/releases)
[![Stars](https://img.shields.io/github/stars/Peebify-Launcher/peebify-launcher-lite?style=flat-square&color=f5b301)](https://github.com/Peebify-Launcher/peebify-launcher-lite/stargazers)
[![License](https://img.shields.io/badge/license-GPL--3.0-blue?style=flat-square)](LICENSE)
[![Games](https://img.shields.io/badge/games-16-ff69b4?style=flat-square)](#supported-games)

[Website](https://peebify.net/) · [Discord](https://discord.gg/RFmCB499xy) · [Download](https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/latest) · [Status](https://status.peebify.net/)

<img alt="Visitor counter" src="https://count.getloli.com/@peebify-launcher-lite?name=peebify-launcher-lite&theme=gelbooru&padding=7&offset=0&align=top&scale=1&pixelated=1&darkmode=auto" />

</div>

## What it is

Peebify Launcher Lite is a native Windows launcher, written entirely in Rust, that manages and looks after your gacha games in one place. There is no browser engine inside it like most launchers now a days, so it starts fast and stays light while you play.

Lite is the open-source edition of [Peebify](https://peebify.net/): the same launcher core, with no account and nothing that needs one.

## Supported games

| Game | Regions |
|---|---|
| Wuthering Waves | Global, Mainland China |
| Punishing: Gray Raven | Global, Mainland China |
| Genshin Impact | Global, Mainland China |
| Honkai: Star Rail | Global, Mainland China |
| Honkai Impact 3rd | Global, Mainland China, Southeast Asia, Japan, Korea, Taiwan/Hong Kong/Macau |
| Petit Planet | Global, Mainland China |
| Zenless Zone Zero | Global, Mainland China |
| Arknights: Endfield | Global, Mainland China |
| Neverness to Everness | Global, Mainland China |
| Girls' Frontline 2: Exilium | Global, Mainland China, Haoplay (Asia, Japan, Korea) |
| Arknights | Global, Mainland China, Japan, Korea |
| Reverse: 1999 | Global, Japan, Korea |
| Brown Dust II | Global |
| Duet Night Abyss | Global |
| Silver Palace | Global |
| Girls' Frontline | Global (Steam only) |
| Blue Archive | Global (Steam only) |
| Action Taimanin | Global (Steam only) |

To install a specific region, pick it from the dropdown in the install dialog, or switch regions in **Settings → Games**; Peebify can keep several regions of the same game installed side by side.

## Features

**Games**
- Install, update and repair with no official launcher, even while you're away from the PC.
- Pre-download the next version before release day.
- Downloads pause when the network drops and pick up again by themselves.
- Steam copies are updated and repaired too; Steam only launches them.
- Per-game launch options, a storage overview, and one-click Add to Steam.

**Shaders**
- Compiles a game's shaders before you launch, so the first session doesn't stutter.
- Works on NVIDIA, AMD and Intel, for DirectX 11 and 12.
- Shared shaders from other players fill the gaps. No account needed, and yours are shared without your name.

**Mods**
- Mods for visuals and skins, built on [XXMI Launcher's](https://github.com/SpectrumQT/XXMI-Launcher) framework, with the tools installed for you.
- Browse GameBanana inside the launcher and keep mod profiles.
- FPS unlocker for Genshin Impact, and the 120 FPS option for Honkai: Star Rail and Wuthering Waves.

**Overlay and captures**
- An in-game overlay on a hotkey, in the same glass look as the launcher.
- Screenshots and video clips, with a gallery to browse and favourite them.

**Everything else**
- News from every game in one feed, plus links to wikis, maps and pity calculators.
- Playtime tracking, stored on your PC.
- Static and animated wallpapers, per-game colors, and Discord Rich Presence.
- Touch support for handhelds.

## Lite vs. full Peebify

| | Lite | Full |
|---|:---:|:---:|
| Everything listed above | ✅ | ✅ |
| Account syncing for playtime, settings and mods | | ✅ |
| Cloud mods | | ✅ |
| Open source | ✅ | |

## Installation

1. Download `Peebify-Launcher-Lite-Setup-x.x.x.exe` from the [latest release](https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/latest).
2. Run it and follow the steps. From there, have fun gambling.

It installs for your user only, so it needs no admin rights, and it keeps itself up to date from this repository's signed releases.

> [!NOTE]
> The installer isn't code-signed, so Windows may show "Windows protected your PC". If you downloaded it from this repository, choose **More info → Run anyway**.

## Privacy

Lite has no account, It talks to:

- **Game publishers**, to download and update your games and their news.
- **Peebify's servers**, for wallpapers, shared shaders and the launcher's settings feed. Turn this off with **Peebify online content** in Settings → Launcher.
- **Peebify's servers**, for an anonymous usage check-in about twice a day: for wallpapers, shared shaders and the launcher's settings feed, a random install ID, the launcher version, how many times Lite started and crashed, and a report of each crash (with your user folders hidden). Turn this off with **Usage check-in** in the same tab; it is also off while Peebify online content is off.
- **GitHub**, to look for a newer Lite. Turn this off with **Check for updates** in the same tab.

## Building from source

You need Windows 10/11 and [Rust](https://rustup.rs/) (stable) with the MSVC build tools. There is no Node or npm.

```
cargo dev          run the launcher in dev mode
cargo build-exe    build the release installer into dist/installer/
cargo update-all   take every compatible dependency update
```

Your own builds need no key. They work as usual and still accept the official signed updates.

<details>
<summary><b>Releases, signing and tools</b></summary>

<br>

- **Version:** `version` in `launcher/Cargo.toml` is the only copy. Keep `build-type` under `[package.metadata.peebify]` at `"stable"`; every GitHub release is a stable release.
- **Official releases** are signed with the Lite release key, found in `PEEBIFY_LITE_SIGNING_KEY` (a path) or else `~/.peebify-signing/peebify-lite-release.key`. The build then also writes `Peebify-Launcher-Lite-Setup-<version>.exe.sig`.
- **Publishing:** create a GitHub release tagged `v<version>` with both the `.exe` and the `.exe.sig` attached. The version comes from the tag.
- **Keys:** `cargo xtask signing-key` makes a new key. Never put a key inside the repo.
- **Build options:** `cargo xtask build` takes `--skip-app-build`, `--strict` (size budget overruns fail) and `--helpers-only`.
- **Other tools:** `cargo xtask dna-wallpaper [<sheet>]` rebuilds DNA's wallpapers with ffmpeg. `cargo xtask comments [<folder>]` checks every Rust file against the comment rule.
- `cargo build-exe` prints the installer's size and SHA-512. The bare executable is at `target/release/peebify-launcher.exe`.

</details>

<details>
<summary><b>Project layout</b></summary>

<br>

```
launcher/           the launcher: Rust backend (src/backend) and native interface (src/views),
                    plus two crates of its own: src/ui (the native UI kit, peebify-ui) and
                    src/transfer (the download core, peebify-transfer)
helpers/            helper processes: FPS unlocker, mod loader, overlay hotkeys, launch shim,
                    shader compiler, shader recorder host and GPU tool
helpers/recorder/   the shader recorder DLL
installer/          the Windows setup program and its update mode
xtask/              the build tooling behind cargo build-exe and cargo update-all
```

</details>

## Credits

- **Developer:** [Acheuy](https://github.com/Cheu3172)
- **Contributors:** [MrFlashStudio](https://github.com/mrflashstudio) and [Blackwolf](https://github.com/blackwolf660)
- **Built with help from:** [XXMI Launcher](https://github.com/SpectrumQT/XXMI-Launcher), and [SCSKiller](https://github.com/BlueHeisenberg/SCSKiller) as the reference for shader pre-compilation

Released under the [GNU General Public License v3.0](LICENSE). It ships AMD's AGS library (MIT) for the shader compiler on AMD cards, with its licence beside it.

<div align="center">
<sub>Not affiliated with any game publisher. Game names and artwork belong to their owners.</sub>
</div>
