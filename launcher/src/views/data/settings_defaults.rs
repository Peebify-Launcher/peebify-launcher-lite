// ------------ Settings Defaults ------------
// The default value of each launcher setting as plain strings, so stores can use them without the whole settings
// table.

pub static SETTINGS_DEFAULTS: [(&str, &str); 47] = [
    ("startOnBoot", "false"),
    ("startOnBootAction", "open"),
    ("launchAction", "minimize"),
    ("reopenAfterGameClose", "true"),
    ("closeAction", "close"),
    ("minimizeAction", "minimize"),
    ("rememberWindowState", "true"),
    ("osNotifications", "true"),
    ("peebifyContent", "true"),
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
// The defaults and the settings table name the same settings, each default is one its control can show, the shader
// modes default to one of their modes, and the backend starts a fresh config with the same values.

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::{json, Value};

    use super::*;
    use crate::views::data::settings::{all_settings, Choices, Kind, Setting};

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
