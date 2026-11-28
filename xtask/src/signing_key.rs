// ------------ Signing Key ------------
// Makes Lite's ed25519 release signing key where the release build looks for one, limited to the current user, and
// prints its public half for the updater. An existing key is never replaced.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use ed25519_dalek::SigningKey;

use crate::release_signing::{key_path, key_to_pem, public_key_base64};

const TAG: &str = "signing-key";

// Limits the key file to the current user, only warning when that fails.
fn restrict_to_current_user(file: &Path) {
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

// Makes a new release signing key for the current user and prints its public half, never replacing one.
pub fn main(args: &[String]) {
    if let Some(unknown) = args.first() {
        crate::fail(TAG, &format!("unknown option '{unknown}' (this command takes none)"));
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
