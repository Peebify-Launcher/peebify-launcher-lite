// ------------ Signing Key ------------
// Makes Lite's ed25519 release signing key where the release build looks for one, or a backup key in its own file,
// limited to the current user, and prints its public half. An existing key is never replaced.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use ed25519_dalek::SigningKey;

use crate::release_signing::{backup_key_path, key_path, key_to_pem, public_key_base64};

const TAG: &str = "signing-key";

// Limits the key file to the current user, only warning when that fails.
pub(crate) fn restrict_to_current_user(file: &Path) {
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let icacls = Path::new(&system).join("System32").join("icacls.exe");
    let name = std::env::var("USERNAME").unwrap_or_default();
    let user = match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{domain}\\{name}"),
        _ => name,
    };
    let status = Command::new(icacls)
        .arg(file)
        .args(["/inheritance:r", "/grant:r", &format!("{user}:F")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !status.is_ok_and(|s| s.success()) {
        eprintln!("[{TAG}] warning: could not limit {} to {user}. Check its permissions by hand.", file.display());
    }
}

// Makes a new release signing key (or with --backup a backup key) for the current user, never replacing one.
pub fn main(args: &[String]) {
    if let Some(unknown) = args.iter().find(|a| a.as_str() != "--backup") {
        crate::fail(TAG, &format!("unknown option '{unknown}' (known: --backup)"));
    }
    if !args.is_empty() {
        return make_backup();
    }
    let target = key_path();
    if target.exists() {
        eprintln!("[{TAG}] a key already exists at {}", target.display());
        eprintln!("[{TAG}] It is kept as it is: replacing it would make every installed launcher refuse all");
        eprintln!("[{TAG}] future updates until reinstalled by hand.");
        std::process::exit(1);
    }

    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).unwrap_or_else(|e| crate::fail(TAG, &format!("no system randomness ({e})")));
    let key = SigningKey::from_bytes(&seed);

    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)
            .unwrap_or_else(|e| crate::fail(TAG, &format!("could not create {} ({e})", dir.display())));
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .and_then(|mut f| f.write_all(key_to_pem(&key).as_bytes()))
        .unwrap_or_else(|e| crate::fail(TAG, &format!("could not write {} ({e})", target.display())));
    restrict_to_current_user(&target);

    println!();
    println!("[{TAG}] private key written to {}", target.display());
    println!("[{TAG}] Back it up offline, and keep it out of the source tree: this repository is public.");
    println!("[{TAG}] Anyone holding this file can ship an update every Peebify Lite install will accept and run.");
    println!();
    println!("[{TAG}] Public key (base64):");
    println!();
    println!("    {}", public_key_base64(&key.verifying_key()));
    println!();
    println!("[{TAG}] Paste it into RELEASE_PUBLIC_KEYS in launcher/src/backend/system/updater.rs.");
    println!();
}

// Makes the backup release key in its own new file, refusing when that file exists, and prints its public half.
fn make_backup() {
    let target = backup_key_path();
    if target.exists() {
        eprintln!("[{TAG}] a backup key already exists at {}", target.display());
        eprintln!("[{TAG}] It is kept as it is and never replaced.");
        std::process::exit(1);
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).unwrap_or_else(|e| crate::fail(TAG, &format!("no system randomness ({e})")));
    let key = SigningKey::from_bytes(&seed);
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)
            .unwrap_or_else(|e| crate::fail(TAG, &format!("could not create {} ({e})", dir.display())));
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .and_then(|mut f| f.write_all(key_to_pem(&key).as_bytes()))
        .unwrap_or_else(|e| crate::fail(TAG, &format!("could not write {} ({e})", target.display())));
    restrict_to_current_user(&target);

    println!();
    println!("[{TAG}] backup private key written to {}", target.display());
    println!("[{TAG}] Move it offline. Launchers that trust its public half accept an update signed with it, so it");
    println!("[{TAG}] can take over if the release key is ever lost. Sign with it only through");
    println!("[{TAG}] PEEBIFY_LITE_SIGNING_KEY.");
    println!();
    println!("[{TAG}] Backup public key (base64):");
    println!();
    println!("    {}", public_key_base64(&key.verifying_key()));
    println!();
    println!("[{TAG}] Put it second in RELEASE_PUBLIC_KEYS in launcher/src/backend/system/updater.rs.");
    println!();
}
