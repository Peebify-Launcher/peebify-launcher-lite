// ------------ Game Profiles ------------
// Every supported game's profile: names, executables, download sources, install type, mods and shaders.
// Other files look a game up here by id instead of hardcoding it, and the picked folder is checked here.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use crate::backend::ok_with;
use crate::backend::system::host::{self, App};

pub const GAME_IDS: [&str; 38] = [
    "wuwa", "zzz", "hsr", "nte", "endfield", "genshin", "hi3", "petitplanet", "pgr", "gf2", "gf1", "re1999", "bd2",
    "arknights", "bluearchive", "dna", "taimanin", "silverpalace", "genshin-cn", "hsr-cn", "zzz-cn", "hi3-cn",
    "hi3-sea", "hi3-jp", "hi3-kr", "hi3-tw", "petitplanet-cn", "wuwa-cn", "pgr-cn", "nte-cn", "endfield-cn",
    "arknights-cn", "arknights-jp", "arknights-kr", "re1999-jp", "re1999-kr", "gf2-cn", "gf2-haoplay",
];
pub const DEFAULT_GAME_ID: &str = "wuwa";
pub const VOICE_LANGUAGES: [&str; 4] = ["en-us", "ja-jp", "ko-kr", "zh-cn"];

// Tells whether the id is one of the supported games.
pub fn is_known_game_id(id: &str) -> bool {
    GAME_IDS.contains(&id)
}

// Returns the shared map of each game's chosen voice pack language.
fn voice_map() -> &'static parking_lot::Mutex<std::collections::HashMap<String, String>> {
    static MAP: OnceLock<parking_lot::Mutex<std::collections::HashMap<String, String>>> =
        OnceLock::new();
    MAP.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

// Remembers a game's voice pack language, or forgets it when the language is not supported.
pub fn set_audio_language(profile_id: &str, language: &str) {
    let mut map = voice_map().lock();
    if VOICE_LANGUAGES.contains(&language) {
        log::info!("[voice] {profile_id} voice pack set to {language}");
        map.insert(profile_id.to_string(), language.to_string());
    } else {
        map.remove(profile_id);
    }
}

// Returns a game's voice pack language, falling back to the HoYoverse default.
pub fn audio_language(profile_id: &str) -> String {
    voice_map()
        .lock()
        .get(profile_id)
        .cloned()
        .unwrap_or_else(|| crate::backend::games::sophon::HOYO_AUDIO_LANGUAGE.to_string())
}

// Reads a voice pack language saved in the config, ignoring unsupported values.
fn saved_voice_language(app: &App, key: &str) -> Option<String> {
    crate::backend::backend(app)
        .config
        .get(key)
        .as_str()
        .filter(|lang| VOICE_LANGUAGES.contains(lang))
        .map(str::to_string)
}

// Finds which voice pack an install has on disk, fetching the build when none is given.
async fn voice_language_on_disk(
    profile: &Value,
    dir: &std::path::Path,
    build: Option<&crate::backend::games::sophon::Build>,
) -> Option<String> {
    let probe = dir.to_path_buf();
    let has_files = host::spawn_blocking(move || {
        std::fs::read_dir(&probe).is_ok_and(|mut entries| entries.next().is_some())
    })
    .await
    .unwrap_or(false);
    if !has_files {
        return None;
    }

    let fetched;
    let build = match build {
        Some(build) => build,
        None => {
            let fetch = async {
                let auth = crate::backend::games::sophon::cached_branch_auth_for_profile(profile).await?;
                crate::backend::games::sophon::fetch_build(&auth).await
            };
            match fetch.await {
                Ok(build) => {
                    fetched = build;
                    &fetched
                }
                Err(e) => {
                    log::warn!(
                        "[voice] {}: could not read the build to find the voice pack: {e}",
                        profile_id(profile)
                    );
                    return None;
                }
            }
        }
    };
    match crate::backend::games::sophon::detect_voice_language(dir, build, &VOICE_LANGUAGES).await {
        Ok(found) => found,
        Err(e) => {
            log::warn!(
                "[voice] {}: could not check the voice pack on disk: {e}",
                profile_id(profile)
            );
            None
        }
    }
}

// Works out a game's voice pack from settings, its install record or disk, and saves what it finds.
pub(crate) async fn resolve_audio_language(
    app: &App,
    profile: &Value,
    dir: &std::path::Path,
    build: Option<&crate::backend::games::sophon::Build>,
) -> String {
    let id = profile_id(profile);
    if install_mode(profile) != Some("sophon") {
        return audio_language(id);
    }
    let key = format!("games.{id}.voicePackLanguage");
    if let Some(lang) = saved_voice_language(app, &key) {
        return lang;
    }

    let recorded_dir = dir.to_path_buf();
    let recorded = host::spawn_blocking(move || {
        crate::backend::downloads::validator::Record::load(&recorded_dir)
            .groups
            .into_iter()
            .find(|lang| VOICE_LANGUAGES.contains(&lang.as_str()))
    })
    .await
    .ok()
    .flatten();
    let (found, source) = match recorded {
        Some(lang) => (Some(lang), "Peebify's install record"),
        None => (
            voice_language_on_disk(profile, dir, build).await,
            "the files on disk",
        ),
    };
    let Some(lang) = found else {
        return audio_language(id);
    };

    if let Some(saved) = saved_voice_language(app, &key) {
        return saved;
    }
    log::info!("[voice] {id}: found the {lang} voice pack from {source}.");
    crate::backend::system::config::set_config_value(app, &key, json!(lang));
    set_audio_language(id, &lang);
    crate::backend::downloads::install::invalidate_preview(id);
    let _ = app.emit("settings-changed", json!({ "key": key, "value": lang }));
    lang
}

// Returns the shared map of each game's chosen download server.
fn server_region_map() -> &'static parking_lot::Mutex<std::collections::HashMap<String, String>> {
    static MAP: OnceLock<parking_lot::Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
    MAP.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

// Remembers a game's chosen download server, or forgets it when the game does not offer that server.
pub fn set_server_region(profile_id: &str, region: &str) {
    let offered = known_profile(profile_id).is_some_and(|profile| server_regions(profile).contains(&region));
    let mut map = server_region_map().lock();
    if offered {
        log::info!("[region] {profile_id} downloads from its {region} server");
        map.insert(profile_id.to_string(), region.to_string());
    } else {
        map.remove(profile_id);
    }
}

// Lists the download servers a game offers, its default first, or none when it has no such choice.
pub fn server_regions(profile: &Value) -> Vec<&str> {
    profile.get("serverRegions").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect()
}

// Returns a game's chosen download server, else its default, or an empty string when it has no such choice.
pub fn server_region(profile: &Value) -> String {
    let chosen = server_region_map().lock().get(profile_id(profile)).cloned();
    chosen.or_else(|| server_regions(profile).first().map(|region| region.to_string())).unwrap_or_default()
}

// Returns the shared map of each game's chosen optional content packs.
fn content_tag_map() -> &'static parking_lot::Mutex<std::collections::HashMap<String, Vec<String>>>
{
    static MAP: OnceLock<parking_lot::Mutex<std::collections::HashMap<String, Vec<String>>>> =
        OnceLock::new();
    MAP.get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
}

// Remembers a game's optional content packs, or clears them when none are given.
pub fn set_content_tags(profile_id: &str, tags: Option<Vec<String>>) {
    let mut map = content_tag_map().lock();
    match tags {
        Some(list) => {
            log::info!("[content] {profile_id} optional packs set to {list:?}");
            map.insert(profile_id.to_string(), list);
        }
        None => {
            map.remove(profile_id);
        }
    }
}

// Returns a game's chosen optional content packs, or nothing when none were set.
pub fn content_tags(profile_id: &str) -> Option<Vec<String>> {
    content_tag_map().lock().get(profile_id).cloned()
}

// ------------ Profile Table ------------
// The profile of every supported game, written out as one big JSON value that is built once on first use. Each profile gets its "id" from its key.

// Builds the profile table once on first use, giving each profile its id.
fn profiles() -> &'static Value {
    static PROFILES: OnceLock<Value> = OnceLock::new();
    PROFILES.get_or_init(|| {
        let mut table = json!({
            "wuwa": {
                "wallpaperSlug": "wuthering-waves",
                "displayName": "Wuthering Waves",

                "supportsManagedInstall": true,
                "gameConfigUrl": "https://prod-alicdn-gamestarter.kurogame.com/launcher/game/50004_P7xcUZnEr1AXIGON25E6KjpOgTlVrg6e/G153/official/index.json",
                "extraMirrors": ["https://hw-pcdownload-aliyun.aki-game.net"],

                "executableName": "Wuthering Waves.exe",
                "clientProcessName": "Client-Win64-Shipping.exe",
                "shaders": { "engine": "unreal", "admin": true, "cacheBytesPerItem": 46700 },                "fpsSetting": 120,

                "steamAppId": "3513350",
                "steamAppIdFiles": [["Client", "Binaries", "Win64", "steam_appid.txt"]],

                "graphicsApiArgs": { "dx11": [], "dx12": ["-dx12"] },
                "graphicsApiDefault": "dx12",

                "resourceQualityArgs": { "sd": ["-krqlv=sd"], "hd": ["-krqlv=hd"], "uhd": ["-krqlv=uhd"] },
                "resourceQualityDefault": "hd",
                "resourceQualityDir": ["Client", "Content", "{QUALITY}"],

                "mods": {
                    "variant": "wwmi",
                    "loaderMode": "inject",
                    "forceDx11Args": ["-dx11"],
                    "gameBananaId": 20357,
                    "gameSettings": "wuwa",
                    "unwantedTriggers": ["ib", "vb0"],
                    "ibTriggerReplacement": "$\\WWMIv1\\enable_ib_callbacks = 1",
                    "modIniDefaults": {
                        "Rendering": { "texture_hash": 1, "track_texture_updates": 1, "track_region_hashes": 0, "allow_buffer_resize": 1 },
                        "System": { "dll_initialization_delay": 500 },
                        "Logging": { "show_warnings": 0 }
                    }
                },

                "communityTools": {
                    "official": [
                        {
                            "name": "Wuthering Waves Official",
                            "url": "https://wutheringwaves.kurogames.com/en/main"
                        },
                        {
                            "name": "Wuthering Waves News",
                            "url": "https://wutheringwaves.kurogames.com/en/main#news"
                        }
                    ],
                    "community": [
                        { "name": "Wuthering Waves Tracker", "url": "https://wuwatracker.com/" },
                        { "name": "Wuthering Waves Map", "url": "https://wuthering-waves-map.appsample.com/" },
                        { "name": "Wuthering Waves Builds", "url": "https://game8.co/games/Wuthering-Waves/archives/457465" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.gg/wutheringwaves",
                    "youtube": "https://www.youtube.com/c/WutheringWaves",
                    "x": "https://twitter.com/Wuthering_Waves",
                    "lunite": "https://payment.kurogame-service.com/pay/wutheringwaves/"
                }
            },

            "zzz": {
                "wallpaperSlug": "zenless-zone-zero",
                "displayName": "Zenless Zone Zero",

                "supportsManagedInstall": true,
                "installMode": "sophon",
                "hoyoBiz": "nap_global",
                "hoyoGameId": "U5hbdsT9W7",

                "executableName": "ZenlessZoneZero.exe",
                "clientProcessName": "ZenlessZoneZero.exe",
                "shaders": { "engine": "unity", "admin": true },                "unitySettings": { "registry": "Software\\miHoYo\\ZenlessZoneZero", "screen": "fullscreenMode" },

                "steamAppId": "4162040",
                "steamAppIdFiles": [["steam_appid.txt"]],

                "graphicsApiArgs": { "dx11": [], "dx12": ["-use-d3d12"] },
                "graphicsApiDefault": "dx11",

                "mods": {
                    "variant": "zzmi",
                    "loaderMode": "hook",
                    "forceDx11Args": ["-use-d3d11"],
                    "gameBananaId": 19567,
                    "gameSettings": "zzz",
                    "bundledLibraries": ["Core", "ZZMI", "Libraries"],
                    "modIniDefaults": {
                        "Rendering": { "texture_hash": 0, "track_texture_updates": 0, "track_region_hashes": 0, "allow_buffer_resize": 1 },
                        "System": { "dll_initialization_delay": 0 },
                        "Logging": { "show_warnings": 0 }
                    }
                },

                "communityTools": {
                    "official": [
                        {
                            "name": "Zenless Zone Zero Official",
                            "url": "https://zenless.hoyoverse.com/"
                        },
                        {
                            "name": "Zenless Zone Zero News",
                            "url": "https://zenless.hoyoverse.com/news"
                        }
                    ],
                    "community": [
                        { "name": "Zenless Zone Zero Builds", "url": "https://docs.google.com/spreadsheets/d/e/2PACX-1vTj2PaPq6Py_1B5fsOPj_Moc-tN_7mut7fICczI6lz1njyEIAInTnfB7lAraX4pYCRGNbaHGlIbFZ90/pubhtml" },
                        { "name": "Interknot Network", "url": "https://interknot-network.com/" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.com/invite/zenlesszonezero",
                    "youtube": "https://www.youtube.com/@ZZZ_Official",
                    "x": "https://twitter.com/ZZZ_EN",
                    "hoyolab": "https://www.hoyolab.com/accountCenter/postList?id=219270333"
                }
            },

            "hsr": {
                "wallpaperSlug": "honkai-star-rail",
                "displayName": "Honkai: Star Rail",

                "supportsManagedInstall": true,
                "installMode": "sophon",
                "hoyoBiz": "hkrpg_global",
                "hoyoGameId": "4ziysqXOQ8",

                "executableName": "StarRail.exe",
                "clientProcessName": "StarRail.exe",
                "shaders": { "engine": "unity", "api": "dx11", "admin": true },                "fpsSetting": 120,
                "unitySettings": { "registry": "Software\\Cognosphere\\Star Rail", "fps": "graphicsModel" },

                "mods": {
                    "variant": "srmi",
                    "loaderMode": "hook",
                    "gameBananaId": 18366,
                    "modIniDefaults": {
                        "Rendering": { "texture_hash": 0, "track_texture_updates": 0, "track_region_hashes": 0, "track_implicit_index_buffers": 1, "allow_buffer_resize": 1 },
                        "System": { "dll_initialization_delay": 0 },
                        "Logging": { "show_warnings": 0 }
                    }
                },

                "communityTools": {
                    "official": [
                        {
                            "name": "Honkai: Star Rail Official",
                            "url": "https://hsr.hoyoverse.com/"
                        },
                        {
                            "name": "Honkai: Star Rail News",
                            "url": "https://hsr.hoyoverse.com/en/news"
                        }
                    ],
                    "community": [
                        { "name": "Honkai: Star Rail Builds", "url": "https://game8.co/games/Honkai-Star-Rail/archives/404256" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.gg/honkaistarrail",
                    "youtube": "https://www.youtube.com/@HonkaiStarRail",
                    "x": "https://twitter.com/HonkaiStarRail",
                    "hoyolab": "https://www.hoyolab.com/accountCenter/postList?id=172534910"
                }
            },

            "nte": {
                "wallpaperSlug": "neverness-to-everness",
                "displayName": "Neverness to Everness",

                "supportsManagedInstall": true,
                "installMode": "netease",

                "nteResUrls": [
                    "https://ntecdn1.perfectworld.com/clientRes",
                    "https://ntecdn2.perfectworld.com/clientRes"
                ],
                "nteLauncherUrls": [
                    "https://ntecdn1.perfectworld.com/hd/publish_PC/launcher",
                    "https://ntecdn2.perfectworld.com/hd/publish_PC/launcher"
                ],
                "nteBranch": "publish_PC",
                "nteAppId": "3000001",

                "installRootMarker": ["Client", "WindowsNoEditor", "HT", "Binaries", "Win64", "HTGame.exe"],
                "launchCandidates": [
                    { "path": ["NTEGlobal", "NTEGlobalGame.exe"], "args": ["/launcher"] },
                    { "path": ["Client", "WindowsNoEditor", "HT", "Binaries", "Win64", "HTGame.exe"] }
                ],
                "executableName": "NTEGlobalGame.exe",
                "clientProcessName": "HTGame.exe",
                "shaders": { "engine": "unreal", "api": "dx12", "admin": true, "recorder": false },
                "exitCompanions": ["NTEGlobalGame.exe", "NTEGlobalBrowser.exe", "NTEGlobalWebBooster.exe"],
                "frontEnd": {
                    "readyLog": ["NTEGlobal", "UserData", "Log", "NTEGlobalGame.log"],
                    "readyLine": "all ready, wait for start game",
                    "button": "TextButton_"
                },

                "communityTools": {
                    "official": [
                        {
                            "name": "NTE Official",
                            "url": "https://nte.perfectworld.com/en/"
                        },
                        {
                            "name": "NTE News",
                            "url": "https://nte.perfectworld.com/en/article/news/gamenews/index.html"
                        }
                    ],
                    "community": [
                        { "name": "Neverness to Everness Builds", "url": "https://game8.co/games/Neverness-to-Everness/archives/596186" }
                    ]
                },

                "socialUrls": {}
            },

            "endfield": {
                "wallpaperSlug": "arknights-endfield",
                "displayName": "Arknights: Endfield",

                "supportsManagedInstall": true,
                "installMode": "hypergryph",

                "hgApiUrl": "https://launcher.gryphline.com/api/proxy/batch_proxy",
                "hgWebApiUrl": "https://launcher.gryphline.com/api/proxy/web/batch_proxy",
                "hgAppCode": "YDUTE5gscDZ229CW",
                "hgChannel": "6",
                "hgSubChannel": "6",
                "hgSeq": "3",
                "hgLanguage": "en-us",
                "hgLauncherAppCode": "TiaytKBUIEdoEwRT",

                "executableName": "Endfield.exe",
                "clientProcessName": "Endfield.exe",
                "launchParent": "Games.exe",

                "steamAppId": "4732690",

                "shaders": { "engine": "unity", "api": "vulkan", "admin": true },

                "mods": {
                    "variant": "efmi",
                    "loaderMode": "inject",
                    "forceDx11Args": ["-force-d3d11"],
                    "gameBananaId": 21842,
                    "unwantedTriggers": ["ib"],
                    "unwantedModFiles": ["VSCheck.ini"],
                    "modIniDefaults": {
                        "Rendering": { "texture_hash": 0, "track_texture_updates": 0, "track_region_hashes": 1, "track_implicit_index_buffers": 1, "allow_buffer_resize": 0 },
                        "System": { "dll_initialization_delay": 0 },
                        "Logging": { "show_warnings": 0 }
                    }
                },

                "communityTools": {
                    "official": [
                        {
                            "name": "Arknights: Endfield Official",
                            "url": "https://endfield.gryphline.com/en-us#home"
                        },
                        {
                            "name": "Arknights: Endfield News",
                            "url": "https://endfield.gryphline.com/en-us#notice"
                        }
                    ],
                    "community": []
                },

                "socialUrls": {
                    "discord": "https://discord.com/invite/akendfield",
                    "youtube": "https://youtube.com/@arknightsendfielden",
                    "x": "https://x.com/AKEndfield"
                }
            },

            "genshin": {
                "wallpaperSlug": "genshin-impact",
                "displayName": "Genshin Impact",

                "supportsManagedInstall": true,
                "installMode": "sophon",
                "hoyoBiz": "hk4e_global",
                "hoyoGameId": "gopR6Cufr3",

                "executableName": "GenshinImpact.exe",
                "clientProcessName": "GenshinImpact.exe",
                "shaders": { "engine": "unity", "api": "dx11", "admin": true, "log": "output_log.txt" },

                "fpsUnlock": true,                "unitySettings": { "registry": "Software\\miHoYo\\Genshin Impact", "screen": "isFullscreen" },

                "mods": {
                    "variant": "gimi",
                    "loaderMode": "hook",
                    "gameBananaId": 8552,
                    "gameSettings": "genshin",
                    "bundledLibraries": ["Core", "GIMI", "Libraries"],
                    "modIniDefaults": {
                        "Rendering": { "texture_hash": 0, "track_texture_updates": 0, "track_region_hashes": 0, "allow_buffer_resize": 1 },
                        "System": { "dll_initialization_delay": 0 },
                        "Logging": { "show_warnings": 0 }
                    }
                },

                "communityTools": {
                    "official": [
                        {
                            "name": "Genshin Impact Official",
                            "url": "https://genshin.hoyoverse.com/"
                        },
                        {
                            "name": "Genshin Impact News",
                            "url": "https://genshin.hoyoverse.com/en/news"
                        }
                    ],
                    "community": [
                        { "name": "Genshin Interactive Map", "url": "https://act.hoyolab.com/ys/app/interactive-map/index.html" },
                        { "name": "Genshin Impact Builds", "url": "https://genshin-builds.com/" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.gg/genshinimpact",
                    "youtube": "https://www.youtube.com/@GenshinImpact",
                    "x": "https://twitter.com/GenshinImpact",
                    "hoyolab": "https://www.hoyolab.com/accountCenter/postList?id=143134221"
                }
            },

            "hi3": {
                "wallpaperSlug": "honkai-impact-3rd",
                "displayName": "Honkai Impact 3rd",

                "supportsManagedInstall": true,
                "installMode": "sophon",
                "hoyoGameId": "5TIVvvcwtM",
                "hoyoBiz": "bh3_global",

                "executableName": "BH3.exe",
                "clientProcessName": "BH3.exe",
                "shaders": { "engine": "unity", "api": "dx11", "admin": true },
                "unitySettings": { "registry": "Software\\miHoYo\\Honkai Impact 3rd", "screen": "isFullscreen" },

                "mods": {
                    "variant": "himi",
                    "loaderMode": "hook",
                    "gameBananaId": 10349,
                    "experimental": true,
                    "modIniDefaults": {
                        "Rendering": { "texture_hash": 0, "track_texture_updates": 0, "track_region_hashes": 0, "allow_buffer_resize": 1 },
                        "System": { "dll_initialization_delay": 0 },
                        "Logging": { "show_warnings": 0 }
                    }
                },

                "steamAppId": "1671200",

                "communityTools": {
                    "official": [
                        {
                            "name": "Honkai Impact 3rd Official",
                            "url": "https://honkaiimpact3.hoyoverse.com/"
                        },
                        {
                            "name": "Honkai Impact 3rd News",
                            "url": "https://honkaiimpact3.hoyoverse.com/news"
                        }
                    ],
                    "community": [
                        { "name": "Honkai Impact 3rd Builds", "url": "https://game8.co/games/Honkai-Impact-3rd" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.gg/honkaiimpact3",
                    "youtube": "https://www.youtube.com/@HonkaiImpact3rd",
                    "x": "https://twitter.com/HonkaiImpact3",
                    "hoyolab": "https://www.hoyolab.com/accountCenter/postList?id=73565430"
                }
            },

            "petitplanet": {
                "wallpaperSlug": "petit-planet",
                "displayName": "Petit Planet",

                "supportsManagedInstall": true,
                "installMode": "sophon",
                "hoyoBiz": "hyg_global",
                "hoyoGameId": "viiywh5G2H",

                "executableName": "PetitPlanet.exe",
                "clientProcessName": "PetitPlanet.exe",
                "shaders": { "engine": "unity", "api": "dx11", "admin": true },
                "unitySettings": { "registry": "Software\\miHoYo\\PetitPlanet", "screen": "fullscreenMode" },

                "communityTools": {
                    "official": [
                        {
                            "name": "Petit Planet Official",
                            "url": "https://planet.hoyoverse.com/"
                        }
                    ],
                    "community": []
                },

                "socialUrls": {
                    "discord": "https://discord.com/invite/petitplanetofficial",
                    "youtube": "https://www.youtube.com/@PetitPlanetGame",
                    "x": "https://x.com/PetitPlanetGame",
                    "hoyolab": "https://www.hoyolab.com/circles/10"
                }
            },

            "pgr": {
                "wallpaperSlug": "punishing-gray-raven",
                "displayName": "Punishing: Gray Raven",

                "supportsManagedInstall": true,
                "gameConfigUrl": "https://prod-alicdn-gamestarter.kurogame.com/launcher/game/G143/50015_LWdk9D2Ep9mpJmqBZZkcPBU2YNraEWBQ/index.json",
                "extraMirrors": ["https://zspms-alicdn-gamestarter.kurogame.net"],
                "newsSource": "pgr",

                "executableName": "PGR.exe",
                "clientProcessName": "PGR.exe",
                "shaders": { "engine": "unity" },

                "steamAppId": "4125930",

                "graphicsApiArgs": { "dx11": ["-force-d3d11"], "dx12": ["-force-d3d12"] },
                "graphicsApiDefault": "dx11",

                "communityTools": {
                    "official": [
                        {
                            "name": "Punishing: Gray Raven Official",
                            "url": "https://pgr.kurogame.net/"
                        },
                        {
                            "name": "Punishing: Gray Raven News",
                            "url": "https://pgr.kurogame.net/news"
                        }
                    ],
                    "community": [
                        { "name": "Punishing: Gray Raven Builds", "url": "https://grayravens.com/wiki/Guides" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.gg/pgr",
                    "youtube": "https://www.youtube.com/@PunishingGrayRaven",
                    "x": "https://twitter.com/PGR_Global"
                }
            },

            "gf2": {
                "wallpaperSlug": "girls-frontline-2",
                "displayName": "Girls' Frontline 2: Exilium",

                "supportsManagedInstall": true,
                "installMode": "gf2",

                "gf2ConfigUrl": "https://gf2-launcher-us.sunborngame.com/flexible_config?version=1.0.2",
                "gf2ClientPackage": "GF2_Exilium_Origin.zip",

                "executableName": "GF2_Exilium.exe",
                "clientProcessName": "GF2_Exilium.exe",
                "shaders": { "engine": "unity", "api": "dx11" },

                "steamAppId": "3347400",

                "communityTools": {
                    "official": [
                        {
                            "name": "Girls' Frontline 2 Official",
                            "url": "https://gf2exilium.sunborngame.com/"
                        },
                        {
                            "name": "Girls' Frontline 2 News",
                            "url": "https://gf2exilium.sunborngame.com/main/noticeMore"
                        }
                    ],
                    "community": [
                        { "name": "IOP Wiki", "url": "https://iopwiki.com/wiki/Girls%27_Frontline_2:_Exilium" },
                        { "name": "Girls' Frontline 2 Builds", "url": "https://game8.co/games/Girls-Frontline-2-Exilium" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.gg/gfl2",
                    "youtube": "https://www.youtube.com/@GFL2EXILIUM",
                    "x": "https://x.com/gfl2exilium_en"
                }
            },

            "gf1": {
                "wallpaperSlug": "girls-frontline",
                "displayName": "Girls' Frontline",
                "supportsManagedInstall": false,
                "newsSource": "steam",

                "executableName": "GirlsFrontLine.exe",
                "clientProcessName": "GirlsFrontLine.exe",
                "exitCompanions": ["ZFGameBrowser.exe"],

                "steamAppId": "3887700",

                "communityTools": {
                    "official": [
                        {
                            "name": "Girls' Frontline Official",
                            "url": "https://gf.sunborngame.com/"
                        },
                        {
                            "name": "Girls' Frontline News",
                            "url": "https://store.steampowered.com/news/app/3887700"
                        }
                    ],
                    "community": [
                        { "name": "IOP Wiki", "url": "https://iopwiki.com/wiki/Girls%27_Frontline" },
                        { "name": "Girls' Frontline Guides", "url": "https://iopwiki.com/wiki/Category:Guides" }
                    ]
                },

                "socialUrls": {
                    "x": "https://x.com/GirlsFrontlineE"
                }
            },

            "re1999": {
                "wallpaperSlug": "reverse-1999",
                "displayName": "Reverse: 1999",

                "supportsManagedInstall": true,
                "installMode": "bluepoch",

                "maxPathTail": 200,

                "bpHotUpdateUrls": [
                    "https://hotupdate-hw.sl916.com",
                    "https://hotupdate-bak-hw.sl916.com"
                ],
                "bpActivityUrls": [
                    "https://launcher-hw.sl916.com",
                    "https://launcher-bak-hw.sl916.com"
                ],
                "extraMirrors": ["https://download.bluepoch.com", "https://download-bak.bluepoch.com"],
                "bpGameId": "60001",
                "bpChannelId": 200,
                "bpSubChannelId": "6001",
                "bpOsType": 2,
                "bpEnvType": 4,
                "bpLang": "en",
                "bpNewsUrl": "https://re1999.bluepoch.com/",

                "executableName": "reverse1999.exe",
                "clientProcessName": "reverse1999.exe",
                "shaders": { "engine": "unity", "files": true, "api": "dx11", "admin": true },
                "exitCompanions": ["ZFGameBrowser.exe", "UnityCrashHandler64.exe"],

                "communityTools": {
                    "official": [
                        {
                            "name": "Reverse: 1999 Official",
                            "url": "https://re1999.bluepoch.com/"
                        },
                        {
                            "name": "Reverse: 1999 News",
                            "url": "https://re1999.bluepoch.com/#news"
                        }
                    ],
                    "community": [
                        { "name": "Reverse: 1999 Wiki", "url": "https://reverse1999.fandom.com/wiki/Reverse:1999_Wiki" },
                        { "name": "Reverse: 1999 Builds", "url": "https://game8.co/games/Reverse-1999" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.gg/reverse1999",
                    "youtube": "https://www.youtube.com/@Reverse1999",
                    "x": "https://twitter.com/Reverse1999_GL"
                }
            },

            "bd2": {
                "wallpaperSlug": "brown-dust-2",
                "displayName": "Brown Dust II",

                "supportsManagedInstall": true,
                "installMode": "bd2",

                "bdStarterConfigUrl": "https://pc.bd2.pmang.cloud/browndust2starter/starter/config/launcher_g.json",
                "bdGameKey": "10000002",
                "bdNewsApiUrl": "https://webapi.browndust2.com/api",
                "bdNewsUrl": "https://www.browndust2.com",
                "bdNewsLocale": "en-us",

                "executableName": "BrownDust II.exe",
                "clientProcessName": "BrownDust II.exe",
                "shaders": { "engine": "unity", "files": true, "api": "dx11" },
                "exitCompanions": ["UnityCrashHandler64.exe"],

                "communityTools": {
                    "official": [
                        {
                            "name": "Brown Dust II Official",
                            "url": "https://www.browndust2.com/en-us/"
                        },
                        {
                            "name": "Brown Dust II News",
                            "url": "https://www.browndust2.com/en-us/news?page=0&type=all"
                        }
                    ],
                    "community": [
                        { "name": "Brown Dust 2 Database", "url": "https://dotgg.gg/brown-dust-2/" },
                        { "name": "Brown Dust 2 Tier Lists", "url": "https://dotgg.gg/brown-dust-2/tier-lists/" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.com/invite/qMbpbvWwja",
                    "youtube": "https://www.youtube.com/channel/UCmnj4VhKgycXSq3-GrQhhgQ"
                }
            },

            "arknights": {
                "wallpaperSlug": "arknights",
                "displayName": "Arknights",

                "supportsManagedInstall": true,
                "installMode": "yostar",

                "ysApiUrl": "https://api-launcher-en.yo-star.com",
                "ysGameTag": "Arknights_EN",
                "ysLauncherVersion": "1.8.1",
                "ysSignKey": "DE7108E9B2842FD460F4777702727869",
                "ysNewsUrl": "https://www.arknights.global/news",
                "ysNewsApi": "https://www.arknights.global/api/resource/news",

                "executableName": "Arknights.exe",
                "clientProcessName": "Arknights.exe",
                "shaders": { "engine": "unity", "files": true, "admin": true },
                "exitCompanions": ["UnityCrashHandler64.exe"],

                "graphicsApiArgs": { "dx11": ["-force-d3d11"], "dx12": ["-force-d3d12"] },
                "graphicsApiDefault": "dx11",

                "communityTools": {
                    "official": [
                        {
                            "name": "Arknights Official",
                            "url": "https://www.arknights.global/"
                        },
                        {
                            "name": "Arknights News",
                            "url": "https://www.arknights.global/news"
                        }
                    ],
                    "community": [
                        { "name": "Arknights Terra Wiki", "url": "https://arknights.wiki.gg/" },
                        { "name": "Penguin Statistics", "url": "https://penguin-stats.io/" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.com/invite/arknights",
                    "youtube": "https://www.youtube.com/channel/UCR0J2NYGuC8epsa1O4DMmXQ",
                    "x": "https://x.com/ArknightsEN"
                }
            },
            "bluearchive": {
                "wallpaperSlug": "blue-archive",
                "displayName": "Blue Archive",
                "supportsManagedInstall": false,
                "newsSource": "nexon",

                "nexonForumUrl": "https://forum.nexon.com",
                "nexonForumAlias": "bluearchive-en",
                "nexonCountryCode": "US",
                "nexonNoticeBoards": ["3028", "3219"],
                "nexonNewsBoards": ["3217", "3218"],

                "executableName": "BlueArchive.exe",
                "clientProcessName": "BlueArchive.exe",

                "steamAppId": "3557620",

                "communityTools": {
                    "official": [
                        {
                            "name": "Blue Archive Official",
                            "url": "https://bluearchive.nexon.com/home"
                        },
                        {
                            "name": "Blue Archive News",
                            "url": "https://forum.nexon.com/bluearchive-en/board_list?board=3028"
                        }
                    ],
                    "community": [
                        { "name": "SchaleDB", "url": "https://schaledb.com/" },
                        { "name": "Blue Archive Wiki", "url": "https://bluearchive.wiki/" }
                    ]
                },

                "socialUrls": {
                    "discord": "https://discord.gg/bluearchiveglobal",
                    "x": "https://x.com/en_BlueArchive"
                }
            },
            "dna": {
                "wallpaperSlug": "duet-night-abyss",
                "displayName": "Duet Night Abyss",

                "supportsManagedInstall": true,
                "installMode": "dna",

                "dnaCdns": [
                    "https://pan01-cdn-ali-jp.dna-panstudio.com",
                    "https://pan01-cdn-eo-jp.dna-panstudio.com",
                    "https://pan01-cdn-aws-jp.dna-panstudio.com",
                    "https://pan01-cdn-hs-jp.dna-panstudio.com"
                ],
                "dnaPackagePath": "Packages/Global/WindowsNoEditor/PC_OBT_Global_Pub",
                "dnaSiteUrl": "https://duetnightabyss.dna-panstudio.com",
                "dnaNewsCategory": "860",
                "dnaNewsLanguage": "EN",

                "executableName": "EM.exe",
                "clientProcessName": "EM-Win64-Shipping.exe",
                "shaders": { "engine": "unreal", "admin": true },

                "graphicsApiArgs": { "dx11": ["-dx11"], "dx12": [] },
                "graphicsApiDefault": "dx12",

                "communityTools": {
                    "official": [
                        {
                            "name": "Duet Night Abyss Official",
                            "url": "https://duetnightabyss.dna-panstudio.com/#/home"
                        },
                        {
                            "name": "Duet Night Abyss News",
                            "url": "https://duetnightabyss.dna-panstudio.com/#/news"
                        }
                    ],
                    "community": []
                },

                "socialUrls": {
                    "discord": "https://discord.com/invite/CuYCcPhKfA",
                    "youtube": "https://www.youtube.com/@DuetNightAbyss_Official",
                    "x": "https://x.com/DNAbyss_EN"
                }
            },
            "taimanin": {
                "wallpaperSlug": "action-taimanin",
                "displayName": "Action Taimanin",
                "supportsManagedInstall": false,
                "newsSource": "steam",

                "executableName": "ActionTaimanin.exe",
                "clientProcessName": "ActionTaimanin.exe",

                "steamAppId": "1335200",

                "communityTools": {
                    "official": [
                        {
                            "name": "Action Taimanin Official",
                            "url": "https://www.actiontaimanin.net/"
                        },
                        {
                            "name": "Action Taimanin News",
                            "url": "https://www.actiontaimanin.net/news"
                        }
                    ],
                    "community": []
                },

                "socialUrls": {
                    "youtube": "https://www.youtube.com/c/officialactiontaimanin",
                    "x": "https://x.com/Action_Taimanin"
                }
            },
            "silverpalace": {
                "wallpaperSlug": "silver-palace",
                "displayName": "Silver Palace",

                "supportsManagedInstall": true,
                "installMode": "silverpalace",
                "spSiteUrl": "https://silverpalace.elementagames.com",

                "spApiUrls": [
                    "https://launch-server-ob.silverpalacegame.com",
                    "https://launch-server-ob.elementagames.com"
                ],
                "spAppId": "silver",
                "spPlatform": "official",

                "installRootMarker": ["SilverPalace", "Binaries", "Win64", "SilverPalaceClient-Win64-Shipping.exe"],
                "launchCandidates": [
                    { "path": ["SilverPalaceClient.exe"] }
                ],
                "executableName": "SilverPalaceClient-Win64-Shipping.exe",
                "clientProcessName": "SilverPalaceClient-Win64-Shipping.exe",
                "shaders": { "engine": "unreal", "api": "dx12", "admin": true },

                "communityTools": {
                    "official": [
                        {
                            "name": "Silver Palace Official",
                            "url": "https://silverpalace.elementagames.com/en-us/"
                        }
                    ],
                    "community": []
                },

                "socialUrls": {
                    "discord": "https://discord.gg/silverpalace",
                    "youtube": "https://www.youtube.com/@SilverPalace-Official",
                    "x": "https://x.com/SilverPalace_EN"
                }
            }
        });
        add_regions(&mut table);
        for (id, profile) in table.as_object_mut().expect("the table is an object") {
            profile["id"] = json!(id);
        }
        table
    })
}

// ------------ Profile Lookups ------------
// Small getters that read one field out of a profile, so callers do not poke at the raw JSON. Endpoint fields are the
// built-in values only, with the chosen download server filled in.

const REGION_SLOT: &str = "{region}";

// Returns the profile for an id, or nothing when the id is unknown.
pub fn known_profile(id: &str) -> Option<&'static Value> {
    profiles().get(id)
}

// Returns the profile for an id, falling back to Wuthering Waves with a warning when unknown.
pub fn profile(id: &str) -> &'static Value {
    match known_profile(id) {
        Some(p) => p,
        None => {
            log::warn!("game_profiles: unknown game id \"{id}\", falling back to WUWA.");
            profiles()
                .get(DEFAULT_GAME_ID)
                .expect("WUWA profile must exist")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Unity,
    Unreal,
}

impl Engine {
    // Returns the engine's name as the profiles spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Unity => "unity",
            Engine::Unreal => "unreal",
        }
    }

    // Returns the window class name the engine's game windows use.
    pub fn window_class(self) -> &'static str {
        match self {
            Engine::Unity => "UnityWndClass",
            Engine::Unreal => "UnrealWindow",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderProfile<'a> {
    pub engine: Engine,
    pub api: Option<&'a str>,
    pub admin: bool,
    pub files: bool,
    pub cache_bytes_per_item: Option<u64>,
    pub log: Option<&'a str>,
    pub recorder: bool,
}

// Reads a game's shader settings, or nothing when the game has no known shader engine.
pub fn shader_profile(profile: &Value) -> Option<ShaderProfile<'_>> {
    let shaders = profile.get("shaders")?;
    let engine = match shaders.get("engine").and_then(Value::as_str)? {
        "unity" => Engine::Unity,
        "unreal" => Engine::Unreal,
        _ => return None,
    };
    Some(ShaderProfile {
        engine,
        api: shaders.get("api").and_then(Value::as_str),
        admin: shaders.get("admin") == Some(&Value::Bool(true)),
        files: shaders.get("files") == Some(&Value::Bool(true)),
        cache_bytes_per_item: shaders.get("cacheBytesPerItem").and_then(Value::as_u64).filter(|bytes| *bytes > 0),
        log: shaders.get("log").and_then(Value::as_str).filter(|name| !name.is_empty() && !name.contains(['/', '\\'])),
        recorder: shaders.get("recorder") != Some(&Value::Bool(false)),
    })
}

// Lists the ids of every game that supports shader pre-compilation.
pub fn shader_game_ids() -> impl Iterator<Item = &'static str> {
    GAME_IDS
        .iter()
        .copied()
        .filter(|id| known_profile(id).and_then(shader_profile).is_some())
}

// Tells whether Peebify can install and update the game itself.
pub fn is_managed(profile: &Value) -> bool {
    profile
        .get("supportsManagedInstall")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

// Returns the profile's install mode name, or nothing for the default downloader.
pub fn install_mode(profile: &Value) -> Option<&str> {
    profile.get("installMode").and_then(Value::as_str)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    Default,
    Sophon,
    Netease,
    Hypergryph,
    Gf2,
    Bluepoch,
    Bd2,
    Dna,
    Yostar,
    SilverPalace,
    Unknown,
}

impl InstallMode {
    // Maps a profile's install mode name to its install mode, with Unknown for unrecognised names.
    pub fn of(profile: &Value) -> Self {
        match install_mode(profile) {
            None => Self::Default,
            Some("sophon") => Self::Sophon,
            Some("netease") => Self::Netease,
            Some("hypergryph") => Self::Hypergryph,
            Some("gf2") => Self::Gf2,
            Some("bluepoch") => Self::Bluepoch,
            Some("bd2") => Self::Bd2,
            Some("dna") => Self::Dna,
            Some("yostar") => Self::Yostar,
            Some("silverpalace") => Self::SilverPalace,
            Some(_) => Self::Unknown,
        }
    }
}

// Returns a trimmed text field of the profile, or an empty string when it is missing.
pub fn profile_str<'a>(profile: &'a Value, key: &str) -> &'a str {
    profile.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

// Returns a text field of the profile, or an error naming the game when it is missing.
pub fn required_str<'a>(profile: &'a Value, key: &str) -> Result<&'a str, String> {
    match profile_str(profile, key) {
        "" => Err(format!("{} is missing its {key} setting.", display_name(profile))),
        value => Ok(value),
    }
}

// Fills the chosen download server into an endpoint that names one.
fn with_region(profile: &Value, value: String) -> String {
    match value.contains(REGION_SLOT) {
        true => value.replace(REGION_SLOT, &server_region(profile)),
        false => value,
    }
}

// Returns the value the signed endpoint list sets for the game's field, or nothing when it sets none.
fn signed_endpoint(profile: &Value, key: &str) -> Option<Value> {
    crate::backend::system::remote_config::signed_endpoint(profile_id(profile), key)
}

// Fills in the download server of a signed text value and keeps it only when it is allowed for the field.
fn signed_text(profile: &Value, key: &str, signed: Option<&Value>) -> Option<String> {
    let value = with_region(profile, signed?.as_str()?.trim().to_string());
    if value.is_empty() || !crate::backend::system::remote_config::endpoint_allowed(key, &value) {
        crate::backend::system::remote_config::note_refused_endpoint(profile_id(profile), key);
        return None;
    }
    Some(value)
}

// Fills in the download server of a signed list and keeps it only when every entry is allowed for the field.
fn signed_list(profile: &Value, key: &str, signed: Option<&Value>) -> Option<Vec<String>> {
    let items = signed?.as_array()?;
    let filled: Option<Vec<String>> = items
        .iter()
        .map(|item| Some(with_region(profile, item.as_str()?.trim().to_string())))
        .collect();
    let allowed = |values: &Vec<String>| {
        !values.is_empty()
            && values.iter().all(|value| crate::backend::system::remote_config::endpoint_allowed(key, value))
    };
    let kept = filled.filter(allowed);
    if kept.is_none() {
        crate::backend::system::remote_config::note_refused_endpoint(profile_id(profile), key);
    }
    kept
}

// Returns a text field of the profile with the chosen download server filled in, or nothing when it is empty.
pub fn endpoint(profile: &Value, key: &str) -> Option<String> {
    if let Some(value) = signed_text(profile, key, signed_endpoint(profile, key).as_ref()) {
        return Some(value);
    }
    Some(profile_str(profile, key)).filter(|value| !value.is_empty()).map(|value| with_region(profile, value.into()))
}

// Returns a text field of the profile with the download server filled in, or an error naming the game when missing.
pub fn required_endpoint(profile: &Value, key: &str) -> Result<String, String> {
    endpoint(profile, key).ok_or_else(|| format!("{} is missing its {key} setting.", display_name(profile)))
}

// Returns a list field of the profile with the download server filled in, without empty entries.
pub fn endpoint_list(profile: &Value, key: &str) -> Vec<String> {
    if let Some(values) = signed_list(profile, key, signed_endpoint(profile, key).as_ref()) {
        return values;
    }
    profile
        .get(key)
        .and_then(string_array)
        .unwrap_or_default()
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(|value| with_region(profile, value))
        .collect()
}

// Returns the game's display name, or an empty string when it has none.
pub fn display_name(profile: &Value) -> &str {
    profile["displayName"].as_str().unwrap_or("")
}

// Returns the profile's id, falling back to the default game id.
pub fn profile_id(profile: &Value) -> &str {
    profile["id"].as_str().unwrap_or(DEFAULT_GAME_ID)
}

// Returns the file name of the game's main executable.
pub fn executable_name(profile: &Value) -> &str {
    profile["executableName"].as_str().unwrap_or("")
}

// Returns the Unity data folder that sits beside the executable.
pub fn data_dir(install_path: &Path, executable_name: &str) -> PathBuf {
    install_path.join(format!("{}_Data", executable_name.trim_end_matches(".exe")))
}

// Returns a folder name safe for Windows, made from the game's display name or id.
pub fn install_folder_name(profile: &Value) -> String {
    let name = display_name(profile);
    let name = if name.is_empty() {
        profile_id(profile)
    } else {
        name
    };
    name.chars()
        .filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect::<String>()
        .trim()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string()
}

pub const DEFAULT_MAX_PATH_TAIL: usize = 160;

// Returns how many path characters the game needs below its folder, with a default.
pub fn max_path_tail(profile: &Value) -> usize {
    profile
        .get("maxPathTail")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_PATH_TAIL)
}

// Returns the name of the game's real client process, falling back to its executable.
pub fn client_process_name(profile: &Value) -> &str {
    profile
        .get("clientProcessName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| executable_name(profile))
}

// Returns the default resource quality, only for games that offer quality choices.
pub fn resource_quality_default(profile: &Value) -> Option<&str> {
    profile.get("resourceQualityArgs")?;
    profile.get("resourceQualityDefault").and_then(Value::as_str)
}

// Returns the path parts of the file that marks a game's install root, if it has one.
pub fn install_root_marker(profile: &Value) -> Option<Vec<String>> {
    string_array(profile.get("installRootMarker")?)
}

// Returns the helper processes that should close together with the game.
pub fn exit_companions(profile: &Value) -> Vec<String> {
    profile
        .get("exitCompanions")
        .and_then(string_array)
        .unwrap_or_default()
}

// Returns the name of the process the game must be launched from, if any.
pub fn launch_parent(profile: &Value) -> Option<&str> {
    profile.get("launchParent")?.as_str().filter(|name| !name.is_empty())
}

pub struct FrontEnd {
    pub ready_log: Vec<String>,
    pub ready_line: String,
    pub button: String,
}

// Returns the game's front end settings when the given executable is its own front end.
pub fn front_end(profile: &Value, executable: &std::path::Path) -> Option<FrontEnd> {
    let spec = profile.get("frontEnd")?;
    let file_name = executable.file_name()?.to_str()?;
    if !file_name.eq_ignore_ascii_case(executable_name(profile)) {
        return None;
    }
    let text = |key: &str| {
        spec.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Some(FrontEnd {
        ready_log: spec.get("readyLog").and_then(string_array)?,
        ready_line: text("readyLine")?,
        button: text("button")?,
    })
}

pub struct LaunchCandidate {
    pub parts: Vec<String>,
    pub args: Vec<String>,
}

// Lists the executables to try at launch, with the main executable as the fallback.
pub fn launch_candidates(profile: &Value) -> Vec<LaunchCandidate> {
    if let Some(list) = profile.get("launchCandidates").and_then(Value::as_array) {
        let candidates: Vec<LaunchCandidate> = list
            .iter()
            .filter_map(|entry| {
                Some(LaunchCandidate {
                    parts: string_array(entry.get("path")?)?,
                    args: entry.get("args").and_then(string_array).unwrap_or_default(),
                })
            })
            .collect();
        if !candidates.is_empty() {
            return candidates;
        }
    }

    vec![LaunchCandidate {
        parts: vec![executable_name(profile).to_string()],
        args: Vec::new(),
    }]
}

// Returns the game's mod settings, or nothing when it has no mod support.
pub fn mod_config(profile: &Value) -> Option<&Value> {
    profile.get("mods").filter(|v| v.is_object())
}

// Returns the mod loader variant the game uses, if any.
pub fn mod_variant(profile: &Value) -> Option<&str> {
    mod_config(profile)?.get("variant")?.as_str()
}

// Returns how the mod loader attaches to the game, defaulting to hook.
pub fn mod_loader_mode(profile: &Value) -> &str {
    mod_config(profile)
        .and_then(|m| m.get("loaderMode"))
        .and_then(Value::as_str)
        .unwrap_or("hook")
}

// Returns the launch arguments that force DX11 when mods are on.
pub fn mod_force_dx11_args(profile: &Value) -> Vec<String> {
    mod_config(profile)
        .and_then(|m| m.get("forceDx11Args"))
        .and_then(string_array)
        .unwrap_or_default()
}

// Returns the game's GameBanana id, if it has one.
pub fn mod_gamebanana_id(profile: &Value) -> Option<u64> {
    mod_config(profile)?.get("gameBananaId")?.as_u64()
}

// Lists the mod loader ini values the game needs, as section, key and value text.
pub fn mod_ini_defaults(profile: &Value) -> Vec<(String, String, String)> {
    let Some(Value::Object(sections)) = mod_config(profile).and_then(|m| m.get("modIniDefaults"))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (section, keys) in sections {
        let Value::Object(keys) = keys else {
            continue;
        };
        for (key, value) in keys {
            let text = match value {
                Value::String(s) => s.clone(),
                Value::Bool(b) => u8::from(*b).to_string(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            out.push((section.clone(), key.clone(), text));
        }
    }
    out
}

// Tells whether the game's mod support is marked experimental.
pub fn mod_is_experimental(profile: &Value) -> bool {
    mod_config(profile)
        .and_then(|m| m.get("experimental"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

// Tells whether the game runs on Unity, which takes the window size and mode as launch arguments.
pub fn is_unity(profile: &Value) -> bool {
    shader_profile(profile).is_some_and(|shaders| shaders.engine == Engine::Unity)
}

// Returns the frame rate the game's own settings can be raised to, or nothing when it has no such option.
pub fn frame_rate_setting(profile: &Value) -> Option<u32> {
    profile.get("fpsSetting").and_then(Value::as_u64).and_then(|fps| u32::try_from(fps).ok())
}

// Reads a JSON array of strings, treating an empty array as missing.
fn string_array(v: &Value) -> Option<Vec<String>> {
    let arr = v.as_array()?;
    if arr.is_empty() {
        return None;
    }
    Some(
        arr.iter()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect(),
    )
}

// ------------ Game Paths ------------
// Where a game really lives from the folder someone picked, the Windows path length budget, and the places Peebify
// offers to install a game into, best first.

// ------------ Game Path Checks ------------
// Figures out where a game really lives from the folder someone picked, looking a few levels in each direction for its executable, and decides if that folder is acceptable.
// It also holds the Windows path length budget, since some games break when installed too deep.

pub struct Validation {
    pub is_valid: bool,
    pub error: Option<String>,
    pub resolved_path: Option<String>,
}

impl Validation {
    // Builds a failed check carrying the given error.
    fn invalid(error: impl Into<String>) -> Self {
        Self {
            is_valid: false,
            error: Some(error.into()),
            resolved_path: None,
        }
    }
}

// Returns the absolute form of a path, or the path itself when that fails.
fn resolve(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

const WALK_DIR_BUDGET: usize = 5_000;
const WHOLE_DRIVE: &str = "Pick the game's own folder, not a whole drive.";

// Tells whether the path is the root of a whole drive.
fn is_volume_root(path: &Path) -> bool {
    resolve(path).parent().is_none()
}

// Tells whether a folder is hidden, a system folder or the Windows folder, which searches skip.
fn skipped_dir(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    if entry
        .metadata()
        .is_ok_and(|m| m.file_attributes() & HIDDEN_OR_SYSTEM != 0)
    {
        return true;
    }
    std::env::var_os("SystemRoot")
        .is_some_and(|root| entry.path().as_os_str().eq_ignore_ascii_case(&root))
}

// Lists a folder's searchable subfolders, or nothing once the shared search budget runs out.
fn subdirs(dir: &Path, budget: &mut usize) -> Option<Vec<PathBuf>> {
    if *budget == 0 {
        return None;
    }
    *budget -= 1;
    Some(
        std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false) && !skipped_dir(e))
            .map(|e| e.path())
            .collect(),
    )
}

// Finds the folder holding the executable, searching the picked folder and a few levels below it.
pub fn find_game_install_root(
    game_path: &Path,
    executable_name: &str,
    max_depth: u32,
) -> Option<PathBuf> {
    if executable_name.is_empty() {
        return None;
    }
    if game_path.join(executable_name).exists() {
        return Some(game_path.to_path_buf());
    }
    if is_volume_root(game_path) {
        return None;
    }

    fn walk(
        dir: &Path,
        exe: &str,
        depth: u32,
        max_depth: u32,
        budget: &mut usize,
    ) -> Option<PathBuf> {
        if depth > max_depth {
            return None;
        }
        let entries = subdirs(dir, budget)?;

        for sub in &entries {
            if sub.join(exe).exists() {
                return Some(sub.clone());
            }
        }
        for sub in &entries {
            if let Some(found) = walk(sub, exe, depth + 1, max_depth, budget) {
                return Some(found);
            }
        }
        None
    }

    let mut budget = WALK_DIR_BUDGET;
    walk(game_path, executable_name, 1, max_depth, &mut budget)
}

// Finds the install root by its marker file, looking up through the parents and then down.
pub fn find_install_root_by_marker(
    game_path: &Path,
    marker_parts: &[String],
    max_depth: u32,
) -> Option<PathBuf> {
    if marker_parts.is_empty() {
        return None;
    }

    let marker_exists = |root: &Path| {
        let mut p = root.to_path_buf();
        for part in marker_parts {
            p.push(part);
        }
        p.exists()
    };

    let mut dir = resolve(game_path);
    for _ in 0..5 {
        if marker_exists(&dir) {
            return Some(dir);
        }
        match dir.parent() {
            Some(parent) if parent != dir => dir = parent.to_path_buf(),
            _ => break,
        }
    }

    if is_volume_root(game_path) {
        return None;
    }

    fn walk(
        dir: &Path,
        depth: u32,
        max_depth: u32,
        marker_exists: &dyn Fn(&Path) -> bool,
        budget: &mut usize,
    ) -> Option<PathBuf> {
        if depth > max_depth {
            return None;
        }
        if marker_exists(dir) {
            return Some(dir.to_path_buf());
        }
        if depth == max_depth {
            return None;
        }
        for sub in subdirs(dir, budget)? {
            if let Some(found) = walk(&sub, depth + 1, max_depth, marker_exists, budget) {
                return Some(found);
            }
        }
        None
    }

    let mut budget = WALK_DIR_BUDGET;
    walk(&resolve(game_path), 0, max_depth, &marker_exists, &mut budget)
}

// Returns the first launch executable that exists and its arguments, else the first candidate.
pub fn resolve_launch(install_root: &Path, profile: &Value) -> (PathBuf, Vec<String>) {
    let candidates = launch_candidates(profile);
    let joined = |candidate: &LaunchCandidate| {
        candidate
            .parts
            .iter()
            .fold(install_root.to_path_buf(), |p, part| p.join(part))
    };
    for candidate in &candidates {
        let path = joined(candidate);
        if path.exists() {
            return (path, candidate.args.clone());
        }
    }
    match candidates.first() {
        Some(first) => (joined(first), first.args.clone()),
        None => (
            install_root.join(executable_name(profile)),
            Vec::new(),
        ),
    }
}

// Returns the path of the executable a launch would start.
pub fn launch_executable_path(install_root: &Path, profile: &Value) -> PathBuf {
    resolve_launch(install_root, profile).0
}

pub const WINDOWS_MAX_PATH: usize = 259;

// Returns the longest install folder path the game can use under the Windows limit.
pub fn max_install_root_len(profile: &Value) -> usize {
    WINDOWS_MAX_PATH.saturating_sub(max_path_tail(profile))
}

// Tells whether the folder is short enough for the game's path budget.
pub fn fits_path_budget(root: &Path, profile: &Value) -> bool {
    root_len(root) <= max_install_root_len(profile)
}

// Returns a folder path's length in UTF-16 characters, ignoring trailing slashes.
pub(crate) fn root_len(root: &Path) -> usize {
    root.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .encode_utf16()
        .count()
}

// Explains how far a folder is over the game's path budget, or nothing when it fits.
pub fn path_budget_error(root: &Path, profile: &Value) -> Option<String> {
    let limit = max_install_root_len(profile);
    let len = root_len(root);
    if len <= limit {
        return None;
    }
    Some(format!(
        "This folder is {} character{} too deep for {}. Windows limits the game to {WINDOWS_MAX_PATH}-character paths, and {} needs {} of those for the files it writes itself, so its folder has to be at most {limit} characters long (this one is {len}). Pick a shorter folder, such as one directly off C:\\.",
        len - limit,
        if len - limit == 1 { "" } else { "s" },
        display_name(profile),
        display_name(profile),
        max_path_tail(profile),
    ))
}

// Checks a picked folder for the game and gives back the real install root when it differs.
pub fn validate_game_path_for_profile(game_path: &str, profile: &Value) -> Validation {
    if game_path.is_empty() {
        return Validation::invalid("No path provided.");
    }
    let picked = Path::new(game_path);

    if let Some(marker) = install_root_marker(profile) {
        let Some(install_root) = find_install_root_by_marker(picked, &marker, 4) else {
            return Validation::invalid(if is_volume_root(picked) {
                WHOLE_DRIVE.to_string()
            } else {
                format!("Could not find {} game files in this folder or its parents.", display_name(profile))
            });
        };
        let launch_exe = launch_executable_path(&install_root, profile);
        if !launch_exe.exists() {
            let base = launch_exe
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            return Validation::invalid(format!(
                "\"{base}\" not found under the detected install folder."
            ));
        }
        let selected = resolve(picked);
        let resolved = resolve(&install_root);
        return Validation {
            is_valid: true,
            error: None,
            resolved_path: (resolved != selected)
                .then(|| install_root.to_string_lossy().to_string()),
        };
    }

    let exe = executable_name(profile);
    let Some(resolved) = find_game_install_root(picked, exe, 4) else {
        return Validation::invalid(if is_volume_root(picked) {
            WHOLE_DRIVE.to_string()
        } else {
            format!("\"{exe}\" not found in this folder or its subfolders.")
        });
    };
    let resolved_str = resolved.to_string_lossy().to_string();
    Validation {
        is_valid: true,
        error: None,
        resolved_path: (resolved_str != game_path).then_some(resolved_str),
    }
}

// ------------ Default Install Folders ------------
// The places Peebify offers to install a game into, best first, and whether a game already sits in one of them.
pub(crate) const GAMES_DIR_NAME: &str = "games";

// Returns the launcher's own folder, or the project folder in debug builds.
pub(crate) fn launcher_dir() -> PathBuf {
    if cfg!(debug_assertions) {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default()
    } else {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_default()
    }
}

// Tells whether a folder is inside Program Files or the Windows folder.
pub(crate) fn is_protected_root(dir: &Path) -> bool {
    let protected_roots: Vec<String> = [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "SystemRoot",
        "windir",
    ]
    .iter()
    .filter_map(|var| std::env::var(var).ok())
    .filter(|v| !v.is_empty())
    .map(|v| v.to_lowercase())
    .collect();
    let dir_lower = dir.to_string_lossy().to_lowercase();
    protected_roots
        .iter()
        .any(|root| dir_lower == *root || dir_lower.starts_with(&format!("{root}\\")))
}

// Lists the folders Peebify offers for a new install, those that fit the path budget first.
pub(crate) fn default_install_dirs(profile: &Value) -> Vec<(&'static str, PathBuf)> {
    let folder_name = install_folder_name(profile);

    let mut candidates: Vec<(&'static str, PathBuf)> = Vec::with_capacity(3);

    let dir = launcher_dir();
    if !is_protected_root(&dir) {
        candidates.push(("launcher", dir.join(GAMES_DIR_NAME).join(&folder_name)));
    }

    let home = std::env::var("USERPROFILE").unwrap_or_default();
    if !home.is_empty() {
        candidates.push((
            "user-home",
            Path::new(&home).join("Peebify Games").join(&folder_name),
        ));
    }

    candidates.push(("system-drive", system_drive_games_root().join(&folder_name)));

    candidates.sort_by_key(|(_, dir)| !fits_path_budget(dir, profile));
    candidates
}

// Returns the Peebify Games folder at the root of the system drive.
pub(crate) fn system_drive_games_root() -> PathBuf {
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    Path::new(&format!("{system_drive}\\")).join("Peebify Games")
}

// Finds a valid install of the game in one of the default folders, skipping unfinished fresh installs.
pub(crate) fn install_in_default_dirs(profile: &'static Value) -> Option<String> {
    default_install_dirs(profile)
        .into_iter()
        .find_map(|(_, dir)| {
            if !dir.is_dir() {
                return None;
            }
            let picked = dir.to_string_lossy().to_string();
            let validation = validate_game_path_for_profile(&picked, profile);
            if !validation.is_valid {
                return None;
            }
            let resolved = validation.resolved_path.unwrap_or(picked);
            if is_unfinished_fresh_install(&dir, Path::new(&resolved)) {
                log::info!(
                    "Startup scan: skipped {resolved} because a fresh install there never finished."
                );
                return None;
            }
            Some(resolved)
        })
}

// Tells whether a fresh install that never finished owns the folder or its install root.
pub(crate) fn is_unfinished_fresh_install(dir: &Path, resolved: &Path) -> bool {
    crate::backend::downloads::validator::install_marker_owns_dir(dir) == Some(true)
        || crate::backend::downloads::validator::install_marker_owns_dir(resolved) == Some(true)
}

// ------------ Game Regions ------------
// The other regions of a game, each its own library entry built from its base game's profile with the region's own
// values on top. A region is offered once every endpoint it needs is known.

pub const REGIONAL_IDS: [&str; 20] = [
    "genshin-cn",
    "hsr-cn",
    "zzz-cn",
    "hi3-cn",
    "hi3-sea",
    "hi3-jp",
    "hi3-kr",
    "hi3-tw",
    "petitplanet-cn",
    "wuwa-cn",
    "pgr-cn",
    "nte-cn",
    "endfield-cn",
    "arknights-cn",
    "arknights-jp",
    "arknights-kr",
    "re1999-jp",
    "re1999-kr",
    "gf2-cn",
    "gf2-haoplay",
];

const HYP_CN_API_URL: &str = "https://hyp-api.mihoyo.com/hyp/hyp-connect/api";
const HYP_CN_LAUNCHER_ID: &str = "jGHBHlcOq1";
const CN_BUILD_URL: &str = "https://downloader-api.mihoyo.com/downloader/sophon_chunk/api/getBuild";
const CN_PATCH_BUILD_URL: &str = "https://downloader-api.mihoyo.com/downloader/sophon_chunk/api/getPatchBuild";
const KURO_CN_INDEX: &str = "https://prod-cn-alicdn-gamestarter.kurogame.com/launcher/game";
const HG_CN_API: &str = "https://launcher.hypergryph.com/api/proxy";
const HG_CN_LAUNCHER_APP_CODE: &str = "abYeZZ16BPluCFyT";
const NTE_GAME_EXE: [&str; 6] = ["Client", "WindowsNoEditor", "HT", "Binaries", "Win64", "HTGame.exe"];

// Returns what a HoYoverse China region sets over its base game: the China HoYoPlay launcher and its own game.
fn hoyo_cn(name: &str, (biz, game_id): (&str, &str), exe: &str, settings: Value) -> Value {
    json!({
        "displayName": name,
        "region": "cn",
        "overrideFamily": "hoyoplay-cn",
        "hypApiUrl": HYP_CN_API_URL,
        "hypLauncherId": HYP_CN_LAUNCHER_ID,
        "buildUrl": CN_BUILD_URL,
        "patchBuildUrl": CN_PATCH_BUILD_URL,
        "hypLanguage": "zh-cn",
        "hoyoBiz": biz,
        "hoyoGameId": game_id,
        "executableName": exe,
        "clientProcessName": exe,
        "unitySettings": settings,
        "steamAppId": null,
        "steamAppIdFiles": null,
        "regionNeeds": ["hoyoBiz", "hypLauncherId", "buildUrl"]
    })
}

// Returns what a Honkai Impact 3rd region on the global HoYoPlay launcher sets over the global game: its own game id.
fn hi3_global_api(name: &str, region: &str, game_id: &str, registry: &str) -> Value {
    json!({
        "displayName": name,
        "region": region,
        "hoyoGameId": game_id,
        "unitySettings": { "registry": registry, "screen": "isFullscreen" },
        "steamAppId": null,
        "regionNeeds": ["hoyoBiz", "hoyoGameId"]
    })
}

// Returns what any other region sets over its base game: its name and region, no Steam copy, and its own values.
fn regional(name: &str, region: &str, needs: &[&str], own: Value) -> Value {
    let patch = json!({
        "displayName": name,
        "region": region,
        "steamAppId": null,
        "steamAppIdFiles": null,
        "regionNeeds": needs
    });
    with_own(patch, own)
}

// Adds a region's own values to a patch, keeping each null so that it still removes the base game's field.
fn with_own(mut patch: Value, own: Value) -> Value {
    if let (Some(fields), Value::Object(own)) = (patch.as_object_mut(), own) {
        fields.extend(own);
    }
    patch
}

// Returns what a Kuro Games China region sets over its base game: its own launcher index, which lists its own CDNs.
fn kuro_cn(name: &str, index: &str) -> Value {
    let own = json!({ "gameConfigUrl": format!("{KURO_CN_INDEX}/{index}/index.json"), "extraMirrors": null });
    regional(name, "cn", &["gameConfigUrl"], own)
}

// Returns what a Hypergryph China entry sets over its base game: the China launcher API with the official channel.
fn hypergryph_cn(name: &str, app_code: &str, own: Value) -> Value {
    let patch = json!({
        "installMode": "hypergryph",
        "hgApiUrl": format!("{HG_CN_API}/batch_proxy"),
        "hgWebApiUrl": format!("{HG_CN_API}/web/batch_proxy"),
        "hgAppCode": app_code,
        "hgChannel": "1",
        "hgSubChannel": "1",
        "hgSeq": "3",
        "hgLanguage": "zh-cn",
        "hgLauncherAppCode": HG_CN_LAUNCHER_APP_CODE,
        "newsFromBase": true
    });
    regional(name, "cn", &["hgApiUrl", "hgAppCode"], with_own(patch, own))
}

// Returns what an Arknights region on Yostar's launcher API sets over the global game: its own API host and tag.
fn yostar_region(name: &str, region: &str, tag: &str) -> Value {
    let own = json!({
        "ysApiUrl": format!("https://api-launcher-{region}.yo-star.com"),
        "ysGameTag": tag,
        "newsFromBase": true
    });
    regional(name, region, &["ysApiUrl", "ysGameTag"], own)
}

// Returns what a Reverse: 1999 region sets over the global game: its own game, channel and sub-channel ids.
fn bluepoch_region(name: &str, region: &str, (game_id, channel, sub_channel): (&str, u32, &str), own: Value) -> Value {
    let patch = json!({
        "bpGameId": game_id,
        "bpChannelId": channel,
        "bpSubChannelId": sub_channel,
        "newsFromBase": true
    });
    regional(name, region, &["bpGameId"], with_own(patch, own))
}

// Returns each regional entry's id, base game and the values it sets over the base game's profile.
fn region_table() -> [(&'static str, &'static str, Value); 20] {
    [
        (
            "genshin-cn",
            "genshin",
            hoyo_cn(
                "Genshin Impact CN",
                ("hk4e_cn", "1Z8W5NHUQb"),
                "YuanShen.exe",
                json!({ "registry": "Software\\miHoYo\\原神", "screen": "isFullscreen" }),
            ),
        ),
        (
            "hsr-cn",
            "hsr",
            hoyo_cn(
                "Honkai: Star Rail CN",
                ("hkrpg_cn", "64kMb5iAWu"),
                "StarRail.exe",
                json!({ "registry": "Software\\miHoYo\\崩坏：星穹铁道", "fps": "graphicsModel" }),
            ),
        ),
        (
            "zzz-cn",
            "zzz",
            hoyo_cn(
                "Zenless Zone Zero CN",
                ("nap_cn", "x6znKlJ0xK"),
                "ZenlessZoneZero.exe",
                json!({ "registry": "Software\\miHoYo\\绝区零", "screen": "fullscreenMode" }),
            ),
        ),
        (
            "hi3-cn",
            "hi3",
            hoyo_cn(
                "Honkai Impact 3rd CN",
                ("bh3_cn", "osvnlOc0S8"),
                "BH3.exe",
                json!({ "registry": "Software\\miHoYo\\崩坏3", "screen": "isFullscreen" }),
            ),
        ),
        (
            "hi3-sea",
            "hi3",
            hi3_global_api("Honkai Impact 3rd SEA", "sea", "bxPTXSET5t", "Software\\miHoYo\\Honkai Impact 3"),
        ),
        ("hi3-jp", "hi3", hi3_global_api("Honkai Impact 3rd JP", "jp", "g0mMIvshDb", "Software\\miHoYo\\崩壊3rd")),
        ("hi3-kr", "hi3", hi3_global_api("Honkai Impact 3rd KR", "kr", "uxB4MC7nzC", "Software\\miHoYo\\붕괴3rd")),
        ("hi3-tw", "hi3", hi3_global_api("Honkai Impact 3rd TW", "tw", "wkE5P5WsIf", "Software\\miHoYo\\崩壊3rd")),
        (
            "petitplanet-cn",
            "petitplanet",
            hoyo_cn(
                "Petit Planet CN",
                ("hyg_cn", "ERYDdvf0w8"),
                "PetitPlanet.exe",
                json!({ "registry": "Software\\miHoYo\\星布谷地", "screen": "fullscreenMode" }),
            ),
        ),
        ("wuwa-cn", "wuwa", kuro_cn("Wuthering Waves CN", "10003_oLNgHF1CESo51DGHN2odtp40e3oI1HfZ/G152/official")),
        ("pgr-cn", "pgr", kuro_cn("Punishing: Gray Raven CN", "G148/10012_RnIUKs3r59Csliu3N0rl5uRWWBOFDaJL")),
        (
            "nte-cn",
            "nte",
            regional(
                "Neverness to Everness CN",
                "cn",
                &["nteAppId"],
                json!({
                    "nteResUrls": ["https://yhcdn1.wmupd.com/clientRes", "https://yhcdn2.wmupd.com/clientRes"],
                    "nteLauncherUrls": null,
                    "nteAppId": "1289",
                    "launchCandidates": [{ "path": NTE_GAME_EXE }],
                    "executableName": "HTGame.exe",
                    "exitCompanions": null,
                    "frontEnd": null
                }),
            ),
        ),
        ("endfield-cn", "endfield", hypergryph_cn("Arknights: Endfield CN", "6LL0KJuqHBVz33WK", json!({}))),
        (
            "arknights-cn",
            "arknights",
            hypergryph_cn(
                "Arknights CN",
                "GzD1CpaWgmSq1wew",
                json!({
                    "ysApiUrl": null,
                    "ysGameTag": null,
                    "ysLauncherVersion": null,
                    "ysSignKey": null,
                    "ysNewsUrl": null,
                    "ysNewsApi": null
                }),
            ),
        ),
        ("arknights-jp", "arknights", yostar_region("Arknights JP", "jp", "Arknights_JP")),
        ("arknights-kr", "arknights", yostar_region("Arknights KR", "kr", "Arknights_KR")),
        ("re1999-jp", "re1999", bluepoch_region("Reverse: 1999 JP", "jp", ("70001", 300, "6002"), json!({}))),
        (
            "re1999-kr",
            "re1999",
            bluepoch_region("Reverse: 1999 KR", "kr", ("90001", 202, "6004"), json!({ "extraMirrors": null })),
        ),
        (
            "gf2-cn",
            "gf2",
            regional(
                "Girls' Frontline 2: Exilium CN",
                "cn",
                &["gf2ConfigUrl"],
                json!({ "gf2ConfigUrl": "https://gf2-zoneinfo.sunborngame.com/flexible_config?version=1.0.2" }),
            ),
        ),
        (
            "gf2-haoplay",
            "gf2",
            regional(
                "Girls' Frontline 2: Exilium Haoplay",
                "haoplay",
                &["gf2ConfigUrl"],
                json!({
                    "gf2ConfigUrl": "https://gf2-launcher-{region}.haoplay.com/flexible_config?version=1.0.2",
                    "serverRegions": ["asia", "jp", "kr"]
                }),
            ),
        ),
    ]
}

// Lays the patch over the profile: a null removes a field, an object merges into an object, anything else replaces.
fn merge(target: &mut Map<String, Value>, patch: &Value) {
    for (key, value) in patch.as_object().into_iter().flatten() {
        match (value, target.get_mut(key)) {
            (Value::Null, _) => {
                target.remove(key);
            }
            (Value::Object(_), Some(Value::Object(inner))) => merge(inner, value),
            _ => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

// Adds every regional entry to the profile table, each a copy of its base game's profile with its own values on top.
fn add_regions(table: &mut Value) {
    for (id, base, patch) in region_table() {
        let Some(Value::Object(mut profile)) = table.get(base).cloned() else {
            continue;
        };
        merge(&mut profile, &patch);
        profile.insert("baseGame".to_string(), json!(base));
        table[id] = Value::Object(profile);
    }
}

// Returns the game a regional entry was made from, or the game's own id when it is not a regional entry.
pub fn base_id(profile: &Value) -> &str {
    match profile_str(profile, "baseGame") {
        "" => profile_id(profile),
        base => base,
    }
}

// Tells whether a game belongs in lists of games: a main game always, a regional entry once it is in the library.
pub fn listed(id: &str, visible: &Value) -> bool {
    !REGIONAL_IDS.contains(&id) || visible.as_array().is_some_and(|shown| shown.iter().any(|entry| entry == id))
}

// Tells whether every endpoint a regional entry needs is known, so it can be offered.
pub fn region_ready(profile: &Value) -> bool {
    profile
        .get("regionNeeds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .all(|key| endpoint(profile, key).is_some())
}

// Lists the regional entries that can be chosen now.
pub fn ready_regions() -> Vec<&'static str> {
    REGIONAL_IDS.iter().copied().filter(|id| known_profile(id).is_some_and(region_ready)).collect()
}

// Answers get-game-regions with the regional entries whose endpoints are known.
pub(crate) async fn get_game_regions(_app: &App, _args: &[Value]) -> Result<Value, String> {
    Ok(ok_with(json!({ "ready": ready_regions() })))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::{executable_name, profile, profile_id, GAME_IDS, *};

    // ------------ Game Regions Tests ------------

    #[test]
    fn every_regional_entry_is_a_known_game_built_from_its_base() {
        for (id, base, _) in region_table() {
            assert!(GAME_IDS.contains(&id), "{id}");
            let regional = profile(id);
            assert_eq!(profile_id(regional), id);
            assert_eq!(base_id(regional), base);
            assert_eq!(regional["wallpaperSlug"], profile(base)["wallpaperSlug"], "{id} shares its base's art");
            if id != "arknights-cn" {
                assert_eq!(regional["installMode"], profile(base)["installMode"], "{id} keeps its base's publisher");
            }
            assert!(!profile_str(regional, "region").is_empty(), "{id}");
            assert!(regional.get("steamAppId").is_none(), "{id} has no Steam copy");
            assert_ne!(regional["displayName"], profile(base)["displayName"], "{id} installs to its own folder");
        }
        assert_eq!(base_id(profile("genshin")), "genshin");
        assert_eq!(profile_str(profile("genshin"), "region"), "");
        assert_eq!(executable_name(profile("genshin-cn")), "YuanShen.exe");
        assert_eq!(profile("hi3-sea")["mods"], profile("hi3")["mods"]);
    }

    #[test]
    fn a_region_is_offered_only_once_its_endpoints_are_known() {
        for id in REGIONAL_IDS {
            assert!(region_ready(profile(id)), "{id} is built in");
        }
        assert!(!region_ready(&json!({ "regionNeeds": ["hoyoBiz"], "hoyoBiz": "" })));
        assert!(region_ready(profile("genshin")), "a main entry needs nothing");
        assert!(ready_regions().iter().all(|id| REGIONAL_IDS.contains(id)));
    }

    #[test]
    fn the_built_in_regions_carry_their_own_launcher_game_and_settings_key() {
        let china = profile("hsr-cn");
        assert_eq!(profile_str(china, "hypLauncherId"), "jGHBHlcOq1");
        assert_eq!(profile_str(china, "hoyoBiz"), "hkrpg_cn");
        assert_eq!(profile_str(china, "hoyoGameId"), "64kMb5iAWu");
        assert!(profile_str(china, "buildUrl").starts_with("https://downloader-api.mihoyo.com/"));
        assert_eq!(china["unitySettings"]["registry"], "Software\\miHoYo\\崩坏：星穹铁道");
        assert_eq!(china["unitySettings"]["fps"], "graphicsModel", "the base game's frame-rate setting is kept");
        assert_eq!(executable_name(profile("genshin-cn")), "YuanShen.exe");
        let japan = profile("hi3-jp");
        assert_eq!(profile_str(japan, "hoyoBiz"), "bh3_global");
        assert_eq!(profile_str(japan, "hoyoGameId"), "g0mMIvshDb");
        assert!(japan.get("hypLauncherId").is_none(), "HI3's regions use the global launcher");
        assert_eq!(profile("hi3-tw")["unitySettings"]["registry"], "Software\\miHoYo\\崩壊3rd");
        let planet = profile("petitplanet-cn");
        assert_eq!((profile_str(planet, "hoyoBiz"), profile_str(planet, "hoyoGameId")), ("hyg_cn", "ERYDdvf0w8"));
        assert_eq!(profile_str(planet, "hypLauncherId"), "jGHBHlcOq1");
        assert_eq!(planet["unitySettings"]["registry"], "Software\\miHoYo\\星布谷地");
        assert_eq!(planet["unitySettings"]["screen"], "fullscreenMode");
        assert_eq!(profile_str(profile("petitplanet"), "hoyoBiz"), "hyg_global");
        assert_eq!(profile("petitplanet")["unitySettings"]["registry"], "Software\\miHoYo\\PetitPlanet");
    }

    #[test]
    fn the_other_publishers_regions_carry_their_own_feeds() {
        assert!(profile_str(profile("wuwa-cn"), "gameConfigUrl").contains("/10003_oLNgHF1CESo51DGHN2odtp40e3oI1HfZ/"));
        assert!(profile("wuwa-cn").get("extraMirrors").is_none(), "the China index lists its own CDNs");
        let nte = profile("nte-cn");
        assert_eq!((profile_str(nte, "nteAppId"), executable_name(nte)), ("1289", "HTGame.exe"));
        assert!(nte.get("nteLauncherUrls").is_none() && nte.get("frontEnd").is_none());
        let arknights = profile("arknights-cn");
        assert_eq!(profile_str(arknights, "installMode"), "hypergryph");
        assert_eq!(profile_str(arknights, "hgAppCode"), "GzD1CpaWgmSq1wew");
        assert!(arknights.get("ysApiUrl").is_none(), "the China build does not use Yostar's API");
        assert_eq!(executable_name(arknights), "Arknights.exe");
        assert_eq!(profile_str(profile("endfield-cn"), "launchParent"), "Games.exe");
        assert_eq!(profile_str(profile("arknights-kr"), "ysApiUrl"), "https://api-launcher-kr.yo-star.com");
        assert_eq!(profile("re1999-kr")["bpChannelId"], 202);
        assert!(profile("re1999-kr").get("extraMirrors").is_none());
        assert_eq!(profile("re1999-jp")["extraMirrors"], profile("re1999")["extraMirrors"]);
        assert!(profile("gf2-haoplay").get("steamAppId").is_none());
    }

    #[test]
    fn a_haoplay_entry_downloads_from_the_server_it_was_set_to() {
        let haoplay = profile("gf2-haoplay");
        assert_eq!(super::server_regions(haoplay), ["asia", "jp", "kr"]);
        let url = |profile| endpoint(profile, "gf2ConfigUrl").unwrap();
        assert_eq!(url(haoplay), "https://gf2-launcher-asia.haoplay.com/flexible_config?version=1.0.2");
        super::set_server_region("gf2-haoplay", "kr");
        assert_eq!(url(haoplay), "https://gf2-launcher-kr.haoplay.com/flexible_config?version=1.0.2");
        super::set_server_region("gf2-haoplay", "us");
        assert!(url(haoplay).contains("-asia."), "a server it does not offer falls back to the default");
        assert_eq!(super::server_region(profile("gf2")), "");
    }

    #[test]
    fn a_signed_value_is_used_only_on_its_publishers_hosts_and_a_refused_one_falls_back() {
        let wuwa = profile("wuwa");
        let moved = json!("https://other-gamestarter.kurogame.com/launcher/index.json");
        let taken = super::signed_text(wuwa, "gameConfigUrl", Some(&moved));
        assert_eq!(taken.as_deref(), moved.as_str());
        assert_eq!(super::signed_text(wuwa, "gameConfigUrl", Some(&json!("https://evil.example/index.json"))), None);
        assert_eq!(super::signed_text(wuwa, "gameConfigUrl", None), None);
        assert!(endpoint(wuwa, "gameConfigUrl").unwrap().contains("prod-alicdn-gamestarter.kurogame.com"));

        let haoplay = profile("gf2-haoplay");
        let filled = super::signed_text(haoplay, "gf2ConfigUrl", Some(&json!("https://gf2-{region}.haoplay.com/c")));
        assert!(filled.is_some_and(|url| !url.contains("{region}")));
        let dna = profile("dna");
        let mixed = json!(["https://pan02-cdn.dna-panstudio.com", "https://cdn.evil.example"]);
        assert_eq!(super::signed_list(dna, "dnaCdns", Some(&mixed)), None);
        let list = super::signed_list(dna, "dnaCdns", Some(&json!(["https://pan02-cdn.dna-panstudio.com"])));
        assert_eq!(list, Some(vec!["https://pan02-cdn.dna-panstudio.com".to_string()]));
    }

    #[test]
    fn a_regional_entry_is_listed_only_once_it_is_in_the_library() {
        assert!(listed("genshin", &Value::Null));
        assert!(!listed("genshin-cn", &json!(["genshin"])));
        assert!(listed("genshin-cn", &json!(["genshin", "genshin-cn"])));
    }

    #[test]
    fn a_patch_removes_merges_and_replaces() {
        let mut target = json!({ "a": 1, "b": { "x": 1, "y": 2 }, "c": [1] }).as_object().cloned().unwrap();
        merge(&mut target, &json!({ "a": null, "b": { "y": 3 }, "c": [2], "d": "" }));
        assert_eq!(Value::Object(target), json!({ "b": { "x": 1, "y": 3 }, "c": [2], "d": "" }));
    }
}

#[cfg(test)]
mod game_profiles_tests {
    use std::path::{Path, PathBuf};

    use super::{fits_path_budget, is_volume_root, max_path_tail, WHOLE_DRIVE, WINDOWS_MAX_PATH, *};

    // ------------ Game Profiles Tests ------------
    // Every profile's install mode, shaders entry and launcher, the default install folders offered and adopted, the
    // games folder the installer spares, and the Windows path length budget.

    #[test]
    fn every_profile_names_a_known_install_mode() {
        for id in GAME_IDS {
            assert_ne!(InstallMode::of(profile(id)), InstallMode::Unknown, "{id}");
        }
        assert_eq!(InstallMode::of(&json!({})), InstallMode::Default);
        assert_eq!(InstallMode::of(&json!({ "installMode": "hoyoplay" })), InstallMode::Unknown);
    }

    #[test]
    fn every_shaders_entry_names_a_known_engine_and_one_source_for_its_graphics_api() {
        let mut games = 0;
        for id in GAME_IDS {
            let profile = profile(id);
            let Some(raw) = profile.get("shaders") else {
                continue;
            };
            games += 1;
            let shaders = shader_profile(profile).unwrap_or_else(|| panic!("{id}'s shaders entry doesn't parse"));
            assert!(matches!(shaders.engine, Engine::Unity | Engine::Unreal), "{id}");
            assert_eq!(raw.get("api").is_some(), shaders.api.is_some(), "{id}'s shaders api is text");
            assert_eq!(raw.get("log").is_some(), shaders.log.is_some(), "{id}'s shaders log is a file name");
            assert!(
                !(shaders.api.is_some() && profile.get("graphicsApiArgs").is_some()),
                "{id} sets both shaders.api and graphicsApiArgs, so shaders.api is never read"
            );
            assert!(
                shaders.api.is_some_and(|api| matches!(api, "dx11" | "dx12" | "vulkan"))
                    || profile.get("graphicsApiArgs").is_some(),
                "{id} names no graphics API, so it would be taken for DirectX 11"
            );
            assert_eq!(
                raw.get("cacheBytesPerItem").is_some(),
                shaders.cache_bytes_per_item.is_some(),
                "{id}'s cacheBytesPerItem is a whole number of bytes"
            );
        }
        assert_eq!(shader_game_ids().count(), games);
        let wuwa = shader_profile(profile("wuwa")).and_then(|shaders| shaders.cache_bytes_per_item);
        assert!(
            wuwa.is_some_and(|bytes| (40_000..50_000).contains(&bytes)),
            "WuWa's raster pipelines measured on NVIDIA"
        );
        let recordable = |id| shader_profile(profile(id)).is_some_and(|shaders| shaders.recorder);
        assert!(!recordable("nte") && !recordable("nte-cn"), "NTE's protection keeps the recorder's hook out");
        assert!(recordable("wuwa") && recordable("gf2") && recordable("petitplanet"), "opt-in, as its siblings");
        assert!(recordable("silverpalace"), "ACE, opt-in with the ban-risk warning as WuWa");
        assert!(shader_profile(&json!({ "shaders": { "engine": "godot" } })).is_none());
        assert!(shader_profile(&json!({ "shaders": {} })).is_none());
        assert!(shader_profile(&json!({})).is_none());
    }

    #[test]
    fn only_the_nte_launcher_is_driven_out_of_sight() {
        let nte = profile("nte");
        let driven = front_end(nte, std::path::Path::new(r"D:\Games\NTE\NTEGlobal\ntegloBALgame.EXE"))
            .expect("NTE's launcher is driven");
        assert_eq!(driven.ready_log.last().map(String::as_str), Some("NTEGlobalGame.log"));
        assert!(!driven.ready_line.is_empty() && !driven.button.is_empty());
        assert!(front_end(
            nte,
            std::path::Path::new(r"D:\Games\NTE\Client\WindowsNoEditor\HT\Binaries\Win64\HTGame.exe")
        )
        .is_none());
        assert!(front_end(profile("wuwa"), std::path::Path::new(r"D:\Games\NTEGlobalGame.exe")).is_none());
    }

    fn dir_for<'a>(dirs: &'a [(&'static str, PathBuf)], kind: &str) -> Option<&'a std::path::Path> {
        dirs.iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, dir)| dir.as_path())
    }

    #[test]
    fn a_game_folder_is_offered_next_to_the_launcher_and_under_the_profile() {
        let dirs = default_install_dirs(profile("wuwa"));

        assert_eq!(dirs.len(), 3, "tests do not run from a protected root");
        assert!(dir_for(&dirs, "launcher")
            .expect("a launcher folder")
            .ends_with(Path::new("games").join("Wuthering Waves")));
        assert!(dir_for(&dirs, "user-home")
            .expect("a profile folder")
            .ends_with(Path::new("Peebify Games").join("Wuthering Waves")));
        assert!(dir_for(&dirs, "system-drive")
            .expect("a drive-root folder")
            .ends_with(Path::new("Peebify Games").join("Wuthering Waves")));
    }

    #[test]
    fn a_name_windows_cannot_use_is_stripped_the_same_way_on_both_sides() {
        let dirs = default_install_dirs(profile("gf2"));

        let launcher = dir_for(&dirs, "launcher").expect("a launcher folder");
        assert!(
            launcher.ends_with(Path::new("games").join("Girls' Frontline 2 Exilium")),
            "unexpected folder: {}",
            launcher.display()
        );
    }

    #[test]
    fn a_game_that_needs_room_is_not_offered_the_deepest_folder_first() {
        let profile = profile("re1999");
        let dirs = default_install_dirs(profile);

        let launcher = dir_for(&dirs, "launcher").expect("a launcher folder");
        if !fits_path_budget(launcher, profile) {
            assert_ne!(
                dirs[0].0,
                "launcher",
                "offered a folder the game cannot write from: {}",
                launcher.display()
            );
        }
        assert!(
            fits_path_budget(dirs[0].1.as_path(), profile),
            "the first choice has no room for the game's own paths: {}",
            dirs[0].1.display()
        );
        assert!(
            dirs.iter().any(|(kind, _)| *kind == "launcher"),
            "detection can no longer find installs next to the launcher"
        );
    }

    #[test]
    fn nothing_is_adopted_from_a_folder_that_holds_no_game() {
        let empty = std::env::temp_dir().join(format!(
            "peebify-detect-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&empty).unwrap();

        let validation = validate_game_path_for_profile(
            &empty.to_string_lossy(),
            profile("wuwa"),
        );

        let _ = std::fs::remove_dir_all(&empty);
        assert!(!validation.is_valid);
    }

    #[test]
    fn only_a_fresh_install_that_never_finished_blocks_adoption() {
        let tmp = crate::backend::system::fs_util::TempDir::new("marker");
        let dir = tmp.path().to_path_buf();
        let nested = dir.join("Game");
        std::fs::create_dir_all(&nested).unwrap();

        assert!(!is_unfinished_fresh_install(&dir, &nested));

        std::fs::write(dir.join(".peebify-install"), r#"{"ownedDir": false}"#).unwrap();
        assert!(!is_unfinished_fresh_install(&dir, &nested));

        std::fs::write(dir.join(".peebify-install"), r#"{"ownedDir": true}"#).unwrap();
        assert!(is_unfinished_fresh_install(&dir, &nested));

        std::fs::remove_file(dir.join(".peebify-install")).unwrap();
        std::fs::write(nested.join(".peebify-install"), r#"{"ownedDir": true}"#).unwrap();
        assert!(is_unfinished_fresh_install(&dir, &nested));

    }

    #[test]
    fn the_games_folder_matches_the_one_the_installer_spares() {
        let installer = include_str!("../../../../installer/src/consts.rs");
        let declared = format!("pub const GAMES_DIR_NAME: &str = \"{GAMES_DIR_NAME}\";");
        assert!(installer.contains(&declared));
    }

    // ------------ Path Budget ------------
    // The Windows path length budget against the path a game failed on, trailing separators and characters outside
    // the BMP, and finding a game below or above the picked folder.

    const RE1999_WORST_TAIL: &str = concat!(
        r"reverse1999_Data\StreamingAssets\PersistentRoot\_tmp1\60001\Windows\",
        r"b506cfbcc5e4cd49f865962da80b7300\",
        "hotupdate_847690_49bb686f5d6b59c49f47158e0c30c633_",
        "7256a44a1d7e5767113affb11ad09e8d.zip",
    );

    #[test]
    fn the_budget_covers_the_path_the_game_actually_failed_on() {
        let profile = profile("re1999");
        let needed = RE1999_WORST_TAIL.len() + 1;
        assert!(
            needed <= max_path_tail(profile),
            "{} needs {needed} characters below its folder, but the budget is {}",
            display_name(profile),
            max_path_tail(profile),
        );
    }

    #[test]
    fn the_folder_that_broke_the_game_is_refused() {
        let profile = profile("re1999");
        let too_deep = Path::new(
            r"C:\Users\Alice\AppData\Local\Programs\Peebify Launcher\games\Reverse 1999",
        );

        assert!(!fits_path_budget(too_deep, profile));
        let message = path_budget_error(too_deep, profile).expect("a reason");
        assert!(message.contains("Reverse: 1999"), "unhelpful: {message}");

        let full = too_deep.join(RE1999_WORST_TAIL);
        assert!(full.to_string_lossy().chars().count() > WINDOWS_MAX_PATH);
    }

    #[test]
    fn a_short_folder_is_accepted_and_has_no_complaint() {
        let profile = profile("re1999");
        let fine = Path::new(r"C:\Users\Alice\Peebify Games\Reverse 1999");

        assert!(fits_path_budget(fine, profile));
        assert!(path_budget_error(fine, profile).is_none());
        assert!(
            fine.join(RE1999_WORST_TAIL)
                .to_string_lossy()
                .chars()
                .count()
                <= WINDOWS_MAX_PATH
        );
    }

    #[test]
    fn a_trailing_separator_does_not_change_the_verdict() {
        let profile = profile("re1999");
        let limit = max_install_root_len(profile);
        let exact = "a".repeat(limit);

        assert!(fits_path_budget(Path::new(&exact), profile));
        assert!(fits_path_budget(Path::new(&format!("{exact}\\")), profile));
        assert!(!fits_path_budget(Path::new(&format!("{exact}a")), profile));
    }

    #[test]
    fn characters_outside_the_bmp_count_as_two_path_units() {
        let profile = profile("re1999");
        let limit = max_install_root_len(profile);
        let ascii = "a".repeat(limit - 1);
        let with_emoji = format!("{ascii}\u{1F600}");

        assert_eq!(root_len(Path::new(&with_emoji)), limit + 1);
        assert!(!fits_path_budget(Path::new(&with_emoji), profile));
        assert!(path_budget_error(Path::new(&with_emoji), profile).is_some());
        assert!(fits_path_budget(Path::new(&format!("{ascii}\u{e9}")), profile));
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_root_is_not_searched_below() {
        assert!(is_volume_root(Path::new(r"C:\")));
        assert!(is_volume_root(Path::new(r"D:\")));
        assert!(is_volume_root(Path::new(r"\\server\share\")));
        assert!(!is_volume_root(Path::new(r"C:\Games")));
        assert!(!is_volume_root(Path::new(r"D:\Games\Wuthering Waves")));

        assert_eq!(find_game_install_root(Path::new(r"C:\"), "no-such-game.exe", 4), None);
        let validation =
            validate_game_path_for_profile(r"C:\", profile("re1999"));
        assert!(!validation.is_valid);
        assert_eq!(validation.error.as_deref(), Some(WHOLE_DRIVE));
    }

    #[test]
    fn a_game_below_the_picked_folder_is_still_found() {
        let root = std::env::temp_dir().join(format!("peebify-locate-{}", uuid::Uuid::new_v4()));
        let game = root.join("Games").join("Game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("game.exe"), b"x").unwrap();

        let found = find_game_install_root(&root, "game.exe", 4);
        let direct = find_game_install_root(&game, "game.exe", 4);
        let too_shallow = find_game_install_root(&root, "game.exe", 1);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(found, Some(game.clone()));
        assert_eq!(direct, Some(game));
        assert_eq!(too_shallow, None);
    }
}
