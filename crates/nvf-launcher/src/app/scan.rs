//! The Mods page's scan of the mods folder, and the refresh that runs it by itself when the
//! launcher window gets focus back (#8196). The scan reads files and changes nothing; the page
//! takes its result on the UI thread, so the list on screen stays until the new one is ready.

use super::{clash_notes, conflict_counts, data_plugin_files, loose_plugin_files, mod_file_keys_cancellable, top_level_names, App, Clash, ModRow, Page};
use crate::mod_select::ModSelection;
use fnv_install::{guard_write, plugins, write_whole, EngineHome, GameInstall};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Live progress and cooperative cancellation reported by [`scan_with_progress_and_rows`] while
/// scanning mod folders off the UI thread (co-authored with `@jojokengly`, `#10194`).
#[derive(Default)]
pub(crate) struct ScanProgress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    pub phase: Mutex<String>,
    pub current: Mutex<String>,
    pub cancel: AtomicBool,
}

impl ScanProgress {
    pub(crate) fn set_phase(&self, text: &str) {
        if let Ok(mut p) = self.phase.lock() {
            p.clear();
            p.push_str(text);
        }
    }

    pub(crate) fn set_current(&self, text: &str) {
        if let Ok(mut c) = self.current.lock() {
            c.clear();
            c.push_str(text);
        }
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn snapshot(&self) -> (usize, usize, String, String) {
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let phase = self.phase.lock().map(|g| g.clone()).unwrap_or_default();
        let current = self.current.lock().map(|g| g.clone()).unwrap_or_default();
        (done, total, phase, current)
    }
}

/// Consistent on-disk identity stamp `(len, mtime)` for plugin files across mod folders, loose
/// plugins, and the game's `Data` folder so same-name or same-size replacements invalidate scans.
pub(crate) fn file_stamp(path: &std::path::Path) -> (u64, Option<std::time::SystemTime>) {
    std::fs::metadata(path).map_or((0, None), |m| (m.len(), m.modified().ok()))
}

/// Fingerprint of the row layout (folder names, on/off state, separators) used to verify
/// precomputed masters/clashes still match `self.mod_rows` when a background scan finishes.
pub(crate) fn mod_rows_key(rows: &[ModRow]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for r in rows {
        r.name.to_ascii_lowercase().hash(&mut h);
        (r.on, r.separator).hash(&mut h);
    }
    h.finish()
}

pub(crate) type ClashSummary = (HashMap<String, Vec<Clash>>, HashMap<String, (usize, usize, usize, usize)>);

/// How long a failed auto-refresh scan waits before it is tried again.
const AUTO_RETRY_PAUSE: Duration = Duration::from_secs(1);

/// What one mod folder holds.
pub(crate) struct Folder {
    pub files: Vec<String>,
    pub top_level: Vec<String>,
    pub kind: &'static str,
    pub note: String,
    pub source: Option<String>,
    /// The plugins in the folder, as the game's lookup lists them.
    pub plugins: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Scan {
    /// Folders in the mods folder that the rows scanned did not name. Only a full scan looks.
    pub new_folders: Vec<String>,
    /// Every folder found, for taking a folder's own letter case. Only a full scan looks.
    pub found: Vec<String>,
    /// The mods folder could not be read: nothing is to be changed from this scan.
    pub unread: bool,
    /// Cooperative cancellation fired before the scan finished.
    pub cancelled: bool,
    /// Present folders, by the row's name.
    pub folders: HashMap<String, Folder>,
    /// Rows whose folder is not there (name in lower case), with the plugins last recorded.
    pub gone: HashMap<String, Vec<String>>,
    pub loose: HashSet<String>,
    pub overwrite: HashMap<String, PathBuf>,
    pub data_plugins: HashMap<String, PathBuf>,
    /// Every plugin in the mods folder or `Data`. Only a full scan reads it.
    pub present: Option<Vec<String>>,
    /// Precomputed active plugin files & TES4 masters (populated off-thread when rows are given).
    pub precomputed_masters: Option<(HashSet<String>, HashMap<String, plugins::Masters>)>,
    /// Precomputed loose-file clashes & per-mod counts (populated off-thread when rows are given).
    pub precomputed_clashes: Option<ClashSummary>,
    /// Row-layout key for which `precomputed_masters` and `precomputed_clashes` were computed.
    pub precomputed_rows_key: Option<u64>,
    /// A fingerprint of what the files say, to tell a scan that found nothing new.
    pub print: u64,
}

impl Scan {
    fn covers(&self, name: &str) -> bool {
        self.folders.keys().any(|k| k.eq_ignore_ascii_case(name)) || self.gone.contains_key(&name.to_ascii_lowercase())
    }
}

/// Reads the folders `names` (rows' names), and with `full` also looks for folders the rows do
/// not name and for the plugins everywhere.
pub(crate) fn scan(home: &EngineHome, game: Option<&GameInstall>, names: &[String], full: bool) -> Scan {
    scan_with_progress_and_rows(home, game, names, None, full, None)
}

/// Same as [`scan`], reporting live folder progress and checking cooperative cancellation via
/// `progress`. When `rows` is supplied, also reads TES4 masters and computes loose-file clashes
/// on the same background thread so the UI thread does zero disk I/O.
pub(crate) fn scan_with_progress_and_rows(
    home: &EngineHome,
    game: Option<&GameInstall>,
    names: &[String],
    rows: Option<&[ModRow]>,
    full: bool,
    progress: Option<&ScanProgress>,
) -> Scan {
    let mods = home.mods();
    let mut out = Scan::default();
    let mut all: Vec<String> = names.to_vec();
    if let Some(p) = progress {
        if p.is_cancelled() {
            out.cancelled = true;
            return out;
        }
        p.set_phase("Listing mod folders…");
    }
    if full {
        let found = match std::fs::read_dir(&mods) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && names.is_empty() && !home.root.join("mod-order.txt").is_file() => Some(Vec::new()),
            Err(_) => None,
            Ok(_) => crate::modlist::mod_folders(&mods),
        };
        match found {
            None => {
                out.unread = true;
                return out;
            }
            Some(found) => {
                out.found = found.clone();
                for name in &mut all {
                    if let Some(disk) = found.iter().find(|f| f.eq_ignore_ascii_case(name)) {
                        *name = disk.clone();
                    }
                }
                out.new_folders = found.iter().filter(|f| !names.iter().any(|n| n.eq_ignore_ascii_case(f))).cloned().collect();
                all.extend(out.new_folders.iter().cloned());
            }
        }
    }
    if let Some(p) = progress {
        if p.is_cancelled() {
            out.cancelled = true;
            return out;
        }
        p.total.store(all.len(), Ordering::Relaxed);
        p.done.store(0, Ordering::Relaxed);
        p.set_phase("Scanning mod folders…");
    }
    let loose_files = loose_plugin_files(&mods);
    out.loose = loose_files.iter().map(|(k, _)| k.clone()).collect();
    let recorded = crate::modlist::read_mod_plugins(&std::fs::read_to_string(home.root.join(crate::modlist::MOD_PLUGINS)).unwrap_or_default());
    let mut print = 0u64;
    let mut add = |part: &dyn Fn(&mut std::collections::hash_map::DefaultHasher)| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        part(&mut h);
        print = print.wrapping_add(h.finish());
    };
    let mut seen_present: BTreeSet<String> = BTreeSet::new();
    let mut folder_plugin_paths: HashMap<String, Vec<(String, PathBuf)>> = HashMap::new();
    let reads = read_folders_with_progress(home, &mods, &all, progress);
    if progress.is_some_and(ScanProgress::is_cancelled) {
        out.cancelled = true;
        return out;
    }
    for (name, read) in all.into_iter().zip(reads) {
        let key = name.to_ascii_lowercase();
        let read = match read {
            FolderRead::Ok(r) => r,
            FolderRead::Missing => {
                let kept: Vec<String> = recorded.get(&key).into_iter().flatten().cloned().collect();
                add(&|h| (&key, &kept).hash(h));
                out.gone.insert(key, kept);
                continue;
            }
            FolderRead::Unreadable => {
                // Keep unreadable on-disk folders out of `out.gone` so they are not falsely
                // reported as missing; record an empty file list instead.
                let kept: Vec<String> = recorded.get(&key).into_iter().flatten().cloned().collect();
                for plug in &kept {
                    seen_present.insert(plug.clone());
                }
                add(&|h| (&key, "unreadable", &kept).hash(h));
                out.folders.insert(
                    name,
                    Folder {
                        files: Vec::new(),
                        top_level: Vec::new(),
                        kind: "",
                        note: String::new(),
                        source: None,
                        plugins: kept,
                    },
                );
                continue;
            }
        };
        let Read { files, top_level, kind, note, source, listed, stamps, plugin_paths } = read;
        for plug in &listed {
            seen_present.insert(plug.clone());
        }
        folder_plugin_paths.insert(key, plugin_paths);
        add(&|h| (&name, &files, &top_level, kind, &note, &source, &listed, &stamps).hash(h));
        out.folders.insert(name, Folder { files, top_level, kind, note, source, plugins: listed });
    }
    if let Some(p) = progress {
        if p.is_cancelled() {
            out.cancelled = true;
            return out;
        }
        p.set_phase("Checking game Data plugins…");
        p.set_current("");
    }
    let mut loose: Vec<(&String, (u64, Option<std::time::SystemTime>))> = loose_files.iter().map(|(k, p)| (k, file_stamp(p))).collect();
    loose.sort();
    add(&|h| loose.hash(h));
    let mut overwrite = plugins::plugins_in_tree(&home.overwrite());
    overwrite.sort_by_key(|(_, path)| path.components().count());
    for (name, path) in &overwrite {
        out.overwrite.entry(name.to_ascii_lowercase()).or_insert_with(|| path.clone());
    }
    let mut stamps: Vec<_> = overwrite.iter().map(|(_, path)| (path, file_stamp(path))).collect();
    stamps.sort();
    add(&|h| stamps.hash(h));
    out.data_plugins = game.map(|g| data_plugin_files(&g.data)).unwrap_or_default();
    let mut data: Vec<(&String, (u64, Option<std::time::SystemTime>))> = out.data_plugins.iter().map(|(k, p)| (k, file_stamp(p))).collect();
    data.sort();
    add(&|h| data.hash(h));
    out.print = print;
    if full {
        let mut present: Vec<String> = seen_present.into_iter().collect();
        for (_, path) in overwrite.iter().chain(&loose_files) {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if !present.iter().any(|p| p.eq_ignore_ascii_case(name)) {
                    present.push(name.to_string());
                }
            }
        }
        for path in out.data_plugins.values() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if !present.iter().any(|p| p.eq_ignore_ascii_case(name)) {
                    present.push(name.to_string());
                }
            }
        }
        plugins::sort_plugins(&mut present);
        out.present = Some(present);
    }
    if let Some(mod_rows) = rows {
        if progress.is_some_and(ScanProgress::is_cancelled) {
            out.cancelled = true;
            return out;
        }
        out.precomputed_rows_key = Some(mod_rows_key(mod_rows));
        let sources = resolve_precomputed_sources(mod_rows, &folder_plugin_paths, &out.overwrite, &loose_files, &out.data_plugins);
        if let Some(p) = progress {
            p.total.store(sources.len(), Ordering::Relaxed);
            p.done.store(0, Ordering::Relaxed);
            p.set_phase("Reading plugin masters…");
        }
        let plugin_files: HashSet<String> = sources.keys().cloned().collect();
        let mut plugin_masters: HashMap<String, plugins::Masters> = HashMap::with_capacity(sources.len());
        for (idx, (key, path)) in sources.into_iter().enumerate() {
            if let Some(p) = progress {
                if p.is_cancelled() {
                    out.cancelled = true;
                    return out;
                }
                p.set_current(&key);
            }
            plugin_masters.insert(key, plugins::read_masters(&path));
            if let Some(p) = progress {
                p.done.store(idx + 1, Ordering::Relaxed);
            }
        }
        out.precomputed_masters = Some((plugin_files, plugin_masters));

        if let Some(p) = progress {
            if p.is_cancelled() {
                out.cancelled = true;
                return out;
            }
            p.set_phase("Checking loose-file conflicts…");
            p.set_current("");
        }
        let row_flags: Vec<(String, bool)> = mod_rows.iter().map(|r| (r.name.clone(), r.on)).collect();
        let mut files_by_row: HashMap<String, Vec<String>> = HashMap::with_capacity(mod_rows.len());
        for row in mod_rows.iter().filter(|r| !r.separator) {
            if let Some((_, f)) = out.folders.iter().find(|(k, _)| k.eq_ignore_ascii_case(&row.name)) {
                files_by_row.insert(row.name.clone(), f.files.clone());
            }
        }
        let clashes = clash_notes(&row_flags, &files_by_row);
        let counts: HashMap<String, (usize, usize, usize, usize)> = clashes.iter().map(|(name, notes)| (name.clone(), conflict_counts(notes))).collect();
        out.precomputed_clashes = Some((clashes, counts));
    }
    out
}

/// Resolves winning plugin paths from already-scanned mod folders, loose plugins, and `Data`
/// using the exact precedence of `plugins::layered_plugin_files` + `Data`.
fn resolve_precomputed_sources(
    mod_rows: &[ModRow],
    folder_plugin_paths: &HashMap<String, Vec<(String, PathBuf)>>,
    overwrite: &HashMap<String, PathBuf>,
    loose_files: &[(String, PathBuf)],
    data_plugins: &HashMap<String, PathBuf>,
) -> HashMap<String, PathBuf> {
    let mut sources = overwrite.clone();
    for row in mod_rows.iter().rev().filter(|r| r.on && !r.separator) {
        if let Some(listed) = folder_plugin_paths.get(&row.name.to_ascii_lowercase()) {
            for (name, path) in listed {
                sources.entry(name.to_ascii_lowercase()).or_insert_with(|| path.clone());
            }
        }
    }
    for (key, path) in loose_files {
        sources.entry(key.clone()).or_insert_with(|| path.clone());
    }
    for (key, path) in data_plugins {
        sources.entry(key.clone()).or_insert_with(|| path.clone());
    }
    sources
}

/// What reading one mod folder gives, before it is put in a [`Scan`].
#[derive(Debug, PartialEq)]
struct Read {
    files: Vec<String>,
    top_level: Vec<String>,
    kind: &'static str,
    note: String,
    source: Option<String>,
    listed: Vec<String>,
    stamps: Vec<(u64, Option<std::time::SystemTime>)>,
    plugin_paths: Vec<(String, PathBuf)>,
}

/// Outcome of reading a single mod folder. Distinguishes a folder that is truly absent on disk
/// (`Missing`) from one that exists but cannot be opened (`Unreadable`, e.g. `PermissionDenied`).
#[derive(Debug, PartialEq)]
enum FolderRead {
    Ok(Read),
    Unreadable,
    Missing,
}

impl FolderRead {
    #[cfg(test)]
    fn ok(self) -> Option<Read> {
        match self {
            Self::Ok(r) => Some(r),
            Self::Unreadable | Self::Missing => None,
        }
    }
}

/// Reads one folder, distinguishing `NotFound` from permission/IO errors.
fn read_folder_cancellable(home: &EngineHome, mods: &std::path::Path, name: &str, cancel: Option<&AtomicBool>) -> FolderRead {
    let folder = mods.join(name);
    if let Err(e) = std::fs::read_dir(&folder) {
        return if e.kind() == std::io::ErrorKind::NotFound {
            FolderRead::Missing
        } else {
            FolderRead::Unreadable
        };
    }
    let files = mod_file_keys_cancellable(&folder, cancel);
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return FolderRead::Unreadable;
    }
    let top_level = top_level_names(&folder);
    let kind = if folder.is_symlink() { "linked" } else { crate::modlist::folder_type(&files, &top_level) };
    let note = std::fs::read_to_string(home.root.join("mod-meta").join(name).join("note.txt")).unwrap_or_default();
    let source = source_line(home, name);
    let mut plugin_paths = plugins::plugins_in_tree(&folder);
    let mut stamped: Vec<(String, (u64, Option<std::time::SystemTime>))> = plugin_paths.iter().map(|(n, p)| (n.clone(), file_stamp(p))).collect();
    stamped.sort();
    let (listed, stamps) = stamped.into_iter().unzip();
    plugin_paths.sort_by_key(|(_, path)| path.components().count());
    FolderRead::Ok(Read { files, top_level, kind, note, source, listed, stamps, plugin_paths })
}

#[cfg(test)]
fn read_folder(home: &EngineHome, mods: &std::path::Path, name: &str) -> Option<Read> {
    read_folder_cancellable(home, mods, name, None).ok()
}

#[cfg(test)]
fn read_folders(home: &EngineHome, mods: &std::path::Path, names: &[String]) -> Vec<Option<Read>> {
    read_folders_with_progress(home, mods, names, None).into_iter().map(FolderRead::ok).collect()
}

fn read_folders_with_progress(home: &EngineHome, mods: &std::path::Path, names: &[String], progress: Option<&ScanProgress>) -> Vec<FolderRead> {
    let cancel = progress.map(|p| &p.cancel);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8).min(names.len().max(1));
    let next = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<FolderRead>>> = names.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                if progress.is_some_and(ScanProgress::is_cancelled) {
                    break;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(name) = names.get(i) else { break };
                if let Some(p) = progress {
                    p.set_current(name);
                }
                let read = read_folder_cancellable(home, mods, name, cancel);
                if let Ok(mut slot) = slots[i].lock() {
                    *slot = Some(read);
                }
                if let Some(p) = progress {
                    p.done.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    if progress.is_some_and(ScanProgress::is_cancelled) {
        return Vec::new();
    }
    slots.into_iter().zip(names).map(|(slot, name)| slot.into_inner().ok().flatten().unwrap_or_else(|| read_folder_cancellable(home, mods, name, cancel))).collect()
}

/// A mod's install source as the table's tooltip shows it.
pub(super) fn source_line(home: &EngineHome, name: &str) -> Option<String> {
    if App::one_name(name).is_err() {
        return None;
    }
    let text = std::fs::read_to_string(home.root.join("mod-meta").join(name).join("source.txt")).ok()?;
    let mut lines = text.lines();
    let file = lines.next()?;
    let when = lines.next().unwrap_or("");
    let file = std::path::Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or(file);
    Some(format!("from {file} · {when}"))
}

/// Adds the folders `found` that no row names, at the bottom (`on` or off), and takes the
/// folder's own letter case for a row that matches one. Returns how many rows it added.
pub(super) fn add_found_rows(rows: &mut Vec<ModRow>, found: &[String], on: bool) -> usize {
    let mut added = 0;
    for name in found {
        match rows.iter_mut().find(|r| !r.separator && r.name.eq_ignore_ascii_case(name)) {
            // It may have come back in another letter case.
            Some(row) => row.name = name.clone(),
            None => {
                rows.push(ModRow::module(name.clone(), on));
                added += 1;
            }
        }
    }
    added
}

/// Keeps a selected row selected when [`add_found_rows`] is about to give it its folder's new
/// letter case: the selection goes by the row's exact name.
fn select_new_case(selected: &mut ModSelection, rows: &[ModRow], found: &[String]) {
    for row in rows.iter().filter(|r| !r.separator) {
        if let Some(name) = found.iter().find(|f| f.eq_ignore_ascii_case(&row.name) && **f != row.name) {
            selected.rename(&row.name, name);
        }
    }
}

impl App {
    /// The rows' folder names, for [`scan`].
    pub(super) fn scan_names(&self) -> Vec<String> {
        self.mod_rows.iter().filter(|r| !r.separator).map(|r| r.name.clone()).collect()
    }

    /// Puts a scan's result on the page: what each folder holds, the missing mods and the
    /// plugins they keep, the record of each mod's plugins, and the clashes.
    pub(super) fn apply_scan(&mut self, s: Scan) {
        self.plugin_folders.clear();
        self.plugin_masters.clear();
        self.plugin_home.clear();
        self.folder_counts.clear();
        self.folder_files.clear();
        self.folder_top_level.clear();
        self.folder_warnings.clear();
        self.folder_types.clear();
        self.mod_notes.clear();
        self.mod_sources.clear();
        self.row_plugins.clear();
        self.loose_plugins.clear();
        self.overwrite_plugins.clear();
        self.mod_missing.clear();
        self.kept_plugins.clear();
        let Some(home) = self.home.clone() else { return };
        self.loose_plugins = s.loose;
        self.overwrite_plugins = s.overwrite;
        let mut folders = s.folders;
        let record_path = home.root.join(crate::modlist::MOD_PLUGINS);
        let recorded = std::fs::read_to_string(&record_path).unwrap_or_default();
        // Only removing a mod forgets it: the rows of another profile may still list it.
        let mut record = crate::modlist::read_mod_plugins(&recorded);
        for row in &self.mod_rows {
            if row.separator {
                continue;
            }
            let key = row.name.to_ascii_lowercase();
            if let Some(kept) = s.gone.get(&key) {
                for plugin in kept {
                    let plugin = plugin.to_ascii_lowercase();
                    // A mod that is there wins the name; this only fills a gap, for the tick box.
                    self.plugin_home.entry(plugin.clone()).or_insert_with(|| row.name.clone());
                    self.kept_plugins.insert(plugin);
                }
                self.mod_missing.insert(key);
                continue;
            }
            // The folder may be keyed by the disk's letter case, the row by another.
            let disk_key = folders.keys().find(|k| k.eq_ignore_ascii_case(&row.name)).cloned();
            let Some(f) = disk_key.and_then(|k| folders.remove(&k)) else { continue };
            if f.plugins.is_empty() {
                record.remove(&key);
            } else {
                record.insert(key, f.plugins.iter().cloned().collect::<BTreeSet<_>>());
            }
            self.folder_counts.insert(row.name.clone(), f.plugins.len());
            self.folder_types.insert(row.name.clone(), f.kind);
            self.mod_notes.insert(row.name.clone(), f.note);
            if let Some(source) = f.source {
                self.mod_sources.insert(row.name.clone(), source);
            }
            self.row_plugins.insert(row.name.clone(), f.plugins.iter().map(|n| n.to_ascii_lowercase()).collect());
            self.folder_warnings.insert(row.name.clone(), crate::modlist::folder_kind(&f.files));
            self.folder_files.insert(row.name.clone(), f.files);
            self.folder_top_level.insert(row.name.clone(), f.top_level);
            for name in &f.plugins {
                let key = name.to_ascii_lowercase();
                self.plugin_home.insert(key.clone(), row.name.clone());
                if row.on {
                    self.plugin_folders.entry(key).or_default().push(row.name.clone());
                }
            }
        }
        let text = crate::modlist::mod_plugins_text(&record);
        if text != recorded && guard_write(&record_path, self.game().as_ref()).is_ok() {
            if let Err(e) = write_whole(&record_path, text.as_bytes()) {
                self.message = Some((e.to_string(), true));
            }
        }
        self.data_plugins = s.data_plugins;
        self.origins = super::plugin_origins(&self.mod_rows, &self.row_plugins, &self.loose_plugins, &self.overwrite_plugins);
        self.master_cache.clear();
        self.notes_gen = self.notes_gen.wrapping_add(1);
        self.scan_print = s.print;
        self.row_cache_dirty = true;
        let rows_unchanged = s.precomputed_rows_key == Some(mod_rows_key(&self.mod_rows));
        if rows_unchanged {
            if let Some((files, masters)) = s.precomputed_masters {
                self.plugin_files = files;
                self.plugin_masters = masters;
                self.master_files_key = Some(self.master_files_fingerprint());
                self.master_key = None;
            }
            if let Some((clashes, counts)) = s.precomputed_clashes {
                self.clashes = clashes;
                self.clash_counts = counts;
                self.refresh_cached_overlaps();
            } else {
                self.recompute_clashes();
            }
        } else {
            self.master_files_key = None;
            self.master_key = None;
            self.recompute_clashes();
        }
    }

    /// Gives every plugin in `present` a line, and drops the lines of plugins whose files are
    /// gone (not those of a missing mod). Returns how many lines it added.
    pub(super) fn adopt_present(&mut self, present: Option<Vec<String>>) -> usize {
        let Some(present) = present else { return 0 };
        let added = self.mods.as_mut().map_or(0, |list| list.add_new(&present).len());
        self.mods_present = present.into_iter().map(|s| s.to_ascii_lowercase()).collect();
        self.drop_gone_plugins();
        added
    }

    /// Why a refresh by itself waits: the game or an install runs, or the player is in the
    /// middle of something that points at a row by its place (a drag, a rename, a removal, a
    /// separator, a profile deletion), or the home folder is being copied.
    pub(in crate::app) fn auto_refresh_blocked(&self) -> bool {
        self.child.is_some()
            || self.bench.is_some()
            || self.install_job.is_some()
            || self.mod_drag.is_some()
            || self.mods_drag.is_some()
            || self.mod_rename.is_some()
            || self.mod_recycle.is_some()
            || self.separator_at.is_some()
            || self.separator_edit.is_some()
            || self.profile_delete_ask.is_some()
            || self.apply_ask
            || self.home_job.is_some()
    }

    /// Once a frame. Notes the window getting focus back, and on the Mods page, when nothing
    /// holds it, scans on a thread of its own and takes the result when it is ready. Says
    /// nothing when the scan found what the page already shows.
    pub(super) fn auto_refresh(&mut self, ctx: &eframe::egui::Context) {
        // A result for a page that is no longer open is not wanted.
        if self.page != Page::Mods {
            self.auto_scan = None;
        }
        // Coming back to the Mods page is a focus regain of its own: a refresh deferred
        // while another page was open (or a folder copied in meanwhile) is not lost.
        let on_mods = self.page == Page::Mods;
        if super::should_queue_mods_entry_refresh(on_mods, self.was_mods, self.jobs.is_scanning()) {
            self.auto_wanted = true;
            self.auto_retries = 0;
        }
        self.was_mods = on_mods;
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if focused && !self.was_focused {
            self.auto_wanted = true;
            self.auto_retries = 0;
        }
        self.was_focused = focused;
        if self.page != Page::Mods {
            self.auto_wanted = false;
        }
        if self.auto_refresh_blocked() || self.jobs.is_scanning() {
            return;
        }
        if let Some(rx) = &self.auto_scan {
            match rx.try_recv() {
                Ok(done) => {
                    self.auto_scan = None;
                    // The page changed since it was read (an install, a rename, a refresh): the
                    // result is old. Scan again.
                    if self.notes_gen == self.auto_gen {
                        self.take_auto_scan(done);
                    } else {
                        self.auto_wanted = true;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // The thread went away without sending (a panic in the scan): try
                    // again after a pause, a few times, then wait for the next focus.
                    self.auto_scan = None;
                    self.auto_retries = self.auto_retries.saturating_add(1);
                    if self.auto_retries < 5 {
                        self.auto_wanted = true;
                        self.auto_retry_at = Some(Instant::now() + AUTO_RETRY_PAUSE);
                    } else {
                        self.auto_wanted = false;
                    }
                }
            }
        }
        if let Some(at) = self.auto_retry_at {
            let now = Instant::now();
            if now < at {
                // Re-issued every frame while the retry is pending: a repaint requested
                // once, when the retry was set, would fire once and go dark again on an
                // idle launcher.
                ctx.request_repaint_after(at - now);
                return;
            }
            self.auto_retry_at = None;
        }
        if !self.auto_wanted || self.auto_scan.is_some() {
            return;
        }
        let Some(home) = self.home.clone() else { return };
        self.auto_wanted = false;
        let names = self.scan_names();
        let game = self.game();
        self.auto_gen = self.notes_gen;
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(scan(&home, game.as_ref(), &names, true));
            repaint.request_repaint();
        });
        self.auto_scan = Some(rx);
    }

    fn take_auto_scan(&mut self, mut s: Scan) {
        let present = s.present.take();
        let mut said: Vec<String> = Vec::new();
        let profiles_before: Vec<String> = self.profile_choices.iter().map(|(n, _)| n.clone()).collect();
        if let Some(name) = self.refresh_profile_list() {
            said.push(format!("profile {name} is gone, so no profile is open (the lists stay on the page)"));
        } else if profiles_before != self.profile_choices.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>() {
            said.push("profiles changed".into());
        }
        if !s.unread {
            self.auto_retries = 0;
            // The rows moved on while it ran (a rename, an install): scan again.
            if self.mod_rows.iter().any(|r| !r.separator && !s.covers(&r.name) && !s.new_folders.iter().any(|n| n.eq_ignore_ascii_case(&r.name))) {
                self.auto_wanted = true;
            } else if let Some(home) = self.home.clone() {
                let first = !home.root.join("mod-order.txt").is_file();
                select_new_case(&mut self.mod_selected, &self.mod_rows, &s.found);
                let new = add_found_rows(&mut self.mod_rows, &s.found, first);
                let was_missing = self.mod_missing.clone();
                let applied = new > 0 || s.print != self.scan_print;
                if applied {
                    self.apply_scan(s);
                    let newly = self.mod_missing.difference(&was_missing).count();
                    if new > 0 {
                        said.push(format!("{new} new"));
                    }
                    if newly > 0 {
                        said.push(format!("{newly} missing"));
                    }
                    if new == 0 && newly == 0 {
                        said.push("mod files changed".into());
                    }
                }
                let added = self.adopt_present(present);
                if applied {
                    self.drop_inactive_mod_plugins();
                }
                if added > 0 {
                    said.push(format!("{added} new plugin{}", if added == 1 { "" } else { "s" }));
                }
            }
        } else {
            // The mods folder could not be read (it is being replaced, perhaps): try
            // again after a pause, a few times, then wait for the next focus.
            self.auto_retries = self.auto_retries.saturating_add(1);
            if self.auto_retries < 5 {
                self.auto_wanted = true;
                self.auto_retry_at = Some(Instant::now() + AUTO_RETRY_PAUSE);
            }
        }
        if !said.is_empty() && !self.message.as_ref().is_some_and(|(_, bad)| *bad) {
            self.message = Some((format!("Mods refreshed: {}.", said.join(", ")), false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> (EngineHome, PathBuf) {
        let root = std::env::temp_dir().join(format!("nvf-scan-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("mods")).unwrap();
        (EngineHome::new(&root), root)
    }

    #[test]
    fn a_full_scan_finds_new_folders_and_missing_rows() {
        let (home, root) = home("full");
        for name in ["Here", "Copied In"] {
            std::fs::create_dir_all(home.mods().join(name)).unwrap();
        }
        std::fs::write(home.mods().join("Here").join("Here.esp"), b"TES4").unwrap();
        std::fs::write(root.join(crate::modlist::MOD_PLUGINS), "gone\tGone.esp\r\n").unwrap();
        let names = vec!["Here".to_string(), "Gone".to_string()];
        let s = scan(&home, None, &names, true);
        assert!(!s.unread);
        assert_eq!(s.new_folders, ["Copied In"]);
        assert_eq!(s.folders["Here"].plugins, ["Here.esp"]);
        assert_eq!(s.gone["gone"], ["Gone.esp"]);
        assert!(s.covers("Gone") && s.covers("Copied In") && !s.covers("Other"));
        // A scan by the rows alone looks for nothing else.
        assert!(scan(&home, None, &names, false).new_folders.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_selected_row_stays_selected_when_its_folder_changes_letter_case() {
        let mut rows = vec![ModRow::module("Pack", true), ModRow::module("Other", true)];
        let mut selected = ModSelection::default();
        selected.click(crate::mod_select::ClickKind::Plain, "Pack", &["Pack", "Other"]);
        let found = ["PACK".to_string(), "Other".to_string()];
        select_new_case(&mut selected, &rows, &found);
        assert_eq!(add_found_rows(&mut rows, &found, false), 0);
        assert_eq!(rows[0].name, "PACK");
        assert!(selected.contains("PACK") && !selected.contains("Other"));
        assert_eq!(selected.len(), 1);
    }

    #[test]
    fn the_fingerprint_changes_only_when_the_files_do() {
        let (home, root) = home("print");
        std::fs::create_dir_all(home.mods().join("Pack")).unwrap();
        let names = vec!["Pack".to_string()];
        let first = scan(&home, None, &names, true).print;
        assert_eq!(first, scan(&home, None, &names, false).print, "a full scan with nothing new reads the same");
        std::fs::write(home.mods().join("Pack").join("a.txt"), b"x").unwrap();
        let second = scan(&home, None, &names, true).print;
        assert_ne!(first, second);
        std::fs::remove_dir_all(home.mods().join("Pack")).unwrap();
        assert_ne!(second, scan(&home, None, &names, true).print);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn set_mtime(path: &std::path::Path, secs_since_epoch: u64) {
        let t = std::time::UNIX_EPOCH + Duration::from_secs(secs_since_epoch);
        std::fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn the_fingerprint_ignores_row_order_and_sees_a_plugin_replaced_in_place() {
        let (home, root) = home("order");
        for name in ["A", "B"] {
            std::fs::create_dir_all(home.mods().join(name)).unwrap();
        }
        let plugin = home.mods().join("A").join("A.esp");
        std::fs::write(&plugin, b"TES4").unwrap();
        set_mtime(&plugin, 1_700_000_000);
        let ab = vec!["A".to_string(), "B".to_string()];
        let ba = vec!["B".to_string(), "A".to_string()];
        let first = scan(&home, None, &ab, true).print;
        assert_eq!(first, scan(&home, None, &ba, true).print, "a drag changes no file");
        std::fs::write(&plugin, b"TES5").unwrap();
        set_mtime(&plugin, 1_700_000_060);
        let second = scan(&home, None, &ab, true).print;
        assert_ne!(first, second, "mod-folder plugin: same name + same size, new mtime");
        std::fs::write(&plugin, b"TES4 and more").unwrap();
        assert_ne!(second, scan(&home, None, &ab, true).print, "mod-folder plugin: same name, new size");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_fingerprint_sees_loose_and_data_plugins_replaced_in_place() {
        let (home, root) = home("loose-data");
        let game_root = root.join("game");
        std::fs::create_dir_all(game_root.join("Data")).unwrap();
        let base_esm = game_root.join("Data").join("FalloutNV.esm");
        let data_esp = game_root.join("Data").join("DataMod.esp");
        let loose_esp = home.mods().join("LooseMod.esp");
        std::fs::write(&base_esm, b"TES4").unwrap();
        std::fs::write(&data_esp, b"TES4").unwrap();
        std::fs::write(&loose_esp, b"TES4").unwrap();
        set_mtime(&base_esm, 1_700_000_000);
        set_mtime(&data_esp, 1_700_000_000);
        set_mtime(&loose_esp, 1_700_000_000);
        let game = GameInstall::open(&game_root).unwrap();

        let p0 = scan(&home, Some(&game), &[], true).print;
        std::fs::write(&loose_esp, b"TES4_LONGER").unwrap();
        set_mtime(&loose_esp, 1_700_000_000);
        let p1 = scan(&home, Some(&game), &[], true).print;
        assert_ne!(p0, p1);
        std::fs::write(&loose_esp, b"TES5_LONGER").unwrap();
        set_mtime(&loose_esp, 1_700_000_060);
        let p2 = scan(&home, Some(&game), &[], true).print;
        assert_ne!(p1, p2);
        std::fs::write(&data_esp, b"TES5").unwrap();
        set_mtime(&data_esp, 1_700_000_060);
        let p3 = scan(&home, Some(&game), &[], true).print;
        assert_ne!(p2, p3);
        std::fs::write(&data_esp, b"TES4_BIGGER").unwrap();
        set_mtime(&data_esp, 1_700_000_060);
        let p4 = scan(&home, Some(&game), &[], true).print;
        assert_ne!(p3, p4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn full_scan_present_order_matches_data_plugins_masters_first() {
        let (home, root) = home("present-order");
        let game_root = root.join("game");
        std::fs::create_dir_all(game_root.join("Data")).unwrap();
        for name in ["Zebra.esp", "FalloutNV.esm", "DeadMoney.esm", "CustomMaster.esm", "Alpha.esp"] {
            std::fs::write(game_root.join("Data").join(name), b"TES4").unwrap();
        }
        std::fs::create_dir_all(home.mods().join("ModA")).unwrap();
        std::fs::write(home.mods().join("ModA").join("AAAMod.esp"), b"TES4").unwrap();
        std::fs::write(home.mods().join("ModA").join("BetaMaster.esm"), b"TES4").unwrap();
        std::fs::write(home.mods().join("Loose.esp"), b"TES4").unwrap();
        let game = GameInstall::open(&game_root).unwrap();

        let s = scan(&home, Some(&game), &["ModA".to_string()], true);
        let present = s.present.expect("full scan populates present plugins");
        assert_eq!(
            present,
            vec!["FalloutNV.esm", "DeadMoney.esm", "BetaMaster.esm", "CustomMaster.esm", "AAAMod.esp", "Alpha.esp", "Loose.esp", "Zebra.esp"]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn overwrite_plugins_are_discovered_on_a_fresh_home_and_invalidate_the_scan() {
        let (home, root) = home("overwrite-scan");
        let before = scan(&home, None, &[], true);
        std::fs::create_dir_all(home.overwrite()).unwrap();
        let path = home.overwrite().join("New.esp");
        std::fs::write(&path, b"TES4").unwrap();
        let s = scan_with_progress_and_rows(&home, None, &[], Some(&[]), true, None);
        assert_ne!(s.print, before.print);
        assert_eq!(s.present.unwrap(), ["New.esp"]);
        assert_eq!(s.overwrite["new.esp"], path);
        assert!(s.precomputed_masters.unwrap().0.contains("new.esp"));
        assert_eq!(super::super::master_sources(Some(&home.mods()), &[], &HashMap::new())["new.esp"], path);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn mod_rows_key_detects_mid_scan_row_changes() {
        let a = vec![ModRow::module("One", true), ModRow::module("Two", true)];
        let b = vec![ModRow::module("One", false), ModRow::module("Two", true)];
        let c = vec![ModRow::module("Two", true), ModRow::module("One", true)];
        assert_ne!(mod_rows_key(&a), mod_rows_key(&b));
        assert_ne!(mod_rows_key(&a), mod_rows_key(&c));
    }

    #[test]
    fn fresh_home_without_mods_dir_still_discovers_data_plugins() {
        let root = std::env::temp_dir().join(format!("nvf-scan-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let game_root = root.join("game");
        std::fs::create_dir_all(game_root.join("Data")).unwrap();
        std::fs::write(game_root.join("Data").join("FalloutNV.esm"), b"TES4").unwrap();
        let game = GameInstall::open(&game_root).unwrap();
        let home = EngineHome::new(&root);
        assert!(!home.mods().exists());

        let s = scan(&home, Some(&game), &[], true);
        assert!(!s.unread);
        assert_eq!(s.present.as_deref(), Some(&["FalloutNV.esm".to_string()][..]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_precomputed_sources_matches_layered_precedence() {
        let rows = vec![ModRow::module("Low", true), ModRow::module("High", true), ModRow::module("Disabled", false)];
        let mut by_folder: HashMap<String, Vec<(String, PathBuf)>> = HashMap::new();
        by_folder.insert("low".into(), vec![("Shared.esp".into(), PathBuf::from("low/Shared.esp")), ("OnlyLow.esp".into(), PathBuf::from("low/OnlyLow.esp"))]);
        by_folder.insert("high".into(), vec![("Shared.esp".into(), PathBuf::from("high/Shared.esp"))]);
        by_folder.insert("disabled".into(), vec![("Shared.esp".into(), PathBuf::from("disabled/Shared.esp")), ("OnlyOff.esp".into(), PathBuf::from("disabled/OnlyOff.esp"))]);
        let loose = vec![("shared.esp".into(), PathBuf::from("mods/Shared.esp")), ("loose.esp".into(), PathBuf::from("mods/Loose.esp"))];
        let mut data = HashMap::new();
        data.insert("falloutnv.esm".into(), PathBuf::from("Data/FalloutNV.esm"));
        data.insert("loose.esp".into(), PathBuf::from("Data/Loose.esp"));

        let got = resolve_precomputed_sources(&rows, &by_folder, &HashMap::new(), &loose, &data);
        assert_eq!(got.get("shared.esp"), Some(&PathBuf::from("high/Shared.esp")));
        assert_eq!(got.get("onlylow.esp"), Some(&PathBuf::from("low/OnlyLow.esp")));
        assert_eq!(got.get("loose.esp"), Some(&PathBuf::from("mods/Loose.esp")));
        assert_eq!(got.get("falloutnv.esm"), Some(&PathBuf::from("Data/FalloutNV.esm")));
        assert!(!got.contains_key("onlyoff.esp"));
    }

    #[test]
    fn cancelled_scan_exits_early_and_marks_cancelled() {
        let (home, root) = home("cancelled");
        std::fs::create_dir_all(home.mods().join("ModA")).unwrap();
        let prog = ScanProgress::default();
        prog.cancel();
        let s = scan_with_progress_and_rows(&home, None, &["ModA".to_string()], None, true, Some(&prog));
        assert!(s.cancelled);
        assert!(s.folders.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unreadable_mods_folder_is_not_a_scan() {
        let (home, root) = home("unread");
        std::fs::remove_dir_all(home.mods()).unwrap();
        let s = scan(&home, None, &["Pack".to_string()], true);
        assert!(s.unread && s.folders.is_empty() && s.gone.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn found_folders_start_off_and_a_changed_case_is_taken() {
        let mut rows = vec![ModRow::module("Foo", true), ModRow::divider("Sep")];
        let added = add_found_rows(&mut rows, &["foo".to_string(), "New".to_string()], false);
        assert_eq!(added, 1);
        let seen: Vec<(&str, bool)> = rows.iter().map(|r| (r.name.as_str(), r.on)).collect();
        assert_eq!(seen, [("foo", true), ("Sep", false), ("New", false)]);
    }

    /// `NVF_BENCH_MODS=<mods folder> cargo test -p nvf-launcher --profile release-quick read_folders_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a real mods folder in NVF_BENCH_MODS"]
    fn read_folders_bench_matches_one_after_another() {
        let Some(mods) = std::env::var_os("NVF_BENCH_MODS").map(PathBuf::from) else { return };
        let (home, root) = home("bench");
        let names: Vec<String> = crate::modlist::mod_folders(&mods).expect("the mods folder is readable");
        // One untimed pass, so neither timed run pays for a cold disk cache.
        let _ = read_folders(&home, &mods, &names);
        let started = Instant::now();
        let one_by_one: Vec<Option<Read>> = names.iter().map(|n| read_folder(&home, &mods, n)).collect();
        let serial = started.elapsed();
        let started = Instant::now();
        let together = read_folders(&home, &mods, &names);
        let parallel = started.elapsed();
        println!("{} folders: one after another {serial:?}, side by side {parallel:?}", names.len());
        assert_eq!(one_by_one, together);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_folders_side_by_side_matches_one_after_another() {
        let (home, root) = home("side");
        let mods = home.mods();
        // Two folders with one plugin name in different case, a loose plugin at the top of the
        // mods folder, a skipped `docs` folder, and a name whose folder is gone.
        for (dir, file) in [("One", "A.esp"), ("Two", "a.ESP"), ("Two", "B.esm"), ("docs", "Skipped.esp")] {
            std::fs::create_dir_all(mods.join(dir)).unwrap();
            std::fs::write(mods.join(dir).join(file), dir).unwrap();
        }
        std::fs::write(mods.join("Loose.esp"), "top").unwrap();
        let names: Vec<String> = ["One", "Gone", "Two", "docs"].iter().map(|s| s.to_string()).collect();
        let together = read_folders(&home, &mods, &names);
        let one_by_one: Vec<Option<Read>> = names.iter().map(|n| read_folder(&home, &mods, n)).collect();
        assert_eq!(one_by_one, together);
        assert!(together[1].is_none(), "the folder that is gone");
        assert_eq!(together[0].as_ref().map(|r| r.listed.clone()), Some(vec!["A.esp".to_string()]));
        assert_eq!(together[2].as_ref().map(|r| r.listed.clone()), Some(vec!["B.esm".to_string(), "a.ESP".to_string()]));
        // A folder named `docs` is read when a row names it; only a walk inside a folder skips one.
        assert_eq!(together[3].as_ref().map(|r| r.listed.clone()), Some(vec!["Skipped.esp".to_string()]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_named_in_another_case_than_its_row_is_found_not_gone() {
        let (home, root) = home("case");
        std::fs::create_dir_all(home.mods().join("Foo")).unwrap();
        std::fs::write(home.mods().join("Foo").join("Foo.esp"), b"TES4").unwrap();
        // The row says `foo`, the disk says `Foo`: a full scan goes by the disk.
        let s = scan(&home, None, &["foo".to_string()], true);
        assert!(!s.gone.contains_key("foo"), "the folder is there, in another case");
        assert_eq!(s.folders["Foo"].plugins, ["Foo.esp"]);
        assert!(s.covers("foo"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mod_file_keys_cancellable_stops_when_cancelled() {
        let (home, root) = home("cancel-walk");
        let dir = home.mods().join("ModA");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.esp"), b"TES4").unwrap();
        let flag = AtomicBool::new(true);
        assert!(super::mod_file_keys_cancellable(&dir, Some(&flag)).is_empty());
        flag.store(false, Ordering::Relaxed);
        assert_eq!(super::mod_file_keys_cancellable(&dir, Some(&flag)), vec!["a.esp"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_mod_folder_is_not_classified_as_missing() {
        use std::os::unix::fs::PermissionsExt;
        // Skip when running as root (euid 0 ignores chmod 000).
        if std::fs::read_to_string("/proc/self/status").is_ok_and(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t"))) {
            return;
        }
        let (home, root) = home("unreadable");
        let dir = home.mods().join("LockedMod");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("locked.esp"), b"TES4").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let s = scan(&home, None, &["LockedMod".to_string()], false);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!s.gone.contains_key("lockedmod"), "existing unreadable folder must not be marked missing");
        assert!(s.folders.contains_key("LockedMod"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
