// ------------ Archive Extraction ------------
// Runs the unpacking tools games ship in (7-Zip and hpatchz) below normal priority while a game runs, flushes what
// they wrote before anything records it as installed, and weighs each archive's share of the unpacking progress.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::Sealed;
use peebify_transfer::part::discard_part;
use serde_json::json;

use crate::backend::downloads::engine::JobCore;
use crate::backend::downloads::install::GameDownloadManager;
use crate::backend::downloads::manifest::{Container, Entry, PatchFile, PatchJob, Patched, Patcher};
use crate::backend::downloads::queue::Phase;
use crate::backend::downloads::validator::PART_ARTIFACT_SUFFIXES;
use crate::backend::system::fs_util::{manifest_key, safe_join};
use crate::backend::system::process::CREATE_NO_WINDOW;

// ------------ 7-Zip ------------
// Finds the extractor (the bundled copy, or one on the system) and runs it with progress.

// Tells whether a 7-Zip error means the archive itself is damaged.
pub(super) fn is_damaged_archive_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "data error",
        "crc failed",
        "headers error",
        "unexpected end of archive",
        "can not open the file as archive",
        "is not archive",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

// Returns the flags tools start with: no window, and below normal priority while a game runs.
fn tool_creation_flags() -> u32 {
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    if crate::backend::system::http::shared_transfer().is_playing() {
        CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
    } else {
        CREATE_NO_WINDOW
    }
}

// Extracts the archive into the folder with 7-Zip, reporting each percent it prints.
pub async fn run_7z_extract(
    seven_zip: &Path,
    archive: &Path,
    install_path: &Path,
    mut on_percent: impl FnMut(f64),
) -> Result<(), String> {
    use tokio::io::AsyncReadExt;

    let mut cmd = tokio::process::Command::new(seven_zip);
    cmd.arg("x")
        .arg(archive)
        .arg("-y")
        .arg("-bsp1")
        .arg("-sccUTF-8")
        .arg(format!("-o{}", install_path.display()))
        .current_dir(install_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd.creation_flags(tool_creation_flags());

    let mut child = cmd.spawn().map_err(|e| format!("7z spawn failed: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("failed to capture 7z stdout")?;
    let mut stderr_pipe = child.stderr.take().ok_or("failed to capture 7z stderr")?;

    let stderr_task = crate::backend::system::host::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    let percent_re = regex_lite::Regex::new(r"(\d{1,3})%").expect("static regex");
    let mut tail = String::new();
    let mut buf = vec![0u8; 4096];
    loop {
        let n = stdout
            .read(&mut buf)
            .await
            .map_err(|e| format!("7z stdout read failed: {e}"))?;
        if n == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&buf[..n]);
        let combined = format!("{tail}{text}");
        if let Some(m) = percent_re
            .captures_iter(&combined)
            .last()
            .and_then(|c| c[1].parse::<f64>().ok())
        {
            on_percent(m);
        }
        tail = combined
            .chars()
            .rev()
            .take(8)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
    }

    let status = child
        .wait()
        .await
        .map_err(|e| format!("7z wait failed: {e}"))?;
    let stderr_text = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let code = status.code().unwrap_or(-1);
        return Err(format!(
            "Process exited with code {code} ({}) while extracting {}: {}",
            seven_zip_exit_meaning(code),
            archive.display(),
            if stderr_text.trim().is_empty() {
                "unknown error"
            } else {
                stderr_text.trim()
            }
        ));
    }
    Ok(())
}

// Returns what a 7-Zip exit code means in plain words.
fn seven_zip_exit_meaning(code: i32) -> &'static str {
    match code {
        1 => "warning",
        2 => "fatal error",
        7 => "command line error",
        8 => "not enough memory",
        255 => "stopped by user",
        _ => "unexpected exit",
    }
}

// Finds a 7-Zip to use, falling back to one on the system path.
pub async fn resolve_7z_binary() -> Result<PathBuf, String> {
    resolve_7z(true).await
}

// Finds the 7-Zip bundled with Peebify, failing with advice when it is missing.
pub async fn resolve_bundled_7z_binary() -> Result<PathBuf, String> {
    resolve_7z(false).await
}

// Looks for the bundled 7-Zip and, when allowed, one on the system path.
async fn resolve_7z(allow_system: bool) -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Ok(env_path) = std::env::var("PEEBIFY_7Z_PATH") {
        if !env_path.is_empty() {
            return Ok(PathBuf::from(env_path));
        }
    }
    if let Some(resource_dir) = crate::backend::system::host::resource_dir() {
        for candidate in [
            resource_dir.join("resources").join("7z.exe"),
            resource_dir.join("7z.exe"),
        ] {
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    if cfg!(debug_assertions) {
        let dev_resources = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources");
        for candidate in [dev_resources.join("7z.exe")] {
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    if !allow_system {
        return Err(
            "The extractor bundled with Peebify is missing. Repair the launcher by reinstalling it, then try again."
                .to_string(),
        );
    }
    let mut cmd = tokio::process::Command::new("where");
    cmd.arg("7z")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.creation_flags(CREATE_NO_WINDOW);
    if let Ok(status) = cmd.status().await {
        if status.success() {
            log::warn!("Peebify's bundled extractor is missing, so 7-Zip from PATH is used.");
            return Ok(PathBuf::from("7z"));
        }
    }
    Err("No 7z extractor found. Reinstall Peebify to restore its bundled extractor, or install 7-Zip.".to_string())
}

// Returns where each downloaded package part sits in the install folder.
pub(super) fn downloaded_package_paths(install_path: &Path, parts: &[Entry]) -> Vec<PathBuf> {
    parts
        .iter()
        .filter_map(|p| Path::new(&*p.path).file_name())
        .map(|name| install_path.join(name))
        .collect()
}

// Deletes the downloaded packages, ignoring those already gone.
pub(super) fn remove_downloaded_packages(packages: &[PathBuf]) {
    if packages.is_empty() {
        return;
    }
    for fp in packages {
        if let Err(e) = std::fs::remove_file(fp) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Failed to remove downloaded package {}: {e}", fp.display());
            }
        }
    }
    log::info!(
        "Package cleanup finished for {} manifest entr{}.",
        packages.len(),
        if packages.len() == 1 { "y" } else { "ies" }
    );
}

// ------------ Split Archives ------------
// Endfield and Reverse: 1999 ship their game as archives (whole, or split into .001 parts) that are unpacked once
// they have all landed, with progress weighted by each archive's size.

// Tells whether the archives still need unpacking, false when that version is already installed.
pub(in crate::backend) fn needs_unpack(install_path: &Path, version: &str) -> bool {
    match crate::backend::library::launch::local_game_version_at(install_path) {
        Some(local) if crate::backend::system::fs_util::same_version(&local, version) => {
            log::info!(
                "Split-archive install: installed version {local} matches remote {version}; skipping package validation (installer archives may already be removed after extraction)."
            );
            false
        }
        _ => true,
    }
}

// Unpacks every downloaded archive with weighted progress, removing one found damaged for a fresh fetch.
pub(super) async fn split_archives(
    job: &GameDownloadManager,
    install_path: &Path,
    parts: &[Entry],
    sealed: Sealed,
) -> Result<(Vec<PathBuf>, Sealed), String> {
    let dest_set: HashSet<String> = parts
        .iter()
        .map(|p| p.path.to_string())
        .filter(|d| !d.is_empty())
        .collect();
    let disk_files: Vec<String> = std::fs::read_dir(install_path)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();

    let seven_zip = resolve_7z_binary().await?;
    log::info!("Using extractor binary: {}", seven_zip.display());

    let is_first_part = |name: &str| {
        let lower = name.to_lowercase();
        lower.ends_with(".zip.001") || lower.ends_with(".7z.001")
    };

    let split_first_parts: Vec<PathBuf> = disk_files
        .iter()
        .filter(|f| is_first_part(f) && (dest_set.is_empty() || dest_set.contains(*f)))
        .map(|f| install_path.join(f))
        .collect();

    let archive_ext = |name: &str| {
        let lower = name.to_lowercase();
        lower.ends_with(".zip") || lower.ends_with(".7z")
    };
    let mut standalone: Vec<PathBuf> = Vec::new();
    for dest in &dest_set {
        if !archive_ext(dest) {
            continue;
        }
        let stem = dest.rsplit_once('.').map(|(s, _)| s).unwrap_or(dest);
        if dest_set.contains(&format!("{stem}.zip.001"))
            || dest_set.contains(&format!("{stem}.7z.001"))
        {
            continue;
        }
        let Ok(fp) = crate::backend::system::fs_util::safe_join(install_path, dest) else {
            continue;
        };
        if fp.exists() {
            standalone.push(fp);
        }
    }

    let mut archives = split_first_parts;
    archives.extend(standalone);

    if archives.is_empty() {
        log::warn!(
            "No archives (.zip / .zip.001 / .7z / .7z.001) found to extract for {}.",
            job.profile_id()
        );
        return Ok((Vec::new(), sealed));
    }

    let _extracting = job.begin_extracting();
    job.note_install_write();
    job.send_progress(
        Phase::Extracting,
        "Extracting packages...",
        json!({ "message": "Downloaded packages complete. Extracting game files..." }),
    );

    let total_archive_bytes: f64 = parts.iter().map(|p| p.size as f64).sum();
    let extraction = Arc::new(Mutex::new(ExtractionProgress::new(
        archives.len(),
        archive_weights(&archives, parts),
    )));

    let mut written = Vec::new();
    for archive in &archives {
        let base_name = archive
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        log::info!("Extracting package: {base_name}");
        let prior_percent = extraction.lock().percent_of(archive);
        job.emit_extraction_progress(
            &extraction,
            archive,
            prior_percent,
            total_archive_bytes,
            &format!("Extracting {base_name}..."),
        );

        job.gate
            .cancellable(run_7z_extract(&seven_zip, archive, install_path, |percent| {
                job.emit_extraction_progress(
                    &extraction,
                    archive,
                    percent,
                    total_archive_bytes,
                    &format!("Extracting {base_name}..."),
                );
            }))
            .await
            .map_err(|e| job.cancel_aware(e))
            .inspect_err(|e| {
                if !job.is_cancelled() && is_damaged_archive_error(e) {
                    let _ = std::fs::remove_file(archive);
                    discard_part(archive);
                    log::warn!("Removed the damaged {base_name} so the next attempt downloads it again.");
                }
            })?;
        if job.is_cancelled() {
            return Err("Download aborted by user.".to_string());
        }
        written.push(unpacked_by_7z(&seven_zip, archive, install_path).await);

        job.emit_extraction_progress(
            &extraction,
            archive,
            100.0,
            total_archive_bytes,
            &format!("Extracted {base_name}"),
        );
    }

    let sealed = seal_extracted(written).await?;
    Ok((downloaded_package_paths(install_path, parts), sealed))
}

// ------------ Packages ------------
// A game that ships its own packages unpacks each with its own reader or tool, which its container carries.
pub(in crate::backend) const VERIFIED_SUFFIX: &str = ".verified";

// Unpacks every package of a container with its unpacker, in order, and flushes what they wrote.
pub(super) async fn unpack_package(
    job: &Arc<JobCore>,
    dir: &Path,
    container: &Container,
    wanted: Option<&HashSet<String>>,
) -> Result<(Vec<Entry>, Sealed), String> {
    let (Some(unpacker), false) = (&container.unpack, container.parts.is_empty()) else {
        return Err("There is no package to unpack.".to_string());
    };
    let (mut files, mut written) = (Vec::new(), Vec::new());
    for part in &container.parts {
        let unpacked = unpacker.unpack(job, dir, &safe_join(dir, &part.path)?, wanted).await?;
        files.extend(unpacked.files);
        written.push(unpacked.written);
    }
    Ok((files, seal_extracted(written).await?))
}

// Removes package files of other versions an older download left beside the current ones.
pub(in crate::backend) fn remove_other_packages(dir: &Path, container: &Container) {
    let Some(unpacker) = &container.unpack else {
        return;
    };
    let kept: Vec<PathBuf> = container.parts.iter().filter_map(|part| safe_join(dir, &part.path).ok()).collect();
    let names: HashSet<String> =
        kept.iter().filter_map(|path| path.file_name()).map(|name| name.to_string_lossy().into_owned()).collect();
    let folders: HashSet<&Path> = kept.iter().filter_map(|path| path.parent()).collect();
    for entry in folders.into_iter().flat_map(|folder| std::fs::read_dir(folder).into_iter().flatten().flatten()) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let stem = name
            .strip_suffix(VERIFIED_SUFFIX)
            .or_else(|| PART_ARTIFACT_SUFFIXES.iter().find_map(|suffix| name.strip_suffix(suffix)))
            .unwrap_or(&name);
        if !names.contains(stem) && unpacker.is_package(stem) {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => log::info!("Removed {name}, left by an older download."),
                Err(e) => log::warn!("Could not remove the old download {name} ({e})."),
            }
        }
    }
}

// ------------ Flushing Unpacked Files ------------
// What an extractor wrote is flushed to disk before any install record trusts it.
pub enum Extracted {
    Files(Vec<PathBuf>),
    Tree { root: PathBuf, skip: Vec<PathBuf> },
}

impl Extracted {
    // Lists the named files under the root, skipping names that would leave it.
    pub fn files<'a>(root: &Path, names: impl IntoIterator<Item = &'a str>) -> Self {
        Self::Files(
            names
                .into_iter()
                .filter_map(|name| crate::backend::system::fs_util::safe_join(root, name).ok())
                .collect(),
        )
    }
}

// Flushes everything the extractors wrote to disk before the install record may trust it.
pub async fn seal_extracted(written: Vec<Extracted>) -> Result<Sealed, String> {
    let ledger = peebify_transfer::Ledger::new(None);
    let adopting = Arc::clone(&ledger);
    let count = crate::backend::system::host::spawn_blocking(move || {
        let mut count = 0;
        for set in written {
            match set {
                Extracted::Files(files) => {
                    for file in files.into_iter().filter(|f| f.is_file()) {
                        adopting.adopt_file(file);
                        count += 1;
                    }
                }
                Extracted::Tree { root, skip } => {
                    let skip: Vec<&Path> = skip.iter().map(PathBuf::as_path).collect();
                    count += adopting.adopt_tree(&root, &skip);
                }
            }
        }
        count
    })
    .await
    .map_err(|e| format!("flush task panicked: {e}"))?;
    let started = std::time::Instant::now();
    let sealed = ledger.seal().await?;
    log::info!(
        "Flushed {count} unpacked file(s) to disk in {:.1}s.",
        started.elapsed().as_secs_f64()
    );
    Ok(sealed)
}

// Lists the files inside an archive with 7-Zip.
async fn list_7z(seven_zip: &Path, archive: &Path) -> Result<Vec<String>, String> {
    let mut cmd = tokio::process::Command::new(seven_zip);
    cmd.arg("l")
        .arg("-slt")
        .arg("-ba")
        .arg("-sccUTF-8")
        .arg(archive)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd.creation_flags(tool_creation_flags());
    match cmd.output().await {
        Ok(out) if out.status.success() => Ok(parse_7z_listing(&String::from_utf8_lossy(&out.stdout))),
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

// Returns the files 7-Zip unpacked from the archive, or the whole folder when it cannot be listed.
pub async fn unpacked_by_7z(seven_zip: &Path, archive: &Path, into: &Path) -> Extracted {
    match list_7z(seven_zip, archive).await {
        Ok(names) => Extracted::files(into, names.iter().map(String::as_str)),
        Err(why) => {
            log::warn!(
                "Could not list {} ({why}), so all of {} is flushed.",
                archive.display(),
                into.display()
            );
            Extracted::Tree {
                root: into.to_path_buf(),
                skip: Vec::new(),
            }
        }
    }
}

// Returns the keys of every file inside the archives, or nothing when one cannot be listed.
pub(in crate::backend) async fn archive_members(archives: &[PathBuf]) -> Option<HashSet<String>> {
    let seven_zip = resolve_7z_binary().await.ok()?;
    let mut members = HashSet::new();
    for archive in archives {
        match list_7z(&seven_zip, archive).await {
            Ok(names) => members.extend(names.iter().map(|name| manifest_key(name))),
            Err(why) => {
                log::warn!("Could not list {} ({why}).", archive.display());
                return None;
            }
        }
    }
    Some(members)
}

// Reads the file paths out of a 7-Zip technical listing, leaving out folders.
fn parse_7z_listing(text: &str) -> Vec<String> {
    let mut files = Vec::new();
    for block in text.replace("\r\n", "\n").split("\n\n") {
        let mut path = None;
        let mut folder = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("Path = ") {
                path = Some(p);
            } else if line == "Folder = +" {
                folder = true;
            } else if let Some(attributes) = line.strip_prefix("Attributes = ") {
                folder |= attributes.starts_with('D');
            }
        }
        if let Some(p) = path.filter(|p| !p.is_empty() && !folder) {
            files.push(p.to_string());
        }
    }
    files
}

// ------------ hpatchz ------------
// Duet Night Abyss ships its builds as HDiffPatch archives, and the same tool applies a patch that turns one old file
// into one new file (HDiffPatch or VCDIFF). A directory patch is never applied as a one-file patch.
pub(super) const HPATCHZ: &str = "hpatchz.exe";
const PATCH_POLL: std::time::Duration = std::time::Duration::from_millis(200);

// Builds the hpatchz command that turns the old file or folder and the patch into the output.
fn hpatchz_command(hpatchz: &Path, old: Option<&Path>, diff: &Path, out: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(hpatchz);
    cmd.arg("-f");
    match old {
        Some(old) => cmd.arg(old),
        None => cmd.arg(""),
    };
    cmd.arg(diff)
        .arg(out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd.creation_flags(tool_creation_flags());
    cmd
}

// Words an hpatchz failure with its exit code and the last lines it printed.
fn hpatchz_failure(code: Option<i32>, diff: &Path, said: &str) -> String {
    let detail: Vec<&str> = said.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let tail = detail[detail.len().saturating_sub(4)..].join(" | ");
    format!(
        "hpatchz exited with code {} while installing from {}: {}",
        code.unwrap_or(-1),
        diff.display(),
        if tail.is_empty() { "no output" } else { &tail }
    )
}

// Runs hpatchz over the archive into the folder and fails with its output when it fails.
pub async fn run_hpatchz(
    hpatchz: &Path,
    old_dir: Option<&Path>,
    archive: &Path,
    install_path: &Path,
) -> Result<(), String> {
    let output = hpatchz_command(hpatchz, old_dir, archive, install_path)
        .spawn()
        .map_err(|e| format!("hpatchz spawn failed: {e}"))?
        .wait_with_output()
        .await
        .map_err(|e| format!("hpatchz wait failed: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Err(hpatchz_failure(output.status.code(), archive, &said))
}

struct HpatchzFile;

// Returns the patcher that applies one-file patches with the bundled hpatchz.
pub(in crate::backend) fn hpatchz_patcher() -> Arc<dyn Patcher> {
    Arc::new(HpatchzFile)
}

impl Patcher for HpatchzFile {
    // Applies one patch with the bundled hpatchz, failing when the tool is missing.
    fn apply<'a>(&'a self, job: &'a PatchJob) -> BoxFuture<'a, Result<Patched, String>> {
        Box::pin(async move {
            let hpatchz = crate::backend::system::fs_util::resource(HPATCHZ)
                .ok_or("The patch tool bundled with Peebify is missing. Repair the launcher by reinstalling it.")?;
            patch_file(&hpatchz, job).await
        })
    }
}

// Tells whether the patch is a directory patch by its HDIFF19 header.
fn is_directory_patch(patch: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 7];
    std::fs::File::open(patch).and_then(|mut file| file.read_exact(&mut magic)).is_ok() && &magic == b"HDIFF19"
}

// Writes one output from one old file, restarting after a pause and reporting bytes written.
async fn patch_file(hpatchz: &Path, job: &PatchJob) -> Result<Patched, String> {
    use tokio::io::AsyncReadExt;

    let (old, [output]): (Option<&PatchFile>, &[PatchFile]) = (job.bases.first(), &job.outputs[..]) else {
        return Err("hpatchz writes one file from one patch".to_string());
    };
    if job.bases.len() > 1 {
        return Err("hpatchz reads one old file for one patch".to_string());
    }
    if is_directory_patch(&job.patch) {
        return Err("the patch is a directory patch, which names its own files instead of writing the one it was fetched for".to_string());
    }
    let mut reported = 0u64;
    loop {
        peebify_transfer::wait_while_paused(job.control.as_ref()).await;
        if job.cancelled() {
            return Err(super::manifest::PATCH_CANCELLED.to_string());
        }
        let _ = std::fs::remove_file(&output.path);
        let mut child = hpatchz_command(hpatchz, old.map(|file| file.path.as_path()), &job.patch, &output.path)
            .spawn()
            .map_err(|e| format!("hpatchz spawn failed: {e}"))?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let said = crate::backend::system::host::spawn(async move {
            let mut text = Vec::new();
            if let Some(mut pipe) = stdout {
                let _ = pipe.read_to_end(&mut text).await;
            }
            text.push(b'\n');
            if let Some(mut pipe) = stderr {
                let _ = pipe.read_to_end(&mut text).await;
            }
            String::from_utf8_lossy(&text).into_owned()
        });
        let status = loop {
            tokio::select! {
                status = child.wait() => break Some(status.map_err(|e| format!("hpatchz wait failed: {e}"))?),
                () = tokio::time::sleep(PATCH_POLL) => {
                    if job.cancelled() || job.paused() {
                        let _ = child.kill().await;
                        break None;
                    }
                    let written = std::fs::metadata(&output.path).map_or(0, |meta| meta.len()).min(output.size);
                    job.wrote(written.saturating_sub(reported));
                    reported = reported.max(written);
                }
            }
        };
        let Some(status) = status else {
            let _ = std::fs::remove_file(&output.path);
            continue;
        };
        if !status.success() {
            return Err(hpatchz_failure(status.code(), &job.patch, &said.await.unwrap_or_default()));
        }
        job.wrote(output.size.saturating_sub(reported));
        return Ok(Patched::unchecked());
    }
}

// ------------ Unpacking Progress ------------
// Overall progress across several archives, weighted by their size, with a smoothed speed and time left.
pub(super) struct ExtractionProgress {
    per_archive: HashMap<PathBuf, f64>,
    weights: HashMap<PathBuf, f64>,
    archive_count: usize,
    last_tick_bytes: f64,
    last_tick_time: std::time::Instant,
    smoothed_speed: f64,
}

pub(super) struct ExtractionTick {
    pub(super) percent: f64,
    pub(super) speed: f64,
    pub(super) unpacked: f64,
    pub(super) eta: f64,
}

impl ExtractionProgress {
    // Creates unpacking progress for the archives with their size weights.
    pub(super) fn new(archive_count: usize, weights: HashMap<PathBuf, f64>) -> Self {
        Self {
            per_archive: HashMap::new(),
            weights,
            archive_count: archive_count.max(1),
            last_tick_bytes: 0.0,
            last_tick_time: std::time::Instant::now(),
            smoothed_speed: 0.0,
        }
    }

    // Returns the overall percent, weighted by size when every archive has a weight.
    fn overall_percent(&self) -> f64 {
        let weighted = self.weights.len() == self.archive_count
            && self.weights.values().all(|w| *w > 0.0);
        if !weighted {
            let sum: f64 = self.per_archive.values().sum();
            return (sum / self.archive_count as f64).min(100.0);
        }
        let total: f64 = self.weights.values().sum();
        let done: f64 = self
            .per_archive
            .iter()
            .map(|(archive, pct)| self.weights.get(archive).copied().unwrap_or(0.0) * pct)
            .sum();
        (done / total).min(100.0)
    }

    // Returns how far the archive has unpacked, zero when it has not started.
    pub(super) fn percent_of(&self, archive: &Path) -> f64 {
        self.per_archive.get(archive).copied().unwrap_or(0.0)
    }

    // Records the archive's percent and returns overall progress with a smoothed speed and time left.
    pub(super) fn tick(&mut self, archive: &Path, archive_percent: f64, total_bytes: f64) -> ExtractionTick {
        self.per_archive
            .insert(archive.to_path_buf(), archive_percent.clamp(0.0, 100.0));
        let percent = self.overall_percent();
        let unpacked = total_bytes * (percent / 100.0);
        let now = std::time::Instant::now();
        let dt = now.duration_since(self.last_tick_time).as_secs_f64();
        if dt >= 0.25 {
            let instant = ((unpacked - self.last_tick_bytes) / dt).max(0.0);
            self.smoothed_speed = if self.smoothed_speed > 0.0 {
                self.smoothed_speed * 0.6 + instant * 0.4
            } else {
                instant
            };
            self.last_tick_bytes = unpacked;
            self.last_tick_time = now;
        }
        let remaining = (total_bytes - unpacked).max(0.0);
        let eta = if self.smoothed_speed > 0.0 {
            remaining / self.smoothed_speed
        } else {
            0.0
        };
        ExtractionTick {
            percent,
            speed: self.smoothed_speed,
            unpacked,
            eta,
        }
    }
}

// Weighs each archive by its size, adding up all numbered parts of a split archive.
pub(super) fn archive_weights(archives: &[PathBuf], parts: &[Entry]) -> HashMap<PathBuf, f64> {
    let sizes: Vec<(String, u64)> = parts
        .iter()
        .filter_map(|p| {
            let name = Path::new(&*p.path).file_name()?.to_string_lossy().to_lowercase();
            Some((name, p.size))
        })
        .collect();
    archives
        .iter()
        .map(|archive| {
            let name = archive
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let weight: u64 = match name.strip_suffix(".001") {
                Some(stem) => sizes
                    .iter()
                    .filter(|(part, _)| {
                        part.strip_prefix(stem)
                            .and_then(|rest| rest.strip_prefix('.'))
                            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                    })
                    .map(|(_, size)| size)
                    .sum(),
                None => sizes
                    .iter()
                    .filter(|(part, _)| *part == name)
                    .map(|(_, size)| size)
                    .sum(),
            };
            (archive.clone(), weight as f64)
        })
        .collect()
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Archive Extraction Tests ------------
    // The 7-Zip listing parser, damaged archive detection, the size weighting of unpacking progress and single-file
    // patches.

    fn res(dest: &str, size: u64) -> Entry {
        Entry::new(dest, size, crate::backend::downloads::manifest::Hash::None, "")
    }

    #[test]
    fn a_7z_listing_names_files_and_leaves_out_folders() {
        let listing = "Path = a.txt\r\nFolder = -\r\nSize = 3\r\nAttributes = A\r\n\r\nPath = Data\r\nFolder = +\r\nAttributes = D\r\n\r\nPath = empty\r\nSize = 0\r\nAttributes = D\r\n\r\nPath = Data\\sub\\b é.pak\r\nSize = 3\r\nAttributes = A\r\n\r\n";
        assert_eq!(parse_7z_listing(listing), vec!["a.txt", "Data\\sub\\b é.pak"]);
    }

    #[test]
    fn damaged_archives_are_told_apart_from_other_unpack_failures() {
        assert!(is_damaged_archive_error(
            "Process exited with code 2 (fatal error) while extracting x.zip: ERROR: Data Error : Client/a.pak"
        ));
        assert!(is_damaged_archive_error("ERROR: x.zip Can not open the file as archive"));
        assert!(is_damaged_archive_error("Unexpected end of archive"));
        assert!(!is_damaged_archive_error(
            "Process exited with code 2 (fatal error) while extracting x.zip: There is not enough space on the disk."
        ));
        assert!(!is_damaged_archive_error("cancelled"));
    }

    #[test]
    fn a_big_archive_weighs_more_than_a_voice_pack() {
        let dir = PathBuf::from("C:/Games/Endfield");
        let game = dir.join("game.zip.001");
        let voice = dir.join("voice_en.zip");
        let resources = [
            res("game.zip.001", 20),
            res("game.zip.002", 20),
            res("voice_en.zip", 5),
            res("unrelated.zip.001x", 99),
        ];
        let weights = archive_weights(&[game.clone(), voice.clone()], &resources);
        assert_eq!(weights[&game], 40.0);
        assert_eq!(weights[&voice], 5.0);

        let mut ex = ExtractionProgress::new(2, weights);
        ex.per_archive.insert(game.clone(), 50.0);
        let half_of_game = ex.overall_percent();
        assert!((half_of_game - 20.0 / 45.0 * 100.0).abs() < 1e-9, "{half_of_game}");
        ex.per_archive.insert(game, 100.0);
        ex.per_archive.insert(voice, 100.0);
        assert!((ex.overall_percent() - 100.0).abs() < 1e-9);
    }

    #[test]
    fn extraction_falls_back_to_equal_weights_when_a_size_is_unknown() {
        let a = PathBuf::from("a.zip");
        let b = PathBuf::from("b.zip");
        let weights = archive_weights(&[a.clone(), b.clone()], &[res("a.zip", 10)]);
        assert_eq!(weights[&b], 0.0);
        let mut ex = ExtractionProgress::new(2, weights);
        ex.per_archive.insert(a, 100.0);
        assert_eq!(ex.overall_percent(), 50.0);

        let mut single = ExtractionProgress::new(1, HashMap::new());
        single.per_archive.insert(PathBuf::from("pkg.zip"), 30.0);
        assert_eq!(single.overall_percent(), 30.0);
    }

    struct Stop(bool);

    impl peebify_transfer::control::Control for Stop {
        fn is_cancelled(&self) -> bool {
            self.0
        }
    }

    const BRAVE_PATCH: &[u8] = b"HDIFF13&\0\x11\x0b\x02\x06\0\x01\0\0\0\x06\0\x00\x00\x06\x00\x06\x05\x10brave ";

    fn patch_job(dir: &TempDir, bases: &[&str], cancelled: bool) -> (PatchJob, Arc<std::sync::atomic::AtomicU64>) {
        let file = |rel: &str, size: u64| PatchFile {
            rel: rel.into(),
            path: dir.path().join(rel),
            size,
            hash: crate::backend::downloads::manifest::Hash::None,
        };
        let written = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counter = Arc::clone(&written);
        let job = PatchJob {
            patch: dir.write("new.bin.peebify-patch", BRAVE_PATCH),
            bases: bases.iter().map(|rel| file(rel, 11)).collect(),
            outputs: vec![file("new.bin.peebify-new", 17)],
            control: Arc::new(Stop(cancelled)),
            progress: Arc::new(move |bytes| {
                counter.fetch_add(bytes, std::sync::atomic::Ordering::SeqCst);
            }),
        };
        (job, written)
    }

    #[tokio::test]
    async fn hpatchz_turns_one_old_file_into_one_new_file() {
        let tool = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources").join(HPATCHZ);
        if !tool.exists() {
            return;
        }
        let dir = TempDir::new("hpatchz-file");
        dir.write("old.bin", b"hello world");
        let (job, written) = patch_job(&dir, &["old.bin"], false);
        assert_eq!(patch_file(&tool, &job).await, Ok(Patched::unchecked()));
        assert_eq!(std::fs::read(&job.outputs[0].path).unwrap(), b"hello brave world");
        assert_eq!(written.load(std::sync::atomic::Ordering::SeqCst), 17, "the whole output is reported once it is written");

        dir.write("old.bin", b"HELLO WORLD");
        patch_file(&tool, &job).await.unwrap();
        assert_eq!(std::fs::read(&job.outputs[0].path).unwrap(), b"HELLO brave WORLD", "another base gives another file, which the engine rejects");

        dir.write("old.bin", b"short");
        let refused = patch_file(&tool, &job).await.unwrap_err();
        assert!(refused.starts_with("hpatchz exited with code"), "{refused}");

        let (two, _) = patch_job(&dir, &["old.bin", "other.bin"], false);
        assert!(patch_file(&tool, &two).await.is_err());
        let (stopped, _) = patch_job(&dir, &["old.bin"], true);
        let _ = std::fs::remove_file(&stopped.outputs[0].path);
        assert_eq!(
            patch_file(&tool, &stopped).await,
            Err(crate::backend::downloads::manifest::PATCH_CANCELLED.to_string())
        );
        assert!(!stopped.outputs[0].path.exists(), "a cancelled patch writes nothing");
    }

    #[tokio::test]
    async fn a_directory_patch_is_never_applied_as_a_one_file_patch() {
        let dir = TempDir::new("hpatchz-dir-patch");
        dir.write("old.bin", b"hello world");
        let (job, _) = patch_job(&dir, &["old.bin"], false);
        std::fs::write(&job.patch, b"HDIFF19&zstd&fadler64\0\x01\x01").unwrap();
        let refused = patch_file(Path::new("no-such-tool.exe"), &job).await.unwrap_err();
        assert!(refused.contains("directory patch"), "{refused}");
        assert!(!job.outputs[0].path.exists(), "nothing is written for a patch that names its own files");
    }

    #[test]
    fn downloaded_packages_are_listed_and_removed_from_the_install_root() {
        let dir = TempDir::new("packages");
        let first = dir.write("game.zip.001", b"a");
        let second = dir.write("game.zip.002", b"b");
        let unpacked = dir.write("Game/data.bin", b"c");
        let packages = downloaded_package_paths(
            dir.path(),
            &[
                res("game.zip.001", 1),
                res("sub/game.zip.002", 1),
                res("", 0),
                res("gone.zip", 1),
            ],
        );
        assert_eq!(
            packages,
            vec![first.clone(), second.clone(), dir.path().join("gone.zip")]
        );
        remove_downloaded_packages(&packages);
        assert!(!first.exists());
        assert!(!second.exists());
        assert!(unpacked.exists());
    }
}
