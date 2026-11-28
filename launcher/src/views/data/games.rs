// ------------ Games ------------
// Every game the launcher knows about, the types that describe one, and each game's chart color.

use std::str::FromStr;

use peebify_ui::look::Fill;
use peebify_ui::Color;

use crate::views::lib::i18n::{t, tv, Arg};

// ------------ Game Types ------------
// The supported game ids and the shape of a game entry, plus the graphics API and quality choices.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GameId {
    Wuwa,
    Zzz,
    Hsr,
    Nte,
    Endfield,
    Genshin,
    Hi3,
    Pgr,
    Gf2,
    Gf1,
    Re1999,
    Bd2,
    Arknights,
    BlueArchive,
    Dna,
    Taimanin,
}

impl GameId {
    pub const ALL: [GameId; 16] = [
        GameId::Wuwa,
        GameId::Zzz,
        GameId::Hsr,
        GameId::Nte,
        GameId::Endfield,
        GameId::Genshin,
        GameId::Hi3,
        GameId::Pgr,
        GameId::Gf2,
        GameId::Gf1,
        GameId::Re1999,
        GameId::Bd2,
        GameId::Arknights,
        GameId::BlueArchive,
        GameId::Dna,
        GameId::Taimanin,
    ];

    // Returns the game's wire id, as the backend and saved settings spell it.
    pub fn as_str(self) -> &'static str {
        game(self).id
    }
}

impl FromStr for GameId {
    type Err = ();

    // Reads a game id from its wire string, failing for a game the launcher does not know.
    fn from_str(value: &str) -> Result<GameId, ()> {
        GameId::ALL.into_iter().find(|id| id.as_str() == value).ok_or(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GraphicsApi {
    Dx11,
    Dx12,
}

impl GraphicsApi {
    // Returns the graphics API's wire string, dx11 or dx12.
    pub fn as_str(self) -> &'static str {
        match self {
            GraphicsApi::Dx11 => "dx11",
            GraphicsApi::Dx12 => "dx12",
        }
    }
}

impl FromStr for GraphicsApi {
    type Err = ();

    // Reads a graphics API from its wire string, failing for anything other than dx11 or dx12.
    fn from_str(value: &str) -> Result<GraphicsApi, ()> {
        GRAPHICS_APIS.iter().map(|(api, _)| *api).find(|api| api.as_str() == value).ok_or(())
    }
}

pub static GRAPHICS_APIS: [(GraphicsApi, &str); 2] = [
    (GraphicsApi::Dx11, "DX11"),
    (GraphicsApi::Dx12, "DX12"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceQuality {
    Sd,
    Hd,
    Uhd,
}

impl ResourceQuality {
    pub const ALL: [ResourceQuality; 3] = [ResourceQuality::Sd, ResourceQuality::Hd, ResourceQuality::Uhd];

    // Returns the resource quality's wire string, sd, hd or uhd.
    pub fn as_str(self) -> &'static str {
        match self {
            ResourceQuality::Sd => "sd",
            ResourceQuality::Hd => "hd",
            ResourceQuality::Uhd => "uhd",
        }
    }
}

impl FromStr for ResourceQuality {
    type Err = ();

    // Reads a resource quality from its wire string, failing for an unknown one.
    fn from_str(value: &str) -> Result<ResourceQuality, ()> {
        ResourceQuality::ALL.into_iter().find(|quality| quality.as_str() == value).ok_or(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fallback {
    pub light: Color,
    pub light_y: f32,
    pub from: Color,
    pub to: Color,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Game {
    pub id: &'static str,
    pub short: &'static str,
    pub name: &'static str,
    pub icon: &'static str,
    pub wallpaper_static: &'static str,
    pub wallpaper_fallback: Fallback,
    pub color: Color,
    pub install_help_url: Option<&'static str>,
    pub managed: bool,
    pub note: Option<&'static str>,
    pub graphics_api_choice: bool,
    pub graphics_api_default: GraphicsApi,
    pub resource_quality_choice: bool,
    pub voice_pack_choice: bool,
    pub content_pack_choice: bool,
    pub supports_quick_repair: bool,
    pub fps_unlock: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameMeta {
    pub name: String,
    pub icon: Option<&'static str>,
}

// ------------ Wallpaper Fallback ------------
// The two-layer gradient shown under a game's still: a 160deg wash, and a soft glow of the game's light near the top
// right (CSS `radial-gradient(120% 95% at 80% y, light, transparent 55%)` over `linear-gradient(160deg, from 0%, to 70%)`).

const LIGHT_X: f32 = 0.8;
const LIGHT_SIZE: (f32, f32) = (1.2, 0.95);
const LIGHT_END: f32 = 0.55;
const WASH_ANGLE: f32 = 160.0;
const WASH_END: f32 = 0.7;

impl Fallback {
    // Returns the fallback's 160 degree wash from its dark top colour to its darker bottom one.
    pub fn wash(&self) -> Fill {
        Fill::Linear { angle: WASH_ANGLE, stops: vec![(0.0, self.from), (WASH_END, self.to)] }
    }

    // Returns the fallback's soft radial glow of the game's light near the top right.
    pub fn glow(&self) -> Fill {
        Fill::Radial {
            at: (LIGHT_X, self.light_y),
            size: LIGHT_SIZE,
            stops: vec![(0.0, self.light), (LIGHT_END, Color { a: 0.0, ..self.light })],
        }
    }
}

// Turns a 0xRRGGBB number into an opaque colour.
const fn hex(value: u32) -> Color {
    Color { r: (value >> 16) as u8, g: (value >> 8) as u8, b: value as u8, a: 1.0 }
}

// Builds a color from red, green, blue and an opacity.
const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r, g, b, a }
}

// ------------ Game List ------------
// Every game the launcher knows about, in the order of GameId: its name, icon, wallpaper fallback, chart color, and
// which extras it supports (graphics API choice, voice packs, quality, FPS unlock and so on).

pub static GAMES: [Game; 16] = [
    Game {
        id: "wuwa",
        short: "WW",
        name: "Wuthering Waves",
        icon: "/icons/wuwa.webp",
        wallpaper_static: "/icons/wallpaper_wuwa_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(45, 212, 191, 0.45),
            light_y: 0.12,
            from: hex(0x0c2a2b),
            to: hex(0x0a0e14),
        },
        color: hex(0x2dd4bf),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: true,
        graphics_api_default: GraphicsApi::Dx12,
        resource_quality_choice: true,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "zzz",
        short: "ZZ",
        name: "Zenless Zone Zero",
        icon: "/icons/zzz.webp",
        wallpaper_static: "/icons/wallpaper_zzz_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(255, 212, 0, 0.4),
            light_y: 0.1,
            from: hex(0x241f08),
            to: hex(0x0c0a08),
        },
        color: hex(0xfcd34d),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: true,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: true,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "hsr",
        short: "HSR",
        name: "Honkai: Star Rail",
        icon: "/icons/honkaistarrail.webp",
        wallpaper_static: "/icons/wallpaper_honkaistarrail_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(150, 130, 255, 0.45),
            light_y: 0.1,
            from: hex(0x181433),
            to: hex(0x0a0a14),
        },
        color: hex(0x9a8cff),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: true,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "nte",
        short: "NtE",
        name: "Neverness to Everness",
        icon: "/icons/nte.webp",
        wallpaper_static: "/icons/wallpaper_nte_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(255, 93, 158, 0.42),
            light_y: 0.1,
            from: hex(0x2a1020),
            to: hex(0x0d0810),
        },
        color: hex(0xff5d9e),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: true,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "endfield",
        short: "AE",
        name: "Arknights: Endfield",
        icon: "/icons/endfield.webp",
        wallpaper_static: "/icons/wallpaper_endfield_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(255, 196, 0, 0.38),
            light_y: 0.1,
            from: hex(0x26200a),
            to: hex(0x0d0c08),
        },
        color: hex(0xffa726),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: false,
        fps_unlock: false,
    },
    Game {
        id: "genshin",
        short: "GI",
        name: "Genshin Impact",
        icon: "/icons/genshin.webp",
        wallpaper_static: "/icons/wallpaper_genshin_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(120, 180, 255, 0.42),
            light_y: 0.1,
            from: hex(0x101c33),
            to: hex(0x0a0d14),
        },
        color: hex(0x5bc0eb),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: true,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: true,
    },
    Game {
        id: "hi3",
        short: "HI3",
        name: "Honkai Impact 3rd",
        icon: "/icons/honkai3d.webp",
        wallpaper_static: "/icons/wallpaper_hi3_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(192, 132, 252, 0.42),
            light_y: 0.1,
            from: hex(0x1d1233),
            to: hex(0x0b0912),
        },
        color: hex(0xc084fc),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: true,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "pgr",
        short: "PGR",
        name: "Punishing: Gray Raven",
        icon: "/icons/punishing.webp",
        wallpaper_static: "/icons/wallpaper_pgr_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(255, 107, 87, 0.4),
            light_y: 0.1,
            from: hex(0x2a1410),
            to: hex(0x0f0a09),
        },
        color: hex(0xff6b57),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: true,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "gf2",
        short: "GF2",
        name: "Girls' Frontline 2: Exilium",
        icon: "/icons/gfl2.webp",
        wallpaper_static: "/icons/wallpaper_gfl2_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(214, 92, 72, 0.36),
            light_y: 0.1,
            from: hex(0x241312),
            to: hex(0x0c0a0a),
        },
        color: hex(0xa3e635),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "gf1",
        short: "GF",
        name: "Girls' Frontline",
        icon: "/icons/gf1.webp",
        wallpaper_static: "/icons/wallpaper_gf1_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(198, 64, 78, 0.34),
            light_y: 0.1,
            from: hex(0x1f171a),
            to: hex(0x0b0a0b),
        },
        color: hex(0xe11d48),
        install_help_url: Some("https://store.steampowered.com/app/3887700/Girls_Frontline/"),
        managed: false,
        note: Some("games.notes.steamOnly"),
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "re1999",
        short: "R1999",
        name: "Reverse: 1999",
        icon: "/icons/re1999.webp",
        wallpaper_static: "/icons/wallpaper_re1999_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(201, 162, 39, 0.38),
            light_y: 0.1,
            from: hex(0x241f14),
            to: hex(0x0c0a09),
        },
        color: hex(0xc9a227),
        install_help_url: None,
        managed: true,
        note: Some("games.notes.re1999"),
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: false,
        fps_unlock: false,
    },
    Game {
        id: "bd2",
        short: "BD2",
        name: "Brown Dust II",
        icon: "/icons/bd2.webp",
        wallpaper_static: "/icons/wallpaper_bd2_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(133, 121, 201, 0.42),
            light_y: 0.1,
            from: hex(0x1d1930),
            to: hex(0x0b0a12),
        },
        color: hex(0x94a3b8),
        install_help_url: None,
        managed: true,
        note: Some("games.notes.bd2"),
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: false,
        fps_unlock: false,
    },
    Game {
        id: "arknights",
        short: "AK",
        name: "Arknights",
        icon: "/icons/arknights.webp",
        wallpaper_static: "/icons/wallpaper_arknights_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(59, 130, 246, 0.36),
            light_y: 0.1,
            from: hex(0x111827),
            to: hex(0x0a0b0e),
        },
        color: hex(0x3b82f6),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: true,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "bluearchive",
        short: "BA",
        name: "Blue Archive",
        icon: "/icons/bluearchive.webp",
        wallpaper_static: "/icons/wallpaper_bluearchive_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(56, 189, 248, 0.36),
            light_y: 0.1,
            from: hex(0x10243a),
            to: hex(0x080d14),
        },
        color: hex(0x38bdf8),
        install_help_url: Some("https://store.steampowered.com/app/3557620/Blue_Archive/"),
        managed: false,
        note: Some("games.notes.steamOnly"),
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
    Game {
        id: "dna",
        short: "DNA",
        name: "Duet Night Abyss",
        icon: "/icons/dna.webp",
        wallpaper_static: "/icons/wallpaper_dna_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(201, 169, 110, 0.34),
            light_y: 0.1,
            from: hex(0x141a2e),
            to: hex(0x090a12),
        },
        color: hex(0xc9a96e),
        install_help_url: None,
        managed: true,
        note: Some("games.notes.dna"),
        graphics_api_choice: true,
        graphics_api_default: GraphicsApi::Dx12,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: false,
        fps_unlock: false,
    },
    Game {
        id: "taimanin",
        short: "AT",
        name: "Action Taimanin",
        icon: "/icons/taimanin.webp",
        wallpaper_static: "/icons/wallpaper_taimanin_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(124, 58, 237, 0.4),
            light_y: 0.1,
            from: hex(0x1a1233),
            to: hex(0x0a0912),
        },
        color: hex(0x7c3aed),
        install_help_url: Some("https://store.steampowered.com/app/1335200/Action_Taimanin/"),
        managed: false,
        note: Some("games.notes.steamOnly"),
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx11,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
    },
];

// ------------ Lookups ------------
// A game by id, the name and icon a capture or session shows for any id, and the per-game rules other files ask about.

// Returns the table entry for a game.
pub fn game(id: GameId) -> &'static Game {
    &GAMES[id as usize]
}

// Returns the name and icon to show for any game id, naming an unknown id as it is and none as Other.
pub fn game_meta(id: Option<&str>) -> GameMeta {
    let Some(id) = id else {
        return GameMeta { name: t("games.other"), icon: None };
    };
    match id.parse::<GameId>() {
        Ok(known) => GameMeta { name: game(known).name.to_string(), icon: Some(game(known).icon) },
        Err(()) => GameMeta { name: id.to_string(), icon: None },
    }
}

// Tells whether the launcher installs and updates the game itself, rather than leaving it to Steam.
pub fn is_managed(id: GameId) -> bool {
    game(id).managed
}

// Tells whether the game offers a quick repair.
pub fn supports_quick_repair(id: GameId) -> bool {
    game(id).supports_quick_repair
}

impl Game {
    // Returns the game's note with its name filled in, or nothing when it has none.
    pub fn beta_note(&self) -> Option<String> {
        self.note.map(|key| tv(key, &[("game", Arg::Text(self.name.to_string()))]))
    }
}

// ------------ Game Colors ------------
// The default chart color for each game, plus helpers to read a custom color someone picked in settings.

const NO_COLOR: Color = hex(0x888888);

// Reads a custom colour written as #rgb or #rrggbb, ignoring spaces around it.
pub fn parse_game_color(value: &str) -> Option<Color> {
    let digits = value.trim().strip_prefix('#')?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let full = match digits.len() {
        3 => digits.chars().flat_map(|c| [c, c]).collect::<String>(),
        6 => digits.to_string(),
        _ => return None,
    };
    u32::from_str_radix(&full, 16).ok().map(hex)
}

// Tells whether a saved value is a valid custom colour.
pub fn is_game_color(value: Option<&str>) -> bool {
    value.and_then(parse_game_color).is_some()
}

// Returns the colour picked in settings when valid, else the game's own chart colour, else grey.
pub fn game_color(id: &str, custom: Option<&str>) -> Color {
    if let Some(picked) = custom.and_then(parse_game_color) {
        return picked;
    }
    id.parse::<GameId>().map_or(NO_COLOR, |known| game(known).color)
}

// ------------ Tests ------------
// The table's ids, order and assets, its agreement with the backend's game profiles, the wallpaper gradients, the
// lookups and the color rules.

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use crate::backend::library::game_profiles;
    use crate::views::lib::assets;
    use super::*;

    #[test]
    fn every_id_reads_back_from_its_wire_string_in_table_order() {
        for (index, id) in GameId::ALL.into_iter().enumerate() {
            assert_eq!(id as usize, index);
            assert_eq!(id.as_str().parse::<GameId>(), Ok(id));
            assert_eq!(game(id).id, GAMES[index].id);
        }
        let mut wires: Vec<&str> = GAMES.iter().map(|g| g.id).collect();
        wires.sort_unstable();
        wires.dedup();
        assert_eq!(wires.len(), GAMES.len());
        assert_eq!("zelda".parse::<GameId>(), Err(()));
        assert_eq!("".parse::<GameId>(), Err(()));
    }

    #[test]
    fn the_table_agrees_with_the_backend_profiles() {
        let ids: Vec<&str> = GameId::ALL.iter().map(|id| id.as_str()).collect();
        assert_eq!(ids, game_profiles::GAME_IDS);
        for game in &GAMES {
            let profile = game_profiles::profile(game.id);
            let id = game.id;
            assert_eq!(game_profiles::display_name(profile), game.name, "{id} name");
            assert_eq!(game_profiles::is_managed(profile), game.managed, "{id} managed");
            let api = profile.get("graphicsApiArgs").map(|_| {
                profile.get("graphicsApiDefault").and_then(Value::as_str).unwrap_or("dx11")
            });
            assert_eq!(api.is_some(), game.graphics_api_choice, "{id} graphics api choice");
            if let Some(api) = api {
                assert_eq!(api, game.graphics_api_default.as_str(), "{id} graphics api default");
            }
            assert_eq!(
                game_profiles::resource_quality_default(profile).is_some(),
                game.resource_quality_choice,
                "{id} resource quality choice"
            );
            assert_eq!(game_profiles::install_mode(profile) == Some("sophon"), game.voice_pack_choice, "{id} voice packs");
            assert_eq!(profile.get("fpsUnlock") == Some(&Value::Bool(true)), game.fps_unlock, "{id} fps unlock");
        }
    }

    #[test]
    fn icons_and_stills_are_public_webp_files() {
        for game in &GAMES {
            for path in [game.icon, game.wallpaper_static] {
                assert!(path.starts_with("/icons/") && path.ends_with(".webp"), "{path}");
            }
            assert!(game.wallpaper_static.contains("_noneanimated"), "{}", game.id);
            assert!(assets::get(game.icon).is_some(), "{}", game.icon);
        }
    }

    #[test]
    fn the_wallpaper_fallback_is_the_css_gradient() {
        let wuwa = game(GameId::Wuwa).wallpaper_fallback;
        assert_eq!(
            wuwa.glow(),
            Fill::Radial {
                at: (0.8, 0.12),
                size: (1.2, 0.95),
                stops: vec![(0.0, rgba(45, 212, 191, 0.45)), (0.55, rgba(45, 212, 191, 0.0))],
            }
        );
        assert_eq!(
            wuwa.wash(),
            Fill::Linear {
                angle: 160.0,
                stops: vec![(0.0, rgba(0x0c, 0x2a, 0x2b, 1.0)), (0.7, rgba(0x0a, 0x0e, 0x14, 1.0))],
            }
        );
        let zzz = game(GameId::Zzz).wallpaper_fallback;
        assert_eq!(zzz.light_y, 0.1);
        assert_eq!(zzz.light, rgba(255, 212, 0, 0.4));
    }

    #[test]
    fn only_some_games_offer_quick_repair_and_steam_games_are_not_managed() {
        let no_quick: Vec<GameId> = GameId::ALL.into_iter().filter(|id| !supports_quick_repair(*id)).collect();
        assert_eq!(no_quick, [GameId::Endfield, GameId::Re1999, GameId::Bd2, GameId::Dna]);
        let steam: Vec<GameId> = GameId::ALL.into_iter().filter(|id| !is_managed(*id)).collect();
        assert_eq!(steam, [GameId::Gf1, GameId::BlueArchive, GameId::Taimanin]);
        for id in steam {
            assert!(game(id).install_help_url.is_some_and(|url| url.starts_with("https://store.steampowered.com/")));
            assert_eq!(game(id).note, Some("games.notes.steamOnly"));
        }
    }

    #[test]
    fn a_beta_note_names_its_game() {
        let gf1 = game(GameId::Gf1);
        let expected = tv("games.notes.steamOnly", &[("game", Arg::Text("Girls' Frontline".to_string()))]);
        assert_eq!(gf1.beta_note(), Some(expected));
        assert_eq!(game(GameId::Wuwa).beta_note(), None);
        assert!(game(GameId::Dna).beta_note().is_some());
    }

    #[test]
    fn game_meta_names_known_unknown_and_missing_games() {
        assert_eq!(game_meta(None), GameMeta { name: t("games.other"), icon: None });
        assert_eq!(game_meta(Some("hsr")), GameMeta { name: "Honkai: Star Rail".to_string(), icon: Some("/icons/honkaistarrail.webp") });
        assert_eq!(game_meta(Some("osu")), GameMeta { name: "osu".to_string(), icon: None });
    }

    #[test]
    fn graphics_api_and_quality_read_their_wire_strings() {
        for (api, _) in GRAPHICS_APIS {
            assert_eq!(api.as_str().parse::<GraphicsApi>(), Ok(api));
        }
        assert_eq!("vulkan".parse::<GraphicsApi>(), Err(()));
        for quality in ResourceQuality::ALL {
            assert_eq!(quality.as_str().parse::<ResourceQuality>(), Ok(quality));
        }
        assert_eq!("8k".parse::<ResourceQuality>(), Err(()));
    }

    #[test]
    fn a_custom_color_wins_only_when_it_is_a_hex_color() {
        assert_eq!(game_color("wuwa", None), hex(0x2dd4bf));
        assert_eq!(game_color("wuwa", Some("  #FF0080 ")), hex(0xff0080));
        assert_eq!(game_color("wuwa", Some("#abc")), hex(0xaabbcc));
        assert_eq!(game_color("wuwa", Some("red")), hex(0x2dd4bf));
        assert_eq!(game_color("wuwa", Some("#abcd")), hex(0x2dd4bf));
        assert_eq!(game_color("wuwa", Some("#ggg")), hex(0x2dd4bf));
        assert_eq!(game_color("somewhere", None), hex(0x888888));
        assert!(is_game_color(Some(" #123456")));
        assert!(!is_game_color(Some("#12345")));
        assert!(!is_game_color(Some("#+12")));
        assert!(!is_game_color(None));
    }
}
