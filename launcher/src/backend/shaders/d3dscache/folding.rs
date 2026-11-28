// ------------ Folding A Folder ------------
// A folder's dbs go into the game's folder (found, remembered or made before its first run) one by one; a damaged one
// flags the compile, and a folder that can't go in for good waits in <gameDir>\d3dscache for a later fold.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::backend::system::fs_util::free_bytes_for;
use crate::backend::now_ms;
use super::super::fold::{
    clear_copying, copy_db, folder_compiler, held, intact, merge_db, park_folder, same_volume, Fail, Stop,
    OTHER_COMPILER,
};
use super::super::status::{unreached, GameState};
use super::{
    db_name, find_game_folder, folder_name, followed, is_link, listing, looked_for, plain, read_folder, sidecar,
    staged_folders, waiting_dir, waiting_folders, AppIdentity, DbLength, FoldState, Game, Stamp, FREE_SLACK,
    FULL_CHECK_MS, MIB, REFUSED_COMPILER,
};

pub(super) struct Home {
    path: PathBuf,
    exe: String,
}

pub(super) type Report = Box<dyn Fn(u64, u64) + Send>;

pub(super) struct FoldRun<'a> {
    pub(super) root: PathBuf,
    pub(super) dir: PathBuf,
    pub(super) game_id: &'a str,
    pub(super) game: Game,
    pub(super) identity: Result<Option<AppIdentity>, &'static str>,
    pub(super) stop: Arc<Stop>,
    pub(super) state: FoldState,
    pub(super) home: Option<Home>,
    pub(super) moved: usize,
    pub(super) cheap: bool,
    pub(super) report: Option<Report>,
    pub(super) bytes: (u64, u64),
}

impl FoldRun<'_> {
    // Returns the game's folder to fold into, choosing it on first use.
    fn home(&mut self) -> Result<&Home, Fail> {
        if self.home.is_none() {
            self.home = Some(self.find_home()?);
        }
        self.home.as_ref().ok_or_else(|| Fail::Refuse("the game's folder couldn't be chosen".into()))
    }

    // Chooses the game's folder, found, remembered or made before its first run, refusing a taken name.
    fn find_home(&mut self) -> Result<Home, Fail> {
        if let Some((folder, exe)) = find_game_folder(&self.root, &self.game, &self.state.folder, self.cheap) {
            (self.state.folder, self.state.exe) = (folder.name, exe.clone());
            return Ok(Home { path: folder.path, exe });
        }
        let state = &self.state;
        let remembered = !state.folder.is_empty() && self.game.owns(&state.exe) && folder_name(&state.exe) == state.folder;
        let path = self.root.join(&state.folder);
        let empty = |path: &Path| listing(path).is_none_or(|(stamp, _)| stamp.is_empty());
        let home = if is_link(&path) { followed(&path) } else { Some(path) };
        if let Some(path) = home.filter(|path| remembered && empty(path)) {
            std::fs::create_dir_all(&path).map_err(|e| Fail::Wait(e.to_string()))?;
            return Ok(Home { path, exe: state.exe.clone() });
        }
        if self.cheap && !looked_for(&self.game) {
            return Err(Fail::Wait("its D3DSCache folder is looked for once it closes".into()));
        }
        let name = folder_name(&self.game.launch);
        let path = self.root.join(&name);
        if is_link(&path) || (path.exists() && std::fs::read_dir(&path).map_or(true, |mut e| e.next().is_some())) {
            return Err(Fail::Refuse("the folder for the game's launch path holds something else".into()));
        }
        std::fs::create_dir_all(&path).map_err(|e| Fail::Wait(e.to_string()))?;
        log::info!("shaders: {}: its D3DSCache folder was made before its first run", self.game_id);
        (self.state.folder, self.state.exe, self.state.made) = (name.clone(), self.game.launch.clone(), name);
        Ok(Home { path, exe: self.game.launch.clone() })
    }

    // Puts one folder's dbs into the game's folder, dropping damaged ones, and returns the dbs copied whole.
    fn put_folder(&mut self, folder: &Path, into: Option<&Home>) -> Result<Vec<String>, Fail> {
        let (_, mut dbs) = listing(folder).ok_or_else(|| Fail::Wait("it couldn't be listed".into()))?;
        for db in &dbs {
            if [db.clone(), sidecar(db, "-wal"), sidecar(db, "-shm")].iter().any(|p| is_link(p)) {
                return Err(Fail::Refuse("one of its files is a link".into()));
            }
            if held(db) || held(&sidecar(db, "-wal")) {
                return Err(Fail::Wait("another program has its files open".into()));
            }
        }
        let mut damaged = Vec::new();
        for db in &dbs {
            match intact(db) {
                Ok(()) => {}
                Err(Fail::Damaged(why)) => damaged.push((db.clone(), why)),
                Err(other) => return Err(other),
            }
        }
        if !damaged.is_empty() && damaged.len() == dbs.len() {
            return Err(Fail::Damaged(damaged.remove(0).1));
        }
        for (db, why) in &damaged {
            log::warn!("shaders: {}: {why}, so that part of the compile is left out and compiles again", self.game_id);
            self.state.damaged = true;
            for file in [db.clone(), sidecar(db, "-wal"), sidecar(db, "-shm")] {
                let _ = std::fs::remove_file(file);
            }
        }
        dbs.retain(|db| !damaged.iter().any(|(bad, _)| bad == db));
        if dbs.is_empty() {
            return Ok(Vec::new());
        }
        let identity = self.identity.clone().map_err(|why| Fail::Refuse(why.into()))?;
        let (home_path, exe) = match into {
            Some(home) => (home.path.clone(), home.exe.clone()),
            None => self.home().map(|home| (home.path.clone(), home.exe.clone()))?,
        };
        let mut moved = Vec::new();
        for db in &dbs {
            self.stop.fail()?;
            let name = db.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let target = home_path.join(&name);
            if is_link(&target) {
                return Err(Fail::Refuse("the game's db is a link".into()));
            }
            let len = std::fs::metadata(db).map_or(0, |meta| meta.len());
            let in_place = !target.exists() && same_volume(db, &home_path);
            if !in_place && free_bytes_for(&home_path).is_some_and(|free| free < len + FREE_SLACK) {
                return Err(Fail::Wait("the game's drive is short of free space".into()));
            }
            if target.exists() {
                let check = self.needs_check(&name, &target);
                let game = &self.game;
                merge_db(db, &target, &|path| game.owns(path), identity.as_ref(), &self.stop, check)?;
            } else {
                copy_db(db, &target, &exe, identity.as_ref(), &self.stop)?;
                moved.push(name.clone());
            }
            if db_name(&name) == Some(true) {
                self.state.identity = Some(identity.clone().unwrap_or_default());
            }
            self.advance(len);
        }
        self.moved += dbs.len();
        Ok(moved)
    }

    // Tells whether a game db needs a full integrity check, skipped when unchanged and read this week.
    fn needs_check(&self, name: &str, target: &Path) -> bool {
        let len = std::fs::metadata(target).map_or(0, |meta| meta.len());
        let same = self.state.dbs.iter().any(|db| db.name == name && db.len == len);
        let fresh = self.state.read_ms.is_some_and(|at| now_ms() - at < FULL_CHECK_MS);
        !(same && fresh)
    }

    // Adds the bytes handed over and reports the fold's progress.
    fn advance(&mut self, len: u64) {
        self.bytes.0 += len;
        self.bytes.1 = self.bytes.1.max(self.bytes.0);
        if let Some(report) = &self.report {
            report(self.bytes.0, self.bytes.1);
        }
    }

    // Returns the old folder of a game that moved, when it holds dbs naming only the old exe.
    fn moved_folder(&self) -> Option<PathBuf> {
        let state = &self.state;
        let gone = !state.exe.is_empty() && !self.game.owns(&state.exe) && !Path::new(&state.exe).exists();
        if !gone || state.folder.is_empty() {
            return None;
        }
        let path = self.root.join(&state.folder);
        let old = plain(&state.exe);
        let folder = read_folder(&path)?;
        let only_old = !folder.paths.is_empty() && folder.paths.iter().all(|p| plain(p) == old);
        (!folder.unreadable && !folder.dbs.is_empty() && !is_link(&path) && only_old).then_some(path)
    }

    // Folds a moved game's old folder into its new one, keeping the old record when it must wait.
    fn adopt_moved(&mut self) -> bool {
        let Some(old) = self.moved_folder() else {
            return true;
        };
        let was = (std::mem::take(&mut self.state.folder), std::mem::take(&mut self.state.exe));
        let made = std::mem::take(&mut self.state.made);
        self.home = None;
        let result = self.put_folder(&old, None);
        if matches!(result, Err(Fail::Wait(_))) {
            (self.state.folder, self.state.exe) = was;
            self.state.made = made;
            self.home = None;
        } else {
            log::info!("shaders: {}: the game moved, so its compiled pipelines follow it to its new folder", self.game_id);
        }
        self.settle(&old, result, false)
    }

    // Removes, keeps or sets aside a folder by how it went in, and tells whether it is dealt with.
    pub(super) fn settle(&mut self, folder: &Path, result: Result<Vec<String>, Fail>, park: bool) -> bool {
        let id = self.game_id;
        match result {
            Ok(_) => {
                let _ = std::fs::remove_dir_all(folder);
                log::info!("shaders: {id}: the compiled pipelines in {} went into its D3DSCache folder", folder.display());
                true
            }
            Err(Fail::Wait(why)) => {
                log::info!("shaders: {id}: {} waits for a later fold: {why}", folder.display());
                false
            }
            Err(Fail::Damaged(why)) => {
                log::warn!("shaders: {id}: the compile's Windows shader cache is damaged ({why}), so it compiles again");
                self.state.damaged = true;
                let _ = std::fs::remove_dir_all(folder);
                true
            }
            Err(Fail::Refuse(why)) if park => match park_folder(folder, &waiting_dir(&self.dir)) {
                Ok(at) => {
                    log::warn!("shaders: {id}: {} can't go in ({why}), so it waits in {}", folder.display(), at.display());
                    self.state.refused = if why == OTHER_COMPILER { REFUSED_COMPILER.into() } else { String::new() };
                    true
                }
                Err(e) => {
                    log::warn!("shaders: {id}: {} can't go in ({why}) and couldn't be set aside ({e})", folder.display());
                    false
                }
            },
            Err(Fail::Refuse(why)) => {
                log::info!("shaders: {id}: {} still can't go in ({why})", folder.display());
                true
            }
        }
    }

    // Folds the staged, moved and waiting folders into the game's and tells whether all of them went in.
    pub(super) fn fold(&mut self, exe_name: &str, rescue: bool) -> bool {
        clear_copying(&waiting_dir(&self.dir));
        let staged = staged_folders(&self.root, &self.dir, &self.game, exe_name, self.state.since_ms, rescue);
        let folders = staged.iter().map(|folder| folder.path.clone()).chain(waiting_folders(&self.dir));
        let moving = self.moved_folder();
        self.bytes.1 = folders.chain(moving).map(|path| folder_bytes(&path)).sum();
        if self.bytes.1 > 0 {
            self.advance(0);
        }
        let mut all = self.adopt_moved();
        for folder in &staged {
            if self.stop.now() {
                all = false;
                break;
            }
            if let Some(made_by) = folder_compiler(&folder.path) {
                for waiting in waiting_folders(&self.dir) {
                    if folder_compiler(&waiting).is_some_and(|other| other != made_by) {
                        log::info!("shaders: {}: {} was an older driver's, so it was removed", self.game_id, waiting.display());
                        let _ = std::fs::remove_dir_all(&waiting);
                    }
                }
            }
            let result = self.put_folder(&folder.path, None);
            all &= self.settle(&folder.path, result, true);
        }
        if all && !self.stop.now() {
            self.state.since_ms = None;
        }
        self.reconcile_made();
        for waiting in waiting_folders(&self.dir) {
            if self.stop.now() {
                return false;
            }
            let result = self.put_folder(&waiting, None);
            all &= self.settle(&waiting, result, false);
        }
        if waiting_folders(&self.dir).is_empty() {
            self.state.refused.clear();
        }
        all && !self.stop.now()
    }

    // Merges a folder made before the first run into the one the game really uses, then removes it.
    fn reconcile_made(&mut self) {
        if self.state.made.is_empty() || self.stop.now() {
            return;
        }
        let made = self.root.join(&self.state.made);
        let Some((found, exe)) = find_game_folder(&self.root, &self.game, "", self.cheap) else {
            return;
        };
        if found.name == self.state.made || is_link(&made) {
            return;
        }
        let Some(ours) = read_folder(&made).filter(|f| !f.unreadable && f.paths.iter().all(|p| self.game.owns(p))) else {
            return;
        };
        let before = listing(&made).map(|(stamp, _)| stamp).unwrap_or_default();
        let home = Home { path: found.path.clone(), exe: exe.clone() };
        let Ok(moved) = self.put_folder(&ours.path, Some(&home)) else {
            return;
        };
        let after = listing(&made).map(|(stamp, _)| stamp).unwrap_or_default();
        let expected: Stamp = before.into_iter().filter(|(name, ..)| !moved.iter().any(|m| name.starts_with(m))).collect();
        let free = ours.dbs.iter().all(|db| !held(db));
        if after == expected && free && std::fs::remove_dir_all(&made).is_ok() {
            log::info!("shaders: {}: the D3DSCache folder made before its first run went into the one it uses", self.game_id);
            (self.state.made, self.state.folder, self.state.exe) = (String::new(), found.name, exe);
        }
    }

    // Records the game folder's db names and sizes after a fold, so the next one can skip checks.
    pub(super) fn record(&mut self) {
        if self.state.folder.is_empty() {
            return;
        }
        let Some((stamp, _)) = listing(&self.root.join(&self.state.folder)) else {
            return;
        };
        self.state.dbs = stamp
            .into_iter()
            .filter(|(name, ..)| db_name(name).is_some())
            .map(|(name, len, _)| DbLength { name, len })
            .collect();
        self.state.read_ms = Some(now_ms());
    }
}

// Returns the total size of a folder's dbs.
fn folder_bytes(path: &Path) -> u64 {
    listing(path).map_or(0, |(_, dbs)| dbs.iter().filter_map(|db| std::fs::metadata(db).ok()).map(|m| m.len()).sum())
}

// Returns the hand-over speed in megabytes a second, zero within the first second.
pub(super) fn hand_rate(done: u64, secs: f64) -> f64 {
    match done > 0 && secs >= 1.0 {
        true => done as f64 / MIB / secs,
        false => 0.0,
    }
}

// Copies a fold's results into the saved state, clearing the pending compile only if no newer one began.
pub(super) fn keep_folded(saved: &mut GameState, folded: FoldState, since: Option<i64>, moved: bool) {
    let into = &mut saved.d3dscache;
    (into.folder, into.exe, into.made, into.identity) = (folded.folder, folded.exe, folded.made, folded.identity);
    into.damaged |= folded.damaged;
    if folded.since_ms.is_none() && into.since_ms == since {
        into.since_ms = None;
    }
    if moved {
        (into.dbs, into.read_ms) = (folded.dbs, folded.read_ms);
        if unreached(saved) {
            saved.reach = None;
        }
    }
}
