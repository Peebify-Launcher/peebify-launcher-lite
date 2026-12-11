// ------------ Data ------------
// The two tables the views read: every game the launcher knows about with its regions, and every setting on
// the Settings page with its default value.

use std::str::FromStr;

use peebify_ui::Color;
use peebify_ui::look::Fill;

use crate::views::text::{t, tv, Arg};

use self::SettingText::{Key, Name};

// ------------ Game Table ------------
// Every game the launcher knows about, the types that describe one, each game's chart color, and the other regions
// a game's sidebar place can switch to, each its own entry that wears its base game's art.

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
    PetitPlanet,
    Pgr,
    Gf2,
    Gf1,
    Re1999,
    Bd2,
    Arknights,
    BlueArchive,
    Dna,
    Taimanin,
    SilverPalace,
    GenshinCn,
    HsrCn,
    ZzzCn,
    Hi3Cn,
    Hi3Sea,
    Hi3Jp,
    Hi3Kr,
    Hi3Tw,
    PetitPlanetCn,
    WuwaCn,
    PgrCn,
    NteCn,
    EndfieldCn,
    ArknightsCn,
    ArknightsJp,
    ArknightsKr,
    Re1999Jp,
    Re1999Kr,
    Gf2Cn,
    Gf2Haoplay,
}

impl GameId {
    pub const BASE: [GameId; 18] = [
        GameId::Wuwa,
        GameId::Zzz,
        GameId::Hsr,
        GameId::Nte,
        GameId::Endfield,
        GameId::Genshin,
        GameId::Hi3,
        GameId::PetitPlanet,
        GameId::Pgr,
        GameId::Gf2,
        GameId::Gf1,
        GameId::Re1999,
        GameId::Bd2,
        GameId::Arknights,
        GameId::BlueArchive,
        GameId::Dna,
        GameId::Taimanin,
        GameId::SilverPalace,
    ];

    pub const ALL: [GameId; 38] = [
        GameId::Wuwa,
        GameId::Zzz,
        GameId::Hsr,
        GameId::Nte,
        GameId::Endfield,
        GameId::Genshin,
        GameId::Hi3,
        GameId::PetitPlanet,
        GameId::Pgr,
        GameId::Gf2,
        GameId::Gf1,
        GameId::Re1999,
        GameId::Bd2,
        GameId::Arknights,
        GameId::BlueArchive,
        GameId::Dna,
        GameId::Taimanin,
        GameId::SilverPalace,
        GameId::GenshinCn,
        GameId::HsrCn,
        GameId::ZzzCn,
        GameId::Hi3Cn,
        GameId::Hi3Sea,
        GameId::Hi3Jp,
        GameId::Hi3Kr,
        GameId::Hi3Tw,
        GameId::PetitPlanetCn,
        GameId::WuwaCn,
        GameId::PgrCn,
        GameId::NteCn,
        GameId::EndfieldCn,
        GameId::ArknightsCn,
        GameId::ArknightsJp,
        GameId::ArknightsKr,
        GameId::Re1999Jp,
        GameId::Re1999Kr,
        GameId::Gf2Cn,
        GameId::Gf2Haoplay,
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
    pub unity: bool,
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
// Every main game, in the order of GameId: its name, icon, wallpaper fallback, chart color, and which extras it
// supports (graphics API choice, voice packs, quality, FPS unlock and so on).

const MAIN: [Game; 18] = [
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
        fps_unlock: true,
        unity: false,    },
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
        unity: true,    },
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
        fps_unlock: true,
        unity: true,    },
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
        unity: false,    },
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
        unity: true,    },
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
        unity: true,    },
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
        unity: true,    },
    Game {
        id: "petitplanet",
        short: "PP",
        name: "Petit Planet",
        icon: "/icons/petitplanet.webp",
        wallpaper_static: "/icons/wallpaper_petitplanet_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(134, 239, 172, 0.4),
            light_y: 0.1,
            from: hex(0x13291c),
            to: hex(0x0a0f0c),
        },
        color: hex(0x86efac),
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
        unity: true,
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
        unity: true,    },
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
        unity: true,    },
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
        unity: false,    },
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
        unity: true,    },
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
        unity: true,    },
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
        unity: true,    },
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
        unity: false,    },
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
        unity: false,    },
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
        unity: false,    },
    Game {
        id: "silverpalace",
        short: "SP",
        name: "Silver Palace",
        icon: "/icons/silverpalace.webp",
        wallpaper_static: "/icons/wallpaper_silverpalace_noneanimated.webp",
        wallpaper_fallback: Fallback {
            light: rgba(253, 164, 175, 0.38),
            light_y: 0.1,
            from: hex(0x1a1838),
            to: hex(0x0b0a14),
        },
        color: hex(0xfda4af),
        install_help_url: None,
        managed: true,
        note: None,
        graphics_api_choice: false,
        graphics_api_default: GraphicsApi::Dx12,
        resource_quality_choice: false,
        voice_pack_choice: false,
        content_pack_choice: false,
        supports_quick_repair: true,
        fps_unlock: false,
        unity: false,
    },
];

// ------------ Regions ------------
// The other regions a game can switch to, after the main games in the order of GameId. Each entry copies its base
// game and takes its own wire id, name, a short tag the sidebar shows on its icon, and the servers it downloads from.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub id: GameId,
    pub base: GameId,
    pub wire: &'static str,
    pub name: &'static str,
    pub tag: &'static str,
    pub label: &'static str,
    pub servers: &'static [(&'static str, &'static str)],
    pub downloads_as: GameId,
}

// Builds a regional entry from its ids, name, sidebar tag and the key of its region's name.
const fn region_of(id: GameId, base: GameId, wire: &'static str, name: &'static str, tag: &'static str) -> Region {
    let label = match tag.as_bytes() {
        b"CN" => "games.regions.cn",
        b"SEA" => "games.regions.sea",
        b"JP" => "games.regions.jp",
        b"KR" => "games.regions.kr",
        b"Haoplay" => "games.regions.haoplay",
        _ => "games.regions.tw",
    };
    Region { id, base, wire, name, tag, label, servers: &[], downloads_as: base }
}

// Gives a regional entry another game's downloader, whose repair choices it then offers.
const fn downloaded_as(region: Region, game: GameId) -> Region {
    Region { downloads_as: game, ..region }
}

// Gives a regional entry the servers it can download from, each with the key of its name, the default first.
const fn served(region: Region, servers: &'static [(&'static str, &'static str)]) -> Region {
    Region { servers, ..region }
}

const HAOPLAY_SERVERS: [(&str, &str); 3] = [
    ("asia", "maintenance.serverRegion.asia"),
    ("jp", "maintenance.serverRegion.jp"),
    ("kr", "maintenance.serverRegion.kr"),
];

pub static REGIONS: [Region; 20] = REGION_LIST;

const REGION_LIST: [Region; 20] = [
    region_of(GameId::GenshinCn, GameId::Genshin, "genshin-cn", "Genshin Impact CN", "CN"),
    region_of(GameId::HsrCn, GameId::Hsr, "hsr-cn", "Honkai: Star Rail CN", "CN"),
    region_of(GameId::ZzzCn, GameId::Zzz, "zzz-cn", "Zenless Zone Zero CN", "CN"),
    region_of(GameId::Hi3Cn, GameId::Hi3, "hi3-cn", "Honkai Impact 3rd CN", "CN"),
    region_of(GameId::Hi3Sea, GameId::Hi3, "hi3-sea", "Honkai Impact 3rd SEA", "SEA"),
    region_of(GameId::Hi3Jp, GameId::Hi3, "hi3-jp", "Honkai Impact 3rd JP", "JP"),
    region_of(GameId::Hi3Kr, GameId::Hi3, "hi3-kr", "Honkai Impact 3rd KR", "KR"),
    region_of(GameId::Hi3Tw, GameId::Hi3, "hi3-tw", "Honkai Impact 3rd TW", "TW"),
    region_of(GameId::PetitPlanetCn, GameId::PetitPlanet, "petitplanet-cn", "Petit Planet CN", "CN"),
    region_of(GameId::WuwaCn, GameId::Wuwa, "wuwa-cn", "Wuthering Waves CN", "CN"),
    region_of(GameId::PgrCn, GameId::Pgr, "pgr-cn", "Punishing: Gray Raven CN", "CN"),
    region_of(GameId::NteCn, GameId::Nte, "nte-cn", "Neverness to Everness CN", "CN"),
    region_of(GameId::EndfieldCn, GameId::Endfield, "endfield-cn", "Arknights: Endfield CN", "CN"),
    downloaded_as(
        region_of(GameId::ArknightsCn, GameId::Arknights, "arknights-cn", "Arknights CN", "CN"),
        GameId::Endfield,
    ),
    region_of(GameId::ArknightsJp, GameId::Arknights, "arknights-jp", "Arknights JP", "JP"),
    region_of(GameId::ArknightsKr, GameId::Arknights, "arknights-kr", "Arknights KR", "KR"),
    region_of(GameId::Re1999Jp, GameId::Re1999, "re1999-jp", "Reverse: 1999 JP", "JP"),
    region_of(GameId::Re1999Kr, GameId::Re1999, "re1999-kr", "Reverse: 1999 KR", "KR"),
    region_of(GameId::Gf2Cn, GameId::Gf2, "gf2-cn", "Girls' Frontline 2: Exilium CN", "CN"),
    served(
        region_of(GameId::Gf2Haoplay, GameId::Gf2, "gf2-haoplay", "Girls' Frontline 2: Exilium Haoplay", "Haoplay"),
        &HAOPLAY_SERVERS,
    ),
];

// Builds the whole table: the main games, then each regional entry as its base game with its own id and name.
const fn with_regions() -> [Game; 38] {
    let mut all = [MAIN[0]; 38];
    let mut at = 0;
    while at < MAIN.len() {
        all[at] = MAIN[at];
        at += 1;
    }
    let mut next = 0;
    while next < REGION_LIST.len() {
        let region = REGION_LIST[next];
        let supports_quick_repair = MAIN[region.downloads_as as usize].supports_quick_repair;
        let base = MAIN[region.base as usize];
        all[MAIN.len() + next] = Game { id: region.wire, name: region.name, supports_quick_repair, ..base };
        next += 1;
    }
    all
}

pub static GAMES: [Game; 38] = with_regions();

// Returns the regional entry an id names, or nothing for a main game.
pub fn region(id: GameId) -> Option<&'static Region> {
    REGIONS.iter().find(|region| region.id == id)
}

// Lists the other regions a main game can switch to.
pub fn regions_of(base: GameId) -> impl Iterator<Item = &'static Region> {
    REGIONS.iter().filter(move |region| region.base == base)
}

// Returns the game whose art and loader an entry shares: its base game for a regional entry, else itself.
pub fn base_of(id: GameId) -> GameId {
    region(id).map_or(id, |region| region.base)
}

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

// ------------ Settings Table ------------
// A table of every toggle, dropdown and slider on the Settings page, grouped into sections and tabs, and the
// default value of each setting as plain strings, so stores can use them without the whole table.

// ------------ The Table ------------
// A table of every toggle, dropdown and slider on the Settings page, grouped into sections and tabs. The settings
// rows are drawn from it; the default values are in Settings Defaults below.

// ------------ Setting Types ------------
// What a row is: its text, its icon (a Lucide name), where it sits and which control it shows.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsCategory {
    General,
    Appearance,
    Games,
    Shaders,
    Mods,
    Overlay,
    Launcher,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingText {
    Key(&'static str),
    Name(&'static str),
}

impl SettingText {
    // Returns the text to show, translating a key or giving a fixed name as it is.
    pub fn text(&self) -> String {
        match self {
            Key(key) => t(key),
            Name(name) => name.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingOption {
    pub value: &'static str,
    pub label: SettingText,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choices {
    List(&'static [SettingOption]),
    Languages { system: SettingOption },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Segmented { width: Option<f32>, options: &'static [SettingOption] },
    Toggle { invert: bool },
    Select { options: Choices, unit: Option<&'static str> },
    Number { min: u32, max: u32, unit: &'static str },
    Action { button: SettingText },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct When {
    pub setting: &'static str,
    pub is: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Setting {
    pub id: &'static str,
    pub icon: &'static str,
    pub title: SettingText,
    pub description: &'static str,
    pub group: Option<&'static str>,
    pub parent: Option<&'static str>,
    pub indent: bool,
    pub folds: bool,
    pub disable_when: Option<When>,
    pub kind: Kind,
}

impl Setting {
    // Tells whether the row is greyed out because the setting it depends on holds the blocking value.
    pub fn disabled<'a>(&self, value_of: impl Fn(&str) -> Option<&'a str>) -> bool {
        self.disable_when.is_some_and(|when| value_of(when.setting) == Some(when.is))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tab {
    pub label: &'static str,
    pub icon: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingsSection {
    pub category: SettingsCategory,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub tab: Option<Tab>,
    pub settings: &'static [Setting],
}

pub const UPDATES_GROUP: &str = "settings.groups.launcherUpdates";
const PRIVACY_GROUP: &str = "settings.groups.privacy";
const STARTUP_GROUP: &str = "settings.groups.languageAndStartup";
const WINDOW_GROUP: &str = "settings.groups.windowBehavior";
const NOTICES_GROUP: &str = "settings.groups.notificationsAndDiscord";
const DOWNLOADS_GROUP: &str = "settings.groups.gameDownloads";
const HOME_GROUP: &str = "settings.groups.homeScreen";
const SIDEBAR_GROUP: &str = "settings.groups.sidebar";
const DISPLAY_GROUP: &str = "settings.groups.display";
const SHOTS_GROUP: &str = "common.screenshots";
const RECORDING_GROUP: &str = "settings.groups.recording";

const ROW: Setting = Setting {
    id: "",
    icon: "",
    title: Name(""),
    description: "",
    group: None,
    parent: None,
    indent: false,
    folds: false,
    disable_when: None,
    kind: Kind::Toggle { invert: false },
};

const TOGGLE: Kind = Kind::Toggle { invert: false };
const SHOWN_TOGGLE: Kind = Kind::Toggle { invert: true };

// Builds a choice from its saved value and its label.
const fn option(value: &'static str, label: SettingText) -> SettingOption {
    SettingOption { value, label }
}

// Returns a segmented control of the given choices at its natural width.
const fn segmented(options: &'static [SettingOption]) -> Kind {
    Kind::Segmented { width: None, options }
}

// Returns an action row whose button shows the translated label.
const fn action(button: &'static str) -> Kind {
    Kind::Action { button: Key(button) }
}

const TRI_STATE: [SettingOption; 3] = [
    option("minimize", Key("common.minimize")),
    option("tray", Key("settings.options.toTray")),
    option("close", Key("common.close")),
];

// ------------ General ------------
// Language and startup, window behaviour, notifications, and game downloads.

const GENERAL: [Setting; 14] = [
    Setting {
        id: "language",
        icon: "languages",
        group: Some(STARTUP_GROUP),
        title: Key("language.title"),
        description: "language.description",
        kind: Kind::Select {
            options: Choices::Languages { system: option("system", Key("language.systemDefault")) },
            unit: None,
        },
        ..ROW
    },
    Setting {
        id: "startOnBoot",
        icon: "power",
        group: Some(STARTUP_GROUP),
        title: Key("settings.items.startOnBoot.title"),
        description: "settings.items.startOnBoot.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "startOnBootAction",
        icon: "app-window",
        parent: Some("startOnBoot"),
        indent: true,
        folds: true,
        group: Some(STARTUP_GROUP),
        title: Key("settings.items.startOnBootAction.title"),
        description: "settings.items.startOnBootAction.description",
        kind: segmented(&[
            option("open", Key("settings.items.startOnBootAction.options.open")),
            option("minimized", Key("settings.items.startOnBootAction.options.minimized")),
            option("tray", Key("settings.options.toTray")),
        ]),
        ..ROW
    },
    Setting {
        id: "rememberWindowState",
        icon: "frame",
        group: Some(STARTUP_GROUP),
        title: Key("settings.items.rememberWindowState.title"),
        description: "settings.items.rememberWindowState.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "launchAction",
        icon: "gamepad-2",
        group: Some(WINDOW_GROUP),
        title: Key("settings.items.launchAction.title"),
        description: "settings.items.launchAction.description",
        kind: segmented(&TRI_STATE),
        ..ROW
    },
    Setting {
        id: "closeAction",
        icon: "x",
        group: Some(WINDOW_GROUP),
        title: Key("settings.items.closeAction.title"),
        description: "settings.items.closeAction.description",
        kind: segmented(&TRI_STATE),
        ..ROW
    },
    Setting {
        id: "minimizeAction",
        icon: "minus",
        group: Some(WINDOW_GROUP),
        title: Key("settings.items.minimizeAction.title"),
        description: "settings.items.minimizeAction.description",
        kind: segmented(&TRI_STATE),
        ..ROW
    },
    Setting {
        id: "reopenAfterGameClose",
        icon: "undo-2",
        group: Some(WINDOW_GROUP),
        title: Key("settings.items.reopenAfterGameClose.title"),
        description: "settings.items.reopenAfterGameClose.description",
        disable_when: Some(When { setting: "launchAction", is: "close" }),
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "osNotifications",
        icon: "bell",
        group: Some(NOTICES_GROUP),
        title: Key("settings.items.osNotifications.title"),
        description: "settings.items.osNotifications.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "discordPresence",
        icon: "message-circle",
        group: Some(NOTICES_GROUP),
        title: Key("settings.items.discordPresence.title"),
        description: "settings.items.discordPresence.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "discordAccount",
        icon: "user-round",
        parent: Some("discordPresence"),
        indent: true,
        group: Some(NOTICES_GROUP),
        title: Key("settings.items.discordAccount.title"),
        description: "settings.items.discordAccount.description",
        kind: Kind::Select {
            options: Choices::List(&[option("", Key("settings.items.discordAccount.options.firstAvailable"))]),
            unit: None,
        },
        ..ROW
    },
    Setting {
        id: "downloadSpeedLimit",
        icon: "gauge",
        group: Some(DOWNLOADS_GROUP),
        title: Key("settings.items.downloadSpeedLimit.title"),
        description: "settings.items.downloadSpeedLimit.description",
        kind: Kind::Select {
            options: Choices::List(&[
                option("0", Key("settings.items.downloadSpeedLimit.unlimited")),
                option("5", Name("5 MB/s")),
                option("10", Name("10 MB/s")),
                option("25", Name("25 MB/s")),
                option("50", Name("50 MB/s")),
                option("100", Name("100 MB/s")),
                option("250", Name("250 MB/s")),
                option("500", Name("500 MB/s")),
            ]),
            unit: Some("MB/s"),
        },
        ..ROW
    },
    Setting {
        id: "downloadWhileGaming",
        icon: "gamepad-2",
        group: Some(DOWNLOADS_GROUP),
        title: Key("settings.items.downloadWhileGaming.title"),
        description: "settings.items.downloadWhileGaming.description",
        kind: Kind::Segmented {
            width: Some(300.0),
            options: &[
                option("off", Key("settings.items.downloadWhileGaming.options.off")),
                option("slow", Key("settings.items.downloadWhileGaming.options.slow")),
                option("pause", Key("settings.items.downloadWhileGaming.options.pause")),
            ],
        },
        ..ROW
    },
    Setting {
        id: "downloadConnections",
        icon: "network",
        group: Some(DOWNLOADS_GROUP),
        title: Key("settings.items.downloadConnections.title"),
        description: "settings.items.downloadConnections.description",
        kind: Kind::Segmented {
            width: Some(300.0),
            options: &[
                option("0", Key("settings.items.downloadConnections.auto")),
                option("4", Name("4")),
                option("8", Name("8")),
                option("16", Name("16")),
                option("32", Name("32")),
            ],
        },
        ..ROW
    },
];

// ------------ Appearance ------------
// The home screen and sidebar switches (shown when on), and the display choices.

const APPEARANCE: [Setting; 12] = [
    Setting {
        id: "hideNewsPanel",
        icon: "newspaper",
        group: Some(HOME_GROUP),
        title: Key("settings.items.hideNewsPanel.title"),
        description: "settings.items.hideNewsPanel.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSocials",
        icon: "share-2",
        group: Some(HOME_GROUP),
        title: Key("settings.items.hideSocials.title"),
        description: "settings.items.hideSocials.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hidePlaytime",
        icon: "timer",
        group: Some(HOME_GROUP),
        title: Key("settings.items.hidePlaytime.title"),
        description: "settings.items.hidePlaytime.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideBottomRightButtons",
        icon: "mouse-pointer-click",
        group: Some(HOME_GROUP),
        title: Key("settings.items.hideBottomRightButtons.title"),
        description: "settings.items.hideBottomRightButtons.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarPlaytime",
        icon: "line-chart",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarPlaytime.title"),
        description: "settings.items.hideSidebarPlaytime.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarGallery",
        icon: "images",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarGallery.title"),
        description: "settings.items.hideSidebarGallery.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarDownloads",
        icon: "download",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarDownloads.title"),
        description: "settings.items.hideSidebarDownloads.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarMods",
        icon: "puzzle",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarMods.title"),
        description: "settings.items.hideSidebarMods.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "hideSidebarVersion",
        icon: "tag",
        group: Some(SIDEBAR_GROUP),
        title: Key("settings.items.hideSidebarVersion.title"),
        description: "settings.items.hideSidebarVersion.description",
        kind: SHOWN_TOGGLE,
        ..ROW
    },
    Setting {
        id: "uiScale",
        icon: "zoom-in",
        group: Some(DISPLAY_GROUP),
        title: Key("settings.items.uiScale.title"),
        description: "settings.items.uiScale.description",
        kind: Kind::Select {
            options: Choices::List(&[
                option("80", Name("80%")),
                option("90", Name("90%")),
                option("100", Key("settings.items.uiScale.options.default")),
                option("110", Name("110%")),
                option("125", Name("125%")),
                option("150", Name("150%")),
                option("175", Name("175%")),
                option("200", Name("200%")),
            ]),
            unit: None,
        },
        ..ROW
    },
    Setting {
        id: "animatedWallpaper",
        icon: "film",
        group: Some(DISPLAY_GROUP),
        title: Key("settings.items.animatedWallpaper.title"),
        description: "settings.items.animatedWallpaper.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "timeFormat",
        icon: "clock",
        group: Some(DISPLAY_GROUP),
        title: Key("settings.items.timeFormat.title"),
        description: "settings.items.timeFormat.description",
        kind: segmented(&[
            option("system", Key("settings.items.timeFormat.options.system")),
            option("12", Key("settings.items.timeFormat.options.h12")),
            option("24", Key("settings.items.timeFormat.options.h24")),
        ]),
        ..ROW
    },
];

// ------------ Mods ------------
// The GameBanana switch the Mods page shows.

const MODS: [Setting; 1] = [Setting {
    id: "showNsfwMods",
    icon: "eye-off",
    group: Some("settings.groups.gameBanana"),
    title: Key("settings.items.showNsfwMods.title"),
    description: "settings.items.showNsfwMods.description",
    kind: TOGGLE,
    ..ROW
}];

// ------------ Overlay ------------
// The overlay switch, then its screenshot and recording choices, each greyed while the overlay is off.

const OVERLAY: [Setting; 9] = [
    Setting {
        id: "overlayEnabled",
        icon: "monitor",
        group: Some("common.overlay"),
        title: Key("settings.items.overlayEnabled.title"),
        description: "settings.items.overlayEnabled.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "overlayShotFormat",
        icon: "file-image",
        parent: Some("overlayEnabled"),
        group: Some(SHOTS_GROUP),
        title: Key("settings.items.overlayShotFormat.title"),
        description: "settings.items.overlayShotFormat.description",
        kind: segmented(&[option("png", Name("PNG")), option("jpeg", Name("JPEG"))]),
        ..ROW
    },
    Setting {
        id: "overlayShotQuality",
        icon: "sliders-horizontal",
        parent: Some("overlayEnabled"),
        indent: true,
        group: Some(SHOTS_GROUP),
        title: Key("settings.items.overlayShotQuality.title"),
        description: "settings.items.overlayShotQuality.description",
        kind: Kind::Number { min: 40, max: 100, unit: "%" },
        ..ROW
    },
    Setting {
        id: "overlayShotToast",
        icon: "message-square",
        parent: Some("overlayEnabled"),
        group: Some(SHOTS_GROUP),
        title: Key("settings.items.overlayShotToast.title"),
        description: "settings.items.overlayShotToast.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "overlayRecRes",
        icon: "ratio",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayRecRes.title"),
        description: "settings.items.overlayRecRes.description",
        kind: segmented(&[
            option("native", Key("settings.items.overlayRecRes.options.native")),
            option("1440", Name("1440p")),
            option("1080", Name("1080p")),
            option("720", Name("720p")),
        ]),
        ..ROW
    },
    Setting {
        id: "overlayRecFps",
        icon: "fast-forward",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayRecFps.title"),
        description: "settings.items.overlayRecFps.description",
        kind: segmented(&[option("30", Name("30")), option("60", Name("60")), option("120", Name("120"))]),
        ..ROW
    },
    Setting {
        id: "overlayRecCodec",
        icon: "file-video",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayRecCodec.title"),
        description: "settings.items.overlayRecCodec.description",
        kind: segmented(&[
            option("h264", Name("H.264")),
            option("hevc", Name("HEVC (H.265)")),
            option("av1", Name("AV1")),
        ]),
        ..ROW
    },
    Setting {
        id: "overlayRecQuality",
        icon: "sparkles",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayRecQuality.title"),
        description: "settings.items.overlayRecQuality.description",
        kind: segmented(&[
            option("efficient", Key("settings.items.overlayRecQuality.options.efficient")),
            option("balanced", Key("settings.items.overlayRecQuality.options.balanced")),
            option("high", Key("settings.items.overlayRecQuality.options.high")),
        ]),
        ..ROW
    },
    Setting {
        id: "overlayKeepClips",
        icon: "history",
        parent: Some("overlayEnabled"),
        group: Some(RECORDING_GROUP),
        title: Key("settings.items.overlayKeepClips.title"),
        description: "settings.items.overlayKeepClips.description",
        kind: segmented(&[
            option("forever", Key("settings.items.overlayKeepClips.options.forever")),
            option("month", Key("settings.items.overlayKeepClips.options.month")),
            option("size", Key("settings.items.overlayKeepClips.options.size")),
        ]),
        ..ROW
    },
];

// ------------ Launcher ------------
// Launcher updates, privacy, troubleshooting and the danger zone.

const LAUNCHER: [Setting; 8] = [
    Setting {
        id: "checkForUpdates",
        icon: "refresh-cw",
        group: Some(UPDATES_GROUP),
        title: Key("settings.items.checkForUpdates.title"),
        description: "settings.items.checkForUpdates.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "updateBehavior",
        icon: "arrow-down-to-line",
        group: Some(UPDATES_GROUP),
        title: Key("settings.items.updateBehavior.title"),
        description: "settings.items.updateBehavior.description",
        kind: segmented(&[
            option("notify", Key("settings.items.updateBehavior.options.notify")),
            option("auto", Key("settings.items.updateBehavior.options.auto")),
        ]),
        ..ROW
    },
    Setting {
        id: "allowRollback",
        icon: "history",
        group: Some(UPDATES_GROUP),
        title: Key("settings.items.allowRollback.title"),
        description: "settings.items.allowRollback.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "peebifyContent",
        icon: "newspaper",
        group: Some(PRIVACY_GROUP),
        title: Key("settings.items.peebifyContent.title"),
        description: "settings.items.peebifyContent.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "usageCheckIn",
        icon: "line-chart",
        group: Some(PRIVACY_GROUP),
        title: Key("settings.items.usageCheckIn.title"),
        description: "settings.items.usageCheckIn.description",
        kind: TOGGLE,
        ..ROW
    },
    Setting {
        id: "openLogs",
        icon: "scroll-text",
        group: Some("settings.groups.troubleshooting"),
        title: Key("settings.items.openLogs.title"),
        description: "settings.items.openLogs.description",
        kind: action("settings.items.openLogs.button"),
        ..ROW
    },
    Setting {
        id: "saveDiagnostics",
        icon: "archive",
        group: Some("settings.groups.troubleshooting"),
        title: Key("settings.items.saveDiagnostics.title"),
        description: "settings.items.saveDiagnostics.description",
        kind: action("settings.items.saveDiagnostics.button"),
        ..ROW
    },
    Setting {
        id: "clearData",
        icon: "trash-2",
        group: Some("settings.groups.dangerZone"),
        title: Key("settings.items.clearData.title"),
        description: "settings.items.clearData.description",
        kind: Kind::Action { button: Key("settings.items.clearData.button") },
        ..ROW
    },
];

// ------------ Sections ------------
// The sections in SettingsCategory order; every one but Mods (a page of its own) is a tab of Settings.

pub static SETTINGS_SECTIONS: [SettingsSection; 7] = [
    SettingsSection {
        category: SettingsCategory::General,
        title: "settings.sections.general.title",
        subtitle: "settings.sections.general.subtitle",
        tab: Some(Tab { label: "settings.sections.general.title", icon: "sliders-horizontal" }),
        settings: &GENERAL,
    },
    SettingsSection {
        category: SettingsCategory::Appearance,
        title: "settings.sections.appearance.title",
        subtitle: "settings.sections.appearance.subtitle",
        tab: Some(Tab { label: "settings.sections.appearance.title", icon: "palette" }),
        settings: &APPEARANCE,
    },
    SettingsSection {
        category: SettingsCategory::Games,
        title: "settings.sections.games.title",
        subtitle: "settings.sections.games.subtitle",
        tab: Some(Tab { label: "settings.sections.games.title", icon: "gamepad-2" }),
        settings: &[],
    },
    SettingsSection {
        category: SettingsCategory::Shaders,
        title: "common.shaders",
        subtitle: "settings.sections.shaders.subtitle",
        tab: Some(Tab { label: "common.shaders", icon: "zap" }),
        settings: &[],
    },
    SettingsSection {
        category: SettingsCategory::Mods,
        title: "common.mods",
        subtitle: "settings.sections.mods.subtitle",
        tab: None,
        settings: &MODS,
    },
    SettingsSection {
        category: SettingsCategory::Overlay,
        title: "common.overlay",
        subtitle: "settings.sections.overlay.subtitle",
        tab: Some(Tab { label: "common.overlay", icon: "monitor-play" }),
        settings: &OVERLAY,
    },
    SettingsSection {
        category: SettingsCategory::Launcher,
        title: "settings.sections.launcher.title",
        subtitle: "settings.sections.launcher.subtitle",
        tab: Some(Tab { label: "settings.sections.launcher.title", icon: "info" }),
        settings: &LAUNCHER,
    },
];

// Returns the settings section of a category.
pub fn section(category: SettingsCategory) -> &'static SettingsSection {
    &SETTINGS_SECTIONS[category as usize]
}

// Walks every setting row of every section, in page order.
pub fn all_settings() -> impl Iterator<Item = &'static Setting> {
    SETTINGS_SECTIONS.iter().flat_map(|section| section.settings.iter())
}

// Returns the rows of the Mods section.
pub fn mods_settings() -> &'static [Setting] {
    section(SettingsCategory::Mods).settings
}

// Finds the setting row with the given id, or nothing when there is none.
pub fn setting(id: &str) -> Option<&'static Setting> {
    all_settings().find(|setting| setting.id == id)
}

// ------------ Links ------------
// The pages the settings and About credits open.

pub const PEEBIFY_DISCORD_URL: &str = "https://discord.gg/RFmCB499xy";
pub const PEEBIFY_SITE_URL: &str = "https://peebify.net";
pub const XXMI_URL: &str = "https://github.com/SpectrumQT/XXMI-Launcher";
pub const SCSKILLER_URL: &str = "https://github.com/BlueHeisenberg/SCSKiller";

// ------------ Settings Defaults ------------
// The default value of each launcher setting as plain strings, so stores can use them without the whole settings
// table.

pub static SETTINGS_DEFAULTS: [(&str, &str); 51] = [
    ("startOnBoot", "false"),
    ("startOnBootAction", "open"),
    ("launchAction", "minimize"),
    ("reopenAfterGameClose", "true"),
    ("closeAction", "close"),
    ("minimizeAction", "minimize"),
    ("rememberWindowState", "true"),
    ("osNotifications", "true"),
    ("discordPresence", "true"),
    ("discordAccount", ""),
    ("peebifyContent", "true"),
    ("usageCheckIn", "true"),
    ("checkForUpdates", "true"),
    ("updateBehavior", "auto"),
    ("allowRollback", "true"),
    ("hideNewsPanel", "false"),
    ("hideSocials", "false"),
    ("hidePlaytime", "false"),
    ("hideBottomRightButtons", "false"),
    ("hideSidebarPlaytime", "false"),
    ("hideSidebarGallery", "false"),
    ("hideSidebarDownloads", "false"),
    ("hideSidebarMods", "false"),
    ("hideSidebarVersion", "false"),
    ("uiScale", "100"),
    ("animatedWallpaper", "true"),
    ("timeFormat", "system"),
    ("language", "system"),
    ("showNsfwMods", "false"),
    ("overlayEnabled", "false"),
    ("overlayShotToast", "true"),
    ("overlayShotFormat", "png"),
    ("overlayShotQuality", "90"),
    ("overlayRecRes", "native"),
    ("overlayRecFps", "60"),
    ("overlayRecCodec", "h264"),
    ("overlayRecQuality", "balanced"),
    ("overlayKeepClips", "forever"),
    ("downloadSpeedLimit", "0"),
    ("downloadWhileGaming", "off"),
    ("downloadConnections", "0"),
    ("shaderPrecompile", "true"),
    ("shaderBeforeLaunch", "always"),
    ("shaderBackground", "idle"),
    ("shaderShareDownload", "true"),
    ("shaderShareUpload", "true"),
    ("shaderThreads", "0"),
    ("shaderBackgroundThreads", "0"),
    ("shaderCompileMemory", "0"),
    ("shaderRecordLimit", "1024"),
    ("shaderRayTracing", "true"),
];

// Returns the default value of a setting, or nothing for a key that is not in the list.
pub fn default_value(key: &str) -> Option<&'static str> {
    SETTINGS_DEFAULTS.iter().find(|(name, _)| *name == key).map(|(_, value)| *value)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use serde_json::{json, Value};

    use crate::backend::library::game_profiles;
    use crate::views::assets;

    use super::{all_settings, Choices, Kind, Setting, *};

    // ------------ Games Tests ------------
    // The table's ids, order and assets, its agreement with the backend's game profiles, the wallpaper gradients, the
    // lookups and the color rules.

    #[test]
    fn every_id_reads_back_from_its_wire_string_in_table_order() {
        for (index, id) in GameId::ALL.into_iter().enumerate() {
            assert_eq!(id as usize, index);
            assert_eq!(id.as_str().parse::<GameId>(), Ok(id));
            assert_eq!(game(id).id, GAMES[index].id);
        }
        for (index, id) in GameId::BASE.into_iter().enumerate() {
            assert_eq!(GameId::ALL[index], id);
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
            let unlocks = profile.get("fpsUnlock") == Some(&Value::Bool(true)) || profile.get("fpsSetting").is_some();
            assert_eq!(unlocks, game.fps_unlock, "{id} fps unlock");
            assert_eq!(game_profiles::is_unity(profile), game.unity, "{id} unity");
        }
        for entry in &REGIONS {
            let servers: Vec<&str> = entry.servers.iter().map(|(server, _)| *server).collect();
            let profile = game_profiles::profile(entry.wire);
            assert_eq!(servers, game_profiles::server_regions(profile), "{} servers", entry.wire);
        }
    }

    #[test]
    fn a_regional_entry_follows_the_main_games_and_wears_its_base_games_art() {
        for (index, entry) in REGIONS.iter().enumerate() {
            assert_eq!(entry.id as usize, GameId::BASE.len() + index);
            let (shown, base) = (game(entry.id), game(entry.base));
            assert_eq!((shown.id, shown.name), (entry.wire, entry.name));
            assert_eq!((shown.icon, shown.wallpaper_static), (base.icon, base.wallpaper_static));
            assert_eq!(shown.color, base.color);
            assert!(region(entry.base).is_none() && base_of(entry.id) == entry.base);
            assert!(entry.name.ends_with(entry.tag), "{}", entry.wire);
        }
        assert_eq!(regions_of(GameId::Hi3).count(), 5);
        assert_eq!(regions_of(GameId::Arknights).count(), 3);
        assert_eq!(regions_of(GameId::Bd2).count(), 0);
        assert_eq!(base_of(GameId::Nte), GameId::Nte);
        assert!(!game(GameId::ArknightsCn).supports_quick_repair, "it downloads the way Endfield does");
        let servers: Vec<&str> = region(GameId::Gf2Haoplay).unwrap().servers.iter().map(|(id, _)| *id).collect();
        assert_eq!(servers, ["asia", "jp", "kr"]);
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
        let no_quick: Vec<GameId> = GameId::BASE.into_iter().filter(|id| !supports_quick_repair(*id)).collect();
        assert_eq!(no_quick, [GameId::Endfield, GameId::Re1999, GameId::Bd2, GameId::Dna]);
        let steam: Vec<GameId> = GameId::BASE.into_iter().filter(|id| !is_managed(*id)).collect();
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

    // ------------ Settings Table Tests ------------
    // The sections sit in category order with the web's tabs, ids are unique, parents and disable rules name real
    // settings, every row has its text and icon, and the links sit under the site.

    #[test]
    fn every_row_and_tab_icon_is_a_known_lucide_icon() {
        let rows = all_settings().chain(mods_settings()).map(|s| s.icon);
        let tabs = SETTINGS_SECTIONS.iter().filter_map(|s| s.tab.as_ref()).map(|tab| tab.icon);
        for name in rows.chain(tabs) {
            assert!(assets::lucide(name).is_some(), "{name}");
        }
    }

    #[test]
    fn sections_sit_in_category_order_and_mods_has_no_tab() {
        for (index, section) in SETTINGS_SECTIONS.iter().enumerate() {
            assert_eq!(section.category as usize, index);
        }
        let tabs: Vec<SettingsCategory> =
            SETTINGS_SECTIONS.iter().filter(|s| s.tab.is_some()).map(|s| s.category).collect();
        assert_eq!(
            tabs,
            [
                SettingsCategory::General,
                SettingsCategory::Appearance,
                SettingsCategory::Games,
                SettingsCategory::Shaders,
                SettingsCategory::Overlay,
                SettingsCategory::Launcher,
            ]
        );
        assert!(section(SettingsCategory::Games).settings.is_empty());
        let mods: Vec<&str> = mods_settings().iter().map(|s| s.id).collect();
        assert_eq!(mods, ["showNsfwMods"]);
    }

    #[test]
    fn ids_are_unique_and_parents_and_rules_name_settings() {
        let mut seen = HashSet::new();
        for setting in all_settings() {
            assert!(seen.insert(setting.id), "{} twice", setting.id);
            assert!(!setting.id.is_empty() && !setting.icon.is_empty() && !setting.description.is_empty());
            assert!(matches!(setting.title, Key(key) if !key.is_empty()), "{}", setting.id);
            if let Some(parent) = setting.parent {
                let kind = super::setting(parent).map(|found| found.kind);
                assert!(matches!(kind, Some(Kind::Toggle { .. })), "{} parent", setting.id);
            }
            assert!(!setting.folds || setting.parent.is_some(), "{} folds", setting.id);
            if let Some(when) = setting.disable_when {
                assert!(super::setting(when.setting).is_some(), "{} rule", setting.id);
            }
        }
        assert_eq!(seen.len(), 44);
    }

    #[test]
    fn choices_are_unique_and_labelled() {
        for setting in all_settings() {
            let options: Vec<SettingOption> = match setting.kind {
                Kind::Segmented { options, .. } | Kind::Select { options: Choices::List(options), .. } => options.to_vec(),
                Kind::Select { options: Choices::Languages { system }, .. } => vec![system],
                Kind::Toggle { .. } | Kind::Number { .. } | Kind::Action { .. } => continue,
            };
            assert!(!options.is_empty(), "{}", setting.id);
            let values: HashSet<&str> = options.iter().map(|o| o.value).collect();
            assert_eq!(values.len(), options.len(), "{} repeats a choice", setting.id);
            for choice in &options {
                assert!(!matches!(choice.label, Key("") | Name("")), "{}", setting.id);
            }
        }
    }

    #[test]
    fn a_rule_greys_its_row_only_on_the_named_value() {
        let Some(reopen) = setting("reopenAfterGameClose") else {
            panic!("reopenAfterGameClose is in the table");
        };
        let values: HashMap<&str, &str> = HashMap::from([("launchAction", "close")]);
        assert!(reopen.disabled(|key| values.get(key).copied()));
        let values: HashMap<&str, &str> = HashMap::from([("launchAction", "tray")]);
        assert!(!reopen.disabled(|key| values.get(key).copied()));
        assert!(!reopen.disabled(|_| None));
        let Some(boot) = setting("startOnBoot") else {
            panic!("startOnBoot is in the table");
        };
        assert!(!boot.disabled(|_| Some("close")));
    }

    #[test]
    fn setting_text_reads_keys_through_the_translator_and_names_as_written() {
        assert_eq!(Key("common.close").text(), t("common.close"));
        assert_eq!(Name("H.264").text(), "H.264");
    }

    #[test]
    fn the_links_are_https() {
        for url in [PEEBIFY_SITE_URL, PEEBIFY_DISCORD_URL, XXMI_URL, SCSKILLER_URL] {
            assert!(url.starts_with("https://"), "{url}");
        }
    }

    // ------------ Settings Defaults Tests ------------
    // The defaults and the settings table name the same settings, each default is one its control can show, the shader
    // modes default to one of their modes, and the backend starts a fresh config with the same values.

    const SHADER_PAGE: [&str; 10] = [
        "shaderPrecompile",
        "shaderBeforeLaunch",
        "shaderBackground",
        "shaderRayTracing",
        "shaderShareDownload",
        "shaderShareUpload",
        "shaderThreads",
        "shaderBackgroundThreads",
        "shaderCompileMemory",
        "shaderRecordLimit",
    ];

    fn offered(setting: &Setting) -> Option<Vec<&'static str>> {
        match setting.kind {
            Kind::Segmented { options, .. } | Kind::Select { options: Choices::List(options), .. } => {
                Some(options.iter().map(|option| option.value).collect())
            }
            Kind::Select { options: Choices::Languages { system }, .. } => Some(vec![system.value]),
            Kind::Toggle { .. } => Some(vec!["true", "false"]),
            Kind::Number { .. } | Kind::Action { .. } => None,
        }
    }

    #[test]
    fn each_key_has_one_default() {
        let keys: HashSet<&str> = SETTINGS_DEFAULTS.iter().map(|(key, _)| *key).collect();
        assert_eq!(keys.len(), SETTINGS_DEFAULTS.len());
        assert_eq!(default_value("uiScale"), Some("100"));
        assert_eq!(default_value("peebifyContent"), Some("true"));
        assert_eq!(default_value("openLogs"), None);
    }

    #[test]
    fn every_setting_has_a_default_and_every_default_is_a_setting() {
        for setting in all_settings() {
            let action = matches!(setting.kind, Kind::Action { .. });
            assert_eq!(default_value(setting.id).is_some(), !action, "{}", setting.id);
        }
        for (key, _) in SETTINGS_DEFAULTS {
            let in_table = all_settings().any(|setting| setting.id == key);
            assert!(in_table || SHADER_PAGE.contains(&key), "{key} is no setting");
            assert!(!(in_table && SHADER_PAGE.contains(&key)), "{key} is listed twice");
        }
    }

    #[test]
    fn each_default_is_among_its_choices() {
        for setting in all_settings() {
            let Some(value) = default_value(setting.id) else {
                continue;
            };
            match (offered(setting), setting.kind) {
                (Some(choices), _) => assert!(choices.contains(&value), "{} defaults to {value:?}", setting.id),
                (None, Kind::Number { min, max, .. }) => {
                    let number: u32 = value.parse().unwrap();
                    assert!((min..=max).contains(&number), "{} defaults to {number}", setting.id);
                }
                (None, _) => {}
            }
        }
    }

    #[test]
    fn the_shader_modes_default_to_one_of_their_modes() {
        assert!(["always", "quick", "never"].contains(&default_value("shaderBeforeLaunch").unwrap()));
        assert!(["ask", "idle", "off"].contains(&default_value("shaderBackground").unwrap()));
        for key in SHADER_PAGE {
            assert!(default_value(key).is_some(), "{key}");
        }
    }

    #[test]
    fn the_backend_starts_with_the_same_values() {
        let mut fresh = json!({});
        crate::backend::system::config::sanitize_behavior(&mut fresh);
        let behavior = fresh["behavior"].as_object().unwrap();
        let flat = |value: &Value| match value {
            Value::Bool(on) => on.to_string(),
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let mut compared = 0;
        for (key, value) in SETTINGS_DEFAULTS {
            let backend = match key {
                "animatedWallpaper" => behavior.get("disableAnimations").map(|off| (off != true).to_string()),
                "updateBehavior" => behavior.get(key).map(|saved| match saved.as_str() {
                    Some("auto-install") => "auto".to_string(),
                    _ => flat(saved),
                }),
                _ => behavior.get(key).map(flat),
            };
            if let Some(backend) = backend {
                assert_eq!(backend, value, "{key}");
                compared += 1;
            }
        }
        assert!(compared >= 42, "only {compared} defaults are in the backend's config");
    }
}
