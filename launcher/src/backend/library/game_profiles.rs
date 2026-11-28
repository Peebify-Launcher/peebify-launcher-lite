// ------------ Game Profiles ------------
// Every supported game's profile: names, executables, download sources, install type, mods and shaders.
// Other files look a game up here by id instead of hardcoding it, and the picked folder is checked here.

use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::backend::system::host::{self, App};

mod lookups;
mod paths;
pub use lookups::{
    client_process_name, data_dir, display_name, executable_name, exit_companions, front_end, install_folder_name,
    install_mode, install_root_marker, is_managed, known_profile, launch_parent, mod_config, mod_force_dx11_args,
    mod_gamebanana_id, mod_ini_defaults, mod_is_experimental, mod_loader_mode, mod_variant, profile, profile_id,
    profile_str, required_str, resource_quality_default, shader_game_ids, shader_profile, Engine, FrontEnd, InstallMode,
    ShaderProfile,
};
pub use paths::{
    find_game_install_root, find_install_root_by_marker, launch_executable_path, max_install_root_len,
    path_budget_error, resolve_launch, validate_game_path_for_profile,
};
pub(crate) use paths::{
    default_install_dirs, install_in_default_dirs, is_protected_root, is_unfinished_fresh_install, launcher_dir,
    root_len, system_drive_games_root, GAMES_DIR_NAME,
};

pub const GAME_IDS: [&str; 16] = [
    "wuwa", "zzz", "hsr", "nte", "endfield", "genshin", "hi3", "pgr", "gf2", "gf1", "re1999", "bd2",
    "arknights", "bluearchive", "dna", "taimanin",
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
    crate::backend::downloads::engine::invalidate_preview(id);
    let _ = app.emit("settings-changed", json!({ "key": key, "value": lang }));
    lang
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
                "shaders": { "engine": "unreal", "admin": true, "cacheBytesPerItem": 46700 },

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
                "shaders": { "engine": "unity", "admin": true },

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
                "shaders": { "engine": "unity", "api": "dx11", "admin": true },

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
                "shaders": { "engine": "unreal", "api": "dx12", "admin": true },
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

                "fpsUnlock": true,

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
            }
        });
        for (id, profile) in table.as_object_mut().expect("the table is an object") {
            profile["id"] = json!(id);
        }
        table
    })
}

#[cfg(test)]
mod path_budget_tests;

#[cfg(test)]
mod tests;
