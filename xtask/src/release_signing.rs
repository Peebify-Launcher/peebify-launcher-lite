// ------------ Release Signing ------------
// Signs the installer with Lite's ed25519 release key (an unencrypted PKCS#8 PEM file) when one is set up, and checks
// that the launcher trusts that key: it must be in RELEASE_PUBLIC_KEYS in the updater.

use std::path::{Path, PathBuf};

use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};

const UPDATER_SOURCE: &str = "launcher/src/backend/system/updater.rs";
const PAYLOAD_VERSION: &str = "peebify-release-v1";
const KEY_ENV: &str = "PEEBIFY_LITE_SIGNING_KEY";
const PEM_BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
const PEM_END: &str = "-----END PRIVATE KEY-----";
const PKCS8_PREFIX: [u8; 16] =
    [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
const ED25519_OID: [u8; 5] = [0x06, 0x03, 0x2b, 0x65, 0x70];
const SEED_HEADER: [u8; 4] = [0x04, 0x22, 0x04, 0x20];

pub const TOOLING_MARKERS: &[&str] = &["PEEBIFY_LITE_SIGNING_KEY", ".peebify-signing", "peebify-lite-release.key", "peebify-lite-endpoints.key"];

// Returns the standard base64 alphabet that keys and signatures use.
fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

// Returns where the signing key lives by default, in the user's .peebify-signing folder.
pub fn default_key_path() -> PathBuf {
    crate::home_dir().join(".peebify-signing").join("peebify-lite-release.key")
}

// Returns where the backup signing key lives, beside the release key in the user's .peebify-signing folder.
pub fn backup_key_path() -> PathBuf {
    crate::home_dir().join(".peebify-signing").join("peebify-lite-release-backup.key")
}

// Returns the key to sign with: the path in the key variable, else the default one.
pub fn key_path() -> PathBuf {
    match std::env::var_os(KEY_ENV).filter(|v| !v.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => default_key_path(),
    }
}

// Builds the message that says no key was found and how to make or point at one.
pub fn missing_key_message(file: &Path) -> String {
    format!(
        "no release signing key at {}\n         Make one with cargo xtask signing-key, or point {KEY_ENV} at an existing key \
         file.",
        file.display()
    )
}

pub struct Fields {
    pub version: String,
    pub filename: String,
    pub size: u64,
    pub sha512_base64: String,
}

// Builds the exact bytes that are signed, which the updater checks the signature against.
pub fn signing_payload(f: &Fields) -> Vec<u8> {
    [PAYLOAD_VERSION, &f.version, &f.filename, &f.size.to_string(), &f.sha512_base64].join("\n").into_bytes()
}

// Reads an ed25519 private key from an unencrypted PKCS#8 PEM, refusing any other kind.
pub fn key_from_pem(text: &str) -> Result<SigningKey, String> {
    let body = text
        .split_once(PEM_BEGIN)
        .and_then(|(_, rest)| rest.split_once(PEM_END))
        .map(|(body, _)| body.split_whitespace().collect::<String>())
        .ok_or("it is not an unencrypted PKCS#8 PEM key (-----BEGIN PRIVATE KEY-----)")?;
    let der = b64().decode(body).map_err(|e| format!("its PEM body is not base64 ({e})"))?;
    let oid = memchr::memmem::find(&der, &ED25519_OID).ok_or("it is not an ed25519 key")?;
    let at = memchr::memmem::find(&der[oid..], &SEED_HEADER).ok_or("it holds no ed25519 private key")?
        + oid
        + SEED_HEADER.len();
    let seed: [u8; 32] =
        der.get(at..at + 32).and_then(|s| s.try_into().ok()).ok_or("its ed25519 private key is cut short")?;
    Ok(SigningKey::from_bytes(&seed))
}

// Writes the private key as an unencrypted PKCS#8 PEM file body.
pub fn key_to_pem(key: &SigningKey) -> String {
    let mut der = PKCS8_PREFIX.to_vec();
    der.extend_from_slice(&key.to_bytes());
    let body = b64().encode(der);
    let lines: Vec<&str> =
        body.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).expect("base64 is ascii")).collect();
    format!("{PEM_BEGIN}\n{}\n{PEM_END}\n", lines.join("\n"))
}

// Loads the release signing key, explaining what to do when it is missing or unusable.
pub fn load_private_key() -> Result<SigningKey, String> {
    let file = key_path();
    if !file.exists() {
        return Err(missing_key_message(&file));
    }
    let text = std::fs::read_to_string(&file)
        .map_err(|e| format!("could not read the release signing key at {} ({e})", file.display()))?;
    key_from_pem(&text)
        .map_err(|e| format!("release signing key at {} is unusable: {e}, expected ed25519", file.display()))
}

// Returns a public key as base64, the form the updater lists it in.
pub fn public_key_base64(key: &VerifyingKey) -> String {
    b64().encode(key.to_bytes())
}

pub struct Signed {
    pub signature: String,
    pub public_key: String,
}

// Signs the release fields and returns the signature with the public key that made it.
pub fn sign_with(key: &SigningKey, fields: &Fields) -> Signed {
    Signed {
        signature: b64().encode(key.sign(&signing_payload(fields)).to_bytes()),
        public_key: public_key_base64(&key.verifying_key()),
    }
}

// Reads the trusted keys from the updater's RELEASE_PUBLIC_KEYS, skipping unset slots.
pub fn trusted_release_keys(source: &str) -> Result<Vec<String>, String> {
    let missing = || format!("could not find RELEASE_PUBLIC_KEYS in {UPDATER_SOURCE}");
    let at = source.find("const RELEASE_PUBLIC_KEYS").ok_or_else(missing)?;
    let rest = &source[at + "const RELEASE_PUBLIC_KEYS".len()..];
    let rest = rest.trim_start().strip_prefix(':').ok_or_else(missing)?;
    let rest = &rest[rest.find('=').ok_or_else(missing)? + 1..];
    let rest = rest.trim_start().strip_prefix("&[").ok_or_else(missing)?;
    let block = &rest[..rest.find("];").ok_or_else(missing)?];
    Ok(block
        .split('"')
        .skip(1)
        .step_by(2)
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty() && !k.ends_with("_UNSET"))
        .collect())
}

// Checks the signing key is one the launcher trusts and that the signature verifies with it.
pub fn check_signed(fields: &Fields, signed: &Signed, trusted: &[String]) -> Result<(), String> {
    if !trusted.contains(&signed.public_key) {
        let list = if trusted.is_empty() { "(none)".to_string() } else { trusted.join(", ") };
        return Err(format!(
            "signing key {} is not in RELEASE_PUBLIC_KEYS ({UPDATER_SOURCE}), so the launcher would reject this \
             release.\n         Trusted keys: {list}\n         Check {KEY_ENV}.",
            signed.public_key
        ));
    }
    let public: [u8; 32] =
        b64().decode(&signed.public_key).ok().and_then(|k| k.try_into().ok()).ok_or("the public key is malformed")?;
    let signature: [u8; 64] =
        b64().decode(&signed.signature).ok().and_then(|s| s.try_into().ok()).ok_or("the signature is malformed")?;
    let verified = VerifyingKey::from_bytes(&public)
        .is_ok_and(|key| key.verify(&signing_payload(fields), &Signature::from_bytes(&signature)).is_ok());
    if !verified {
        return Err("the release signature does not verify against its own public key".into());
    }
    Ok(())
}

pub struct Release {
    pub report: Vec<String>,
    pub sig_path: PathBuf,
}

// Signs the installer, checks the launcher trusts the key and writes the .sig beside the exe.
pub fn sign_installer(root: &Path, exe: &Path, fields: &Fields) -> Result<Release, String> {
    let key = load_private_key()?;
    let signed = sign_with(&key, fields);
    let source = std::fs::read_to_string(root.join(UPDATER_SOURCE))
        .map_err(|e| format!("could not read {UPDATER_SOURCE} ({e})"))?;
    check_signed(fields, &signed, &trusted_release_keys(&source)?)?;

    let mut sig_path = exe.as_os_str().to_owned();
    sig_path.push(".sig");
    let sig_path = PathBuf::from(sig_path);
    std::fs::write(&sig_path, format!("{}\n", signed.signature))
        .map_err(|e| format!("could not write {} ({e})", sig_path.display()))?;
    Ok(Release {
        report: vec![
            "signing key OK: trusted by the launcher and the signature verifies".into(),
            format!("signed with public key: {}", signed.public_key),
            format!("signature written to {}", sig_path.display()),
        ],
        sig_path,
    })
}

// Returns the lines that say how to publish the signed release on GitHub.
pub fn next_steps(version: &str, exe_name: &str) -> [String; 3] {
    [
        format!("Next: publish a GitHub release tagged \"v{version}\" with both {exe_name} and {exe_name}.sig attached."),
        format!("      The signature is bound to version \"{version}\" and to that file name, so keep both exactly as built."),
        "      Mark it as a pre-release only for beta builds; stable launchers skip pre-releases.".into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn throwaway_key() -> SigningKey {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).unwrap();
        SigningKey::from_bytes(&seed)
    }

    fn fields() -> Fields {
        Fields {
            version: "5.3.3".into(),
            filename: "Peebify-Launcher-Lite-Setup-5.3.3.exe".into(),
            size: 123_456,
            sha512_base64: "c2hhNTEy".into(),
        }
    }

    #[test]
    fn the_signing_payload_matches_what_the_updater_verifies() {
        assert_eq!(
            String::from_utf8(signing_payload(&fields())).unwrap(),
            "peebify-release-v1\n5.3.3\nPeebify-Launcher-Lite-Setup-5.3.3.exe\n123456\nc2hhNTEy"
        );
    }

    #[test]
    fn the_key_lives_only_in_the_lite_places() {
        assert!(default_key_path().ends_with(r".peebify-signing\peebify-lite-release.key"));
        for marker in [KEY_ENV, ".peebify-signing", "peebify-lite-release.key", "peebify-lite-endpoints.key"] {
            assert!(TOOLING_MARKERS.contains(&marker), "{marker}");
        }
    }

    #[test]
    fn a_key_survives_the_pem_round_trip_in_the_pkcs8_layout() {
        let key = throwaway_key();
        let pem = key_to_pem(&key);
        assert!(
            pem.starts_with("-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEI")
                && pem.ends_with("-----END PRIVATE KEY-----\n")
        );
        assert_eq!(pem.lines().count(), 3);
        assert_eq!(key_from_pem(&pem.replace('\n', "\r\n")).unwrap().to_bytes(), key.to_bytes());
    }

    #[test]
    fn other_keys_are_refused() {
        assert!(key_from_pem("-----BEGIN EC PRIVATE KEY-----\nAAAA\n-----END EC PRIVATE KEY-----\n")
            .unwrap_err()
            .contains("PKCS#8"));
        let rsa = format!("{PEM_BEGIN}\n{}\n{PEM_END}\n", b64().encode([0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48]));
        assert_eq!(key_from_pem(&rsa).unwrap_err(), "it is not an ed25519 key");
    }

    #[test]
    fn the_trusted_keys_are_read_from_the_updater_and_unset_slots_skipped() {
        let source = "const X: u8 = 1;\nconst RELEASE_PUBLIC_KEYS: &[&str] = &[\n    \"AAA=\",\n    \"PEEBIFY_LITE_BACKUP_PUBLIC_KEY_UNSET\",\n];\n";
        assert_eq!(trusted_release_keys(source).unwrap(), ["AAA="]);
        assert!(trusted_release_keys("fn main() {}").is_err());
        let updater = std::fs::read_to_string(crate::repo_root().join(UPDATER_SOURCE)).unwrap();
        let keys = trusted_release_keys(&updater).unwrap();
        assert!(!keys.is_empty() && keys.iter().all(|k| b64().decode(k).map(|b| b.len()) == Ok(32)));
    }

    #[test]
    fn a_trusted_key_signs_and_verifies_and_an_untrusted_one_is_refused() {
        let key = throwaway_key();
        let signed = sign_with(&key, &fields());
        let trusted = vec![signed.public_key.clone()];
        assert!(check_signed(&fields(), &signed, &trusted).is_ok());
        let mut other = fields();
        other.version = "5.3.4".into();
        assert!(check_signed(&other, &signed, &trusted).unwrap_err().contains("does not verify"));
        let stranger = vec![public_key_base64(&throwaway_key().verifying_key())];
        assert!(check_signed(&fields(), &signed, &stranger).unwrap_err().contains("is not in RELEASE_PUBLIC_KEYS"));
    }
}
