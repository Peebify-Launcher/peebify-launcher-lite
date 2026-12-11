// ------------ Endpoints ------------
// Makes the ed25519 keys that sign the game endpoint list, and signs a list into endpoints-lite.json and its .sig for
// the server's data/launcher-endpoints folder. The launcher checks every key and host against its own built-in lists.

use std::io::Write;
use std::path::PathBuf;

use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha512};

use crate::release_signing::{key_from_pem, key_to_pem, public_key_base64};

const TAG: &str = "endpoints";
const CONFIG_SOURCE: &str = "launcher/src/backend/system/remote_config.rs";
const PROFILES_SOURCE: &str = "launcher/src/backend/library/game_profiles.rs";
const OUTPUT_NAME: &str = "endpoints-lite.json";
const PAYLOAD_VERSION: &str = "peebify-endpoints-v1";
const SCHEMA: u64 = 1;
const DEFAULT_DAYS: i64 = 30;
const MAX_DAYS: i64 = 90;
const MAX_LIST: usize = 16;
const USAGE: &str = "usage: cargo xtask endpoints key [--backup]
       cargo xtask endpoints sign <list.json> [--serial <n>] [--days <1-90>] [--backup] [--out <folder>]";

// Returns where the endpoint signing key, or its backup, lives in the user's .peebify-signing folder.
fn key_file(backup: bool) -> PathBuf {
    let name = if backup { "peebify-lite-endpoints-backup.key" } else { "peebify-lite-endpoints.key" };
    crate::home_dir().join(".peebify-signing").join(name)
}

// Runs the endpoints command: making a key or signing a list.
pub fn main(args: &[String]) {
    match args.first().map(String::as_str) {
        Some("key") => make_key(&args[1..]),
        Some("sign") => sign(&args[1..]),
        _ => crate::fail(TAG, USAGE),
    }
}

// Makes a new endpoint signing key in its own file, refusing when that file exists, and prints its public half.
fn make_key(args: &[String]) {
    if let Some(unknown) = args.iter().find(|a| a.as_str() != "--backup") {
        crate::fail(TAG, &format!("unknown option '{unknown}' (known: --backup)"));
    }
    let backup = !args.is_empty();
    let target = key_file(backup);
    if target.exists() {
        eprintln!("[{TAG}] a key already exists at {}", target.display());
        eprintln!("[{TAG}] It is kept as it is and never replaced.");
        std::process::exit(1);
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).unwrap_or_else(|e| crate::fail(TAG, &format!("no system randomness ({e})")));
    let key = SigningKey::from_bytes(&seed);
    if let Some(dir) = target.parent() {
        let made = std::fs::create_dir_all(dir);
        made.unwrap_or_else(|e| crate::fail(TAG, &format!("could not create {} ({e})", dir.display())));
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .and_then(|mut f| f.write_all(key_to_pem(&key).as_bytes()))
        .unwrap_or_else(|e| crate::fail(TAG, &format!("could not write {} ({e})", target.display())));
    crate::signing_key::restrict_to_current_user(&target);

    let which = if backup { "backup endpoint" } else { "endpoint" };
    println!();
    println!("[{TAG}] {which} signing key written to {}", target.display());
    println!("[{TAG}] It signs only the game endpoint list, never a release. Keep it offline and out of any zip.");
    println!();
    println!("[{TAG}] Public key (base64):");
    println!();
    println!("    {}", public_key_base64(&key.verifying_key()));
    println!();
    let place = if backup { "second" } else { "first" };
    println!("[{TAG}] Put it in ENDPOINT_PUBLIC_KEYS in {CONFIG_SOURCE} ({place}).");
    println!();
}

// Returns the value that follows an option, failing when it is missing.
fn option_value<'a>(args: &'a [String], at: usize, name: &str) -> &'a str {
    args.get(at + 1).map(String::as_str).unwrap_or_else(|| crate::fail(TAG, &format!("{name} needs a value")))
}

// Signs the list in the given file into endpoints-lite.json and its .sig, after checking it as the launcher does.
fn sign(args: &[String]) {
    let (mut input, mut serial, mut days, mut backup, mut out) = (None, None, DEFAULT_DAYS, false, None);
    let mut at = 0;
    while at < args.len() {
        match args[at].as_str() {
            "--serial" => {
                let value = option_value(args, at, "--serial");
                let parsed = value.parse::<u64>();
                serial = Some(parsed.unwrap_or_else(|_| crate::fail(TAG, "--serial takes a whole number")));
                at += 1;
            }
            "--days" => {
                let value = option_value(args, at, "--days");
                days = value.parse::<i64>().unwrap_or_else(|_| crate::fail(TAG, "--days takes a whole number"));
                at += 1;
            }
            "--out" => {
                out = Some(PathBuf::from(option_value(args, at, "--out")));
                at += 1;
            }
            "--backup" => backup = true,
            other if other.starts_with("--") => crate::fail(TAG, &format!("unknown option '{other}'\n{USAGE}")),
            other => input = Some(PathBuf::from(other)),
        }
        at += 1;
    }
    let input = input.unwrap_or_else(|| crate::fail(TAG, USAGE));
    if !(1..=MAX_DAYS).contains(&days) {
        crate::fail(TAG, &format!("--days must be from 1 to {MAX_DAYS}"));
    }
    let now = chrono::Utc::now().timestamp();
    let serial = serial.unwrap_or(now as u64);
    if serial == 0 {
        crate::fail(TAG, "the serial must be above zero");
    }

    let root = crate::repo_root();
    let read = |path: &std::path::Path| {
        let text = std::fs::read_to_string(path);
        text.unwrap_or_else(|e| crate::fail(TAG, &format!("could not read {} ({e})", path.display())))
    };
    let rules = Rules::from_sources(&read(&root.join(CONFIG_SOURCE)), &read(&root.join(PROFILES_SOURCE)));
    let rules = rules.unwrap_or_else(|e| crate::fail(TAG, &e));
    let list: Value = serde_json::from_str(&read(&input))
        .unwrap_or_else(|e| crate::fail(TAG, &format!("{} is not JSON ({e})", input.display())));
    let games = rules.check(&list).unwrap_or_else(|e| crate::fail(TAG, &e));

    let file = key_file(backup);
    let pem = std::fs::read_to_string(&file).unwrap_or_else(|e| {
        crate::fail(TAG, &format!("no endpoint key at {} ({e}). Make one: cargo xtask endpoints key", file.display()))
    });
    let key = key_from_pem(&pem).unwrap_or_else(|e| crate::fail(TAG, &format!("{} is unusable: {e}", file.display())));
    let public = public_key_base64(&key.verifying_key());
    if !rules.keys.contains(&public) {
        let refused = format!("the key {public} is not in ENDPOINT_PUBLIC_KEYS in {CONFIG_SOURCE}, so it is refused");
        crate::fail(TAG, &refused);
    }

    let expires_at = now + days * 24 * 60 * 60;
    let body = body_text(serial, expires_at, games);
    let signature = key.sign(&payload(serial, expires_at, body.as_bytes()));
    let signature = base64::engine::general_purpose::STANDARD.encode(signature.to_bytes());
    if !verifies(&body, &signature, &public) {
        crate::fail(TAG, "the signature does not verify against its own public key");
    }

    let out = out.unwrap_or_else(|| crate::target_dir(&root).join("endpoints"));
    let failed = |path: &std::path::Path, e: std::io::Error| -> ! {
        crate::fail(TAG, &format!("could not write {} ({e})", path.display()))
    };
    std::fs::create_dir_all(&out).unwrap_or_else(|e| failed(&out, e));
    let (body_path, sig_path) = (out.join(OUTPUT_NAME), out.join(format!("{OUTPUT_NAME}.sig")));
    std::fs::write(&body_path, &body).unwrap_or_else(|e| failed(&body_path, e));
    std::fs::write(&sig_path, format!("{signature}\n")).unwrap_or_else(|e| failed(&sig_path, e));

    let expires = chrono::DateTime::from_timestamp(expires_at, 0).unwrap_or_default();
    println!("[{TAG}] serial {serial}, expires {expires}");
    println!("[{TAG}] signed with {public}");
    println!("[{TAG}] wrote {}", body_path.display());
    println!("[{TAG}] wrote {}", sig_path.display());
    println!("[{TAG}] Copy both into the server's data/launcher-endpoints/ folder. Sign again before it expires.");
}

// Builds the exact list text that is signed and served, with the schema, serial and expiry first.
fn body_text(serial: u64, expires_at: i64, games: Map<String, Value>) -> String {
    let body = json!({ "schema": SCHEMA, "serial": serial, "expiresAt": expires_at, "games": games });
    let mut text = serde_json::to_string_pretty(&body).expect("a JSON value always serializes");
    text.push('\n');
    text
}

// Builds the bytes a list signature covers: the format, serial, expiry and the SHA-512 of the list text.
fn payload(serial: u64, expires_at: i64, body: &[u8]) -> Vec<u8> {
    format!("{PAYLOAD_VERSION}\n{serial}\n{expires_at}\n{}", hex::encode(Sha512::digest(body))).into_bytes()
}

// Tells whether the signature covers the list text under the public key.
fn verifies(body: &str, signature: &str, public: &str) -> bool {
    let Ok(list) = serde_json::from_str::<Value>(body) else { return false };
    let (Some(serial), Some(expires_at)) = (list["serial"].as_u64(), list["expiresAt"].as_i64()) else { return false };
    let b64 = base64::engine::general_purpose::STANDARD;
    let key: Option<[u8; 32]> = b64.decode(public).ok().and_then(|k| k.try_into().ok());
    let signature: Option<[u8; 64]> = b64.decode(signature).ok().and_then(|s| s.try_into().ok());
    let (Some(key), Some(signature)) = (key, signature) else { return false };
    VerifyingKey::from_bytes(&key).is_ok_and(|key| {
        key.verify(&payload(serial, expires_at, body.as_bytes()), &Signature::from_bytes(&signature)).is_ok()
    })
}

// Returns the quoted strings of a constant's block in a source file, or an error naming the constant.
fn quoted_block(source: &str, name: &str) -> Result<Vec<Vec<String>>, String> {
    let missing = || format!("could not find {name} in the launcher source");
    let at = source.find(&format!("const {name}")).ok_or_else(missing)?;
    let rest = &source[at..];
    let open = rest.find("= [").or_else(|| rest.find("= &[")).ok_or_else(missing)?;
    let block = &rest[open..open + rest[open..].find("];").ok_or_else(missing)?];
    Ok(block
        .lines()
        .map(|line| line.split('"').skip(1).step_by(2).map(str::to_string).collect::<Vec<String>>())
        .filter(|quoted| !quoted.is_empty())
        .collect())
}

struct Rules {
    keys: Vec<String>,
    hosts: Vec<(String, Vec<String>)>,
    tokens: Vec<String>,
    games: Vec<String>,
}

impl Rules {
    // Reads the launcher's trusted keys, endpoint keys with their hosts, token keys and game ids from its sources.
    fn from_sources(config: &str, profiles: &str) -> Result<Self, String> {
        let flat = |rows: Vec<Vec<String>>| rows.into_iter().flatten().collect::<Vec<String>>();
        let hosts = quoted_block(config, "ENDPOINT_HOSTS")?
            .into_iter()
            .filter_map(|mut row| (row.len() > 1).then(|| (row.remove(0), row)))
            .collect::<Vec<_>>();
        let rules = Self {
            keys: flat(quoted_block(config, "ENDPOINT_PUBLIC_KEYS")?),
            hosts,
            tokens: flat(quoted_block(config, "ENDPOINT_TOKENS")?),
            games: flat(quoted_block(profiles, "GAME_IDS")?),
        };
        if rules.keys.is_empty() || rules.hosts.is_empty() || rules.games.is_empty() {
            return Err(format!("the endpoint rules in {CONFIG_SOURCE} or the game ids could not be read"));
        }
        Ok(rules)
    }

    // Checks a list's games against the rules and returns them, or an error naming the first problem.
    fn check(&self, list: &Value) -> Result<Map<String, Value>, String> {
        let games = list.get("games").and_then(Value::as_object).ok_or("the list needs a \"games\" object")?;
        for (game, values) in games {
            if !self.games.contains(game) {
                return Err(format!("{game} is not a game id the launcher knows"));
            }
            let values = values.as_object().ok_or_else(|| format!("{game} must hold an object of keys"))?;
            for (key, value) in values {
                self.check_value(key, value).map_err(|e| format!("{game}.{key}: {e}"))?;
            }
        }
        Ok(games.clone())
    }

    // Checks one key's value: a short plain token, or https addresses on the key's own hosts.
    fn check_value(&self, key: &str, value: &Value) -> Result<(), String> {
        if self.tokens.iter().any(|token| token == key) {
            let text = value.as_str().ok_or("must be text")?;
            let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
            return match !text.is_empty() && text.len() <= 64 && text.chars().all(plain) {
                true => Ok(()),
                false => Err("must be 1-64 letters, digits, '_', '.' or '-'".into()),
            };
        }
        let hosts = self.hosts.iter().find(|(name, _)| name == key).map(|(_, hosts)| hosts);
        let hosts = hosts.ok_or("is not a key the launcher takes from the list")?;
        let urls: Vec<&str> = match value {
            Value::String(url) => vec![url.as_str()],
            Value::Array(items) if !items.is_empty() && items.len() <= MAX_LIST => {
                items.iter().map(|item| item.as_str().ok_or("lists hold only text")).collect::<Result<_, _>>()?
            }
            _ => return Err(format!("must be an address or a list of 1-{MAX_LIST} addresses")),
        };
        for url in urls {
            let host = https_host(url).ok_or_else(|| format!("{url} is not a plain https address"))?;
            if !hosts.iter().any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}"))) {
                return Err(format!("{url} is not on {}", hosts.join(", ")));
            }
        }
        Ok(())
    }
}

// Returns the lowercase host of a plain https address without login or port, with a {region} slot as letters.
fn https_host(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next()?.replace("{region}", "region").to_ascii_lowercase();
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    (!host.is_empty() && host.chars().all(plain) && !host.starts_with('.')).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Rules {
        Rules {
            keys: vec!["AAA=".into()],
            hosts: vec![("gameConfigUrl".into(), vec!["kurogame.com".into()])],
            tokens: vec!["nteBranch".into()],
            games: vec!["wuwa".into(), "nte".into()],
        }
    }

    #[test]
    fn the_signed_bytes_match_what_the_launcher_checks() {
        let text = String::from_utf8(payload(7, 1_800_000_000, b"{}\n")).unwrap();
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(&lines[..3], ["peebify-endpoints-v1", "7", "1800000000"]);
        assert_eq!(lines[3].len(), 128);
    }

    #[test]
    fn a_signed_list_verifies_and_a_changed_one_does_not() {
        let key = SigningKey::from_bytes(&[9u8; 32]);
        let body = body_text(5, 1_800_000_000, Map::new());
        let signed = key.sign(&payload(5, 1_800_000_000, body.as_bytes()));
        let signature = base64::engine::general_purpose::STANDARD.encode(signed.to_bytes());
        let public = public_key_base64(&key.verifying_key());
        assert!(verifies(&body, &signature, &public));
        assert!(!verifies(&body.replace("\"serial\": 5", "\"serial\": 6"), &signature, &public));
    }

    #[test]
    fn only_known_games_keys_and_hosts_pass() {
        let rules = rules();
        let wuwa = json!({ "gameConfigUrl": "https://prod-alicdn-gamestarter.kurogame.com/x/index.json" });
        let good = json!({ "games": { "wuwa": wuwa, "nte": { "nteBranch": "PC_150" } } });
        assert_eq!(rules.check(&good).unwrap().len(), 2);
        for bad in [
            json!({ "games": { "genshin": {} } }),
            json!({ "games": { "wuwa": { "gameConfigUrl": "https://evil.example/index.json" } } }),
            json!({ "games": { "wuwa": { "gameConfigUrl": "http://prod.kurogame.com/index.json" } } }),
            json!({ "games": { "wuwa": { "gameConfigUrl": "https://a@kurogame.com/" } } }),
            json!({ "games": { "wuwa": { "gameConfigUrl": "https://kurogame.com:8443/" } } }),
            json!({ "games": { "wuwa": { "otherUrl": "https://kurogame.com/" } } }),
            json!({ "games": { "nte": { "nteBranch": "PC 150/../" } } }),
            json!({ "games": [] }),
        ] {
            assert!(rules.check(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_rules_are_read_from_this_repos_launcher() {
        let root = crate::repo_root();
        let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
        let rules = Rules::from_sources(&read(CONFIG_SOURCE), &read(PROFILES_SOURCE)).unwrap();
        assert_eq!(rules.keys.len(), 2);
        let kuro = rules.hosts.iter().find(|(key, _)| key == "gameConfigUrl").map(|(_, hosts)| hosts);
        assert!(kuro.is_some_and(|hosts| hosts.iter().any(|h| h == "kurogame.com")));
        assert!(rules.tokens.iter().any(|t| t == "nteBranch") && rules.games.iter().any(|g| g == "wuwa-cn"));
    }
}
