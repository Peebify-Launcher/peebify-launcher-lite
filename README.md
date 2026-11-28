<div align="center">

<img width="960" height="540" alt="Peebify Launcher Lite" src="https://github.com/user-attachments/assets/0d646398-f47b-4869-b910-b0a787c0aed5" />

# Peebify Launcher Lite

**One launcher for all your favorite gacha games.**
Install, update, repair, mod and pre-compile shaders, without ever opening an official launcher.

![Platform](https://img.shields.io/badge/platform-Windows-0078D4?style=for-the-badge&logo=windows&logoColor=white)
![Games](https://img.shields.io/badge/games-16-ff69b4?style=for-the-badge)
![Version](https://img.shields.io/badge/version-5.3.2-8a5cf6?style=for-the-badge)
![License](https://img.shields.io/badge/license-GPL--3.0-blue?style=for-the-badge)

[Website](https://peebify.net/) · [Discord](https://discord.gg/RFmCB499xy) · [Lite vs. full](#lite-vs-full-peebify) · [Features](#features) · [Supported Games](#supported-games) · [Installation](#installation) · [Building](#building-from-source) · [Credits](#credits)

</div>

---

## Lite vs. full Peebify

Peebify Launcher Lite is the open-source, standalone edition of [Peebify](https://peebify.net/). It is the same launcher core, with no Peebify account and nothing that needs one.

| | Lite | Full Peebify |
|---|:---:|:---:|
| Install, update, repair and mod games | ✅ | ✅ |
| Shader pre-compilation, with shared shaders | ✅ | ✅ |
| In-game overlay, screenshots and clips | ✅ | ✅ |
| Wallpapers | ✅ | ✅ |
| Launcher updates itself | ✅ (from this repository's releases) | ✅ |
| Optional account with syncing (playtime, settings, mods) | ❌ | ✅ |
| Cloud mods | ❌ | ✅ |
| Discord Rich Presence | ❌ | ✅ |

**What it talks to:**
- **Peebify's servers**, only for the launcher's endpoint config (`launcher/api.json`), the wallpapers, the shader switches of the launcher policy (`launcher/policy.json`) and shared shaders. Turn all of it off with "Peebify online content" in Settings → Launcher.
- **GitHub**, only to check this repository's releases for a newer Lite. Turn it off with "Check for updates" in the same tab.

## Supported Games

<table>
  <tr>
    <td>Wuthering Waves</td>
    <td>Punishing: Gray Raven</td>
    <td>Genshin Impact</td>
  </tr>
  <tr>
    <td>Honkai: Star Rail</td>
    <td>Honkai Impact 3rd</td>
    <td>Zenless Zone Zero</td>
  </tr>
  <tr>
    <td>Arknights: Endfield</td>
    <td>Neverness to Everness</td>
    <td>Girls' Frontline 2: Exilium</td>
  </tr>
  <tr>
    <td>Girls' Frontline <i>(Steam only)</i></td>
    <td>Reverse: 1999</td>
    <td>Brown Dust II</td>
  </tr>
  <tr>
    <td>Arknights</td>
    <td>Blue Archive <i>(Steam only)</i></td>
    <td>Duet Night Abyss</td>
  </tr>
  <tr>
    <td>Action Taimanin <i>(Steam only)</i></td>
  </tr>
</table>

## Features

### A native Windows app
- **Built in Rust with its own native interface**: no browser engine or WebView2 runtime, so it starts fast and stays light while your game runs.
- **Peebify Glass** look with an adjustable interface size, and **touch screen support** for handhelds: tap, hold for the context menu, and drag or flick to scroll.

### Game management
- **Install, update and repair** with no official launcher required, including updates while you're away from the PC.
- **Steam copies too**: games you own on Steam are updated and repaired by Peebify; Steam only launches, moves and uninstalls them.
- **Downloads page** with a queue and in-depth progress, a speed limit, a connection count and a choice of what happens while you play.
- **Storage overview** per game: the game, its mods, its shaders and its captures, plus files Peebify didn't install.

### Shader pre-compilation
- **No more stutter on first play**: compiles a game's shaders for your graphics card before you launch, with progress on the start bar and a "Launch now" button.
- **NVIDIA, AMD and Intel**, DirectX 11 and 12, compiled from the game's own files where it can.
- **Shared shaders** from other players fill the gaps, and you can share yours back, sent without your name. No account needed.
- **Opt-in recorder** per game for the shaders a game only builds while it runs, with a warning for games where recording may be risky and a remote switch that turns it off if a game starts objecting.
- **After game or driver updates** it compiles again in the background when you're idle, or asks first. Everything lives in Settings → Shaders.

### Mods
- **Mods** for visuals and skins, powered by [XXMI Launcher's](https://github.com/SpectrumQT/XXMI-Launcher) framework, with the tools installed for you.
- **Browse GameBanana** from inside the launcher, keep **mod profiles**, and use the **FPS unlocker** for supported games.

### In-game overlay
- **Overlay** you open with a hotkey in game, in the same glass look as the launcher.
- **Screenshots and video clips** with your choice of format, resolution, frame rate and codec, plus an on-screen readout.
- **Gallery** page to browse, filter and favourite your captures.

### Stay informed
- **News & Notices** from every game you play, in one feed.
- **Community Tools** linking to official sites, news, wikis, pity calculators, and character builds.
- **Playtime tracking** with a dedicated page to visualize it, stored locally.

### Make it yours
- **Static & animated wallpapers**, customizable in settings, with per-game artwork and colors.
- **Quick Settings** for common actions like Check for Updates, Game Folder, and Screenshots.
- **Plenty of preferences**: start with Windows, what happens when a game launches or the window closes, hide parts of the sidebar and home screen, and more.

### Keeps itself up to date
- **Updates from this repository's releases**: Lite checks GitHub shortly after it starts and every few hours and downloads a new version in the background. With **Auto-install** (the default) it installs at the next start when nothing is running; with **Notify** it waits for you to press **Update and restart**.
- **Rollback**: if a release is pulled, Lite offers to go back to the latest one still published. You can turn this off.
- **Signed releases**: every update must carry a valid signature from the Lite release key, or Lite refuses it.

## Installation

1. Download `Peebify-Launcher-Lite-Setup-x.x.x.exe` from the [latest release](https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/latest) of this repository.
2. Run the installer and follow the on-screen instructions. From there, have fun gambling.

It installs for your user only, so it doesn't need admin rights. The installer isn't code-signed, so Windows may show a "Windows protected your PC" warning: if you downloaded it from this repository, choose **More info → Run anyway**. After that, Lite updates itself.

## Building from source

You will need Windows 10/11 and [Rust](https://rustup.rs/) (stable) with the MSVC build tools. Everything is Rust and cargo; there is no Node or npm. Run these from the repo root:

| Command | What it does |
|---|---|
| `cargo dev` | Runs the launcher in dev mode (`cargo run -p peebify-launcher`). |
| `cargo update-all` | Takes every semver-compatible update of the whole `Cargo.lock` (`cargo update --verbose`), then lists the dependencies that still have a newer major version. Major bumps are made by hand in the `Cargo.toml` files. |
| `cargo build-exe` | Builds the release installer: the helpers, the shader tools, the launcher, the installer stub and its payload, with every ship check. |

`cargo build-exe` writes the setup installer to `dist/installer/Peebify-Launcher-Lite-Setup-<version>.exe` and prints its size and SHA-512. The bare launcher executable is at `target/release/peebify-launcher.exe`.

- **Version:** `version` in `launcher/Cargo.toml` is the release version (the only copy). Every GitHub release is a stable release; keep `build-type` under `[package.metadata.peebify]` at `"stable"`.
- **Your own builds** work without any key: the installer is built as usual, with a warning that it can't be offered as an update. Builds of this source still accept the official signed updates.
- **Official releases** are signed with the Lite release key, found in `PEEBIFY_LITE_SIGNING_KEY` (a path) or else `~/.peebify-signing/peebify-lite-release.key`. The build then also writes `Peebify-Launcher-Lite-Setup-<version>.exe.sig`. Publish a GitHub release tagged `v<version>` with both the `.exe` and the `.exe.sig` attached; the version comes from the tag. `cargo xtask signing-key` makes a new key; never put a key inside the repo.
- **More:** `cargo xtask build` also takes `--skip-app-build`, `--strict` (size budget overruns fail) and `--helpers-only`. `cargo xtask dna-wallpaper [<sheet>]` rebuilds DNA's wallpapers with ffmpeg. The tooling lives in `xtask/`.

### Project layout

| Path | What it is |
|---|---|
| `launcher/` | The launcher: Rust backend (`src/backend`), native Windows interface (`src/views`, `src/ui`) and download core (`src/transfer`) |
| `helpers/` | Helper processes: FPS unlocker, mod loader, overlay hotkeys, launch shim, the shader compiler (`peebify-shader-warm`, `-warm-nt`), the shader recorder host and the GPU tool |
| `helpers/recorder/` | The shader recorder DLL |
| `installer/` | The Windows setup program and its update mode |
| `xtask/` | The build tooling behind `cargo build-exe` and `cargo update-all` |

## License

Peebify Launcher Lite is free software under the [GNU General Public License v3.0](LICENSE). It ships AMD's AGS library (MIT) for the shader compiler on AMD cards, with its licence beside it.

## Join our Discord

Get help, report a bug, or just say hello in the [Peebify Discord](https://discord.gg/RFmCB499xy).

## Credits

| Role | Who |
|---|---|
| **Developer** | [Acheuy](https://github.com/Cheu3172) |
| **Contributors** | [MrFlashStudio](https://github.com/mrflashstudio) · [Blackwolf](https://github.com/blackwolf660) |
| **Repo credits** | [XXMI Launcher](https://github.com/SpectrumQT/XXMI-Launcher) · [SCSKiller](https://github.com/BlueHeisenberg/SCSKiller) (the reference for shader pre-compilation) |
