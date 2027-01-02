//! The launcher's window: Home (news), Settings, Mods and Game folder pages beside a bar
//! that starts the game.

use crate::catalog::{self, Catalog, Kind, Row};
use crate::catalog::rule_holds;
use crate::channel::{self as chan, shown_version, Channel};
use crate::home_folder;
use crate::intro;
use crate::launch::{self, Start};
use crate::motion;
use crate::news::{self, Post, Source};
use crate::path_box::{self, PathBox, PathKind};
use crate::skin_paint::{self, card as skin_card};
use crate::system_dialog;
use crate::theme;
use crate::tools::{self, Tool};
use crate::update::{self, Msg, Phase, Place};

mod mods;
mod mods_warning;
use mods::{
    byte_size, overwrite_files, resolve_existing, sweep_parts, warn_mark, DOWNLOADS, HeldInstall, InstallDone,
    insertion_index, move_target,
    InstallJob, InstallStep, KeepJob, ManualAsk, OwnClose, PlaceFrom, PROFILE_LOCKS, QuickAsk,
    QUIT_UNPACK_WAIT, RootAsk, TOOL_ACKS, TOOLS,
};
#[cfg(test)]
use mods::{
    dir_is_under, download_files, keep_copy, log_tail, part_owner, part_path,
    row_after_remove, source_file, write_dropped_bytes,
};
mod parts;
pub(crate) mod pictures;
mod post_head;
mod styles;
pub(crate) mod scan;
mod themes;
pub use parts::default_icon;
use nvf_settings_layout::menu;
use eframe::egui::{self, load::Bytes, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Stroke, Vec2};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use fnv_install::{guard_write, ini_get, ini_set, plugins, write_whole, Config, EngineHome, GameInstall};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

const LOGO: &[u8] = include_bytes!("../assets/logo-256.png");
/// The launcher's own keys in the home's INI.
const LAUNCHER: &str = "Launcher";
/// How much of a long post shows before "Read more".
const PREVIEW_CHARS: usize = 700;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Settings,
    Mods,
    CodeMods,
    Game,
    /// Co-op: what it is and Play Co-Op (the game's main menu, where co-op is turned on).
    Coop,
    /// Benchmark (#5085): runs the engine's benchmark and shows the newest result.
    Benchmark,
}

enum NewsState {
    Off,
    Loading,
    Shown(Source),
    Failed(String),
}

/// The Game folder page's NVForever.ini keys (#3483): the keys this launcher reads that are not
/// rows of the game's menu, the new game's start among them (#4313). `[Game] Path` has its own
/// box and Save on that page.
#[derive(Debug, Clone, Default, PartialEq)]
struct IniForm {
    /// `[General] sCharGenQuest` and `sIntroMovie` (src/start.rs).
    start: crate::start::Fields,
    /// `[Launcher] Exe`; empty starts the program beside the launcher.
    exe: String,
    /// `[Launcher] News`.
    news: bool,
    /// `[Launcher] CloseOnPlay`.
    close: bool,
}

/// Whether `path` lies in `tree`, as typed or resolved (the runtime's mount path keeps `TMPDIR`
/// as given, while the launcher's own path is resolved).
fn in_tree(path: &Path, tree: &Path) -> bool {
    path.starts_with(tree) || std::fs::canonicalize(path).is_ok_and(|p| std::fs::canonicalize(tree).is_ok_and(|t| p.starts_with(t)))
}

/// Why the game program `exe` cannot be stored, when it lies in the running AppImage's mounted
/// tree `mount` (#6630): for every way of setting `[Launcher] Exe`.
fn mounted_exe_refusal(exe: &Path, mount: Option<&Path>) -> Option<String> {
    mount.filter(|m| in_tree(exe, m)).map(|_| format!("{} is inside the running AppImage, which goes away when it closes", exe.display()))
}

impl IniForm {
    /// The form as the INI `text` has it, with the launcher's defaults for keys it lacks.
    fn read(text: &str) -> IniForm {
        let flag = |key, default| ini_get(text, LAUNCHER, key).map_or(default, |v| v != "0");
        IniForm {
            start: crate::start::Fields::read(text),
            exe: ini_get(text, LAUNCHER, "Exe").unwrap_or_default(),
            news: flag("News", true),
            close: flag("CloseOnPlay", false),
        }
    }

    /// The form as it would be saved: the typed program without surrounding spaces.
    fn trimmed(&self) -> IniForm {
        IniForm { exe: self.exe.trim().to_string(), ..self.clone() }
    }

    /// Why this form cannot be saved over `was` (the INI as read), if it cannot. Only a
    /// changed program is checked, so a saved one that went missing (an unplugged drive) does
    /// not stop the other keys being saved. An empty program clears `Exe`. `mount` is the
    /// running AppImage's mounted tree: a program there goes away when the AppImage closes, and
    /// another local user could put a file at that path later, so it is refused (#6630).
    fn check(&self, was: &IniForm, is_file: impl Fn(&str) -> bool, mount: Option<&Path>) -> Result<(), String> {
        let now = self.trimmed();
        if now.exe != was.exe && !now.exe.is_empty() && !is_file(&now.exe) {
            return Err(format!("{} is not a file.", now.exe));
        }
        if now.exe != was.exe {
            if let Some(why) = mounted_exe_refusal(Path::new(&now.exe), mount) {
                return Err(format!("{why}: leave the box empty to start the AppImage's own game."));
            }
        }
        Ok(())
    }

    /// `text` with the keys this form changed from `was` set, as the game tabs' Save writes
    /// only the rows that changed; every other line is kept.
    fn apply(&self, was: &IniForm, text: &str) -> String {
        let now = self.trimmed();
        let flag = |on: bool| if on { "1" } else { "0" };
        let mut t = text.to_string();
        if now.start != was.start {
            t = now.start.write(&t);
        }
        if now.exe != was.exe {
            t = ini_set(&t, LAUNCHER, "Exe", &now.exe);
        }
        if now.news != was.news {
            t = ini_set(&t, LAUNCHER, "News", flag(now.news));
        }
        if now.close != was.close {
            t = ini_set(&t, LAUNCHER, "CloseOnPlay", flag(now.close));
        }
        t
    }
}

type NewsResult = Result<(Vec<Post>, Source), String>;
type NextResult = Result<Option<news::NextRelease>, String>;
type LatestResult = Result<Option<news::Latest>, String>;
type NightlyList = Result<Vec<news::Latest>, String>;

/// Where the updater is (docs/design/launcher.md "Updater").
enum Upd {
    Idle,
    Working { phase: Phase, done: u64, total: u64 },
    /// Downloaded and checked; installs as soon as the game is not running.
    Ready(update::Ready),
    Installing,
    /// The new AppImage was started and is watched until it is up (`App::watch_start`).
    Starting,
    /// The swap is done and the new launcher was started: this window is closing (#3117).
    Closing,
    Failed(String),
}

impl Upd {
    /// Whether a close of the window is refused: only during the swap itself, and for the
    /// moment in which a new AppImage that does not start is replaced by the old one. The launcher's
    /// own close after the swap arrives as a close request one frame later, so the state has
    /// to have left `Installing` by then or the launcher cancels its own close (#3117).
    fn refuses_close(&self) -> bool {
        matches!(self, Upd::Installing | Upd::Starting)
    }

    /// The state once the swap went in, by whether the new launcher could be started.
    fn installed(restarted: &Result<(), String>) -> Upd {
        if restarted.is_ok() { Upd::Closing } else { Upd::Idle }
    }
}

/// A launcher started by this one, until it is known to run.
struct Started {
    child: std::process::Child,
    at: std::time::Instant,
    what: Starting,
    /// What this window says when it has to ask before closing ([`App::close_self`]).
    why: &'static str,
}

/// What was started, and so what is undone when it does not run.
enum Starting {
    /// The AppImage after its file was replaced: the version now in the file.
    Swapped(String),
    /// The other build ([`App::switch_channel`]), from the AppImage or to it.
    Switched(Channel),
}

/// Where Remove mod puts a mod folder, as the player knows it.
const BIN: &str = if cfg!(windows) { "the Recycle Bin" } else { "the Trash" };

/// The launcher's version: its build's, or `NVF_LAUNCHER_VERSION` (a test aid: a launcher
/// that takes itself for an older version offers the newest release as an update, so the
/// updater can be tried against a real release; docs/design/launcher.md). A nightly's is its
/// build id (`20261212.1`): what its updater compares, names kept versions by and shows
/// through [`shown_version`] (docs/design/nightly-channel.md §5, §7).
fn version() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let built = nvf_build::build_id().filter(|id| news::is_build_id(id)).unwrap_or(env!("CARGO_PKG_VERSION"));
        std::env::var("NVF_LAUNCHER_VERSION").ok().filter(|v| update::test_aids() && update::safe_component(v)).unwrap_or_else(|| built.to_string())
    })
}

/// At start, before any window opens (main.rs): when the INI wants the other channel and it
/// is installed, start its launcher and say so; this one then exits (docs/design/
/// nightly-channel.md §7). Not after the updater or the other launcher started this one.
pub fn hand_over_to_wanted_channel() -> bool {
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) else { return false };
    let Ok(here) = chan::Here::new(dir, update::appimage().as_ref()) else { return false };
    // The AppImage tells its nightly where it is now, before that one opens.
    if here.image.is_some() {
        let _ = here.remember();
    }
    let started_by_us = |a: &str| [chan::HANDOFF_ARG, "--updated", "--rolled-back"].contains(&a);
    if std::env::args().skip(1).any(|a| started_by_us(&a)) {
        return false;
    }
    let Some(home) = EngineHome::user() else { return false };
    let text = std::fs::read_to_string(home.config_file()).unwrap_or_default();
    let Some(build) = here.handoff(chan::wanted(&text)) else { return false };
    match update::start(&build.program(), crate::protocol::channel_args(std::env::args_os().skip(1))) {
        // The AppImage and its nightly are built differently: one may run here and the other not.
        Ok(child) => !here.with_appimage() || update::came_up(child).is_ok(),
        Err(_) => false,
    }
}

/// Whether the updater started this launcher, a moment after it replaced the files. The launcher
/// before it is still open then and may need the version it kept.
fn after_a_swap(mut args: impl Iterator<Item = String>) -> bool {
    args.any(|a| a == "--updated" || a == "--rolled-back")
}

/// The test aid `NVF_LAUNCHER_UPDATE=now` (debug builds and tests only, like the other updater
/// aids): the update dialog's Update now is pressed for the tester, so a whole update (download,
/// swap, the new launcher started, this one closed) runs without a hand on the window (#5453).
/// The launcher the update starts (`--updated`) inherits the variable but does not update again.
fn auto_update(aid: Option<&str>, test_aids: bool, mut args: impl Iterator<Item = String>) -> bool {
    test_aids && aid == Some("now") && !args.any(|a| a == "--updated" || a == "--rolled-back")
}

/// The message line while the game starts, cleared when it ends without an error.
const STARTING: &str = "The game is starting…";

/// Play listed hand-copied mod folders off instead of loading them, so say so where Play is
/// pressed (#8237 review): before this they loaded, now they wait ticked on the Mods page.
fn new_folders_listed_message(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 new mod folder was added to the list, off: tick it on the Mods page to load it.".into()),
        n => Some(format!("{n} new mod folders were added to the list, off: tick them on the Mods page to load them.")),
    }
}

/// On a start with no game folder set (#2938): at the launcher's start, and on Play.
const NEEDS_FOLDER: &str = "Set your Fallout: New Vegas folder here, then Save: the game needs it to start.";
const NEEDS_FOLDER_FIRST: &str = "Set your Fallout: New Vegas folder first (here, then Save): the game cannot start without it.";

#[derive(Clone)]
struct NewestSave {
    path: PathBuf,
    name: String,
    detail: String,
    shot: Option<Arc<[u8]>>,
}

pub struct App {
    page: Page,
    inbox: Option<crate::protocol::Inbox>,
    code_mods: crate::codemods::view::Browser,
    home: Option<EngineHome>,
    ini_text: String,
    message: Option<(String, bool)>,
    // Settings.
    /// The game's settings menu (src/catalog.rs): its rows, its tabs' names and the words shown.
    rows: Vec<Row>,
    tabs: Vec<String>,
    tab_labels: Vec<String>,
    tab: usize,
    /// The Game folder page's NVForever.ini keys as edited ([`IniForm`]).
    ini: IniForm,
    /// `[Launcher] Scanlines`: the terminal themes' scanlines (docs/design/launcher-themes.md).
    scanlines: theme::Scanlines,
    /// The [`theme::revision`] egui's style was last set for: [`theme::apply`] runs again
    /// when it changes.
    theme_applied: u64,
    /// The player's themes, the dropdown's state and the theme editor (src/app/themes.rs).
    themes: themes::Themes,
    pictures: pictures::Pictures,
    /// The style in use, and whether it was picked just now (src/app/styles.rs).
    skins: crate::skin::Skins,
    style_retry: bool,
    anim_gov: crate::skin_anim::Governor,
    anim_epoch: Option<std::time::Instant>,
    anim_ticking: bool,
    /// Custom heading font loader and transition tracker (phase 5, src/app/styles.rs).
    theme_fonts: styles::ThemeFonts,
    heading_fonts: crate::fonts::HeadingFonts,
    words: HashMap<&'static str, &'static [&'static str]>,
    lists: HashMap<&'static str, &'static [&'static str]>,
    stored: BTreeMap<String, String>,
    edits: BTreeMap<String, String>,
    // Game folder.
    game_edit: String,
    /// The Home folder row's move waiting for the player's Move or Cancel (#6080).
    home_pending: Option<home_folder::Pending>,
    /// A home move running off the UI thread: its target and its answer.
    home_job: Option<(PathBuf, Receiver<Result<fnv_install::home_location::CopyReport, String>>)>,
    /// The start card's Custom… window, open while `Some`: the quest and film as typed there,
    /// put into the NVForever.ini card's start by its OK (#4288, #4313).
    start_custom: Option<crate::start::Fields>,
    // Mods.
    mods: Option<plugins::PluginList>,
    mods_dirty: bool,
    /// The row being dragged in the load order.
    mods_drag: Option<usize>,
    /// How many load-order backups to keep. The cap, not how many exist now.
    backup_max: u32,
    /// A lower cap waiting on a yes before the oldest backups are deleted.
    backup_cut: Option<u32>,
    /// The backup Load backup writes into a profile (`plugins-<this>.txt`).
    backup_pick: Option<String>,
    /// The mod list. A lower ticked mod wins a loose file. Apply does not link into Data.
    mod_rows: Vec<ModRow>,
    /// The mod row being dragged. A locked row stays put.
    mod_drag: Option<usize>,
    /// Plugin names found when the mod list was opened or refreshed.
    mods_present: HashSet<String>,
    /// Listed mods (lower case) whose folder is not there. They stay listed until removed.
    mod_missing: HashSet<String>,
    /// Plugins (lower case) of the missing mods, kept in the load order.
    kept_plugins: HashSet<String>,
    /// The window had focus at the last frame.
    was_focused: bool,
    /// A refresh by itself is due (the window got focus back); it waits while something holds it.
    auto_wanted: bool,
    /// The scan a refresh by itself is running on a thread of its own.
    auto_scan: Option<Receiver<scan::Scan>>,
    /// `notes_gen` when that scan was started.
    auto_gen: u64,
    /// The Mods page was open at the last frame.
    was_mods: bool,
    /// Scans of a refresh by itself that failed in a row (a thread that sent nothing, or a
    /// mods folder that could not be read); at the limit the refresh waits for the next focus.
    auto_retries: u8,
    /// When a failed scan is tried again. A deadline, not a frame count: the launcher is
    /// idle between frames, so counting frames could leave the retry waiting for the next
    /// interaction instead of the pause (peer review on #8256).
    auto_retry_at: Option<std::time::Instant>,
    /// What the last scan put on the page said; a scan that says the same changes nothing.
    scan_print: u64,
    /// Plugin name, then the ticked mods that contain it, top of the mod list first.
    plugin_folders: HashMap<String, Vec<String>>,
    /// What the header of each plugin the game would open says about its masters, by
    /// lowercase name.
    plugin_masters: HashMap<String, plugins::Masters>,
    /// Lowercase names of the plugins with a file the game opens: the mod folders that are
    /// on, the top of the mods folder, or Data (`plugins::layered_plugin_files`).
    plugin_files: HashSet<String>,
    /// The enabled plugins' master checks (`modlist::check_masters`), made again only when
    /// [`App::master_fingerprint`] changes.
    master_checks: HashMap<String, crate::modlist::MasterCheck>,
    master_key: Option<u64>,
    /// The part of that fingerprint the plugin files come from (the folders and the scan),
    /// so a plugin moved or ticked does not walk the mod folders again.
    master_files_key: Option<u64>,
    /// The plugins in the game's Data folder, by lowercase name, from the last folder scan.
    data_plugins: HashMap<String, PathBuf>,
    /// What each plugin file's header said, by path, so a folder switched on or off does not
    /// read every header again. Emptied by each folder scan.
    master_cache: HashMap<PathBuf, plugins::Masters>,
    /// Counts [`App::refresh_plugin_notes`] runs: the folders and files behind the checks.
    notes_gen: u64,
    /// A start waiting for "Play anyway" while plugins would be left out for their masters.
    master_ask: Option<Start>,
    /// The next start skips that question once (the player said Play anyway).
    masters_waved: bool,
    /// Plugin name, then the mod it belongs to. A lower mod wins.
    plugin_home: HashMap<String, String>,
    /// Plugin name, then where under the mods folder it is read from, for the page's rows as
    /// they are this frame (`plugin_origins`). `plugin_origin` adds `Data`.
    origins: HashMap<String, Origin>,
    /// Each mod folder's plugins, lower case, from the last folder scan (`plugins_in_tree`).
    row_plugins: HashMap<String, Vec<String>>,
    /// Plugins loose at the top of the mods folder, from the last folder scan.
    loose_plugins: HashSet<String>,
    overwrite_plugins: HashMap<String, PathBuf>,
    /// The plugin list's view: load order, or sorted by the Origin column.
    plugin_sort: PluginSort,
    /// How many plugins each mod contains.
    folder_counts: HashMap<String, usize>,
    /// Loose files and plugins in each mod, relative to its Data folder when it has one.
    folder_files: HashMap<String, Vec<String>>,
    /// Top-level entry names inside each mod folder (for DLL/exe detection & folder classification).
    folder_top_level: HashMap<String, Vec<String>>,
    /// Precomputed folder warning (`""`, `"empty"`, or `"no-game-files"`) from the last scan.
    folder_warnings: HashMap<String, &'static str>,
    /// Cached NVForever feature overlaps (`mod_overlap::find_with_files`) from the last scan/mutation.
    cached_overlaps: Vec<nvf_settings_layout::mod_overlap::Found>,
    /// Offline compatibility assessments keyed by mod folder name (`#6923`).
    mod_compat: HashMap<String, nvf_settings_layout::mod_runtime::ModAssessment>,
    /// Per-plugin `fnvtool ext connections` results keyed by lowercase plugin name.
    script_scan_results: HashMap<String, nvf_settings_layout::mod_runtime::ScriptScanRow>,
    /// Fingerprint for which `script_scan_results` was computed.
    script_scan_fp: Option<u64>,
    /// Cached result of checking whether sibling `fnvtool` exists for the current `exe` path.
    fnvtool_available: Option<(Option<PathBuf>, bool)>,
    /// Active status filter pill inside the right-pane `Compat` tab.
    compat_tab_filter: Option<nvf_settings_layout::mod_runtime::CompatStatus>,
    /// What each mod folder holds: data, game-root or both (`modlist::folder_type`), or
    /// `linked` when the folder in `mods` is a link to where it really sits.
    folder_types: HashMap<String, &'static str>,
    /// Each mod's note, from the last folder scan, so a search does not read the files.
    mod_notes: HashMap<String, String>,
    /// Each mod's install source line, from the last folder scan: the row's tooltip.
    mod_sources: HashMap<String, String>,
    /// The `mod-order.txt` lines already logged as not a mod this run, so a reload does not
    /// write the same line into `mods.log` again.
    not_mods_logged: HashSet<String>,
    /// Persisted Mods column table order, visibility, widths, and session-local sort / scroll_x.
    mod_table: crate::mods_table::ModTableState,
    /// O(N) precomputed row summary cache rebuilt only when `row_cache_dirty` is set.
    mod_row_cache: crate::mods_table::ModRowCache,
    /// Set whenever rows, tags, scan results, or compat assessments change.
    row_cache_dirty: bool,
    /// Loose-file clashes. A lower ticked mod wins.
    clashes: HashMap<String, Vec<Clash>>,
    /// Precomputed `(wins, loses, won_files, lost_files)` per mod folder name.
    clash_counts: HashMap<String, (usize, usize, usize, usize)>,
    /// Cancellable Mods page background jobs (scan, and script check in Commit 4).
    jobs: mods::ModsJobs,
    /// Whether `plugins.txt` was absent (`ErrorKind::NotFound`) on load.
    plugins_file_missing: bool,
    /// Sticky protection: blocks automatic `plugins.txt` sync after a non-`NotFound` read error.
    plugins_file_read_error: bool,
    /// Monotonic counter incremented on every mod/folder/profile mutation to reject stale scans.
    mod_mutation_gen: u64,
    /// The find box on the load order.
    plugin_find: String,
    /// The find box on the mod list.
    mod_find: String,
    /// The plugin last clicked, so its mod is marked in the mod list.
    picked_plugin: Option<String>,
    /// Target mod name to scroll into view on the next virtualized Mods table frame.
    mod_jump_target: Option<String>,
    /// The Conflicts tab shows only the selected mods' conflicts.
    conflicts_selected_only: bool,
    /// The share of the page's width the mod list takes (`[Launcher] ModsSplit`).
    mods_split: f32,
    warning: mods_warning::Warning,
    /// Ctrl+F asked for the mod search box this frame.
    find_focus: bool,
    /// The Log tab's text, read from `mods.log` when the tab opens or Reload is pressed.
    mod_log: Option<String>,
    /// The Overwrite tab's files, as paths below the folder and their sizes, read when the tab
    /// opens or Reload is pressed.
    overwrite_list: Option<Vec<(String, u64)>>,
    /// The Tools tab's outside programs, from the home's `tools.txt`.
    tools: Vec<Tool>,
    /// The name typed for a new tool.
    tool_name: String,
    /// The tool whose name, path, arguments, folder and close box are being
    /// edited in the tool editor window (`tool_edit_window`).
    tool_edit: Option<usize>,
    tool_edit_name: String,
    tool_edit_path: String,
    tool_edit_args: String,
    tool_edit_work: String,
    tool_edit_close: bool,
    /// Why the editor's last Save was refused, shown in the window until the next Save or the
    /// editor is opened again.
    tool_edit_error: Option<String>,
    /// The programs already started once after the notice that they may change `Data`, by stored
    /// path (`tools-ack.txt`).
    tool_acks: std::collections::BTreeSet<String>,
    /// The tool whose first Run is waiting on that notice: its row and its stored path, so a row
    /// removed or edited meanwhile drops the question instead of starting another program.
    tool_ask: Option<(usize, String)>,
    /// The open path box (off Windows, where there is no file picker) and what it is for.
    path_box: Option<PathBox<PathFor>>,
    /// The desktop's file dialog while one is open (off Windows, `system_dialog.rs`), on a thread
    /// of its own, with the path box to open instead when no dialog could be shown. Dropping it
    /// (the launcher closing) closes the dialog program too.
    path_dialog: Option<(system_dialog::Dialog, PathBox<PathFor>)>,
    /// The Downloads tab's archives, from the home's `downloads` folder.
    downloads_list: Option<Vec<(String, u64)>>,
    /// The download the Downloads tab is asking to remove.
    library_remove: Option<String>,
    /// Archive copies into Downloads still running off the UI thread (`keep_download`).
    keep_jobs: Vec<KeepJob>,
    /// The window was closed while a Downloads copy ran: asking whether to quit anyway.
    keep_quit_ask: bool,
    /// The player chose to quit with a Downloads copy still running.
    keep_quit_ok: bool,
    /// The launcher's own close (`close_self`) held while a Downloads copy runs.
    own_close: Option<OwnClose>,
    /// Why an install's archive was not copied into Downloads, shown after the install's own
    /// message (`keep_download` runs before `finish_import` writes that).
    keep_note: Option<String>,
    /// The install step running off the UI thread, if any (#5396).
    install_job: Option<InstallJob>,
    /// Quit anyway was chosen while an install ran: when, so the window closes once the install
    /// has stopped (an unpack waits at most `QUIT_UNPACK_WAIT`, a copy until its undo is done).
    install_quitting: Option<std::time::Instant>,
    /// Apply is asking before it writes the lists.
    apply_ask: bool,
    /// The name typed for a profile. It is saved under the launcher's profiles folder, next to mods.
    profile_name: String,
    /// Profile name, then the folder that holds its mod list and load order.
    profile_choices: Vec<(String, PathBuf)>,
    /// The profile chosen in the list.
    profile_pick: Option<String>,
    /// Delete is asking before moving that profile (with its cached save count) to [`BIN`]. Mod folders stay.
    profile_delete_ask: Option<usize>,
    /// A mod waiting for a new folder name.
    mod_rename: Option<usize>,
    mod_rename_text: String,
    /// A mod waiting to be moved to the system's bin ([`BIN`]).
    mod_recycle: Option<usize>,
    /// The load order shows this mod's plugins only.
    plugin_only_folder: Option<String>,
    /// The note on the open profile.
    profile_note: String,
    /// Archive names stored with the profile. The mod list does not show them.
    profile_archives: Vec<String>,
    /// Mod list and load order last saved or loaded, so the page can show unsaved changes.
    saved_lists: String,
    /// Plugins that were ticked before a mod was unticked, so ticking it again can put them back.
    plugin_ticks: HashMap<String, HashSet<String>>,
    /// The mod list before the last drag.
    drag_undo: Option<Vec<ModRow>>,
    /// Mods in the multi-select and the anchor a Shift+click range grows from (click, Ctrl+click, Shift+click).
    mod_selected: crate::mod_select::ModSelection,
    /// Plugins in the multi-select. Ctrl-click adds one.
    plugin_selected: HashSet<String>,
    /// Session-local composable filter state for the Mods list (`#7235` M4).
    mod_filters: mods::ModFilters,
    /// Play is asking because the mod list or the load order is unsaved.
    play_dirty_ask: bool,
    /// Set when Add profile would replace a profile that already has a mod list.
    profile_replace: Option<String>,
    /// The mod a new separator sits under.
    separator_at: Option<usize>,
    /// True: the new separator is inserted above that mod. False: below it.
    separator_above: bool,
    /// A separator being renamed. The window uses `separator_name`.
    separator_edit: Option<usize>,
    separator_name: String,
    /// Each mod's tags, by name without case, from the home's `mod-tags.txt` (the same in
    /// every profile).
    mod_tags: HashMap<String, Vec<String>>,
    /// The mod whose tags are being edited.
    tags_for: Option<String>,
    /// The tags the Tags window edits, as typed.
    tags_edit: String,
    /// The tags the open mod's files suggest: shown grey until the player adds one.
    tags_suggested: Vec<&'static str>,
    /// The separator whose colour is being picked, by name (no case).
    sep_colour_for: Option<String>,
    /// The colour the picker holds while it is open.
    sep_colour_edit: [u8; 3],
    /// Focus the separator name once when the window opens.
    separator_focus: bool,
    /// Loose files a ticked mod already has. The install waits until the player decides.
    install_warn: Vec<String>,
    install_ready: Option<PathBuf>,
    /// Which mod's note is open.
    mod_note_for: Option<String>,
    mod_note: String,
    /// An install held until the loose-file clash list has been read.
    held: Option<HeldInstall>,
    /// An archive with more than one folder that could be the mod.
    root_ask: Option<RootAsk>,
    /// The archive the open FOMOD was staged from.
    install_source: Option<PathBuf>,
    /// The remembered profile was already loaded this run.
    profile_restored: bool,
    /// The tab open on the right of the Mods page (`TAB_*`).
    right_tab: u8,
    /// Used once by the next install, when a dropped archive supplies a mod name.
    install_name: String,
    /// Quick Install is open. Nothing is copied yet.
    quick: Option<QuickAsk>,
    /// Manual install is open. Nothing is copied until OK.
    manual: Option<ManualAsk>,
    /// The profile bar, so a drop there is not installed as a mod.
    profile_rect: egui::Rect,
    /// An open FOMOD. Nothing else is added until it is finished.
    wizard: Option<crate::fomod::Wizard>,
    /// Bottom bar height. Saved when the user lets go of the grip.
    bar_h: f32,
    /// The displays, for the Resolution and Monitor lists (asked once at start).
    monitors: Vec<crate::display::Monitor>,
    /// This PC's graphics cards, for the GPU row (asked once at start, src/gpu.rs, #6636).
    gpus: Vec<nvf_settings_layout::gpu::Gpu>,
    /// This Windows build runs under Wine or Proton (src/wine.rs), for the known-crash hints
    /// (#8367, #8607).
    under_wine: bool,
    /// The Language list (the language files found at start).
    languages: Vec<crate::display::Choice>,
    /// "Delete them now": asking first, then the request's answer.
    reports_confirm: bool,
    /// DLSS: what this PC has (read at start and after a download), and the licence open.
    dlss: crate::dlss::Status,
    dlss_licence: bool,
    default_network: bool,
    #[cfg(windows)]
    ffx_licence: bool,
    #[cfg(windows)]
    ffx_rx: Option<Receiver<std::io::Result<()>>>,
    reports_rx: Option<Receiver<Result<crate::reports::Deleted, String>>>,
    // News.
    news: Vec<(Post, Option<Arc<[u8]>>)>,
    news_state: NewsState,
    news_rx: Option<Receiver<NewsResult>>,
    next_rx: Option<Receiver<NextResult>>,
    next: Option<news::NextRelease>,
    latest_rx: Option<Receiver<LatestResult>>,
    /// A release newer than this launcher, when GitHub has one.
    latest: Option<news::Latest>,
    expanded: HashSet<usize>,
    md: CommonMarkCache,
    // The updater.
    upd: Upd,
    upd_rx: Option<Receiver<Msg>>,
    upd_cancel: Arc<AtomicBool>,
    upd_open: bool,
    /// The test aid `NVF_LAUNCHER_UPDATE=now`: press Update now as soon as the dialog offers
    /// it ([`auto_update`]).
    upd_auto: bool,
    // The Stable / Nightly switch (crate::channel, docs/design/nightly-channel.md §5-§7).
    /// The newest nightly, fetched when the first switch's dialog opens on the stable launcher.
    nightly_rx: Option<Receiver<LatestResult>>,
    nightly_latest: Option<news::Latest>,
    nightly_error: Option<String>,
    /// The first switch's dialog (the nightly is not installed yet).
    switch_open: bool,
    /// Its "Copy my saves to Nightly" box.
    switch_copy_saves: bool,
    /// The update under way is that first install, into `<install>/nightly`.
    upd_new_nightly: bool,
    /// Remove Nightly's question.
    remove_nightly_ask: bool,
    /// On a nightly: the picker of every published nightly (#8081), its list (fetched when it
    /// opens) and the one picked to install in place of this one, which the update dialog shows
    /// instead of the newest.
    pick_open: bool,
    pick_rx: Option<Receiver<NightlyList>>,
    pick_list: Option<NightlyList>,
    upd_pick: Option<news::Latest>,
    // Starting the game.
    newest: Option<NewestSave>,
    /// Saves in the home, newest first. Continue loads `newest`.
    saves: Vec<NewestSave>,
    exe: Option<PathBuf>,
    /// The INI's `[Launcher] Exe` is inside the game folder and so not used
    /// ([`launch::find_game`]).
    exe_in_game_folder: bool,
    /// Started from the AppImage, the INI's `[Launcher] Exe` names a program outside it: another
    /// NVForever build (a tarball's) starts instead of this AppImage's game (#6630).
    exe_outside_appimage: bool,
    /// How this launcher runs from the AppImage, looked up once at the start (#6630).
    appimage: Option<update::AppImage>,
    /// The AppImage file this launcher runs from, which an update replaces; `None` for a release
    /// folder and an unpacked AppImage.
    image: Option<update::ImageFile>,
    /// The AppImage's mounted tree this launcher runs from (the folder holding `AppRun`).
    appimage_mount: Option<PathBuf>,
    /// The new AppImage's launcher, while [`Upd::Starting`].
    started: Option<Started>,
    /// The game started with Play, watched off the window's thread (src/watch.rs, #6520).
    child: Option<crate::watch::Watch>,
    // The Benchmark page (#5085, src/bench.rs).
    /// A press of Run while its runs go; `None` when no benchmark runs.
    bench: Option<BenchPress>,
    /// The look picked on the page: "My settings", else the fixed preset.
    bench_mine: bool,
    bench_preset: crate::bench::Preset,
    /// The fixed look's quality preset picked on the page (`None`: not picked, the page's
    /// default, `bench::chosen_tier`).
    bench_quality: Option<crate::bench::Tier>,
    /// The quality presets whose file the game folder has, read when the page is drawn first,
    /// when it opens and when the INI is read again (its game folder may have changed).
    bench_tiers: Option<Vec<crate::bench::Tier>>,
    /// The newest press's results, read when the page opens and after a press (`None`: not
    /// read yet).
    bench_results: Option<Vec<(crate::bench::Found, String)>>,
    /// How the last press ended, shown under Run.
    bench_said: Option<(String, bool)>,
    /// "Send the result" ticked (off at each start of the launcher; shown only with reports on).
    bench_upload: bool,
    /// The engine's `benchmark upload: …` line of each run of this session, by its folder,
    /// for the result card.
    bench_uploads: HashMap<PathBuf, String>,
    /// Test aid: `NVF_LAUNCHER_SHOT=<file.png>[;page]` saves the window once the news has
    /// settled and closes (`NVF_LAUNCHER_PAGE`: home, settings, mods, game, coop, benchmark, intro,
    /// nightly-pick).
    shot: Option<(PathBuf, u32)>,
    /// Frames the shot waited for a background picture or code-mod sources/pictures.
    shot_wait: u32,
    /// When the shot first started waiting on background pictures or code-mod loading.
    shot_started: Option<std::time::Instant>,
    /// The first-launch introduction while it is open (src/intro.rs, #6624).
    intro: Option<intro::Tour>,
}

/// One press of the Benchmark page's Run: what every run of it starts with, its runs and the
/// one going.
struct BenchPress {
    setup: BenchSetup,
    chain: crate::bench::Chain,
    run: BenchRun,
    /// The scenes the press's finished runs skipped, and why (`bench::skipped`).
    skips: Vec<(String, String)>,
}

/// What every run of a press starts with: the same program, mod folders, look and window.
struct BenchSetup {
    exe: PathBuf,
    layers: Vec<PathBuf>,
    look: crate::bench::Look,
    window: Vec<String>,
    /// `--benchmark-upload` for every run of the press.
    upload: bool,
    /// `<home>/benchmarks`.
    benchmarks: PathBuf,
    /// The press's folder name; each run's folder is made from it (`bench::out_dir`).
    id: String,
}

/// One driver process of a press.
struct BenchRun {
    child: Child,
    rx: Receiver<String>,
    /// The driver's lines so far (the newest 200).
    lines: Vec<String>,
    out: PathBuf,
    started: std::time::Instant,
    /// The driver's exit and when it was seen: the run then reads the rest of its lines over
    /// the next frames (`bench::drained`) before it ends, never blocking the window.
    ended: Option<(Result<std::process::ExitStatus, String>, std::time::Instant)>,
}

impl BenchSetup {
    /// Start the driver for `suite` into its own new folder.
    fn start(&self, suite: crate::bench::Suite) -> std::io::Result<BenchRun> {
        let out = crate::bench::out_dir(&self.benchmarks, &self.id, suite);
        let args = crate::bench::Request { suite, look: self.look, window: &self.window, out: &out, upload: self.upload }.args();
        let (child, rx) = crate::bench::spawn(&self.exe, &args, &self.layers)?;
        Ok(BenchRun { child, rx, lines: Vec::new(), out, started: std::time::Instant::now(), ended: None })
    }
}

/// A row of the mod list (`fnv_install::mod_order`): a mod folder or a separator. A locked
/// mod stays put when another row is dragged.
type ModRow = fnv_install::mod_order::ModLine;

/// The Mods page's tabs on the right.
const TAB_PLUGINS: u8 = 0;
const TAB_CONFLICTS: u8 = 1;
const TAB_OVERWRITE: u8 = 2;
const TAB_LIBRARY: u8 = 3;
const TAB_SAVES: u8 = 4;
const TAB_TOOLS: u8 = 5;
const TAB_PROFILE: u8 = 6;
const TAB_FAQ: u8 = 7;
const TAB_RESOURCES: u8 = 8;
const TAB_LOG: u8 = 9;
const TAB_COMPAT: u8 = 10;
/// Each tab: its id, label and tooltip, in the order shown.
const MOD_TABS: &[(u8, &str, &str)] = &[
    (TAB_PLUGINS, "Plugins", "Load order. An ESM should sit above the plugins that need it."),
    (TAB_CONFLICTS, "Conflicts", "Which mod wins each file two enabled mods both have."),
    (TAB_COMPAT, "Compat", "Compatibility status, feature overlaps, and script checks."),
    (TAB_OVERWRITE, "Overwrite", "Files written outside any mod."),
    (TAB_LIBRARY, "Downloads", "Archives kept from installs."),
    (TAB_SAVES, "Saves", "Pick the save Continue uses."),
    (TAB_TOOLS, "Tools", "Outside programs."),
    (TAB_PROFILE, "Profile", "Switch, add, duplicate and back up profiles."),
    (TAB_FAQ, "FAQ", "Short answers."),
    (TAB_RESOURCES, "Resources", "Guides and tools."),
    (TAB_LOG, "Log", "What this page changed."),
];
/// The mod list's share of the page's width: the default and the limits of the splitter.
const MODS_SPLIT_DEFAULT: f32 = 0.55;
const MODS_SPLIT_MIN: f32 = 0.25;
const MODS_SPLIT_MAX: f32 = 0.8;
/// The Log tab shows at most this many of the newest lines.
const LOG_LINES: usize = 500;
/// The Overwrite tab lists at most this many files; the header counts them all.
const OVERWRITE_LINES: usize = 500;
/// Leading gutter width constants live in `crate::mods_table`.
const MOD_COL_GRIP: f32 = crate::mods_table::MOD_COL_GRIP;
const MOD_COL_BOX: f32 = crate::mods_table::MOD_COL_BOX;
const MOD_COL_GAP: f32 = crate::mods_table::MOD_COL_GAP;
/// A row's inner margin at its sides (`Frame::inner_margin`), which the header lines up with.
const MOD_COL_MARGIN: f32 = crate::mods_table::MOD_COL_MARGIN;

/// Each mod's tags, in the launcher home: the same file for every profile.
const MOD_TAGS: &str = "mod-tags.txt";
/// The side file of the home list's locked mods, beside `mod-order.txt`.
const HOME_LOCKS: &str = "mod-locks.txt";

/// What a right-click on a mod row asked for. Applied after the row is drawn.
enum ModAct {
    Open(usize),
    Top(usize),
    Bottom(usize),
    Overwrites,
    CheckScripts(usize),
    Copied(usize),
    Rename(usize),
    Recycle(usize),
    Lock(usize),
    Note(usize),
    /// Name a separator and put it above (true) or below this row.
    Separator(usize, bool),
    /// Rename the separator on this row.
    RenameSeparator(usize),
    /// Turn Overwrite's loose files into a mod under this row.
    MakeBelow(usize),
    /// Edit this mod's tags.
    Tags(usize),
    /// Fold or open the separator on this row.
    Fold(usize),
    /// Collapse (true) or expand (false) every separator in the list, hidden ones too.
    FoldAll(bool),
    /// Pick the colour of the separator on this row.
    Colour(usize),
    /// Put the mod list back to how it was before the last drag.
    Undo,
    /// Show only this mod's plugins on the Plugins tab, or every plugin again.
    FilterPlugins(usize),
    /// Enable or disable every mod in the multi-select.
    SetSelected(bool),
    /// A dated copy of the mod list and the load order. Not a copy of the mod files.
    Backup,
}

/// What the file dialog's or the path box's answer is for: the action a picked file runs on Windows.
enum PathFor {
    InstallMod,
    AddTool,
    /// A tool row's Locate…: its row and its stored path, so a row removed or edited while the
    /// box is open drops the answer instead of moving another tool (as `tool_ask` does).
    LocateTool(usize, String),
    /// The tool editor's Program box, for the tool whose editor opened it: an answer after the
    /// editor closed or moved to another tool is dropped.
    ToolEditPath(usize),
    /// The tool editor's Start in box, guarded as `ToolEditPath`.
    ToolEditWorkdir(usize),
    /// The NVForever.ini card's Game program box.
    IniExe,
    /// The Game page's game folder box.
    GameFolder,
    /// The Game page's Home folder row: the folder to move the home to (#6080).
    HomeFolder,
    /// The Game page's program row: written to `[Launcher] Exe` at once.
    LauncherExe,
    /// The theme editor's Choose…: the background picture, or picture `part`, of the editor that
    /// asked. An answer after it closed is dropped.
    ThemePicture { editor: u64, part: Option<usize> },
    /// The theme editor's Choose… for a heading font (phase 5).
    ThemeFont { editor: u64 },
}

/// What a click on the Home folder row asked for (#6080). Applied after the card is drawn.
enum HomeAct {
    Change,
    Reset,
    Move,
    Cancel,
}







/// Where the game reads a plugin from on a start through the launcher: the plugin list's
/// Origin column, "Open Origin in Explorer", and the mod a picked plugin marks
/// (docs/spec-notes/mod-manager.md, "The plugin list's Origin column").
#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    /// The highest-priority mod folder that is on and has the plugin.
    Mod(String),
    /// Loose at the top of the mods folder, outside every mod folder.
    ModsFolder,
    Overwrite,
    /// The game's `Data` folder.
    Data,
    /// Only in mod folders that are off, so the game does not read it: the highest of them.
    Off(String),
}

impl Origin {
    /// The column's text.
    fn label(&self) -> String {
        match self {
            Origin::Mod(name) => name.clone(),
            Origin::Overwrite => "Overwrite".into(),
            Origin::ModsFolder => "mods folder".into(),
            Origin::Data => "Data".into(),
            Origin::Off(name) => format!("{name} (off)"),
        }
    }

    /// Whether the game reads the plugin from here.
    fn read(&self) -> bool {
        !matches!(self, Origin::Off(_))
    }
}

/// The Origin column's hover text. `None` is a plugin with no file anywhere the column looks.
fn origin_tip(origin: Option<&Origin>) -> String {
    match origin {
        Some(Origin::Mod(name)) => format!("The game reads this plugin from the mod {name}."),
        Some(Origin::Overwrite) => "The game reads this plugin from Overwrite, above installed mods.".into(),
        Some(Origin::ModsFolder) => "The game reads this plugin from the top of the mods folder, outside every mod folder.".into(),
        Some(Origin::Data) => "The game reads this plugin from the game's Data folder.".into(),
        Some(Origin::Off(name)) => format!("Only in {name}, which is off. The game does not read this copy."),
        None => "No file for this plugin: not in a mod folder, the mods folder, or Data.".into(),
    }
}

/// How the plugin list is shown. Only the view changes: the load order stays as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PluginSort {
    #[default]
    Load,
    /// By the Origin column, A to Z.
    OriginUp,
    /// By the Origin column, Z to A.
    OriginDown,
}

impl PluginSort {
    /// What a click on the column's heading turns it into.
    fn next(self) -> Self {
        match self {
            PluginSort::Load => PluginSort::OriginUp,
            PluginSort::OriginUp => PluginSort::OriginDown,
            PluginSort::OriginDown => PluginSort::Load,
        }
    }
}

/// Plugins left loose at the top of the mods folder, outside every mod folder, with their
/// lower-case name and on-disk path: the files `plugins::layered_plugin_files` takes from
/// `mods_top`.
fn loose_plugin_files(mods: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(mods) else { return Vec::new() };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter_map(|p| {
            let lower = p
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| plugins::is_plugin(n))
                .map(str::to_ascii_lowercase)?;
            Some((lower, p))
        })
        .collect()
}

#[cfg(test)]
fn loose_plugins(mods: &Path) -> HashSet<String> {
    loose_plugin_files(mods).into_iter().map(|(k, _)| k).collect()
}

/// Where each plugin under the mods folder is read from on a start through the launcher, from
/// the last folder scan: `row_plugins` holds each mod folder's plugins as
/// `plugins::plugins_in_tree` lists that folder, `loose` the plugins at its top
/// (`loose_plugins`). The game's lookup (`plugins::layered_plugin_files`) searches the same
/// folders, so the order alone decides: the highest folder that is on and has the plugin, then
/// the top of the mods folder. A plugin none of those has gets the highest folder that is off
/// and has it (`Origin::Off`). `Data` comes after the layers and before a folder that is off;
/// `origin_of` adds it. No file is read here, so a folder turned on or off, or moved, costs
/// nothing.
fn plugin_origins(rows: &[ModRow], row_plugins: &HashMap<String, Vec<String>>, loose: &HashSet<String>, overwrite: &HashMap<String, PathBuf>) -> HashMap<String, Origin> {
    let mut found: HashMap<String, Origin> = HashMap::new();
    found.extend(overwrite.keys().cloned().map(|name| (name, Origin::Overwrite)));
    let folders = |on: bool| rows.iter().rev().filter(move |r| r.on == on && !r.separator);
    for row in folders(true) {
        for key in row_plugins.get(&row.name).into_iter().flatten() {
            found.entry(key.clone()).or_insert_with(|| Origin::Mod(row.name.clone()));
        }
    }
    for key in loose {
        found.entry(key.clone()).or_insert(Origin::ModsFolder);
    }
    for row in folders(false) {
        for key in row_plugins.get(&row.name).into_iter().flatten() {
            found.entry(key.clone()).or_insert_with(|| Origin::Off(row.name.clone()));
        }
    }
    found
}

/// One plugin's origin from `found` (`plugin_origins`) and whether the game's `Data` has it
/// (`in_data`): a layer or the top of the mods folder, then `Data`, then a folder that is off.
fn origin_of(key: &str, found: &HashMap<String, Origin>, in_data: bool) -> Option<Origin> {
    match found.get(key) {
        Some(origin) if origin.read() => Some(origin.clone()),
        _ if in_data => Some(Origin::Data),
        off => off.cloned(),
    }
}

/// The order the plugin list draws its entries in (indexes into the load order). Sorted by
/// origin, two plugins with the same origin keep their load order, and a plugin with no
/// origin comes last.
fn plugin_view_order(origins: &[Option<Origin>], sort: PluginSort) -> Vec<usize> {
    let mut order: Vec<usize> = (0..origins.len()).collect();
    if sort == PluginSort::Load {
        return order;
    }
    let text: Vec<Option<String>> = origins.iter().map(|o| o.as_ref().map(|o| o.label().to_lowercase())).collect();
    order.sort_by(|&a, &b| match (&text[a], &text[b]) {
        (Some(x), Some(y)) if sort == PluginSort::OriginDown => y.cmp(x),
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    order
}

/// The plugins only mod folders that are off have, so the game opens none of them on a start
/// through the launcher (`plugins::layered_plugin_files`, then Data): `home` (the page's
/// `plugin_home`) names a folder in `off`, no folder that is on has one (`on_folders`, the
/// page's `plugin_folders`), and `elsewhere` (loose at the top of the mods folder, or in Data)
/// is false. `plugin_home` names one folder a plugin, the highest; a lower folder that is on, or
/// a loose copy, still serves it.
fn only_in_off_folders(home: &HashMap<String, String>, off: &HashSet<String>, on_folders: &HashMap<String, Vec<String>>, elsewhere: impl Fn(&str) -> bool) -> HashSet<String> {
    home.iter()
        .filter(|(plugin, folder)| off.contains(*folder) && !on_folders.contains_key(*plugin) && !elsewhere(plugin))
        .map(|(plugin, _)| plugin.clone())
        .collect()
}

/// What a right-click on a plugin row asked for.
enum PluginAct {
    /// Open the folder the Origin column names, and mark its mod in the mod list.
    Show(usize),
    Copy(String),
    /// Enable or disable the plugins in the multi-select. FalloutNV.esm stays.
    Selected(bool),
    /// Enable or disable every plugin except FalloutNV.esm.
    All(bool),
}


pub(crate) struct Clash {
    pub(crate) other: String,
    pub(crate) files: Vec<String>,
    pub(crate) wins: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> App {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        crate::fonts::install(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx);
        // Test aid: NVF_LAUNCHER_ZOOM=0.6 draws everything smaller (a whole page in one shot).
        if let Some(z) = std::env::var("NVF_LAUNCHER_ZOOM").ok().and_then(|z| z.parse::<f32>().ok()).filter(|z| (0.3..=3.0).contains(z)) {
            cc.egui_ctx.set_zoom_factor(z);
        }
        let home = EngineHome::user();
        // Before anything reads it: a first launch makes the INI (#9903).
        let no_ini = home.as_ref().and_then(|h| launch::ensure_ini(h, EngineHome::legacy().as_ref()).err());
        let menu = Catalog::load(home.as_ref().map(EngineHome::config_file).as_deref());
        let backup_max = read_backup_max(home.as_ref());
        let mut app = App {
            page: Page::Home,
            inbox: None,
            code_mods: crate::codemods::view::Browser::default(),
            home,
            ini_text: String::new(),
            message: None,
            tabs: menu.tab_names(),
            tab_labels: menu.tabs.iter().map(|(_, l)| l.clone()).collect(),
            rows: menu.rows,
            tab: 0,
            ini: IniForm::default(),
            scanlines: theme::Scanlines::Strong,
            theme_applied: u64::MAX,
            themes: themes::Themes::default(),
            pictures: pictures::Pictures::default(),
            skins: crate::skin::Skins::new(crate::skin::STYLES),
            style_retry: false,
            anim_gov: crate::skin_anim::Governor::default(),
            anim_epoch: None,
            anim_ticking: false,
            theme_fonts: styles::ThemeFonts::default(),
            heading_fonts: crate::fonts::HeadingFonts::default(),
            words: catalog::step_words(),
            lists: catalog::list_choices(),
            stored: BTreeMap::new(),
            edits: BTreeMap::new(),
            game_edit: String::new(),
            home_pending: None,
            home_job: None,
            start_custom: None,
            mods: None,
            mods_dirty: false,
            mods_drag: None,
            backup_max,
            backup_cut: None,
            backup_pick: None,
            mod_rows: Vec::new(),
            mod_drag: None,
            mods_present: HashSet::new(),
            mod_missing: HashSet::new(),
            kept_plugins: HashSet::new(),
            was_focused: true,
            auto_wanted: false,
            auto_scan: None,
            auto_gen: 0,
            was_mods: false,
            auto_retries: 0,
            auto_retry_at: None,
            scan_print: 0,
            plugin_folders: HashMap::new(),
            plugin_masters: HashMap::new(),
            plugin_files: HashSet::new(),
            master_checks: HashMap::new(),
            master_key: None,
            master_files_key: None,
            data_plugins: HashMap::new(),
            master_cache: HashMap::new(),
            notes_gen: 0,
            master_ask: None,
            masters_waved: false,
            plugin_home: HashMap::new(),
            origins: HashMap::new(),
            row_plugins: HashMap::new(),
            loose_plugins: HashSet::new(),
            overwrite_plugins: HashMap::new(),
            plugin_sort: PluginSort::Load,
            folder_counts: HashMap::new(),
            folder_files: HashMap::new(),
            folder_top_level: HashMap::new(),
            folder_warnings: HashMap::new(),
            cached_overlaps: Vec::new(),
            mod_compat: HashMap::new(),
            script_scan_results: HashMap::new(),
            script_scan_fp: None,
            fnvtool_available: None,
            compat_tab_filter: None,
            folder_types: HashMap::new(),
            mod_notes: HashMap::new(),
            mod_sources: HashMap::new(),
            not_mods_logged: HashSet::new(),
            mod_table: crate::mods_table::ModTableState::default(),
            mod_row_cache: crate::mods_table::ModRowCache::default(),
            row_cache_dirty: true,
            clashes: HashMap::new(),
            clash_counts: HashMap::new(),
            jobs: mods::ModsJobs::default(),
            plugins_file_missing: false,
            plugins_file_read_error: false,
            mod_mutation_gen: 0,
            plugin_find: String::new(),
            mod_find: String::new(),
            picked_plugin: None,
            mod_jump_target: None,
            conflicts_selected_only: false,
            mods_split: MODS_SPLIT_DEFAULT,
            warning: Default::default(),
            find_focus: false,
            mod_log: None,
            overwrite_list: None,
            tools: Vec::new(),
            tool_name: String::new(),
            tool_edit: None,
            tool_edit_name: String::new(),
            tool_edit_path: String::new(),
            tool_edit_args: String::new(),
            tool_edit_work: String::new(),
            tool_edit_close: false,
            tool_edit_error: None,
            tool_acks: Default::default(),
            tool_ask: None,
            path_box: None,
            path_dialog: None,
            downloads_list: None,
            library_remove: None,
            keep_jobs: Vec::new(),
            keep_quit_ask: false,
            keep_quit_ok: false,
            own_close: None,
            keep_note: None,
            install_job: None,
            install_quitting: None,
            apply_ask: false,
            profile_name: String::new(),
            profile_choices: Vec::new(),
            profile_pick: None,
            profile_delete_ask: None,
            mod_rename: None,
            mod_rename_text: String::new(),
            mod_recycle: None,
            plugin_only_folder: None,
            profile_note: String::new(),
            profile_archives: Vec::new(),
            saved_lists: String::new(),
            plugin_ticks: HashMap::new(),
            drag_undo: None,
            mod_selected: crate::mod_select::ModSelection::default(),
            plugin_selected: HashSet::new(),
            mod_filters: mods::ModFilters::default(),
            play_dirty_ask: false,
            profile_replace: None,
            separator_at: None,
            separator_above: false,
            separator_edit: None,
            separator_name: String::new(),
            mod_tags: HashMap::new(),
            tags_for: None,
            tags_edit: String::new(),
            tags_suggested: Vec::new(),
            sep_colour_for: None,
            sep_colour_edit: [0; 3],
            separator_focus: false,
            install_warn: Vec::new(),
            install_ready: None,
            mod_note_for: None,
            mod_note: String::new(),
            held: None,
            root_ask: None,
            install_source: None,
            profile_restored: false,
            right_tab: 0,
            install_name: String::new(),
            quick: None,
            manual: None,
            profile_rect: egui::Rect::NOTHING,
            wizard: None,
            bar_h: 56.0,
            monitors: crate::display::monitors(),
            gpus: crate::gpu::adapters(),
            under_wine: crate::wine::under_wine(),
            languages: crate::display::language_choices(&fnv_util::words::dirs(
                std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())).as_deref(),
                EngineHome::user().map(|h| h.root).as_deref(),
            )),
            reports_confirm: false,
            dlss: crate::dlss::Status::read(None),
            dlss_licence: false,
            default_network: !std::env::args_os().any(|arg| arg == "--no-default-network"),
            #[cfg(windows)]
            ffx_licence: false,
            #[cfg(windows)]
            ffx_rx: None,
            reports_rx: None,
            news: Vec::new(),
            news_state: NewsState::Off,
            news_rx: None,
            next_rx: None,
            next: None,
            latest_rx: None,
            latest: None,
            expanded: HashSet::new(),
            md: CommonMarkCache::default(),
            upd: Upd::Idle,
            upd_rx: None,
            upd_cancel: Arc::new(AtomicBool::new(false)),
            upd_open: false,
            upd_auto: auto_update(std::env::var("NVF_LAUNCHER_UPDATE").ok().as_deref(), update::test_aids(), std::env::args().skip(1)),
            nightly_rx: None,
            nightly_latest: None,
            nightly_error: None,
            switch_open: false,
            switch_copy_saves: true,
            upd_new_nightly: false,
            remove_nightly_ask: false,
            pick_open: false,
            pick_rx: None,
            pick_list: None,
            upd_pick: None,
            newest: None,
            saves: Vec::new(),
            exe: None,
            exe_in_game_folder: false,
            exe_outside_appimage: false,
            appimage: update::appimage(),
            image: None,
            started: None,
            appimage_mount: update::appimage_mount(),
            child: None,
            bench: None,
            bench_mine: false,
            bench_preset: crate::bench::Preset::Vanilla,
            bench_quality: None,
            bench_tiers: None,
            bench_results: None,
            bench_said: None,
            bench_upload: false,
            bench_uploads: HashMap::new(),
            shot: std::env::var_os("NVF_LAUNCHER_SHOT").map(|p| (PathBuf::from(p), 0)),
            shot_wait: 0,
            shot_started: None,
            intro: None,
        };
        app.page = match std::env::var("NVF_LAUNCHER_PAGE").as_deref() {
            Ok("settings") => Page::Settings,
            Ok("mods") => Page::Mods,
            // `codemods:installed` and `codemods:details:<id>`: that tab, or that mod.
            Ok(p) if p == "codemods" || p.starts_with("codemods:") => {
                app.code_mods.aid(p.strip_prefix("codemods:").unwrap_or_default());
                Page::CodeMods
            }
            Ok("game") => Page::Game,
            Ok("coop") => Page::Coop,
            Ok("benchmark") => Page::Benchmark,
            Ok("update") => {
                app.upd_open = true;
                Page::Home
            }
            // The nightly picker, open (#8081; it fetches the list, installs nothing unasked).
            Ok("nightly-pick") => {
                app.open_pick();
                Page::Game
            }
            // The "Delete them now" question, open (nothing is sent without its button).
            Ok("delete-reports") => {
                app.reports_confirm = true;
                Page::Settings
            }
            // NVIDIA's licence before Download DLSS, open (nothing is fetched without I accept).
            Ok("dlss-licence") => {
                app.dlss_licence = true;
                app.tab = app.tabs.iter().position(|t| t == "Graphics").unwrap_or(0);
                Page::Settings
            }
            // `settings:<tab>`: that tab of the Settings page.
            Ok(p) if p.starts_with("settings:") => {
                let tab = &p["settings:".len()..];
                app.tab = app.tabs.iter().position(|t| t.eq_ignore_ascii_case(tab)).unwrap_or(0);
                Page::Settings
            }
            _ => Page::Home,
        };
        // The INI first: the mod list's sync needs its game folder.
        app.reload_ini();
        app.mod_table = crate::mods_table::ModTableState::from_ini(&app.ini_text);
        let mo2 = mods_warning::mo2_start(fnv_install::mo2::usvfs_loaded(), std::env::args_os().skip(1));
        app.warning = mods_warning::Warning::new(&app.ini_text, Channel::this(), version(), mo2, app.shot.is_some());
        app.theme_test_open();
        // Before anything reads the mods folder: finish what an install cut off by a crash left.
        app.recover_installs();
        app.mods_split = split_from_ini(ini_get(&app.ini_text, LAUNCHER, "ModsSplit").as_deref());
        app.bar_h = ini_get(&app.ini_text, LAUNCHER, "BottomBar").and_then(|s| s.parse::<f32>().ok()).filter(|h| h.is_finite()).unwrap_or(56.0).clamp(48.0, 160.0);
        if app.page == Page::Mods {
            app.enter_mods();
        }
        // No game folder yet (a first start): open on its page (#2938), unless a test aid
        // chose the page.
        if !app.folder_known() && std::env::var_os("NVF_LAUNCHER_PAGE").is_none() {
            app.page = Page::Game;
            app.message = Some((NEEDS_FOLDER.into(), false));
        }
        app.find_newest_save();
        // The introduction over the first window of a home that has not closed it yet; a test
        // aid that chose a page or a screenshot sees it only when it asks (`NVF_LAUNCHER_PAGE=intro`).
        let page_aid = std::env::var("NVF_LAUNCHER_PAGE").ok();
        let asked = page_aid.as_deref() == Some("intro");
        if asked || (page_aid.is_none() && app.shot.is_none() && intro::show_at_start(&app.ini_text)) {
            app.open_intro();
        }
        if let Some(h) = &app.home {
            app.news = news::load_cache(&h.cache()).into_iter().map(|p| (p, None)).collect();
            if !app.news.is_empty() {
                app.news_state = NewsState::Shown(Source::Cache);
            }
        }
        if app.default_network && app.launcher_flag("News", true) {
            app.fetch_news(&cc.egui_ctx);
        }
        // Every write of the launcher's (the INI, the updater's swap) is refused inside the game
        // folder the INI names (fnv_install::guard_write), even where no GameInstall is passed.
        if let Some(g) = app.game() {
            fnv_install::remember_game(&g);
        }
        // A swap cut short in its renames (the window closed, the power lost) is finished
        // first; a swap cut short before them leaves only files to tidy away.
        // The folder the launcher runs from, whether or not nvforever is still beside it.
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) {
            match update::resume_interrupted(&dir, app.game().as_ref()) {
                Some(Ok(v)) => app.message = Some((format!("An update to {} was interrupted; it has been finished.", shown_version(&v)), false)),
                Some(Err(e)) => app.message = Some((format!("An interrupted update could not be finished: {e}. Download the release from its page."), true)),
                None => {}
            }
        }
        if let Some(update::AppImage::Mounted(f)) = &app.appimage {
            let image = update::ImageFile::new(f);
            if !after_a_swap(std::env::args().skip(1)) {
                image.tidy(version(), app.game().as_ref());
            }
            app.image = Some(image);
        }
        // Started by the updater (update::restart): say what changed.
        for a in std::env::args_os().skip(1) {
            match a.to_str().unwrap_or_default() {
                home_folder::MOVED_ARG => {
                    if let Some(h) = &app.home {
                        app.message = Some((format!("NVForever's home folder is now {}.", h.root.display()), false));
                    }
                }
                "--updated" | "--rolled-back" => {
                    // The version the swap wrote (an archive without a launcher leaves this one).
                    let installed = install_dir(app.game().as_ref()).ok().and_then(|d| update::read_manifest(&d)).map_or_else(|| version().to_string(), |m| m.version);
                    app.message = Some(if a == "--updated" {
                        (format!("Updated to {}. Your saves, settings and mods are as they were.", shown_version(&installed)), false)
                    } else {
                        (format!("Rolled back to {}.", shown_version(&installed)), false)
                    });
                }
                chan::HANDOFF_ARG => {
                    app.message = Some((
                        match Channel::this() {
                            Channel::Nightly => format!("This is {}, the experimental build. Its saves are kept apart from Stable's; the Game folder page switches back.", shown_version(version())),
                            Channel::Stable => format!("This is NVForever {} (Stable).", shown_version(version())),
                        },
                        false,
                    ));
                }
                _ => {}
            }
        }
        if let Some(e) = no_ini {
            app.message = Some((format!("NVForever.ini could not be made: {e}"), true));
        }
        // The AppImage and its nightly leave each other word of themselves; the one the INI does
        // not ask for says why it opened (Here::handoff).
        if let Ok(here) = app.here() {
            let _ = here.remember();
            let wanted = chan::wanted(&app.ini_text);
            if app.message.is_none() && wanted != here.this && here.with_appimage() && here.other().is_some_and(|b| b.installed() || matches!(b, chan::Build::AppImage(_))) {
                app.message = Some((format!("This is the {} build. {}", here.this.ini_value(), here.why_not(wanted)), true));
            }
        }
        // Downloads of releases no newer than this one are done with.
        if let Some(h) = &app.home {
            let cache = h.cache();
            std::thread::spawn(move || {
                for d in update::stale_staging(&cache, version()) {
                    let _ = std::fs::remove_dir_all(d);
                }
            });
        }
        // The temporary folders of installs a launcher stopped before they ended, and the
        // `.part` files of Downloads copies cut short (#5395).
        std::thread::spawn(|| crate::fomod::sweep_stale_temps(&std::env::temp_dir(), crate::fomod::process_alive));
        if let Some(h) = &app.home {
            let downloads = h.root.join(DOWNLOADS);
            std::thread::spawn(move || sweep_parts(&downloads, crate::fomod::process_alive));
        }
        if let Some(source) = crate::codemods::cli_source(std::env::args_os().skip(1)) {
            app.code_mods = crate::codemods::view::Browser::from_cli(source);
            app.page = Page::CodeMods;
        }
        app
    }

    fn restart_launcher(&mut self, dir: &Path, reason: &str) -> std::io::Result<()> {
        self.inbox = None;
        let result = update::restart(dir, reason);
        if result.is_err() {
            self.inbox = self.home.as_ref().and_then(crate::protocol::reacquire);
        }
        result
    }

    /// Start the replaced AppImage and watch it ([`App::watch_start`]): the file was tried out
    /// before the swap, but only its launcher shows whether that one runs here.
    fn start_image(&mut self, image: &update::ImageFile, version: &str, reason: &str, why: &'static str) {
        self.inbox = None;
        if let Some(i) = &mut self.image {
            i.remember_installed();
        }
        match image.restart(reason) {
            Ok(child) => {
                self.started = Some(Started { child, at: std::time::Instant::now(), what: Starting::Swapped(version.to_string()), why });
                self.upd = Upd::Starting;
            }
            Err(e) => self.start_failed(version, &e.to_string()),
        }
    }

    /// Close this window once the launcher just started is up, or undo what it was started for.
    fn watch_start(&mut self, ctx: &egui::Context) {
        let Some(s) = &mut self.started else { return };
        match update::start_of(s.child.try_wait(), s.at.elapsed()) {
            update::Start::Waiting => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
            update::Start::Up => {
                let why = s.why;
                self.started = None;
                self.upd = Upd::Closing;
                self.close_self(ctx, why, true);
            }
            update::Start::Failed(e) => {
                match self.started.take().map(|s| s.what) {
                    Some(Starting::Swapped(version)) => self.start_failed(&version, &e),
                    Some(Starting::Switched(to)) => self.switch_failed(to, &e),
                    None => {}
                }
            }
        }
    }

    /// The AppImage put in place (`new`) does not start: this launcher's own version gets its
    /// place back, and this window goes on.
    fn start_failed(&mut self, new: &str, e: &str) {
        self.inbox = self.home.as_ref().and_then(crate::protocol::reacquire);
        self.upd = Upd::Idle;
        self.upd_open = false;
        let (new, old) = (shown_version(new), shown_version(version()));
        let game = self.game();
        let back = self.image.as_mut().map_or(Ok(()), |i| i.put_back(version(), game.as_ref()));
        self.message = Some((
            match back {
                Ok(()) => format!("{new} did not start ({e}), so {old} was put back."),
                Err(b) => format!("{new} did not start ({e}), and {old} could not be put back ({b}): download the AppImage from the release page."),
            },
            true,
        ));
    }

    pub fn with_inbox(mut self, inbox: Option<crate::protocol::Inbox>) -> Self {
        self.inbox = inbox;
        self
    }

    // ---- The INI ----

    fn ini_path(&self) -> Option<PathBuf> {
        self.home.as_ref().map(EngineHome::config_file)
    }

    fn reload_ini(&mut self) {
        self.ini_text = self.ini_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        // As the game reads them: an older pair as the row that took it over (catalog::stored_rows).
        self.stored = catalog::stored_rows(&self.ini_text);
        self.edits.clear();
        self.reload_settings_menu();
        self.game_edit = Config::from_ini(&self.ini_text).game_dir.map(|p| p.display().to_string()).unwrap_or_default();
        self.ini = IniForm::read(&self.ini_text);
        self.resolve_theme();
        self.scanlines = theme::Scanlines::from_ini(ini_get(&self.ini_text, LAUNCHER, "Scanlines").as_deref());
        // None set: the box starts on Steam's usual folder when the game is there; it is
        // stored only by Save (#2938).
        if self.game_edit.is_empty() {
            let usual = launch::usual_game_folders(launch::user_home().as_deref(), cfg!(windows));
            if let Some(f) = launch::first_usable(&usual, |p| GameInstall::open(p).is_ok()) {
                self.game_edit = f.display().to_string();
            }
        }
        // The nightly always starts its own game: the shared INI's Exe is the stable one's.
        let configured = ini_get(&self.ini_text, LAUNCHER, "Exe").filter(|s| !s.is_empty() && Channel::this() == Channel::Stable).map(PathBuf::from);
        let game = self.game();
        self.exe_in_game_folder = configured.as_deref().is_some_and(|p| launch::in_game_folder(p, game.as_ref()));
        self.exe = launch::find_game(configured.as_deref(), game.as_ref());
        let here = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
        self.exe_outside_appimage = self.appimage.is_some() && configured.is_some() && self.exe == configured && !here.is_some_and(|h| self.exe.as_deref().is_some_and(|e| in_tree(e, &h)));
        // The game folder may have changed: the Benchmark page looks for its quality presets again.
        self.bench_tiers = None;
        // The DLSS folder is beside the game this INI starts (crate::dlss::folder_for).
        self.dlss = crate::dlss::Status::read(self.exe.as_deref());
    }

    fn reload_settings_menu(&mut self) {
        let installed = crate::codemods::has_package_manifests(self.home.as_ref(), &self.ini_text);
        let menu = Catalog::load(self.ini_path().as_deref()).with_code_mods(installed);
        let on = self.tabs.get(self.tab).cloned();
        self.tabs = menu.tab_names();
        self.tab_labels = menu.tabs.iter().map(|(_, l)| l.clone()).collect();
        self.rows = menu.rows;
        self.tab = on.and_then(|on| self.tabs.iter().position(|t| *t == on)).unwrap_or(0);
    }

    fn launcher_flag(&self, key: &str, default: bool) -> bool {
        ini_get(&self.ini_text, LAUNCHER, key).map_or(default, |v| v != "0")
    }

    fn game(&self) -> Option<GameInstall> {
        launch::game_from_ini(&self.ini_text)
    }

    /// Whether the game would find its folder when started now ([`launch::folder_known`]).
    fn folder_known(&self) -> bool {
        launch::folder_known(self.game().is_some(), fnv_install::mo2::usvfs_loaded(), std::env::var_os("NVFOREVER_DATA").as_deref())
    }

    fn write_ini(&self, edit: impl FnOnce(String) -> String) -> Result<(), String> {
        let home = self.home.as_ref().ok_or("no home folder (Documents) found")?;
        launch::write_ini(home, true, edit)
    }

    fn set_launcher_key(&mut self, key: &str, value: &str) {
        let _ = self.try_set_launcher_key(key, value);
    }

    fn try_set_launcher_key(&mut self, key: &str, value: &str) -> Result<(), String> {
        let r = self.write_ini(|t| ini_set(&t, LAUNCHER, key, value));
        self.after_write(r.clone(), None);
        r
    }

    fn after_write(&mut self, r: Result<(), String>, done: Option<&str>) {
        let edits = std::mem::take(&mut self.edits);
        match r {
            Ok(()) => {
                self.reload_ini();
                if let Some(d) = done {
                    self.message = Some((d.to_string(), false));
                }
            }
            Err(e) => {
                self.edits = edits;
                self.message = Some((e, true));
            }
        }
    }

    // ---- Saves and news ----

    fn find_newest_save(&mut self) {
        let Some(h) = &self.home else { return };
        let keep = self.newest.as_ref().map(|s| s.path.clone());
        self.saves = fnv_save::list(&h.saves()).into_iter().map(|(path, hd)| {
            let shot = fnv_save::read_header(&path).ok().map(|s| s.shot).filter(|s| !s.is_empty()).map(Arc::from);
            let name = if hd.player_name.is_empty() { path.file_stem().unwrap_or_default().to_string_lossy().into_owned() } else { hd.player_name.clone() };
            let hours = hd.play_seconds / 3600.0;
            let mut parts = vec![format!("Level {}", hd.level)];
            parts.extend(shown_place(&hd.location).map(str::to_string));
            parts.push(format!("{hours:.0} h played"));
            let detail = parts.join(" · ");
            NewestSave { path, name, detail, shot }
        }).collect();
        self.newest = keep.and_then(|p| self.saves.iter().find(|s| s.path == p).cloned()).or_else(|| self.saves.first().cloned());
    }

    fn fetch_news(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(news::fetch());
            c.request_repaint();
        });
        self.news_rx = Some(rx);
        let (tx, rx) = channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(news::fetch_next_release());
            c.request_repaint();
        });
        self.next_rx = Some(rx);
        let (tx, rx) = channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            // A nightly is offered the newest nightly; a stable launcher the newest release.
            let latest = match Channel::this() {
                Channel::Nightly => news::fetch_nightly_latest(),
                Channel::Stable => news::fetch_latest(),
            };
            let _ = tx.send(latest);
            c.request_repaint();
        });
        self.latest_rx = Some(rx);
        self.news_state = NewsState::Loading;
    }

    fn poll_news(&mut self) {
        if let Some(r) = self.next_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.next_rx = None;
            match r {
                Ok(n) => self.next = n,
                Err(e) => eprintln!("launcher: next release: {e}"),
            }
        }
        if let Some(r) = self.latest_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.latest_rx = None;
            match r {
                Ok(l) => self.latest = l.filter(|l| news::is_newer(&l.version, version())),
                Err(e) => eprintln!("launcher: latest release: {e}"),
            }
        }
        if let Some(r) = self.nightly_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.nightly_rx = None;
            match r {
                Ok(Some(l)) => self.nightly_latest = Some(l),
                Ok(None) => self.nightly_error = Some("No nightly has been published yet.".into()),
                Err(e) => self.nightly_error = Some(format!("The nightly could not be found: {e}")),
            }
        }
        let Some(rx) = &self.news_rx else { return };
        let Ok(r) = rx.try_recv() else { return };
        self.news_rx = None;
        match r {
            Ok((posts, source)) => {
                if let Some(h) = &self.home {
                    news::save_cache(&h.cache(), &posts);
                }
                self.news = posts
                    .into_iter()
                    .map(|mut p| {
                        let img = p.image_bytes.take().map(Arc::from);
                        (p, img)
                    })
                    .collect();
                self.expanded.clear();
                self.news_state = NewsState::Shown(source);
            }
            Err(e) => self.news_state = NewsState::Failed(e),
        }
    }

    // ---- Starting ----

    /// Whether the game or a benchmark runs: the starts, Apply, the updater and the reports'
    /// deletion wait for either.
    fn running(&mut self) -> bool {
        let game = self.game_running();
        let bench = self.poll_benchmark();
        self.code_mods.set_running(game || bench);
        game || bench
    }

    fn game_running(&mut self) -> bool {
        match &self.child {
            // Never waits: the watch's own threads wait for the game and read its output
            // (#6520: the window answered no more after the game ended for a lost device).
            Some(w) => match w.poll() {
                crate::watch::Poll::Running => true,
                crate::watch::Poll::Ended(ended) => {
                    self.child = None;
                    self.reload_ini();
                    self.find_newest_save();
                    // An error is said, with where the logs are (a lost graphics device in
                    // its own words); a clean exit only clears "The game is starting…" (#2938).
                    let said = ended.message(self.home.as_ref().map(EngineHome::logs).as_deref());
                    match said {
                        Some(m) => self.message = Some((m, true)),
                        None if self.message.as_ref().is_some_and(|(m, _)| m == STARTING) => self.message = None,
                        None => {}
                    }
                    false
                }
            },
            None => false,
        }
    }

    /// The checks before the game or a benchmark starts, shared by Play and the Benchmark
    /// page's Run: no update being installed, the Mods page's lists stored, the Settings page's
    /// edits saved (a "My settings" benchmark reads them), a game folder known (else its page
    /// asks), the program found. The program, when the start may go ahead.
    fn ready_to_start(&mut self, bench: bool) -> Option<PathBuf> {
        if matches!(self.upd, Upd::Installing | Upd::Starting | Upd::Closing) {
            let then = if bench { "run the benchmark" } else { "play" };
            self.message = Some((format!("The update is being installed: {then} once it is done."), true));
            return None;
        }
        if self.play_dirty_ask {
            self.play_dirty_ask = false;
        } else if self.page_unsaved() {
            self.remember_lists();
            if self.page_unsaved() {
                let what = if bench { "the benchmark" } else { "the game" };
                self.message = Some((format!("The mod list could not be stored, so {what} was not started."), true));
                return None;
            }
        }
        if !self.edits.is_empty() {
            let r = self.save_settings();
            if r.is_err() {
                self.after_write(r, None);
                return None;
            }
            self.after_write(r, None);
        }
        // No game folder: the game would only ask for one (Windows) or quit (elsewhere);
        // the launcher's own page asks instead (#2938).
        if !self.folder_known() {
            self.page = Page::Game;
            self.message = Some((NEEDS_FOLDER_FIRST.into(), true));
            return None;
        }
        let exe = self.exe.clone();
        if exe.is_none() {
            self.message = Some((format!("{} was not found beside the launcher: pick it on the Game folder page.", launch::GAME_EXE), true));
        }
        exe
    }

    /// The game loads a mod folder the list does not name. Lists such folders, off, before a
    /// start, so that what the page shows is what loads, and says so on the message line (the
    /// caller keeps that message over its starting one). Whether the message line was set.
    fn list_new_folders(&mut self) -> bool {
        let Some(home) = self.home.clone() else { return false };
        let Some((_, added)) = crate::modlist::list_with_new_folders(&home.root, &home.mods()) else { return false };
        // Read as the page reads it, so an older list's locks and the side file both carry over.
        let rows = load_mod_rows(&home);
        let mut said = false;
        for (file, body) in [("mod-order.txt", Self::modlist_text(&rows)), (HOME_LOCKS, Self::locks_text(&rows))] {
            let path = home.root.join(file);
            if let Err(e) = guard_write(&path, self.game().as_ref()).and_then(|()| write_whole(&path, body.as_bytes())) {
                self.message = Some((e.to_string(), true));
                said = true;
            }
        }
        if !said {
            if let Some(message) = new_folders_listed_message(added.len()) {
                self.message = Some((message, false));
                said = true;
            }
        }
        // The page's own rows are saved over the file, so they learn of the folders too.
        if !self.mod_rows.is_empty() {
            self.merge_found_mods(&home);
        }
        said
    }

    fn start(&mut self, ctx: &egui::Context, start: Start) {
        if self.bench.is_some() {
            return;
        }
        // Finishing an install writes the lists and plugins.txt: the game does not start between.
        if self.install_running() {
            self.message = Some(("An install is running. Play when it ends.".into(), true));
            return;
        }
        let listed_message = self.list_new_folders();
        let Some(exe) = self.ready_to_start(false) else { return };
        // Last, once the game folder and program are known and the lists are stored: ask
        // before a start the game would make without some plugins (their masters).
        if !std::mem::take(&mut self.masters_waved) {
            if self.mod_rows.is_empty() && self.data_plugins.is_empty() {
                self.master_checks_from_disk();
            } else {
                if self.jobs.is_scanning() {
                    // Force an authoritative fresh master check against current disk files
                    // when a background scan/rescan is in flight so Play never reuses stale
                    // cached headers for a plugin replaced in place.
                    self.data_plugins = self.game().map(|g| data_plugin_files(&g.data)).unwrap_or_default();
                    self.master_cache.clear();
                    self.master_files_key = None;
                    self.master_key = None;
                }
                self.ensure_master_checks();
            }
            if crate::modlist::plugins_left_out(&self.master_checks) > 0 {
                self.master_ask = Some(start);
                return;
            }
        }
        let layers = self.home.as_ref().map(|h| plugins::mod_content_layers(&h.mods())).unwrap_or_default();
        let logs = self.home.as_ref().map(EngineHome::logs);
        let repaint = ctx.clone();
        let extra = self.home.as_ref().map(crate::codemods::launch_args).unwrap_or_default();
        let started = launch::spawn(&exe, &start, &extra, &layers).and_then(|c| crate::watch::Watch::start(c, logs, crate::watch::DRAIN_GRACE, move || repaint.request_repaint()));
        match started {
            Ok(w) => {
                self.child = Some(w);
                self.code_mods.set_running(true);
                self.code_mods.set_started_developer(extra.iter().any(|a| a == "--codemod-dev"));
                // The game started: a picture decode cut short from here on is not the picture's
                // fault (docs/design/install-layout.md, picture-loading and style-loading).
                if let Some(h) = &self.home {
                    crate::picture_loader::clear_marker(&h.root);
                    crate::skin::clear_marker(&h.root);
                }
                if !listed_message {
                    self.message = Some((STARTING.into(), false));
                }
                if self.launcher_flag("CloseOnPlay", false) {
                    self.close_self(ctx, "The game started, and \"Close the launcher when the game starts\" is on.", false);
                }
            }
            Err(e) => self.message = Some((format!("{}: {e}", exe.display()), true)),
        }
    }

    /// Play Co-Op: the plain game at its main menu, as Play's main menu start. Co-op is part
    /// of the game itself (no separate co-op program), run in the game's own home with its
    /// saves, settings and mods; the game's Co-op switch (off by default) turns it on.
    fn start_coop(&mut self, ctx: &egui::Context) {
        self.start(ctx, COOP_START);
    }

    /// The Co-op page: what co-op is, how it is turned on, and Play Co-Op.
    fn coop_page(&mut self, ui: &mut egui::Ui) {
        skin_paint::heading(ui, "Co-op");
        ui.label(RichText::new(COOP_ABOUT).color(theme::p().weak));
        ui.add_space(8.0);
        let running = self.child.is_some() || self.bench.is_some();
        ui.add_enabled_ui(self.exe.is_some() && !running && !self.install_running(), |ui| {
            if big_button(ui, "Play Co-Op", "the main menu: then host or join", true, 58.0).clicked() {
                self.start_coop(ui.ctx());
            }
        });
        if self.exe.is_none() {
            ui.label(RichText::new(format!("{} was not found beside the launcher: pick it on the Game folder page.", launch::GAME_EXE)).color(theme::p().bad));
        }
        if let Some(home) = self.home.as_ref() {
            ui.add_space(4.0);
            ui.label(RichText::new(format!("Co-op uses the game's own saves, settings, mods and logs, in {}", home.root.display())).small().color(theme::p().weak));
        }
    }

    // ---- The Benchmark page (#5085, src/bench.rs) ----

    fn bench_look(&mut self) -> crate::bench::Look {
        if self.bench_mine {
            crate::bench::Look::Mine
        } else {
            crate::bench::Look::Fixed(self.bench_preset, self.bench_tier())
        }
    }

    /// The preset files' tiers, read again when the list was cleared (`reload_ini`, which a
    /// save of the Settings page's edits just before a run also calls).
    fn bench_tiers(&mut self) -> Vec<crate::bench::Tier> {
        if self.bench_tiers.is_none() {
            self.bench_tiers = Some(self.game().map(|g| crate::bench::tiers_in(&crate::bench::quality_folder(&g.root))).unwrap_or_default());
        }
        self.bench_tiers.clone().unwrap_or_default()
    }

    /// The fixed look's quality preset: the one picked, else the page's default; none when the
    /// game folder has no preset file.
    fn bench_tier(&mut self) -> Option<crate::bench::Tier> {
        let found = self.bench_tiers();
        crate::bench::chosen_tier(self.bench_quality, &found)
    }

    /// Run: the New Vegas scenes, then the TTW scenes when TTW is on in the load order, with
    /// the page's look for both. The launcher stays open (CloseOnPlay is the game's) to show
    /// the result. There is no Stop: closing the benchmark's window stops it, as stopping the
    /// driver would leave its scene process running.
    fn start_benchmark(&mut self) {
        if self.bench.is_some() || self.child.is_some() {
            return;
        }
        if self.install_running() {
            self.message = Some(("An install is running. Start the benchmark when it ends.".into(), true));
            return;
        }
        let Some(exe) = self.ready_to_start(true) else { return };
        let Some(home) = self.home.clone() else {
            self.message = Some(("No home folder (Documents) was found, so the benchmark has nowhere to put its result.".into(), true));
            return;
        };
        let look = self.bench_look();
        // The INI as it is now: the Settings page's edits were saved just before.
        let ini = std::fs::read_to_string(home.config_file()).unwrap_or_else(|_| self.ini_text.clone());
        let window = if look == crate::bench::Look::Mine { crate::bench::window_args(&ini) } else { Vec::new() };
        // Only when ticked, and the box is shown only with reports on: the INI as it is now
        // still has them on. The engine decides the rest and says so.
        let upload = self.bench_upload && reports_on(&ini);
        let listed_message = self.list_new_folders();
        let setup = BenchSetup {
            exe,
            layers: plugins::mod_content_layers(&home.mods()),
            look,
            window,
            upload,
            benchmarks: home.root.join(crate::bench::RESULTS_DIR),
            id: uuid::Uuid::new_v4().to_string(),
        };
        let chain = crate::bench::Chain::new(self.ttw_benchmark());
        match setup.start(chain.suite()) {
            Ok(run) => {
                self.bench = Some(BenchPress { setup, chain, run, skips: Vec::new() });
                self.bench_said = None;
                if !listed_message {
                    self.message = Some((BENCH_STARTED.into(), false));
                }
            }
            Err(e) => self.message = Some((format!("{}: {e}", setup.exe.display()), true)),
        }
    }

    /// Follow the press: the driver's lines, and when a run ends, the next run or the press's
    /// end. Whether a benchmark still runs. Never waits: a run that ended reads the rest of
    /// its lines over the next frames.
    fn poll_benchmark(&mut self) -> bool {
        let Some(press) = &mut self.bench else { return false };
        let mut disconnected = false;
        loop {
            match press.run.rx.try_recv() {
                Ok(line) => push_bench_line(&mut press.run.lines, line),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        match &press.run.ended {
            None => {
                match press.run.child.try_wait() {
                    Ok(None) => return true,
                    Ok(Some(status)) => press.run.ended = Some((Ok(status), std::time::Instant::now())),
                    Err(e) => press.run.ended = Some((Err(e.to_string()), std::time::Instant::now())),
                }
                // The driver has ended, after its scene processes: the rest of its lines are in
                // the pipe or on their way, and the reader stops at the pipe's end.
                if !disconnected {
                    return true;
                }
            }
            Some((_, at)) if !crate::bench::drained(disconnected, at.elapsed()) => return true,
            Some(_) => {}
        }
        let Some(mut press) = self.bench.take() else { return false };
        let Some((ended, _)) = press.run.ended.take() else { return false };
        if let Some(line) = crate::bench::upload_line(&press.run.lines) {
            self.bench_uploads.insert(press.run.out.clone(), line.to_string());
        }
        let wrote = matches!(&ended, Ok(s) if s.success()) && press.run.out.join(crate::bench::RESULT_FILE).is_file();
        let total = press.chain.total();
        if wrote {
            press.skips.extend(crate::bench::skipped(&press.run.lines).into_iter().map(|(id, why)| (id.to_string(), why.to_string())));
        }
        let end = match press.chain.ended(wrote) {
            crate::bench::Next::Run(next) => match press.setup.start(next) {
                Ok(run) => {
                    press.run = run;
                    self.bench = Some(press);
                    return true;
                }
                Err(e) => (crate::bench::stopped_message(next, total, &format!("{} could not be started: {e}", press.setup.exe.display()), None), true),
            },
            crate::bench::Next::Finished => (crate::bench::finished_message(&press.skips), !press.skips.is_empty()),
            crate::bench::Next::Stopped(suite) => {
                let reason = match crate::bench::failure(&press.run.lines) {
                    Some(r) => crate::bench::stop_reason(r, &press.run.out),
                    None => match &ended {
                        Ok(s) => crate::bench::exit_reason(s.code(), s.success()),
                        Err(e) => e.clone(),
                    },
                };
                let kept = press.run.out.is_dir().then_some(press.run.out.as_path());
                (crate::bench::stopped_message(suite, total, &reason, kept), true)
            }
        };
        self.bench_said = Some(end.clone());
        self.message = Some(end);
        // Read the newest results again (this press's, when it wrote any).
        self.bench_results = None;
        false
    }

    /// The Benchmark page: what the benchmark does, Run with its look, and the newest result.
    fn benchmark_page(&mut self, ui: &mut egui::Ui) {
        if self.bench_results.is_none() {
            let found = self.home.as_ref().map(|h| crate::bench::last_press(&h.root.join(crate::bench::RESULTS_DIR))).unwrap_or_default();
            self.bench_results = Some(found.into_iter().filter_map(|f| crate::bench::read_result(&f.dir).map(|text| (f, text))).collect());
        }
        let ttw = self.ttw_benchmark();
        let suites = crate::bench::suites(ttw);
        let busy = self.child.is_some() || self.bench.is_some() || self.install_running();
        skin_paint::heading(ui, "Benchmark");
        ui.label(RichText::new(BENCH_ABOUT).color(theme::p().weak));
        ui.add_space(8.0);
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Run").strong());
                ui.label(bench_scenes_line(ttw));
            });
            ui.label(RichText::new("Settings").strong());
            ui.add_enabled_ui(self.bench.is_none(), |ui| {
                control_row(ui, |ui| {
                    ui.radio_value(&mut self.bench_mine, false, "Fixed look");
                    ui.add_enabled_ui(!self.bench_mine, |ui| {
                        for p in [crate::bench::Preset::Vanilla, crate::bench::Preset::Enhanced] {
                            theme::selectable_value(ui, &mut self.bench_preset, p, p.label());
                        }
                    });
                    let tiers = self.bench_tiers();
                    if !tiers.is_empty() {
                        let at = self.bench_tier();
                        ui.add_space(8.0);
                        ui.add_enabled_ui(!self.bench_mine, |ui| {
                            ui.label("Quality");
                            for t in tiers {
                                if ui.add(theme::selectable(theme::Kind::Regular,at == Some(t), t.label())).clicked() {
                                    self.bench_quality = Some(t);
                                }
                            }
                        });
                    }
                });
                ui.label(RichText::new(BENCH_FIXED).small().color(theme::p().weak));
                if !self.bench_mine {
                    ui.label(RichText::new(if self.bench_tier().is_some() { BENCH_QUALITY } else { BENCH_NO_QUALITY }).small().color(theme::p().weak));
                }
                ui.radio_value(&mut self.bench_mine, true, "My settings");
                ui.label(RichText::new(BENCH_MINE).small().color(theme::p().weak));
            });
            ui.add_space(2.0);
            ui.label(RichText::new(BENCH_BASE_ONLY).small().color(theme::p().weak));
            if ttw {
                ui.label(RichText::new(BENCH_TTW_MODS).small().color(theme::p().weak));
            }
            let minutes: u64 = suites.iter().map(|s| s.minutes()).sum();
            ui.label(RichText::new(BENCH_TIME.replace("{n}", &minutes.to_string())).small().color(theme::p().weak));
            if reports_on(&self.ini_text) {
                ui.add_enabled_ui(self.bench.is_none(), |ui| {
                    ui.checkbox(&mut self.bench_upload, BENCH_UPLOAD);
                });
                ui.label(RichText::new(BENCH_UPLOAD_NOTE).small().color(theme::p().weak));
            } else {
                ui.label(RichText::new(BENCH_UPLOAD_OFF).small().color(theme::p().weak));
            }
            ui.add_space(8.0);
            let names: Vec<&str> = suites.iter().map(|s| s.name()).collect();
            let sub = format!("{} · {}", names.join(" + "), self.bench_look().label());
            ui.add_enabled_ui(self.exe.is_some() && !busy, |ui| {
                if big_button(ui, "Run benchmark", &sub, true, 58.0).clicked() {
                    self.start_benchmark();
                }
            });
            if self.exe.is_none() {
                ui.label(RichText::new(format!("{} was not found beside the launcher: pick it on the Game folder page.", launch::GAME_EXE)).color(theme::p().bad));
            }
            if let Some(press) = &self.bench {
                let progress = press.run.lines.iter().rev().find_map(|l| crate::bench::progress(l));
                ui.add_space(4.0);
                ui.label(RichText::new(crate::bench::running_line(&press.chain, progress, press.run.started.elapsed())).color(theme::p().accent_text));
                ui.label(RichText::new(BENCH_STOP).small().color(theme::p().weak));
            } else if let Some((m, bad)) = &self.bench_said {
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(m).color(if *bad { theme::p().bad } else { theme::p().good })).wrap());
            }
        });
        ui.add_space(8.0);
        let benchmarks = self.home.as_ref().map(|h| h.root.join(crate::bench::RESULTS_DIR)).filter(|d| d.is_dir());
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Last result").strong());
                if let Some(dir) = &benchmarks {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(theme::button(theme::Kind::Regular, "All results").small()).on_hover_text(dir.display().to_string()).clicked() {
                            launch::open_folder(dir);
                        }
                    });
                }
            });
            let results = self.bench_results.as_deref().unwrap_or_default();
            if results.is_empty() {
                ui.label(RichText::new("No result yet.").color(theme::p().weak));
            }
            let now = std::time::SystemTime::now();
            for (i, (found, text)) in results.iter().enumerate() {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(found.suite.name()).strong().color(theme::p().accent_text));
                    ui.label(RichText::new(crate::bench::age(now, found.when)).small().color(theme::p().weak));
                    if ui.add(theme::button(theme::Kind::Regular, "Open folder").small()).on_hover_text(found.dir.display().to_string()).clicked() {
                        launch::open_folder(&found.dir);
                    }
                });
                if let Some(line) = self.bench_uploads.get(&found.dir) {
                    ui.add(egui::Label::new(RichText::new(format!("Upload: {line}")).small().color(theme::p().weak)).wrap());
                }
                // The stats table is wide: it scrolls sideways inside the card.
                egui::ScrollArea::horizontal().id_salt(("bench-result", i)).show(ui, |ui| {
                    CommonMarkViewer::new().show(ui, &mut self.md, text);
                });
            }
        });
    }

    fn save_settings(&mut self) -> Result<(), String> {
        self.write_ini(|text| catalog::with_edits(text, &self.edits))
    }
}

/// Keep the newest 200 of a run's driver lines.
fn push_bench_line(lines: &mut Vec<String>, line: String) {
    if lines.len() >= 200 {
        lines.remove(0);
    }
    lines.push(line);
}

/// Whether the INI `text` has reports on (`[Reports] Send=1`), as far as the launcher knows:
/// the engine also checks the consent version, the install ID and its server.
fn reports_on(text: &str) -> bool {
    fnv_install::reports::Reports::from_ini(text).send == Some(true)
}

/// The Benchmark page's line on what Run measures: the New Vegas scenes, then the TTW scenes
/// when TTW is on (no TTW words when it is not).
fn bench_scenes_line(ttw: bool) -> String {
    use crate::bench::Suite;
    let nv = format!("The {} New Vegas scenes", Suite::NewVegas.scenes());
    if ttw {
        format!("{nv}, then the {} {} scenes: two runs, one after the other.", Suite::Ttw.scenes(), Suite::Ttw.name())
    } else {
        format!("{nv}.")
    }
}

impl eframe::App for App {
    /// A decode cut short by closing is not a crash: the markers of the background picture and of the style go.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(h) = &self.home {
            crate::picture_loader::clear_marker(&h.root);
            crate::skin::clear_marker(&h.root);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let title = match &self.profile_pick {
            Some(name) if self.page == Page::Mods => format!("NVForever Launcher — {name}"),
            _ => "NVForever Launcher".into(),
        };
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(title));
        let ctx = &ui.ctx().clone();
        // First, since a style that was read may change the colours.
        self.background_picture(ctx);
        if self.theme_applied != theme::revision() {
            theme::apply(ctx);
            self.theme_applied = theme::revision();
        }
        // With a style they are on its screen only, drawn with the page.
        if theme::p().scanlines && !skin_paint::has_screen(ui) {
            theme::scanlines(ctx, self.scanlines);
        }
        self.window_icon(ctx, frame);
        if let Some(inbox) = &mut self.inbox {
            ctx.request_repaint_after(Duration::from_secs(1));
            if self.code_mods.can_receive_cli() {
                if let Some(repo) = inbox.poll() {
                    self.code_mods.receive_cli(repo);
                    self.page = Page::CodeMods;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            }
        }
        self.poll_news();
        self.poll_keeps(ctx);
        self.poll_install(ctx);
        self.poll_mod_scan(ctx);
        self.poll_script_scan(ctx);
        // Receive results even off the Code Mods page or while waiting to quit.
        if self.code_mods.poll_background() {
            ctx.request_repaint();
        }
        if self.code_mods.install_running() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.auto_refresh(ctx);
        #[cfg(windows)]
        self.poll_ffx();
        let frame_start = std::time::Instant::now();
        let running = self.running();
        self.tick_animations(ctx, running);
        self.poll_update(ctx, running);
        self.poll_home_move(ctx);
        if self.upd.refuses_close() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.message = Some(("Installing the update: the launcher closes by itself when it is done.".into(), false));
        } else if self.bench.is_some() && ctx.input(|i| i.viewport().close_requested()) {
            // Before the Downloads copy's question: a "Quit anyway" would not quit while a
            // benchmark runs.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.message = Some((BENCH_NO_CLOSE.into(), true));
        } else if self.jobs_busy() && !self.keep_quit_ok && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // While the launcher's own close is held, its window already offers Close now.
            if self.install_quitting.is_some() {
                self.message = Some(("Stopping the install: the launcher closes when it has stopped.".into(), false));
            } else if self.own_close.is_none() {
                self.keep_quit_ask = true;
            } else {
                self.message = Some(("The launcher closes when the work it is doing ends; Close now closes it sooner.".into(), false));
            }
        }
        if self.bench.as_ref().is_some_and(|b| b.run.ended.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else if self.bench.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        // While only the game runs the window is not woken: the game's watch asks for a
        // repaint when it ends (src/watch.rs). A window drawing every second through a
        // graphics driver being reset for the game's lost device may stop answering
        // (#6520 [hypothesis]).
        self.top_bar(ui);
        self.bottom_bar(ui, ctx, running);
        self.nav(ui);
        self.test_shot(ctx);
        // A drop can be the first visit to Mods. Resolve it before scheduling dialogs.
        self.take_dropped(ctx);
        let pending = self.page == Page::Mods && self.warning.pending();
        let warning_first = pending && self.warning.ready(self.open_dialogs());
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Update) {
            self.update_window(ctx, running);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Switch) {
            self.switch_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::RemoveNightly) {
            self.remove_nightly_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Pick) {
            self.pick_window(ctx);
        }
        self.reports_window(ctx, running);
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Dlss) {
            self.dlss_licence_window(ctx);
        }
        #[cfg(windows)]
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Ffx) {
            self.ffx_licence_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Installer) {
            self.installer_window(ctx);
        }
        self.keep_quit_window(ctx);
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Editor) {
            self.theme_editor_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Popup) {
            self.theme_popup_window(ctx);
        }
        let margin = if skin_paint::metrics(ui).is_some() {
            skin_paint::content_margin(ui)
        } else {
            Margin::symmetric(12, 8)
        };
        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::clear(theme::p().bg)).inner_margin(margin))
            .show(ui, |ui| {
                theme::backed(ui, theme::p().bg, |ui| {
                    let page = ui.clip_rect();
                    skin_paint::page(ui);
                    match self.page {
            Page::Home => self.home_page(ui),
            Page::Settings => self.settings_page(ui),
            Page::Mods if self.warning.pending() => {
                let rect = ui.available_rect_before_wrap();
                ui.add_enabled_ui(false, |ui| self.mods_page(ui));
                ui.painter().rect_filled(rect, 0.0, egui::Color32::from_black_alpha(115));
                if warning_first {
                    self.show_warning(ui.ctx(), rect);
                }
            }
            Page::Mods => self.mods_page(ui),
            Page::CodeMods => {
                self.code_mods.set_mod_install_running(self.install_job.is_some());
                self.code_mods.page(ui, self.home.as_ref(), &self.ini_text);
                // Read again for its text only: `reload_ini` would drop unsaved settings.
                if self.code_mods.take_ini_changed() {
                    if let Some(text) = self.ini_path().and_then(|p| std::fs::read_to_string(p).ok()) {
                        self.ini_text = text;
                    }
                }
            }
            Page::Game => {
                let w = ui.available_width();
                skin_paint::scroll_beside(ui);
                egui::ScrollArea::vertical().id_salt("game-page").auto_shrink([false, false]).show(ui, |ui| {
                    ui.set_width(w);
                    self.game_page(ui);
                });
            }
            Page::Coop => self.coop_page(ui),
            Page::Benchmark => {
                let w = ui.available_width();
                skin_paint::scroll_beside(ui);
                egui::ScrollArea::vertical().id_salt("benchmark-page").auto_shrink([false, false]).show(ui, |ui| {
                    ui.set_width(w);
                    self.benchmark_page(ui);
                });
            }
        }
                    if theme::p().scanlines {
                        skin_paint::scanlines(ui, page, self.scanlines);
                    }
                })
            });
        self.record_animation_frame(frame_start);
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Separator) {
            self.separator_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Quick) {
            self.quick_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Manual) {
            self.manual_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Backup) {
            self.backup_cut_window(ctx);
        }
        self.master_ask_window(ctx);
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Tool) {
            self.tool_edit_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Path) {
            self.path_box_window(ctx);
        }
        if !pending || self.warning.waiting_for(mods_warning::Dialog::Intro) {
            self.intro_window(ctx);
        }
        // Last, after everything that can draw a link (a post's Markdown is in the central
        // panel): egui's own link opening would skip the https rule.
        for url in take_links(ctx) {
            launch::open_url(&url);
        }
        self.remember_lists();
    }
}


pub(crate) fn fit_to_screen(ctx: &egui::Context) -> Vec2 {
    let size = ctx.viewport_rect().size();
    Vec2::new((size.x - 32.0).max(280.0), (size.y - 32.0).max(200.0))
}

/// The pages egui was asked to open this frame (links in a post's text), taken out of its
/// output so that only [`launch::open_url`] opens them.
fn take_links(ctx: &egui::Context) -> Vec<String> {
    ctx.output_mut(|o| {
        let mut urls = Vec::new();
        o.commands.retain(|c| match c {
            egui::OutputCommand::OpenUrl(u) => {
                urls.push(u.url.clone());
                false
            }
            _ => true,
        });
        urls
    })
}

impl App {
    fn test_shot(&mut self, ctx: &egui::Context) {
        let loading = self.pictures.loading() || self.skins.loading() || self.theme_fonts.loading();
        let sources = self.page == Page::CodeMods && self.code_mods.loading();
        let Some((path, frames)) = &mut self.shot else { return };
        // A background picture, a style, or a code-mod source/picture must settle before the
        // shot; one that never loads fails it once both the frame cap and wall-clock deadline
        // have elapsed.
        if loading || sources {
            let started = *self.shot_started.get_or_insert_with(std::time::Instant::now);
            self.shot_wait += 1;
            if self.shot_wait > 1200 && started.elapsed() > std::time::Duration::from_secs(45) {
                let reason = if loading {
                    "the background picture or the style did not load"
                } else {
                    "the code-mod sources or pictures did not load"
                };
                eprintln!("launcher: screenshot {}: {reason}", path.display());
                std::process::exit(3);
            }
        } else if self.news_rx.is_none() {
            *frames += 1;
        }
        if *frames == 20 {
            let (path, ctx2) = (path.clone(), ctx.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                let [w, h] = img.size;
                let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                match image::save_buffer(&path, &rgba, w as u32, h as u32, image::ColorType::Rgba8) {
                    Ok(()) => println!("launcher: screenshot saved to {}", path.display()),
                    Err(e) => eprintln!("launcher: screenshot {}: {e}", path.display()),
                }
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
                ctx2.request_repaint();
            })));
        }
        ctx.request_repaint();
    }
}

// ---- The frame around the pages ----

impl App {
    fn top_bar(&mut self, root: &mut egui::Ui) {
        let sizes = skin_paint::metrics(root);
        let styled = sizes.is_some();
        let panel = egui::Panel::top("top");
        let panel = if let Some(m) = &sizes { panel.exact_size(m.top_bar_height) } else { panel };
        let margin = if styled { Margin::symmetric(12, 3) } else { Margin::symmetric(12, 6) };
        skin_paint::bar(root, "top_bar", panel, margin, true, |ui| {
            skin_paint::row(ui, styled, |ui| {
                ui.add(egui::Image::from_bytes("bytes://nvf-logo.png", LOGO).fit_to_exact_size(Vec2::splat(if styled { 42.0 } else { 36.0 })));
                let title = |ui: &mut egui::Ui| {
                    let p = theme::p();
                    let name = skin_paint::words(ui, "top_bar", p.panel, p.accent_text, p.text, |ui, ink| ui.label(RichText::new("NVForever").font(crate::fonts::heading(ui, 22.0)).color(ink)));
                    skin_paint::title_ornament(ui, name.rect);
                };
                let mut picker = |ui: &mut egui::Ui| {
                    let p = theme::p();
                    skin_paint::words(ui, "top_bar", p.panel, p.weak, p.text, |ui, ink| ui.label(RichText::new("Launcher").small().color(ink)));
                    self.theme_picker(ui);
                };
                if styled {
                    skin_paint::column(ui, true, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        // The box as high as the row, so that the word before it stands in its middle.
                        ui.spacing_mut().interact_size.y = 24.0;
                        ui.spacing_mut().button_padding.y = 2.0;
                        title(ui);
                        ui.horizontal(picker);
                    });
                } else {
                    ui.horizontal(|ui| {
                        title(ui);
                        picker(ui);
                    });
                }
                let left = ui.min_rect().right().max(skin_paint::title_end(ui));
                let buttons = ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(h) = &self.home {
                        if ui.add(theme::button(theme::Kind::Regular, "Open folder").small()).on_hover_text("Open NVForever's folder (settings, saves, logs)").clicked() {
                            launch::open_folder(&h.root);
                        }
                    }
                    if let Some(l) = &self.latest {
                        let b = gold_button(&format!("Update to {}", shown_version(&l.version)), true);
                        if ui.add(b).on_hover_text(format!("{} is out (this is {})", shown_version(&l.version), shown_version(version()))).clicked() {
                            self.upd_open = true;
                        }
                    }
                });
                let right = buttons.response.rect.left();
                // The countdown (styled readout or plain pill) stands between the title and the buttons, so it waits for both.
                top_bar_middle(ui, left, right, |ui, room| self.countdown(ui, room));
            });
        });
    }

    fn open_intro(&mut self) {
        self.intro = Some(intro::Tour::new(intro::pages().len()));
    }

    /// The first-launch introduction (src/intro.rs, #6624): one page at a time, Back and Next,
    /// Skip, and the page's buttons to the launcher's pages and the home's folders. Closing it
    /// remembers it as seen, or as shown again at the next start with that box ticked.
    fn intro_window(&mut self, ctx: &egui::Context) {
        let Some(tour) = self.intro.as_mut() else { return };
        let pages = intro::pages();
        let Some(page) = pages.get(tour.page) else {
            self.intro = None;
            return;
        };
        let mut step = None;
        let mut go = None;
        let modal = egui::Modal::new(egui::Id::unique("intro")).frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20))).show(ctx, |ui| {
            ui.set_width(520.0f32.min(fit_to_screen(ctx).x));
            ui.horizontal(|ui| {
                ui.label(RichText::new(page.title).size(20.0).strong().color(theme::p().accent_text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(format!("{} of {}", tour.page + 1, tour.count)).small().color(theme::p().weak));
                });
            });
            ui.add_space(8.0);
            for para in &page.body {
                ui.label(*para);
                ui.add_space(4.0);
            }
            if !page.goto.is_empty() || !page.folders.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (to, label) in &page.goto {
                        if ui.add(theme::button(theme::Kind::Regular, *label)).clicked() {
                            go = Some(*to);
                        }
                    }
                    if let Some(h) = &self.home {
                        for (folder, label) in &page.folders {
                            let dir = match folder {
                                intro::Folder::Logs => h.logs(),
                                intro::Folder::Screenshots => h.screenshots(),
                                intro::Folder::Photos => h.root.join("Photos"),
                            };
                            if ui.add(theme::button(theme::Kind::Regular, format!("Open {label}"))).on_hover_text(dir.display().to_string()).clicked() {
                                let _ = std::fs::create_dir_all(&dir);
                                launch::open_folder(&dir);
                            }
                        }
                    }
                });
            }
            ui.add_space(12.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.checkbox(&mut tour.again, "Show this again at the next start");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(gold_button(if tour.is_last() { "Done" } else { "Next" }, true)).clicked() {
                        step = Some(intro::Step::Next);
                    }
                    if ui.add_enabled(tour.page > 0, theme::button(theme::Kind::Regular, "Back")).clicked() {
                        step = Some(intro::Step::Back);
                    }
                    if !tour.is_last() && ui.add(theme::button(theme::Kind::Regular, "Skip")).clicked() {
                        step = Some(intro::Step::Close);
                    }
                });
            });
        });
        if modal.should_close() {
            step = Some(intro::Step::Close);
        }
        let again = tour.again;
        let closed = go.is_some() || step.is_some_and(|s| tour.step(s));
        if !closed {
            return;
        }
        self.intro = None;
        match self.write_ini(|t| intro::remember(&t, again)) {
            Ok(()) => self.ini_text = intro::remember(&self.ini_text, again),
            Err(e) => self.message = Some((format!("The launcher could not remember that the introduction was shown: {e}"), true)),
        }
        if let Some(to) = go {
            self.page = match to {
                intro::Goto::Settings => Page::Settings,
                intro::Goto::Mods => Page::Mods,
                intro::Goto::GameFolder => Page::Game,
                intro::Goto::Benchmark => Page::Benchmark,
            };
            self.message = None;
            match self.page {
                Page::Mods => self.enter_mods(),
                Page::Settings => self.reload_settings_menu(),
                _ => {}
            }
        }
    }

    /// Writes one theme key without [`App::after_write`]'s reload, which would drop the
    /// settings page's unsaved edits; the INI text in memory follows the file.
    fn save_theme_key(&mut self, key: &str, value: &str) {
        match self.write_ini(|t| ini_set(&t, LAUNCHER, key, value)) {
            Ok(()) => self.ini_text = ini_set(&self.ini_text, LAUNCHER, key, value),
            Err(e) => self.message = Some((format!("The theme was not saved: {e}"), true)),
        }
    }

    /// Writes a batch of `[Launcher]` keys without calling `reload_ini()`, preserving unsaved
    /// Settings edits in memory.
    pub(in crate::app) fn save_launcher_keys(&mut self, pairs: &[(&str, &str)]) {
        match self.write_ini(|t| crate::mods_table::apply_launcher_keys(&t, pairs)) {
            Ok(()) => self.ini_text = crate::mods_table::apply_launcher_keys(&self.ini_text, pairs),
            Err(e) => self.message = Some((format!("Launcher view state was not saved: {e}"), true)),
        }
    }

    /// The site's next-release countdown in the middle of the top bar, as the site's own bar
    /// shows it; nothing when the site announces none or the moment has passed. Answers whether it
    /// shows; `room` as for [`draw_countdown`].
    fn countdown(&self, ui: &mut egui::Ui, room: Option<(f32, f32)>) -> bool {
        let Some(n) = &self.next else { return false };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let time = match n.at {
            Some(at) if at > now => Some(news::countdown_text(at - now)),
            Some(_) => return false,
            None => None,
        };
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        draw_countdown(ui, &n.version, time, room)
    }
}

/// Draws the middle of the top bar between `left` and `right`: the countdown (styled readout or
/// plain pill) when it fits, otherwise the style's centre ornament.
fn top_bar_middle(ui: &mut egui::Ui, left: f32, right: f32, show_countdown: impl FnOnce(&mut egui::Ui, Option<(f32, f32)>) -> bool) {
    if !show_countdown(ui, Some((left, right))) {
        skin_paint::centre(ui, left, right);
    }
}

/// Horizontal centre for the top-bar countdown pill between `left` and `right` with an 8 pt
/// margin on each side. Stays at `bar_center_x` when it fits, shifts into the remaining gap when
/// tight, and returns `None` when it cannot fit without overlapping.
fn countdown_pill_x(bar_center_x: f32, left: f32, right: f32, width: f32) -> Option<f32> {
    let min_x = left + 8.0;
    let max_x = right - 8.0;
    if width <= 0.0 || width > max_x - min_x {
        return None;
    }
    Some(bar_center_x.clamp(min_x + width / 2.0, max_x - width / 2.0))
}

impl App {
    fn nav(&mut self, root: &mut egui::Ui) {
        let sizes = skin_paint::metrics(root);
        let styled = sizes.is_some();
        let margin = sizes.as_ref().map_or(10, |m| m.side_bar_margin as i8);
        let width = if styled { crate::skin_geometry::SIDE_BAR_WIDTH } else { 180.0 };
        skin_paint::bar(root, "side_bar", egui::Panel::left("nav").exact_size(width).resizable(false), Margin::same(margin), false, |ui| {
            skin_paint::list_fade(ui, "side_bar");
            // Closer together in a low window, so that the last ones stay in sight.
            let each = (ui.available_height() - NAV_LINE) / (nav_pages().len() + NAV_LINKS.len()) as f32;
            let gap = (each - NAV_BUTTON).clamp(2.0, 4.0);
            egui::ScrollArea::vertical().id_salt("nav").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = gap;
            ui.spacing_mut().interact_size.y = NAV_BUTTON;
            for (page, name) in nav_pages() {
                if nav_button(ui, name, self.page == page).clicked() {
                    self.page = page;
                    self.message = None;
                    if page == Page::Mods {
                        self.enter_mods();
                    }
                    if page == Page::CodeMods {
                        self.code_mods.open();
                    }
                    if page == Page::Settings {
                        self.reload_settings_menu();
                    }
                    if page == Page::Benchmark {
                        // Read the results again: a run from the command line adds one too.
                        self.bench_results = None;
                        self.bench_tiers = None;
                    }
                }
            }
            ui.separator();
            for (link, name) in NAV_LINKS {
                let (on, hover) = match link {
                    NavLink::Website => (false, news::SITE),
                    NavLink::GitHub => (false, REPO),
                    NavLink::Introduction => (self.intro.is_some(), "What NVForever adds and where to find it"),
                };
                if nav_button(ui, name, on).on_hover_text(hover).clicked() {
                    match link {
                        NavLink::Website | NavLink::GitHub => launch::open_url(hover),
                        NavLink::Introduction => self.open_intro(),
                    }
                }
            }
            });
        });
    }

    fn bottom_bar(&mut self, root: &mut egui::Ui, ctx: &egui::Context, running: bool) {
        let sizes = skin_paint::metrics(root);
        let pad_y = sizes.as_ref().map_or(4, |m| m.bottom_bar_padding as i8);
        let style_h = sizes.as_ref().map(|m| m.bottom_bar_height);
        let h = skin_paint::bar_height(self.bar_h, style_h);
        let margin = Margin { left: 12, right: 12, top: pad_y, bottom: if style_h.is_some() { pad_y } else { 8 } };
        skin_paint::bar(root, "bottom_bar", egui::Panel::bottom("bottom").exact_size(h).resizable(false), margin, true, |ui| {
            let (bar, strip, ground) = (ui.clip_rect(), skin_paint::strip_slot(ui), skin_paint::bottom_words(ui));
            // The top edge resizes the bar. There is no drawn grip; the buttons fill the rest.
            let gap = ui.spacing().item_spacing.y;
            ui.spacing_mut().item_spacing.y = 0.0;
            let (grip, grip_resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::drag());
            if grip_resp.hovered() || grip_resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            let _ = grip;
            if grip_resp.dragged() && grip_resp.drag_delta().y != 0.0 {
                self.bar_h = skin_paint::dragged(h, -grip_resp.drag_delta().y, style_h);
            }
            if grip_resp.double_clicked() {
                self.bar_h = skin_paint::BAR_DEFAULT;
                self.set_launcher_key("BottomBar", "56");
            } else if grip_resp.drag_stopped() {
                self.set_launcher_key("BottomBar", &format!("{:.0}", self.bar_h));
            }
            ui.spacing_mut().item_spacing.y = gap;
            let bar_h = ui.available_height().clamp(36.0, 148.0);
            let status = self.message.clone();
            skin_paint::row(ui, style_h.is_some(), |ui| {
                let p = theme::p();
                bottom_version(ui, ground, bar_h, version(), Channel::this());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(!running, |ui| {
                        theme::menu_button(ui, RichText::new("More").size((bar_h * 0.26).clamp(10.0, 28.0)), |ui| {
                            if ui.add(theme::button(theme::Kind::Regular, "New game")).clicked() {
                                self.start(ctx, Start::NewGame);
                                ui.close();
                            }
                            if ui.add(theme::button(theme::Kind::Regular, "Main menu")).clicked() {
                                self.start(ctx, Start::MainMenu);
                                ui.close();
                            }
                            if ui.add(theme::button(theme::Kind::Regular, "Explorer (free camera)")).clicked() {
                                self.start(ctx, Start::Explorer);
                                ui.close();
                            }
                            ui.separator();
                            let mut close = self.launcher_flag("CloseOnPlay", false);
                            if ui.checkbox(&mut close, "Close the launcher when the game starts").changed() {
                                self.set_launcher_key("CloseOnPlay", if close { "1" } else { "0" });
                            }
                        });
                        let (title, sub, start) = match &self.newest {
                            _ if running && self.bench.is_some() => ("Benchmarking…".to_string(), "the benchmark window is open".to_string(), None),
                            _ if running => ("Running…".to_string(), "the game is open".to_string(), None),
                            _ if self.install_running() => ("Installing…".to_string(), "play when the install ends".to_string(), None),
                            Some(s) => ("Continue".to_string(), format!("{} · {}", s.name, s.detail), Some(Start::Load(s.path.clone()))),
                            None => ("Play".to_string(), "new game from the main menu".to_string(), Some(Start::MainMenu)),
                        };
                        let ready = !running && !self.install_running();
                        let (coop, menu) = (self.exe.is_some() && ready, self.newest.is_some() && ready);
                        // A style's higher bar would push the buttons out of a narrow window.
                        let bar_h = if style_h.is_some() {
                            let shot = self.newest.as_ref().is_some_and(|s| s.shot.is_some());
                            let widths = [(true, play_ratio(ui)), (coop, 3.3), (menu, 3.3), (shot, 1.7)];
                            let (n, ratio) = widths.iter().filter(|w| w.0).fold((0.0, 0.0), |(n, r), w| (n + 1.0, r + w.1));
                            skin_paint::button_height(bar_h, ui.available_width() - n * ui.spacing().item_spacing.x, ratio)
                        } else {
                            bar_h
                        };
                        let play = big_button(ui, &title, &sub, true, bar_h);
                        if let Some(summary) = self.code_mods.install_summary() {
                            play.on_hover_text(summary);
                        } else if play.clicked() {
                            if let Some(s) = start {
                                self.start(ctx, s);
                            }
                        }
                        if coop && big_button(ui, "Play Co-Op", "the main menu: then host or join", false, bar_h).clicked() {
                            self.start_coop(ctx);
                        }
                        if menu && big_button(ui, "Main menu", "load or start a game", false, bar_h).clicked() {
                            self.start(ctx, Start::MainMenu);
                        }
                        if let Some(s) = self.newest.clone() {
                            if let Some(shot) = s.shot.clone() {
                                let uri = format!("bytes://{}", s.path.file_name().and_then(|n| n.to_str()).unwrap_or("save"));
                                let resp = ui.add(egui::Image::from_bytes(uri, Bytes::Shared(shot)).fit_to_exact_size(Vec2::new(bar_h * 1.7, bar_h * 0.95)).corner_radius(3).sense(Sense::click())).on_hover_text("Load this save");
                                let lit = motion::of(ui, &resp, false).lit;
                                if lit > 0.0 {
                                    ui.painter().rect_stroke(resp.rect, CornerRadius::same(3), Stroke::new(1.0, theme::p().gold.gamma_multiply(lit)), egui::StrokeKind::Outside);
                                }
                                if resp.clicked() {
                                    self.start(ctx, Start::Load(s.path));
                                }
                            }
                        }
                    });
                    let strip = skin_paint::strip(ui, strip, bar, status.is_some());
                    let framed = skin_paint::message_frame(ui, bar, strip, status.is_some());
                    if let Some((m, bad)) = status {
                        let color = if bad { theme::p().bad } else { theme::p().good };
                        let say = |ui: &mut egui::Ui, color| ui.add(egui::Label::new(RichText::new(&m).small().color(color)).wrap()).on_hover_text(&m);
                        if let Some(room) = framed {
                            ui.scope_builder(egui::UiBuilder::new().max_rect(room).layout(Layout::left_to_right(Align::Center)), |ui| {
                                ui.shrink_clip_rect(room);
                                skin_paint::words(ui, "message_frame", p.panel, color, color, say);
                            });
                        } else {
                            let width = ui.available_width().max(32.0);
                            ui.allocate_ui_with_layout(Vec2::new(width, ui.available_height().max(18.0)), Layout::left_to_right(Align::Center), |ui| {
                                skin_paint::words(ui, ground, p.panel, color, color, say);
                            });
                        }
                    }
                });
            });
        });
    }
}

const REPO: &str = "https://github.com/LootJunkieAzza/NVForever";


/// How Play Co-Op starts the game: the same program and main menu start as Play, nothing
/// co-op on the command line, so co-op stays as the game's own Co-op switch has it [design].
const COOP_START: Start = Start::MainMenu;

/// The Co-op page's text: the game's own menu names (nvf-play `lobby.rs`, `main_menu.rs`, `pause.rs`).
const COOP_ABOUT: &str = "Play the Mojave with friends: one player hosts a lobby and the others join it with its code. Co-op is off until you turn it on in the game's Settings, on the Co-op tab, with the Co-op row. The host then loads a game, opens the pause menu's Co-op and picks Create Lobby; friends (they turn Co-op on too) pick Join Lobby on their main menu and type the code.";

/// The Benchmark page's words (#5085): our own, in English as the rest of the launcher.
const BENCH_ABOUT: &str = "Measures how smoothly NVForever runs on this PC: a camera flies the same route through each scene while every frame's time is recorded. Close other programs first.";
/// The fixed look: the benchmark's own window (engine `--size`'s default, checked by a test).
const BENCH_FIXED: &str = "The same on every PC, in the benchmark's 1280×800 window: compare results between PCs and builds.";
/// The fixed look's Quality choice (engine `--benchmark-quality`): the game folder's quality
/// presets, the rows of the game's Quality preset row (quality.rs, Settings › Graphics ›
/// Quality); and the line instead of the choice when the folder has none of the files.
const BENCH_QUALITY: &str = "Quality applies one of the game folder's quality presets (low.ini to VeryHigh.ini) over the look: the rows the Quality preset row sets in Settings › Graphics. Results compare only at the same quality.";
const BENCH_NO_QUALITY: &str = "The game folder has no quality presets (low.ini to VeryHigh.ini), so the fixed look runs at its own settings.";
const BENCH_MINE: &str = "Your Graphics and Display settings from NVForever.ini, in a window of your window size, or, with Full screen on, filling the main display at its own resolution. Compares only with runs of the same settings.";
/// The stock scenes clear the mod folders and load the base game (engine `Job::builtin`).
const BENCH_BASE_ONLY: &str = "The New Vegas scenes load the base game only: your mods are not used.";
const BENCH_TTW_MODS: &str = "The Tale of Two Wastelands scenes use your load order and mods.";
const BENCH_TIME: &str = "Takes about {n} minutes. The benchmark opens its own window: leave the PC alone while it runs, and close that window to stop it.";
const BENCH_STOP: &str = "Close the benchmark's window to stop it.";
const BENCH_STARTED: &str = "The benchmark is starting…";
/// The launcher stays open while a benchmark runs: it shows the result and starts the TTW run.
/// Sending a result (#5090, engine `reports::bench_upload`): the checkbox, its note, and the
/// line instead of them while reports are off (the launcher's Settings page has the game's
/// Bug Reports rows under Gameplay; nvf-settings-layout).
const BENCH_UPLOAD: &str = "Send the result to NVForever's results";
const BENCH_UPLOAD_NOTE: &str = "For each run of the press, sent with your reports' install ID. A result from a build that is not an official release is stored as a modified build and kept out of the shared figures. The game decides at the end whether it can send, and what it says is shown with the result.";
const BENCH_UPLOAD_OFF: &str = "Sending a result needs reports turned on (Settings › Gameplay › Bug Reports).";
const BENCH_NO_CLOSE: &str = "A benchmark is running: close its window to stop it, then close the launcher.";

/// A page button of the left bar; the open page's has a gold edge and mark.
/// The Mods page's rows: `mod-order.txt` (and its locks) reconciled with the folders in
/// `mods`. A listed mod whose folder is gone keeps its row; a folder the order does not list
/// goes at the end.
pub(crate) fn load_mod_rows(home: &EngineHome) -> Vec<ModRow> {
    let found = crate::modlist::mod_folders(&home.mods()).unwrap_or_default();
    let listed = home.root.join("mod-order.txt");
    // With no list yet every folder is on. After that a folder put there by hand starts off.
    let first = !listed.is_file();
    let text = std::fs::read_to_string(listed).unwrap_or_default();
    let mut rows = fnv_install::mod_order::read_mod_order(&text);
    let locks = std::fs::read_to_string(home.root.join(HOME_LOCKS)).unwrap_or_default();
    fnv_install::mod_order::apply_side_file(&mut rows, &locks);
    let mut order: Vec<ModRow> = Vec::new();
    for row in rows {
        if row.separator {
            order.push(row);
            continue;
        }
        if crate::modlist::is_tool_dir(&row.name) || order.iter().any(|m| !m.separator && m.name.eq_ignore_ascii_case(&row.name)) {
            continue;
        }
        // A listed mod whose folder is gone keeps its row; the page marks it missing.
        let name = found.iter().find(|n| n.eq_ignore_ascii_case(&row.name)).cloned().unwrap_or_else(|| row.name.clone());
        order.push(ModRow { name, ..row });
    }
    for name in found {
        if !order.iter().any(|m| !m.separator && m.name.eq_ignore_ascii_case(&name)) {
            order.push(ModRow::module(name, first));
        }
    }
    order
}

/// The shared files of a mod's clash notes, one `file<TAB>used|skipped<TAB>other mod` line
/// each, sorted (the row menu's copy).
pub(crate) fn shared_paths_text(clashes: &HashMap<String, Vec<Clash>>, name: &str) -> String {
    let Some(notes) = clashes.get(name) else { return String::new() };
    let mut lines = Vec::new();
    for note in notes {
        let which = if note.wins { "used" } else { "skipped" };
        for file in &note.files {
            lines.push(format!("{file}\t{which}\t{}", note.other));
        }
    }
    lines.sort();
    lines.dedup();
    lines.join("\n")
}

/// Hard limits for recursive mod-folder walks so huge or deeply nested trees cannot hang or OOM.
const MAX_MOD_WALK_DEPTH: usize = 32;
const MAX_MOD_WALK_ENTRIES: usize = 100_000;

pub(crate) fn mod_file_keys(folder: &Path) -> Vec<String> {
    mod_file_keys_cancellable(folder, None)
}

pub(crate) fn mod_file_keys_cancellable(folder: &Path, cancel: Option<&std::sync::atomic::AtomicBool>) -> Vec<String> {
    let root = if folder.join("Data").is_dir() { folder.join("Data") } else { folder.to_path_buf() };
    let mut out = Vec::new();
    let mut stack = vec![(root.clone(), 0usize)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_MOD_WALK_DEPTH || visited >= MAX_MOD_WALK_ENTRIES {
            continue;
        }
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            return Vec::new();
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            visited += 1;
            if visited.is_multiple_of(256) && cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                return Vec::new();
            }
            if visited > MAX_MOD_WALK_ENTRIES {
                break;
            }
            // The type comes with the listing: one question to the disk per entry, not two.
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() {
                if depth < MAX_MOD_WALK_DEPTH {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            let Ok(rel) = path.strip_prefix(&root) else { continue };
            let key = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
            // MO2's record of the mod at its top (`meta.ini`) is not a file for the game, so two
            // mods installed by MO2 do not conflict over it [observed: an MO2-installed mod's
            // folder holds one, docs/spec-notes/ext-jg-nif-camera.md]. One deeper down is kept.
            if !key.is_empty() && !crate::modlist::is_mo2_meta(&key) {
                out.push(key);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}


/// Whether a top-level entry in `<home>/overwrite` is `GameRoot` (case-insensitive), which
/// stays in `overwrite` when turning the folder into a mod because mods under `<home>/mods/<name>`
/// do not read `GameRoot`.
fn is_overwrite_game_root_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|s| s.eq_ignore_ascii_case("GameRoot"))
}

/// Whether a relative forward-slash path from `overwrite_files` sits under `GameRoot`.
fn is_overwrite_game_root_rel(rel: &str) -> bool {
    rel.split('/').next().is_some_and(|first| first.eq_ignore_ascii_case("GameRoot"))
}

/// Moves every top-level entry of `dir` (`<home>/overwrite`) except `GameRoot` into `dest`
/// (`<home>/mods/<name>`), keeping `dir` and any `dir/GameRoot` in place. Returns `Ok(false)`
/// without creating `dest` when there are no movable files outside `GameRoot`.
fn move_overwrite_to_mod(dir: &Path, dest: &Path) -> std::io::Result<bool> {
    if !dir.is_dir() || !overwrite_files(dir).iter().any(|(rel, _)| !is_overwrite_game_root_rel(rel)) {
        return Ok(false);
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !is_overwrite_game_root_name(&name) {
            entries.push((entry.path(), dest.join(name)));
        }
    }
    if entries.is_empty() {
        return Ok(false);
    }
    std::fs::create_dir_all(dest)?;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(entries.len());
    for (src, dst) in entries {
        if let Err(e) = std::fs::rename(&src, &dst) {
            for (orig, placed) in moved.into_iter().rev() {
                let _ = std::fs::rename(&placed, &orig);
            }
            let _ = std::fs::remove_dir(dest);
            return Err(e);
        }
        moved.push((src, dst));
    }
    Ok(true)
}

impl KeepJob {
    /// The archive's file name.
    fn name(&self) -> String {
        self.dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// How far the copy is, from 0 to 1.
    fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.done.load(Ordering::Relaxed) as f64 / self.total as f64).clamp(0.0, 1.0) as f32
    }
}




















/// The tags a mod's files suggest: `root` for files that sit beside the game's program,
/// `ini` for an `.ini`, and `engine` for a `.dll` or an `.exe`. The Tags window shows them
/// grey; only the player's click adds one.
fn suggested_tags(kind: &str, files: &[String], roots: &[String]) -> Vec<&'static str> {
    let has = |ends: &[&str]| {
        files.iter().chain(roots.iter()).any(|file| {
            let lower = file.to_ascii_lowercase();
            !crate::modlist::is_mo2_meta(&lower) && ends.iter().any(|end| lower.ends_with(end))
        })
    };
    let mut out = Vec::new();
    if kind == "game-root" || kind == "data+game-root" {
        out.push("root");
    }
    if has(&[".ini"]) {
        out.push("ini");
    }
    if has(&[".dll", ".exe"]) {
        out.push("engine");
    }
    out
}

/// A mod folder's own top-level names, for `modlist::folder_type`.
pub(crate) fn top_level_names(folder: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(folder).into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str().map(str::to_string)).collect();
    out.sort();
    out
}

fn note_files(files: &HashMap<String, Vec<String>>, folder: &str, plugin: &str) -> String {
    let key = plugin.to_ascii_lowercase();
    files.get(folder).and_then(|list| list.iter().find(|f| f.rsplit(['/', '\\']).next().unwrap_or(f).eq_ignore_ascii_case(&key)).cloned()).unwrap_or_else(|| plugin.to_string())
}

pub(crate) fn clash_notes(rows: &[(String, bool)], files: &HashMap<String, Vec<String>>) -> HashMap<String, Vec<Clash>> {
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();
    for (name, on) in rows {
        if !on {
            continue;
        }
        let Some(list) = files.get(name) else { continue };
        for file in list {
            let who = owners.entry(file.clone()).or_default();
            if who.last().map(String::as_str) != Some(name.as_str()) {
                who.push(name.clone());
            }
        }
    }
    let mut grouped: HashMap<(String, String, bool), Vec<String>> = HashMap::new();
    for (file, who) in owners {
        if who.len() < 2 {
            continue;
        }
        let winner = who.last().cloned().unwrap_or_default();
        for loser in &who[..who.len() - 1] {
            grouped.entry((winner.clone(), loser.clone(), true)).or_default().push(file.clone());
            grouped.entry((loser.clone(), winner.clone(), false)).or_default().push(file.clone());
        }
    }
    let mut out: HashMap<String, Vec<Clash>> = HashMap::new();
    for ((folder, other, wins), mut found) in grouped {
        found.sort();
        out.entry(folder).or_default().push(Clash { other, files: found, wins });
    }
    for notes in out.values_mut() {
        notes.sort_by(|a, b| b.wins.cmp(&a.wins).then_with(|| a.other.cmp(&b.other)));
    }
    out
}

/// How a mod's clash notes read: the other mods it wins and loses shared files against, then
/// the shared files each way.
pub(crate) fn conflict_counts(notes: &[Clash]) -> (usize, usize, usize, usize) {
    let wins: Vec<&Clash> = notes.iter().filter(|n| n.wins).collect();
    let loses: Vec<&Clash> = notes.iter().filter(|n| !n.wins).collect();
    let files = |list: &[&Clash]| list.iter().flat_map(|n| n.files.iter()).collect::<HashSet<_>>().len();
    (wins.len(), loses.len(), files(&wins), files(&loses))
}

/// A row of controls and short words that wraps where it has to: as high as a button from its start,
/// so that words before the first button stand in its middle.
pub(crate) fn control_row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal_wrapped(|ui| {
        let button = ui.text_style_height(&egui::TextStyle::Button) + 2.0 * ui.spacing().button_padding.y;
        ui.set_row_height(button);
        add(ui)
    })
    .inner
}

/// Draws the countdown to `version` (`time` left; None: no date yet) in the middle of the bar whose
/// content `ui` is. `room`: what is free there, for a style with a ground of its own for it, where it
/// says less, or stands beside the middle, rather than lie over its neighbours. False: no room for it.
fn draw_countdown(ui: &mut egui::Ui, version: &str, time: Option<String>, room: Option<(f32, f32)>) -> bool {
    let p = theme::p();
    let (time_id, lead_id) = (egui::FontId::proportional(18.0), egui::FontId::proportional(15.0));
    let (full, short) = match &time {
        Some(_) => (format!("NVForever {version} releases in"), format!("{version} in")),
        None => (format!("NVForever {version} is coming soon"), format!("{version} soon")),
    };
    let whole = time.as_ref().map_or_else(|| full.clone(), |t| format!("{full} {t}"));
    let time = time.map(|t| ui.painter().layout_no_wrap(t, time_id, p.accent_text));
    let has_readout = skin_paint::has_readout(ui);
    let readout = room.filter(|_| has_readout);
    let plain_room = if has_readout { None } else { room };
    for (i, lead) in [Some(full), Some(short), None].into_iter().enumerate() {
        let lead = lead.map(|t| ui.painter().layout_no_wrap(t, lead_id.clone(), p.weak));
        let gap = if lead.is_some() && time.is_some() { 12.0 } else { 0.0 };
        let lead_w = lead.as_ref().map_or(0.0, |g| g.size().x) + gap;
        let width = lead_w + time.as_ref().map_or(0.0, |g| g.size().x);
        if width <= 0.0 {
            break;
        }
        let (at, inks) = if let Some((left, right)) = readout {
            let Some(at) = skin_paint::readout(ui, left, right, width) else { continue };
            (at, skin_paint::ground(ui, "top_bar_readout", at.expand2(Vec2::new(6.0, 0.0)), p.selected, [p.weak, p.accent_text], p.text))
        } else {
            let center_x = if let Some((left, right)) = plain_room {
                let Some(center_x) = countdown_pill_x(ui.clip_rect().center().x, left, right, width + 40.0) else { continue };
                center_x
            } else {
                ui.clip_rect().center().x
            };
            let pill = egui::Rect::from_center_size(egui::pos2(center_x, ui.clip_rect().center().y), Vec2::new(width + 40.0, 34.0));
            ui.painter().rect(pill, CornerRadius::same(p.radius(17)), p.selected, Stroke::new(1.0, p.gold_dim), egui::StrokeKind::Inside);
            (pill.shrink2(Vec2::new(16.0, 0.0)), [p.weak, p.accent_text])
        };
        for (words, x, ink) in [(lead, at.left(), inks[0]), (time.clone(), at.left() + lead_w, inks[1])] {
            if let Some(g) = words {
                ui.painter().galley_with_override_text_color(egui::pos2(x, at.center().y - g.size().y / 2.0), g, ink);
            }
        }
        if i > 0 {
            ui.interact(at, ui.scope_id().with("countdown"), egui::Sense::hover()).on_hover_text(whole);
        }
        return true;
    }
    false
}

/// The least height of a button of the left bar when a style is worn.
const NAV_BUTTON: f32 = 34.0;
/// What the left bar's line takes between its pages and its links.
const NAV_LINE: f32 = 10.0;

/// A button of the left bar, as high as `interact_size` says.
fn nav_button(ui: &mut egui::Ui, name: &str, on: bool) -> egui::Response {
    let p = theme::p();
    let m = motion::next(ui, on).of_tab();
    // While it opens or closes its words are those of the end it is nearer to.
    let seems = m.is_on();
    let (plate, own, line) = if seems { (p.selected, p.gold, p.gold_dim) } else { (p.button, p.text, p.line) };
    // The backing goes with the words: a style's pale words on the theme's pale one cannot be read.
    let (plate, ink) = theme::label_on(ui, theme::Kind::Tab, seems, [(plate, own), (plate, p.text)]);
    // Beside a style's picture the words stand at the left, and keep clear of it. They shrink where they
    // would not fit in one line, with a picture or without.
    let icon = nav_icon(name).and_then(|key| Some((key, skin_paint::icon_room(ui, key, on)?)));
    let pad = ui.spacing().button_padding;
    let pad = crate::button_look::look_for(ui, theme::Kind::Tab).and_then(|l| crate::button_look::room(&l, pad, false)).map_or(pad.x, |r| r.0.x);
    let room = ui.available_width() - pad - icon.map_or(pad, |(_, room)| room + 8.0);
    let (words, font) = fit_button_line(ui.painter(), &theme::heading_text(name), crate::fonts::heading(ui, 15.0), ink, room);
    let text = RichText::new(words).font(font).color(ink);
    let b = if icon.is_some() { theme::button(theme::Kind::Tab, (text, egui::Atom::grow())) } else { theme::button(theme::Kind::Tab, text) }
        .on(on)
        .ink(ink)
        .min_size(Vec2::new(ui.available_width(), ui.spacing().interact_size.y))
        .fill(plate)
        .stroke(Stroke::new(1.0, line))
        .open(p.selected, Stroke::new(1.0, p.gold_dim));
    let r = ui.add(b);
    if let Some((key, _)) = icon {
        skin_paint::icon(ui, key, r.rect, m);
    }
    skin_paint::marker(ui, r.rect, m.on);
    if m.on > 0.0 && !shows_open(ui) {
        theme::glow(ui.painter(), r.rect, m.on);
        // The mark at its edge opens from the middle.
        let bar = egui::Rect::from_center_size(egui::pos2(r.rect.left() + 1.5, r.rect.center().y), Vec2::new(3.0, (r.rect.height() - 16.0) * m.on));
        ui.painter().rect_filled(bar, CornerRadius::same(1), theme::p().gold);
    }
    r
}

/// Whether the tabs have a picture of their own for the one that is open: it shows that, and the
/// launcher's edge and mark would lie on it.
fn shows_open(ui: &egui::Ui) -> bool {
    crate::button_look::look_for(ui, theme::Kind::Tab).is_some_and(|l| l.selected.is_some())
}

/// A tab of the Settings page.
fn settings_tab(ui: &mut egui::Ui, name: &str, on: bool) -> egui::Response {
    let p = theme::p();
    let m = motion::next(ui, on);
    let (plate, ink) = match m.is_on() {
        true => theme::label_on(ui, theme::Kind::Tab, true, [(p.gold, p.on_gold), (p.selected, p.text)]),
        false => match theme::label_on(ui, theme::Kind::Tab, false, [(p.button, p.text); 2]) {
            (plate, ink) if plate == p.button => (Color32::TRANSPARENT, ink),
            // Words of a style's picture bring the backing they are read on.
            own => own,
        },
    };
    let b = theme::button(theme::Kind::Tab, RichText::new(name).strong().color(ink)).on(on).ink(ink).fill(plate).stroke(Stroke::NONE).open(p.gold, Stroke::NONE);
    let r = ui.add(b);
    if m.on > 0.0 && !shows_open(ui) {
        theme::glow(ui.painter(), r.rect, m.on);
    }
    r
}

/// A button in the site's primary style when `on` (gold, dark words, 9:1), else a plain one.
fn gold_button(text: &str, on: bool) -> theme::ThemedButton<'static> {
    let words = RichText::new(text.to_string()).strong();
    if on {
        theme::button(theme::Kind::Own, words.color(theme::p().on_gold)).fill(theme::p().gold)
    } else {
        theme::button(theme::Kind::Regular, words)
    }
}

/// A large two-line button (title and a small line under it), gold when `primary`.
/// The plugin files the game would open, by lowercase name, for the master check: the mod
/// folders in `rows` that are on, highest first, then one loose at the top of `mods`
/// (`plugins::layered_plugin_files`, the game's own lookup), then `data`'s.
fn master_sources(mods: Option<&Path>, rows: &[ModRow], data: &HashMap<String, PathBuf>) -> HashMap<String, PathBuf> {
    let mut files: HashMap<String, PathBuf> = match mods {
        Some(mods) => {
            let mut layers: Vec<PathBuf> = rows.iter().filter(|r| r.on && !r.separator).map(|r| plugins::mod_content_root(&mods.join(&r.name))).collect();
            if let Some(root) = mods.parent() {
                layers.push(root.join("overwrite"));
            }
            plugins::layered_plugin_files(&layers, Some(mods)).into_iter().collect()
        }
        None => HashMap::new(),
    };
    for (key, path) in data {
        files.entry(key.clone()).or_insert_with(|| path.clone());
    }
    files
}

/// The plugins directly in the game's `Data` folder (lower-case name to path), links left out.
fn data_plugin_files(data: &Path) -> HashMap<String, PathBuf> {
    let mut out = HashMap::new();
    for entry in std::fs::read_dir(data).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_symlink() || !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if plugins::is_plugin(name) {
            out.insert(name.to_ascii_lowercase(), path);
        }
    }
    out
}

/// Whether the style in use keeps the triangle on its picture for the primary big button.
fn play_mark(ui: &egui::Ui) -> bool {
    crate::skin::worn(ui).is_some_and(|w| w.play_mark)
}

/// How wide the primary big button is, in heights: without the triangle its lines need less.
fn play_ratio(ui: &egui::Ui) -> f32 {
    match crate::button_look::look_for(ui, theme::Kind::Play).and_then(|l| l.normal.slice) {
        Some(_) if play_mark(ui) => 4.4,
        Some(_) => 4.0,
        None => 4.8,
    }
}

// Paints itself rather than building an `egui::Button`, so clippy can't see it: it draws through
// `theme::paint_look` with `theme::Kind::Play` (primary) / `Kind::Regular`, so a theme's button
// pictures reach it too (#7134).
fn big_button(ui: &mut egui::Ui, title: &str, sub: &str, primary: bool, height: f32) -> egui::Response {
    let height = height.clamp(12.0, 180.0);
    let size = Vec2::new(height * if primary { play_ratio(ui) } else { 3.3 }, height);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    let (m, p) = (motion::of(ui, &resp, false), theme::p());
    // Its fill and its line at rest, under the mouse and pressed.
    let (fills, lines) = if primary { ([p.gold, p.gold_hover, p.gold], [p.gold; 3]) } else { ([p.button, p.button_hover, p.button_active], [p.line, p.gold_dim, p.gold]) };
    let [fill, line] = [fills, lines].map(|[rest, lit, down]| rest.lerp_to_gamma(lit, m.lit).lerp_to_gamma(down, m.sunk));
    let frame = rect.expand(m.reach(ui.pixels_per_point()));
    // Over a picture a switched-off one keeps its ground (`theme::backed` undoes egui's dimming).
    let thin = if primary { fill } else { theme::button_fill(ui, fill) };
    let ground = if enabled || thin != fill { thin } else { fill.gamma_multiply(0.5) };
    let fill = if enabled { fill } else { fill.gamma_multiply(0.5) };
    let plain = (theme::p().button, theme::p().text);
    let (kind, own) = if primary { (theme::Kind::Play, (theme::p().gold, theme::p().on_gold)) } else { (theme::Kind::Regular, plain) };
    let (plate, ink) = theme::label_on(ui, kind, false, [own, plain]);
    let pictured = theme::paint_look(ui, kind, frame, &resp, m, plate, ink);
    let p = ui.painter();
    if !pictured {
        p.rect(frame, CornerRadius::same(theme::p().radius(4)), ground, Stroke::new(1.0, line), egui::StrokeKind::Inside);
    }
    let icon = (height * 0.15).clamp(5.0, 13.0);
    let gap = (height * 0.06).clamp(3.0, 8.0);
    let triangle = |left: f32| {
        // It leans towards the words under the mouse, and back when pressed.
        let c = egui::pos2(left + icon + 2.0 * (m.lit - m.sunk).max(0.0), rect.center().y);
        let points = vec![c + Vec2::new(-icon * 0.78, -icon), c + Vec2::new(icon, 0.0), c + Vec2::new(-icon * 0.78, icon)];
        p.add(egui::Shape::convex_polygon(points, ink, Stroke::NONE));
        left + icon * 2.1 + gap
    };
    // In a style's plate: both lines in the middle, on what its frame leaves. Where the style keeps
    // the triangle, they start beside it.
    if let Some(slice) = crate::button_look::look_for(ui, kind).and_then(|l| l.normal.slice) {
        let room = crate::button_look::label_in(&slice, rect);
        let (title_px, sub_px) = ((height * 0.33).clamp(10.0, 30.0), (height * 0.23).clamp(8.0, 18.0));
        // In a low bottom bar the lines come closer together, so that none stands on the frame.
        let squeeze = (room.height() / ((title_px + sub_px) * 1.1)).min(1.0);
        let (title_px, sub_px) = ((title_px * squeeze).max(10.0), (sub_px * squeeze).max(8.0));
        let line = (room.height() / (title_px + sub_px)).min(1.2);
        let (title_h, sub_h) = (title_px * line, sub_px * line);
        let top = room.center().y - (title_h + sub_h) / 2.0;
        let (x, align) = if primary && play_mark(ui) { (triangle(room.left() + gap), egui::Align2::LEFT_CENTER) } else { (rect.center().x, egui::Align2::CENTER_CENTER) };
        let width = if align == egui::Align2::LEFT_CENTER { room.right() - x } else { room.width() };
        for (text, font, y) in [(title, crate::fonts::title(title_px), top + title_h / 2.0), (sub, egui::FontId::proportional(sub_px), top + title_h + sub_h / 2.0)] {
            let (text, font) = fit_button_line(p, text, font, ink, width);
            p.text(egui::pos2(x, y), align, text, font, ink);
        }
        return resp;
    }
    let pad_x = (height * 0.14).clamp(6.0, 18.0);
    let text_x = triangle(rect.left() + pad_x);
    let max_w = (rect.right() - pad_x - text_x).max(8.0);
    let title_px = (height * 0.32).clamp(10.0, 30.0);
    let sub_px = (height * 0.18).clamp(8.0, 18.0);
    let (title_draw, title_font) = fit_button_line(p, title, crate::fonts::title(title_px), ink, max_w);
    let (sub_draw, sub_font) = fit_button_line(p, sub, egui::FontId::proportional(sub_px), ink, max_w);
    p.text(egui::pos2(text_x, rect.top() + height * 0.10), egui::Align2::LEFT_TOP, title_draw, title_font, ink);
    p.text(
        egui::pos2(text_x, rect.bottom() - height * 0.08),
        egui::Align2::LEFT_BOTTOM,
        sub_draw,
        sub_font,
        // The plate over a picture is only as solid as `ink` itself needs: no fading there.
        if pictured { ink } else { crate::readable::sub_line(ink, fill) },
    );
    resp
}

/// Shrink `text` to `max_w`, then cut it only if the smallest size still does not fit.
fn fit_button_line(p: &egui::Painter, text: &str, mut font: egui::FontId, color: egui::Color32, max_w: f32) -> (String, egui::FontId) {
    let min = 8.0;
    while font.size > min && p.layout_no_wrap(text.to_owned(), font.clone(), color).size().x > max_w {
        font.size = (font.size - 0.5).max(min);
    }
    let mut chars: Vec<char> = text.chars().collect();
    let mut shown = text.to_owned();
    while !chars.is_empty() && p.layout_no_wrap(shown.clone(), font.clone(), color).size().x > max_w {
        chars.pop();
        let stem: String = chars.iter().collect();
        shown = format!("{}…", stem.trim_end());
        if chars.is_empty() {
            break;
        }
    }
    (shown, font)
}

/// An on/off switch.
fn toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = Vec2::new(44.0, 22.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let (m, q) = (motion::of(ui, &resp, *on), theme::p());
    let [off, on] = [(q.button_active, q.button_active.lerp_to_gamma(q.gold_dim, 0.4)), (q.gold, q.gold_hover)].map(|(rest, lit)| rest.lerp_to_gamma(lit, m.lit));
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(q.radius(11)), off.lerp_to_gamma(on, t));
    let x = egui::lerp(rect.left() + 11.0..=rect.right() - 11.0, t);
    p.circle_filled(egui::pos2(x, rect.center().y), 8.0 + m.lit - 2.0 * m.sunk, q.text);
    resp
}

/// The part of 0..1 that `text`, typed into a slider of the evenly spread `words`, stands
/// for, as the game's page reads it (`menu::Step::parse`, issue #6632): one of the words
/// (any case), else the word showing the number nearest the one typed, else (no word shows
/// a number) the number as the part; `None`: neither.
fn word_part(words: &[String], text: &str) -> Option<f64> {
    let n = words.len();
    let steps: Vec<menu::Step> = words.iter().enumerate().map(|(i, w)| menu::Step { value: if n > 1 { i as f32 / (n - 1) as f32 } else { 0.0 }, label: w.clone() }).collect();
    menu::Step::parse(&steps, text).map(f64::from)
}

/// Whether the INI's value `v` is one the game's row kind `kind` takes (else the page goes by
/// the value, as for a row with no kind).
fn menu_fits(kind: &menu::Kind, v: &str) -> bool {
    match kind {
        menu::Kind::Switch => matches!(v.trim(), "0" | "1"),
        menu::Kind::Slider { .. } => v.trim().parse::<f32>().is_ok(),
        menu::Kind::List { choices } => choices.iter().any(|c| c.name == v),
    }
}

/// The control for a row of kind `kind` (the game's menu file, src/catalog.rs), drawn as the
/// page draws the other rows; the new value when it changed.
fn menu_control(ui: &mut egui::Ui, key: &str, kind: &menu::Kind, v: &str, control_w: f32) -> Option<String> {
    match kind {
        menu::Kind::Switch => {
            let mut on = v.trim() == "1";
            toggle(ui, &mut on).changed().then(|| if on { "1" } else { "0" }.to_string())
        }
        menu::Kind::Slider { min, step, steps } => {
            // A part of 0..1 whatever the file says (a hand edit, a broken write).
            let min = &if min.is_finite() { min.clamp(0.0, 1.0) } else { 0.0 };
            let mut f: f32 = v.trim().parse().unwrap_or(*min);
            // No egui steps: egui counts them from the range's start, the game from 0
            // (`Slider::fit`), so a value of the game's would move by being drawn. A value the
            // player moves is fitted as the game fits it; one drawn stays as the INI has it.
            let s = egui::Slider::new(&mut f, *min..=1.0).clamping(egui::SliderClamping::Edits);
            let s = if steps.is_empty() {
                s.custom_formatter(|x, _| format!("{:.0}%", x * 100.0)).custom_parser(|s| menu::typed_percent(s).map(f64::from))
            } else {
                let (shown, typed) = (steps.clone(), steps.clone());
                // Typed into it: a step's words (any case), else a number.
                s.custom_formatter(move |x, _| menu::Step::nearest(&shown, x as f32).unwrap_or_default().to_string())
                    .custom_parser(move |t| menu::Step::parse(&typed, t).map(f64::from))
            };
            ui.add_sized([control_w, 20.0], s).changed().then(|| part_text(game_fit(f, *min, *step)))
        }
        menu::Kind::List { choices } => {
            let shown = choices.iter().find(|c| c.name == v).map_or(v.to_string(), |c| c.label.clone());
            let mut picked = None;
            egui::ComboBox::from_id_salt(key).width(control_w - 8.0).selected_text(shown).show_ui(ui, |ui| {
                for c in choices {
                    if ui.add(theme::selectable(theme::Kind::Regular,c.name == v, &c.label)).clicked() && c.name != v {
                        picked = Some(c.name.clone());
                    }
                }
            });
            picked
        }
    }
}

/// `v` brought into `min..=1` and onto a step of `step` from 0, to the thousandth, as the game
/// fits a slider's value (engine/nvf-play/src/settings.rs, `Slider::fit`).
fn game_fit(v: f32, min: f32, step: f32) -> f32 {
    let step = step.max(1e-3);
    let v = (v.clamp(min, 1.0) / step).round() * step;
    ((v * 1000.0).round() / 1000.0).clamp(min, 1.0)
}

/// A slider part (`0.50`) as the INI keeps it: to the thousandth, at least two places.
fn part_text(v: f32) -> String {
    let s = format!("{:.3}", v.clamp(0.0, 1.0));
    if s.ends_with('0') {
        s[..s.len() - 1].to_string()
    } else {
        s
    }
}

/// Resolve a completed Frame Rate Limit text edit (Enter, blur, or Escape) without
/// mutating committed settings while the player is still typing. Returns the text to show
/// in the box and an optional new committed value.
fn finish_frame_cap_edit(draft: &str, canonical: &str, raw_value: &str, cancelled: bool) -> (String, Option<String>) {
    if cancelled {
        return (canonical.to_string(), None);
    }
    match menu::parse_frame_cap(draft) {
        Some(cap) => {
            let formatted = menu::format_frame_cap(cap);
            let picked = (formatted != canonical || raw_value.trim() != formatted).then_some(formatted.clone());
            (formatted, picked)
        }
        None => (canonical.to_string(), None),
    }
}

/// Frame rate limit: direct numeric input (15-1000, or 0 / Off) beside the preset dropdown
/// (`Off`, `30`, `60`, `90`, `120`, `144`), accepting custom caps and legacy float INI parts.
/// Draft text stays separate from committed settings until Enter or a valid blur.
fn frame_cap_control(ui: &mut egui::Ui, v: &str, control_w: f32) -> Option<String> {
    let canonical = menu::parse_stored_frame_cap(v).map(menu::format_frame_cap).unwrap_or_else(|| v.trim().to_string());
    let id = egui::Id::unique("frame-cap-draft");
    let (mut last_canonical, mut draft) = ui
        .data(|d| d.get_temp::<(String, String)>(id))
        .filter(|(last, _)| last == &canonical)
        .unwrap_or_else(|| (canonical.clone(), canonical.clone()));
    let mut picked: Option<String> = None;
    let input_w = 110.0;
    let combo_w = (control_w - input_w - 16.0).max(80.0);
    let presets: Vec<String> = menu::FRAME_CAP_PRESETS.iter().map(|&c| menu::format_frame_cap(c)).collect();
    let preset_label = if presets.contains(&canonical) { canonical.as_str() } else { "Custom" };
    ui.allocate_ui_with_layout(Vec2::new(control_w, 0.0), Layout::left_to_right(Align::Center), |ui| {
        let edit = ui
            .add(theme::text_line(&mut draft).desired_width(input_w).hint_text("Off / 15-1000").char_limit(8))
            .on_hover_text("Type any FPS limit (15-1000, or 0 / Off for unlimited) and press Enter.");
        if edit.lost_focus() {
            let cancelled = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let (next_draft, next_picked) = finish_frame_cap_edit(&draft, &canonical, v, cancelled);
            draft = next_draft;
            last_canonical = draft.clone();
            picked = next_picked;
        }
        egui::ComboBox::from_id_salt("frame-cap-preset").width(combo_w).selected_text(preset_label).show_ui(ui, |ui| {
            for name in &presets {
                if ui.add(theme::selectable(theme::Kind::Regular, canonical == *name, name.as_str())).clicked()
                    && (canonical != *name || v.trim() != *name)
                {
                    draft = name.clone();
                    last_canonical = name.clone();
                    picked = Some(name.clone());
                }
            }
        });
    });
    ui.data_mut(|d| d.insert_temp(id, (last_canonical, draft)));
    picked
}

// ---- The pages ----

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    if skin_paint::metrics(ui).is_some() {
        return skin_card(ui, add);
    }
    Frame::new()
        .fill(theme::box_fill(ui, theme::p().card))
        .corner_radius(theme::p().radius(6))
        .stroke(Stroke::new(1.0, theme::p().line))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, add)
        .inner
}

impl App {
    fn home_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let title = skin_paint::heading(ui, "News");
            let rest = ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let on = self.launcher_flag("News", true);
                if on && !matches!(self.news_state, NewsState::Loading) && ui.add(theme::button(theme::Kind::Regular, "Refresh").small()).clicked() {
                    self.fetch_news(ui.ctx());
                }
                let mut fetch = on;
                if ui.checkbox(&mut fetch, RichText::new("Fetch news").small()).on_hover_text("Ask nv-forever.com (and GitHub) for the news when the launcher opens").changed() {
                    self.set_launcher_key("News", if fetch { "1" } else { "0" });
                    if fetch {
                        self.fetch_news(ui.ctx());
                    } else {
                        self.news_state = NewsState::Off;
                    }
                }
                let note = match &self.news_state {
                    NewsState::Off => "news fetching is off".to_string(),
                    NewsState::Loading => "fetching…".to_string(),
                    NewsState::Shown(Source::Site) => format!("{} posts from nv-forever.com", self.news.len()),
                    NewsState::Shown(Source::Releases) => format!("{} releases from GitHub", self.news.len()),
                    NewsState::Shown(Source::Cache) => "saved posts".to_string(),
                    NewsState::Failed(_) => "offline: showing saved posts".to_string(),
                };
                let l = ui.label(RichText::new(note).small().color(theme::p().weak));
                if let NewsState::Failed(e) = &self.news_state {
                    l.on_hover_text(e);
                }
            });
            skin_paint::ornament(ui, title.rect, rest.response.rect.left() - ui.spacing().item_spacing.x);
        });
        ui.add_space(4.0);
        skin_paint::scroll_beside(ui);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if self.news.is_empty() {
                card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("No news yet").size(20.0).color(theme::p().accent_text));
                    ui.label("Posts from nv-forever.com and the release notes show here once the launcher has fetched them.");
                });
            }
            for i in 0..self.news.len() {
                let (post, img) = &self.news[i];
                let (post, img) = (post.clone(), img.clone());
                card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if let Some(bytes) = img {
                        let w = ui.available_width();
                        ui.add(egui::Image::from_bytes(format!("bytes://news/{i}/{}", post.title), Bytes::Shared(bytes)).max_width(w).max_height(300.0).corner_radius(4));
                    }
                    let by = [post.shown_date(), post.author.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                    post_head::post_head(ui, &post.title, &by);
                    let open = self.expanded.contains(&i);
                    let (text, cut) = preview(&post.body, open);
                    // Room between lines and paragraphs: a bigger body size (the font's own
                    // line height grows with it) and more space between blocks.
                    ui.scope(|ui| {
                        let s = ui.style_mut();
                        s.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(16.0));
                        s.text_styles.insert(egui::TextStyle::Monospace, egui::FontId::monospace(14.0));
                        s.spacing.item_spacing.y = 8.0;
                        CommonMarkViewer::new().show(ui, &mut self.md, text);
                    });
                    ui.horizontal(|ui| {
                        if cut && ui.add(theme::button(theme::Kind::Regular, if open { "Show less" } else { "Read more" })).clicked() {
                            if open {
                                self.expanded.remove(&i);
                            } else {
                                self.expanded.insert(i);
                            }
                        }
                        if let Some(url) = &post.url {
                            if ui.link("Open in the browser").clicked() {
                                launch::open_url(url);
                            }
                        }
                    });
                });
                ui.add_space(4.0);
            }
        });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let title = skin_paint::heading(ui, "Settings");
            let rest = ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let dirty = !self.edits.is_empty();
                if ui.add_enabled(dirty, gold_button("Save", dirty)).clicked() {
                    let r = self.save_settings();
                    self.after_write(r, Some("Settings saved: the game uses them at its next start."));
                }
                if ui.add_enabled(dirty, theme::button(theme::Kind::Regular, "Undo changes")).clicked() {
                    self.edits.clear();
                }
                if dirty {
                    ui.label(RichText::new(format!("{} changed", self.edits.len())).small().color(theme::p().accent_text));
                }
            });
            skin_paint::ornament(ui, title.rect, rest.response.rect.left() - ui.spacing().item_spacing.x);
        });
        ui.label(
            RichText::new("The game's own settings page, kept in NVForever.ini. A row marked \"default\" has not been set: the game uses its own default for it.")
                .small()
                .color(theme::p().weak),
        );
        ui.horizontal_wrapped(|ui| {
            for (i, t) in self.tab_labels.clone().iter().enumerate() {
                let r = settings_tab(ui, t, self.tab == i);
                if r.clicked() {
                    self.tab = i;
                }
            }
        });
        ui.separator();
        let tab = self.tabs.get(self.tab).cloned();
        skin_paint::scroll_beside(ui);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some(tab) = tab {
                if tab == "Graphics" {
                    self.dlss_card(ui);
                    #[cfg(windows)]
                    self.ffx_card(ui);
                }
                // A row with no words of the game's (one missing from the generated table) only
                // while the INI holds it.
                let rows: Vec<Row> = self.rows.iter().filter(|r| r.tab == tab && (!r.unlisted || self.stored.contains_key(&r.key))).cloned().collect();
                let mut heading: Option<Option<String>> = None;
                // The enabled mods' overlaps, found once for the page, not once per row.
                let overlaps = self.mod_overlaps();
                for r in rows {
                    // The game's rules: hidden while the row it goes with is not on its
                    // choice, greyed (with the game's reason) while a row it needs is off.
                    // No tab the launcher shows has only hidden rows (only the game's own
                    // Controls tab can), so a tab is never left empty by them.
                    if r.shown_with.as_ref().is_some_and(|rule| !self.holds(rule)) {
                        continue;
                    }
                    // The GPU row only with two or more cards to choose between (#6636), as the
                    // game hides it (a test of the PC, not of the INI's values).
                    if r.key == nvf_settings_layout::gpu::KEY && !nvf_settings_layout::gpu::shown(&self.gpus) {
                        continue;
                    }
                    let greyed = r.needs.iter().find(|rule| !self.holds(rule)).map(|rule| rule.why.clone());
                    if let Some(colour) = crate::display::colour_of_part(&r.key) {
                        if !self.current(colour).is_some_and(|c| c.eq_ignore_ascii_case(crate::display::CUSTOM)) {
                            continue;
                        }
                    }
                    if heading.as_ref() != Some(&r.heading) {
                        if let Some(h) = &r.heading {
                            ui.add_space(if skin_paint::metrics(ui).is_some() { 8.0 } else { 4.0 });
                            skin_paint::section(ui, &h.to_uppercase());
                        }
                        heading = Some(r.heading.clone());
                    }
                    // The rows a known-crash rule of the game's may refuse (#8367, #8607): a line
                    // under the note, the row not greyed.
                    // A row an enabled mod overlaps (#8682): its line under the note too.
                    let hints: Vec<String> = self.known_crash_hint(&r.key).into_iter().chain(Self::mod_overlap_hints(&overlaps, &r.key)).collect();
                    let note = [r.note.clone()].into_iter().chain(hints).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
                    self.setting_row(ui, &r, &note, greyed.as_deref());
                }
            }
        });
    }

    fn backup_max_picker(&mut self, ui: &mut egui::Ui) {
        let files = self.home.as_ref().map(plugin_backups).unwrap_or_default();
        egui::ComboBox::from_id_salt("plugin-backup-max").width(36.0).selected_text(self.backup_max.to_string()).show_ui(ui, |ui| {
            for n in BACKUP_MAX {
                if ui.add(theme::selectable(theme::Kind::Regular,self.backup_max == *n, n.to_string())).clicked() && self.backup_max != *n {
                    let extra = files.len().saturating_sub(*n as usize);
                    if *n < self.backup_max && extra > 0 {
                        self.backup_cut = Some(*n);
                    } else {
                        self.set_backup_max(*n);
                    }
                }
            }
        });
    }


    /// The NVForever.ini card's `[Launcher] Exe` box.
    fn exe_row(&mut self, ui: &mut egui::Ui) {
        control_row(ui, |ui| {
            ui.label(RichText::new("Game program").small()).on_hover_text("[Launcher] Exe. Empty uses the program beside the launcher.");
            ui.add(theme::text_line(&mut self.ini.exe).hint_text("beside the launcher").desired_width((ui.available_width() - 160.0).max(120.0)));
            if ui.add(theme::button(theme::Kind::Regular, "Choose…")).clicked() {
                if cfg!(windows) {
                    if let Some(f) = pick_file("nvforever") {
                        self.ini.exe = f.display().to_string();
                    }
                } else {
                    self.ask_path(PathBox::new("Game program", PathKind::File, PathFor::IniExe).with_text(&self.ini.exe));
                }
            }
        });
        if self.exe_in_game_folder {
            ui.label(RichText::new("This program is inside the game folder: it is the original game's, which Steam refuses to start this way. The program beside the launcher starts instead; empty the box and Save.").small().color(theme::p().bad));
        }
        if self.exe_outside_appimage {
            ui.label(RichText::new("This program is not the AppImage's own game: another NVForever build starts. To play this AppImage's version, empty the box and Save.").small().color(theme::p().bad));
        }
    }

    /// The Game folder page's NVForever.ini card: the new game's start (#4313), the `[Launcher]`
    /// keys this launcher reads, the game-written input device, the file's place, and the
    /// card's Save.
    fn ini_card(&mut self, ui: &mut egui::Ui) {
        if self.home.is_none() {
            ui.label("No home folder was found, so NVForever.ini cannot be written.");
            return;
        }
        let ttw = self.ttw_active();
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            self.start_row(ui, ttw);
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.ini.news, "Fetch news").on_hover_text("[Launcher] News. Ask nv-forever.com (and GitHub) for the news when the launcher opens.");
                ui.checkbox(&mut self.ini.close, "Close the launcher when the game starts").on_hover_text("[Launcher] CloseOnPlay.");
            });
            self.exe_row(ui);
            let device = ini_get(&self.ini_text, "Controls", "Input Device").filter(|s| !s.is_empty()).unwrap_or_else(|| "not set".into());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("Input device: {device}")).small().color(theme::p().weak)).on_hover_text("[Controls] Input Device. The game writes this. It is not changed here.");
                if let Some(path) = self.ini_path() {
                    ui.label(RichText::new(path.display().to_string()).small().color(theme::p().weak)).on_hover_text("The file these values are saved in. Its folder is NVFOREVER_HOME when that is set, else Documents\\My Games\\NVForever on Windows, ~/Library/Application Support/NVForever on macOS, and ~/.local/share/nvforever (or $XDG_DATA_HOME/nvforever) on Linux.");
                }
            });
            let dirty = self.ini_form_dirty();
            ui.horizontal(|ui| {
                if ui.add_enabled(dirty, gold_button("Save", dirty)).on_hover_text("Writes the values you changed into NVForever.ini.").clicked() {
                    let ctx = ui.ctx().clone();
                    self.save_ini_form(&ctx);
                }
                ui.label(RichText::new("Other lines in the file are left as they are.").small().color(theme::p().weak));
            });
        });
    }

    /// The card's first row, the new game's start (src/start.rs, #2945, moved here from the
    /// Mods page by #4313): the TTW on/off switch (on is TTW's start, off the base game's,
    /// quest `00102037` and `FNVIntro.bik`), a "custom" tag for another mod's start, and
    /// Custom…; #3229's warning under it while it applies. The card's Save writes it.
    fn start_row(&mut self, ui: &mut egui::Ui, ttw: Option<bool>) {
        use crate::start;
        ui.horizontal_wrapped(|ui| {
            if skin_paint::metrics(ui).is_some() {
                // As high as a style's small button, or the words stand above its middle.
                ui.set_row_height(crate::button_look::CUT_HEIGHT_SMALL);
            }
            ui.label(RichText::new("New game start").strong()).on_hover_text("For mods that start somewhere else (their install guide gives the values). TTW off is the New Vegas opening and its film. Saved to NVForever.ini's [General].");
            let mut ttw_on = self.ini.start.is_ttw();
            let label = if ttw_on { "TTW on" } else { "TTW off" };
            if ui.checkbox(&mut ttw_on, label).on_hover_text("On: quest 001FFFF8 and no intro film. Off: the base game, quest 00102037 and FNVIntro.bik. Save to keep it.").changed() {
                self.ini.start = if ttw_on { start::Fields::ttw() } else { start::Fields::original() };
            }
            if self.ini.start.is_custom() {
                ui.label(RichText::new("custom").small().color(theme::p().accent_text)).on_hover_text("Another mod's start quest or intro film, set with Custom…");
            }
            if ui.add(theme::button(theme::Kind::Regular, "Custom…").small()).on_hover_text("Another mod's start quest or intro film (.bik)").clicked() {
                self.start_custom = Some(self.ini.start.clone());
            }
        });
        if let Some(why) = start::ttw_missing(&self.ini.start, ttw) {
            ui.label(RichText::new(why).small().color(theme::p().bad));
        }
        self.start_custom_window(ui.ctx());
    }

    /// Whether TTW's master is on in the load order (`None`: not in it). The Mods page's list
    /// when it has been read; else `plugins.txt` as it is on disk, read without the Mods page's
    /// sync, so opening the Game folder page writes nothing (#4313).
    fn ttw_active(&mut self) -> Option<bool> {
        if self.mods.is_none() {
            if let Some(home) = &self.home {
                // Read once: no file is an empty list (TTW not in it), not a read every frame.
                let text = std::fs::read_to_string(home.plugins_file()).unwrap_or_default();
                self.mods = Some(plugins::PluginList::parse(&text));
            }
        }
        let list = self.mods.as_ref()?;
        list.entries.iter().find(|e| e.name.eq_ignore_ascii_case(crate::start::TTW_PLUGIN)).map(|e| e.active)
    }

    /// Whether a benchmark press also runs the TTW scenes: `TaleOfTwoWastelands.esm` and
    /// `Fallout3.esm` both on in the load order, the masters the engine's TTW scenes need
    /// (engine `benchmark::ttw_loaded`); read as [`App::ttw_active`] reads the list.
    fn ttw_benchmark(&mut self) -> bool {
        if self.ttw_active() != Some(true) {
            return false;
        }
        self.mods.as_ref().is_some_and(|list| list.entries.iter().any(|e| e.active && e.name.eq_ignore_ascii_case(crate::bench::FO3_MASTER)))
    }

    fn ini_form_dirty(&self) -> bool {
        self.ini.trimmed() != IniForm::read(&self.ini_text)
    }

    /// The card's Save: the changed keys over the file as it is on disk ([`IniForm::apply`]).
    fn save_ini_form(&mut self, ctx: &egui::Context) {
        let was = IniForm::read(&self.ini_text);
        let form = self.ini.trimmed();
        if let Err(e) = form.check(&was, |f| PathBuf::from(f).is_file(), self.appimage_mount.as_deref()) {
            self.message = Some((e, true));
            return;
        }
        let r = self.write_ini(|t| form.apply(&was, &t));
        let ok = r.is_ok();
        // Changes not saved yet stay: the Settings page's, and the game folder box above on this
        // page, which the reload after a write would otherwise drop unseen.
        let pending = self.edits.clone();
        let folder = self.game_edit.clone();
        self.after_write(r, Some("NVForever.ini saved."));
        if ok {
            self.edits = pending;
            self.game_edit = folder;
        }
        // As the News card's box does: on fetches the news now, off stops showing it.
        if ok && form.news != was.news {
            if form.news {
                self.fetch_news(ctx);
            } else {
                self.news_state = NewsState::Off;
            }
        }
    }

    /// Row `r` with its control on its value now: the one chosen here, else the INI's, else the
    /// game's default for it, marked so (#9903). A row with none of them says why.
    fn setting_row(&mut self, ui: &mut egui::Ui, r: &Row, note: &str, greyed: Option<&str>) {
        let (key, label, kind) = (r.key.as_str(), r.label.as_str(), r.kind.as_ref());
        let own = self.current(key);
        // The two lists this PC gives, with nothing kept: the game's own choice until one is made.
        let listed = matches!(key, "monitor" | "language") && self.display_choices(key).is_some();
        let value = own.or_else(|| r.start_value().map(str::to_string)).or_else(|| listed.then(String::new));
        let at_default = self.current(key).is_none() && value.is_some() && key != "reports-delete";
        let margin = if skin_paint::metrics(ui).is_some() {
            Margin::symmetric(12, 8)
        } else {
            Margin::symmetric(10, 6)
        };
        Frame::new()
            .fill(theme::box_fill(ui, theme::p().card))
            .corner_radius(theme::p().radius(4))
            .inner_margin(margin)
            .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // Greyed as the game greys it: shown, its value kept, not changed here.
                if greyed.is_some() {
                    ui.disable();
                }
                let control_w = 260.0;
                // Resolution's two lists carry their names to the left: room for them.
                let column_w = match key {
                    "resolution" => control_w + 90.0,
                    // Only the words "game default" stand there: the note takes the rest.
                    _ if value.is_none() && key != "reports-delete" => 100.0,
                    _ => control_w,
                };
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.set_width((ui.available_width() - column_w - 16.0).max(200.0));
                    let changed = self.edits.contains_key(key);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(if changed { format!("{label}  •") } else { label.to_string() }).strong().color(if changed { theme::p().gold } else { theme::p().text }));
                        if at_default {
                            ui.label(RichText::new("default").small().color(theme::p().weak)).on_hover_text("Not set in NVForever.ini: the game uses its own default. Change it here to set it.");
                        }
                    });
                    if !note.is_empty() {
                        ui.label(RichText::new(note).small().color(theme::p().weak));
                    }
                    if let Some(why) = greyed {
                        ui.label(RichText::new(format!("Greyed out: {why}")).small().color(theme::p().weak));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if key == "reports-delete" {
                        self.reports_control(ui);
                        return;
                    }
                    let Some(v) = value else {
                        let why = nvf_settings_layout::defaults::why_left_out(key).unwrap_or("The game sets this at its start.");
                        ui.label(RichText::new("set by the game").small().color(theme::p().weak)).on_hover_text(why);
                        return;
                    };
                    if crate::display::read_only(key) {
                        ui.label(RichText::new("set in the game").small().color(theme::p().weak))
                            .on_hover_text("The game works this out from the rows below; choosing one there sets them all (a preset from the game folder's files).");
                        ui.label(RichText::new(&v).strong());
                        return;
                    }
                    let new = if key == "resolution" {
                        self.resolution_control(ui, &v, control_w)
                    } else if key == nvf_settings_layout::gpu::KEY {
                        // This PC's cards, not the game's menu file's (those of its last start).
                        self.gpu_control(ui, &v, control_w)
                    } else if key == "frame-cap" {
                        frame_cap_control(ui, &v, control_w)
                    } else if let Some(kind) = kind.filter(|k| menu_fits(k, &v)) {
                        // The game's own row (its menu file) whenever the INI's value is one it
                        // takes: before the launcher's lists below, which are copies that can
                        // drift (Frame Rate Limit became a list of names in the overhaul).
                        menu_control(ui, key, kind, &v, control_w)
                    } else if let Some(choices) = if key == "hdr-output" { Some(crate::display::hdr_choices(&v)) } else { self.display_choices(key) } {
                        let at = crate::display::chosen(key, &choices, &v);
                        // Monitor with nothing kept: the display the game takes then (#3334).
                        let at = at.or_else(|| {
                            let m = (key == "monitor" && v.trim().is_empty()).then(|| crate::display::chosen_monitor(&self.monitors, None)).flatten()?;
                            choices.iter().position(|c| c.stored == m.name)
                        });
                        let shown = at.map_or_else(|| if v.is_empty() { "The game's choice".to_string() } else { v.clone() }, |i| choices[i].label.clone());
                        let mut picked = None;
                        egui::ComboBox::from_id_salt(key).width(control_w - 8.0).selected_text(shown).show_ui(ui, |ui| {
                            for (i, c) in choices.iter().enumerate() {
                                if ui.add(theme::selectable(theme::Kind::Regular,at == Some(i), &c.label)).clicked() {
                                    picked = Some(c.stored.clone());
                                }
                            }
                        });
                        picked.filter(|p| at.is_none_or(|i| &choices[i].stored != p))
                    } else if let Some(&list) = self.lists.get(key) {
                        // A list row before its value's kind: an older 1/0 it took over from
                        // shows as the choice it stands for (catalog::list_value).
                        let v = catalog::list_value(key, &v);
                        let mut t = v.clone();
                        egui::ComboBox::from_id_salt(key).width(control_w - 8.0).selected_text(t.clone()).show_ui(ui, |ui| {
                            for c in list.iter() {
                                theme::selectable_value(ui, &mut t, c.to_string(), *c);
                            }
                        });
                        (t != v).then_some(t)
                    } else {
                        match Kind::of_value(&v) {
                        Kind::Switch => {
                            let mut on = v.trim() == "1";
                            toggle(ui, &mut on).changed().then(|| if on { "1" } else { "0" }.to_string())
                        }
                        Kind::Slider => {
                            let mut f: f32 = v.trim().parse().unwrap_or(0.0);
                            let words: Option<Vec<String>> = self.words.get(key).map(|w| w.iter().map(|s| s.to_string()).collect()).or_else(|| crate::display::steps(key));
                            let s = match words {
                                Some(words) => {
                                    let n = words.len();
                                    let typed = words.clone();
                                    egui::Slider::new(&mut f, 0.0..=1.0)
                                        .step_by(1.0 / (n - 1) as f64)
                                        .custom_formatter(move |x, _| words[((x * (n - 1) as f64).round() as usize).min(n - 1)].clone())
                                        .custom_parser(move |t| word_part(&typed, t))
                                }
                                None => egui::Slider::new(&mut f, 0.0..=1.0).custom_formatter(|x, _| format!("{:.0}%", x * 100.0)).custom_parser(|s| menu::typed_percent(s).map(f64::from)),
                            };
                            ui.add_sized([control_w, 20.0], s).changed().then(|| part_text(f))
                        }
                        Kind::Text => {
                            let mut t = v.clone();
                            let edit = ui.add_sized([control_w, 22.0], theme::text_line(&mut t));
                            edit.changed().then_some(t)
                        }
                        }
                    };
                    if let Some(n) = new {
                        // A named colour writes its three parts too: the game reads the parts
                        // after the name, and a part read makes the colour Custom. A part moved
                        // makes it Custom here as in the game.
                        if let (Some(parts), Some(rgb)) = (crate::display::colour_parts(key), crate::display::preset_rgb(&n)) {
                            for (k, c) in parts.into_iter().zip(rgb) {
                                self.set_edit(k, part_text(f32::from(c) / 255.0));
                            }
                        }
                        if let Some(colour) = crate::display::colour_of_part(key) {
                            self.set_edit(colour, crate::display::CUSTOM.to_string());
                        }
                        self.set_edit(key, n);
                    }
                });
            });
        });
        ui.add_space(2.0);
    }

    /// Change `key` to `value` on the page (no change when it is the INI's value, or the game's
    /// default for a row the INI does not hold).
    fn set_edit(&mut self, key: &str, value: String) {
        let default = self.rows.iter().find(|r| r.key == key).and_then(Row::start_value);
        catalog::take_edit(&mut self.edits, &self.stored, default, key, value);
    }

    /// "Reports already sent": what this PC sent, and "Delete them now" (asks first).
    fn reports_control(&mut self, ui: &mut egui::Ui) {
        let sent = self.home.as_ref().is_some_and(crate::reports::any_sent);
        if self.reports_rx.is_some() {
            ui.add(egui::Spinner::new());
            ui.label(RichText::new("Deleting…").small().color(theme::p().weak));
        } else if sent {
            if ui.add(theme::button(theme::Kind::Regular, "Delete them now")).clicked() {
                self.reports_confirm = true;
            }
            ui.label(RichText::new("Kept on the server").small().color(theme::p().weak));
        } else {
            ui.label(RichText::new("None sent from this PC").small().color(theme::p().weak));
        }
    }

    /// The question before deleting, and the request in the background.
    fn reports_window(&mut self, ctx: &egui::Context, running: bool) {
        if let Some(r) = self.reports_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.reports_rx = None;
            self.message = Some(match r {
                Ok(d) => {
                    let mut m = format!("The server was asked to delete the reports of {} install ID(s) from this PC (it removes them within 7 days). Later reports get a new ID.", d.ids);
                    // A report not sent yet that could not be removed would still be sent (#4591).
                    if d.left > 0 {
                        let dir = self.home.as_ref().map(|h| h.reports().join("pending").display().to_string()).unwrap_or_default();
                        m.push_str(&format!(" {} report(s) not sent yet could not be deleted. Delete them by hand from {dir}.", d.left));
                    }
                    (m, d.left > 0)
                }
                Err(e) => (format!("Could not delete the reports: {e}"), true),
            });
            self.reload_ini();
        }
        if !self.reports_confirm {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("reports-delete")).frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20))).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(RichText::new("Delete your reports?").size(20.0).strong().color(theme::p().accent_text));
            ui.add_space(8.0);
            ui.label("NVForever's report server is asked to delete every report this PC sent; it removes them within 7 days. Reports not sent yet are deleted here. Later reports get a new ID, not linked to these.");
            ui.add_space(4.0);
            ui.label(RichText::new("This cannot be undone.").color(theme::p().bad));
            if running {
                let first = if self.bench.is_some() { "Wait for the benchmark to finish first" } else { "Close the game first" };
                ui.label(RichText::new(format!("{first}: it holds this PC's report ID while it runs.")).small().color(theme::p().weak));
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let delete = theme::button(theme::Kind::Own, RichText::new("Delete them").strong().color(theme::p().on_bad)).fill(theme::p().bad);
                if ui.add_enabled(!running, delete).clicked() {
                    if let Some(home) = self.home.clone() {
                        let (tx, rx) = channel();
                        let c = ctx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::reports::delete_all(&home));
                            c.request_repaint();
                        });
                        self.reports_rx = Some(rx);
                    }
                    self.reports_confirm = false;
                }
                if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                    self.reports_confirm = false;
                }
            });
        });
        if modal.should_close() {
            self.reports_confirm = false;
        }
    }

    /// The DLSS card (src/dlss.rs): what DLSS needs, what this PC has, and the download.
    fn dlss_card(&mut self, ui: &mut egui::Ui) {
        use nvf_dlss_files::download;
        let running = download::current().map(|h| h.progress()).filter(|p| !p.phase.finished());
        let last = download::current().map(|h| h.progress()).filter(|p| p.phase.finished());
        if matches!(last.as_ref().map(|p| &p.phase), Some(download::Phase::Done(_))) && !self.dlss.complete() {
            self.dlss = crate::dlss::Status::read(self.exe.as_deref());
        }
        let s = self.dlss.clone();
        let need = |ui: &mut egui::Ui, ok: bool, words: String| {
            ui.horizontal(|ui| {
                // A dot, green or red (the system font has no check marks).
                let (dot, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                ui.painter().circle_filled(dot.center(), 4.5, if ok { theme::p().good } else { theme::p().bad });
                ui.label(RichText::new(words).small());
            });
        };
        ui.add_space(8.0);
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("NVIDIA DLSS").strong().size(17.0));
            ui.label(RichText::new("An optional upscaler beside FSR 3.1 (and DLSS frame generation on RTX 40 or newer). NVForever ships no NVIDIA file: the four upscaling and four frame generation files come from NVIDIA's own Streamline release, under NVIDIA's licence.").small().color(theme::p().weak));
            ui.add_space(6.0);
            let os_words = if s.windows { "Windows".to_string() } else { "Windows. The DLSS files are the Windows build, so this stays off here.".to_string() };
            need(ui, s.windows, os_words);
            let gpu = if s.gpus.is_empty() {
                if s.windows { "no graphics card named by Windows".to_string() } else { "no card named in the NVIDIA driver".to_string() }
            } else {
                s.gpus.join(", ")
            };
            need(ui, s.rtx(), format!("An NVIDIA RTX graphics card with a current driver ({gpu})"));
            need(ui, s.upscaling == nvf_dlss_files::FILES.len(), format!("Upscaling files: {} of {}", s.upscaling, nvf_dlss_files::FILES.len()));
            need(ui, s.frame_generation == nvf_dlss_files::FG_FILES.len(), format!("Frame generation files: {} of {}", s.frame_generation, nvf_dlss_files::FG_FILES.len()));
            match &s.folder {
                Ok(f) => ui.label(RichText::new(format!("In {}", f.display())).small().color(theme::p().weak)),
                Err(e) => ui.label(RichText::new(e.clone()).small().color(theme::p().bad)),
            };
            ui.add_space(6.0);
            if let Some(p) = &running {
                let (words, part) = crate::dlss::progress_words(p);
                let bar = match part {
                    Some(f) => egui::ProgressBar::new(f).text(words),
                    None => egui::ProgressBar::new(0.0).animate(true).text(words),
                };
                ui.add(bar);
                if ui.add(theme::button(theme::Kind::Regular, "Cancel download")).clicked() {
                    if let Some(h) = download::current() {
                        h.cancel();
                    }
                }
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                return;
            }
            if let Some(p) = &last {
                let (words, _) = crate::dlss::progress_words(p);
                let ok = matches!(p.phase, download::Phase::Done(_));
                ui.label(RichText::new(words).small().color(if ok { theme::p().good } else if matches!(p.phase, download::Phase::Cancelled) { theme::p().weak } else { theme::p().bad }));
                if ok {
                    ui.label(RichText::new("Choose DLSS as the Upscaler below (or in the game's settings).").small().color(theme::p().weak));
                }
            }
            ui.horizontal_wrapped(|ui| {
                if s.windows && s.folder.is_ok() && !s.complete() && ui.add(gold_button("Download DLSS…", true)).on_hover_text("Shows NVIDIA's licence first; nothing is downloaded before you accept it.").clicked() {
                    self.dlss_licence = true;
                }
                if let Ok(f) = &s.folder {
                    if ui.add(theme::button(theme::Kind::Regular, "Open dlss folder")).on_hover_text("To copy the files in by hand (docs/dlss.md).").clicked() {
                        match nvf_dlss_files::create_dlss_folder(f) {
                            Ok(()) => launch::open_folder(f),
                            Err(e) => self.message = Some((format!("{}: {e}", f.display()), true)),
                        }
                    }
                }
                if ui.add(theme::button(theme::Kind::Regular, "NVIDIA's release page")).clicked() {
                    launch::open_url(download::RELEASE_PAGE);
                }
                if ui.add(theme::button(theme::Kind::Regular, "Check again")).clicked() {
                    self.dlss = crate::dlss::Status::read(self.exe.as_deref());
                }
            });
        });
        ui.add_space(4.0);
    }

    /// NVIDIA's licence before the download: I accept takes a mouse click only (as the game's
    /// dialog: no key pressed by habit accepts a licence), Cancel closes with nothing done.
    fn dlss_licence_window(&mut self, ctx: &egui::Context) {
        if !self.dlss_licence {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("dlss-licence")).frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20))).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.label(RichText::new("NVIDIA's licence").size(20.0).strong().color(theme::p().accent_text));
            ui.add_space(6.0);
            ui.label("Download DLSS fetches eight files from NVIDIA's Streamline 2.14.16 release on GitHub: the six sl.* files (MIT licence) and nvngx_dlss.dll and nvngx_dlssg.dll, under the licence below. Each file is checked against its pinned SHA-256 and NVIDIA's signatures, and nothing is written unless all pass; a file already in the dlss folder is kept.");
            ui.add_space(6.0);
            Frame::new().fill(theme::p().bg).corner_radius(theme::p().radius(4)).inner_margin(Margin::same(10)).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, false]).show(ui, |ui| {
                    ui.label(RichText::new(nvf_dlss_files::LICENCE).small().monospace());
                });
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let accept = ui.add(gold_button("I accept", true)).on_hover_text("A mouse click only.");
                if accept.clicked_by(egui::PointerButton::Primary) {
                    nvf_dlss_files::download::start_into(nvf_dlss_files::download::LicenceAccepted::by_player(), None, crate::dlss::folder_for(self.exe.as_deref()));
                    self.dlss_licence = false;
                }
                if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                    self.dlss_licence = false;
                }
                if ui.add(theme::button(theme::Kind::Regular, "Open on GitHub")).clicked() {
                    launch::open_url(nvf_dlss_files::download::RELEASE_PAGE);
                }
            });
        });
        if modal.should_close() {
            self.dlss_licence = false;
        }
    }

    #[cfg(windows)]
    fn ffx_card(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("AMD FSR SDK").strong().size(17.0));
            ui.label(RichText::new("Optional FSR 4 upscaling on supported hardware with Vulkan. Use FSR 3.1 as the Upscaler and Game folder as the FSR library.").small().color(theme::p().weak));
            if self.ffx_rx.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Downloading and verifying the AMD files…");
                });
            } else {
                let available = self.default_network && self.exe.is_some();
                let hint = if !self.default_network {
                    "Disabled by --no-default-network."
                } else if self.exe.is_none() {
                    "Choose the NVForever executable in the Game tab first."
                } else {
                    "Review AMD's licence and confirm the download."
                };
                if ui.add_enabled(available, gold_button("Download AMD FSR SDK…", available)).on_disabled_hover_text(hint).on_hover_text(hint).clicked() {
                    self.ffx_licence = true;
                }
            }
        });
        ui.add_space(4.0);
    }

    #[cfg(windows)]
    fn ffx_licence_window(&mut self, ctx: &egui::Context) {
        use nvf_dlss_files::ffx;
        if !self.ffx_licence || !self.default_network || self.ffx_rx.is_some() {
            return;
        }
        let modal = egui::Modal::new(egui::Id::unique("ffx-licence")).frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20))).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.label(RichText::new("AMD FSR SDK 2.4.0").size(20.0).strong().color(theme::p().accent_text));
            ui.add_space(6.0);
            ui.label("Download two Vulkan upscaling DLLs (about 35 MiB) from AMD's official GitHub repository. NVForever checks their SHA-256 hashes and AMD signatures before installing them in the ffx folder beside the selected NVForever executable.");
            ui.add_space(6.0);
            Frame::new().fill(theme::p().bg).corner_radius(theme::p().radius(4)).inner_margin(Margin::same(10)).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, false]).show(ui, |ui| {
                    ui.label(RichText::new(ffx::LICENCE).small().monospace());
                });
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.add(gold_button("Accept and download", true)).clicked_by(egui::PointerButton::Primary) {
                    self.ffx_licence = false;
                    let result = self.exe.as_ref().ok_or_else(|| "Choose the NVForever executable first.".to_string()).and_then(|exe| {
                        let exe = std::path::absolute(exe).map_err(|e| e.to_string())?;
                        let dir = exe.parent().ok_or("The executable has no program folder.")?;
                        guard_write(&dir.join(ffx::FOLDER_NAME), self.game().as_ref()).map_err(|e| e.to_string())?;
                        Ok(dir.to_path_buf())
                    });
                    match result {
                        Ok(dir) => {
                            let (tx, rx) = channel();
                            let ctx = ctx.clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(ffx::download(ffx::LicenceAccepted::by_player(), &dir));
                                ctx.request_repaint();
                            });
                            self.ffx_rx = Some(rx);
                        }
                        Err(why) => self.message = Some((why, true)),
                    }
                }
                if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                    self.ffx_licence = false;
                }
                ui.hyperlink_to("Open on GitHub", ffx::LICENCE_URL);
            });
        });
        if modal.should_close() {
            self.ffx_licence = false;
        }
    }

    #[cfg(windows)]
    fn poll_ffx(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let Some(rx) = &self.ffx_rx else { return };
        self.message = Some(match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => ("The AMD FSR SDK download stopped.".into(), true),
            Ok(Err(why)) => (format!("The AMD FSR SDK download failed. {why}"), true),
            Ok(Ok(())) => ("AMD FSR SDK verified and installed. Restart NVForever if it is already running.".into(), false),
        });
        self.ffx_rx = None;
    }

    /// The value of `key` as the page shows it now: an unsaved change, else the INI's.
    /// The known-crash hint for row `key` (nvf_settings_layout `known_crash::hint_for`): one of the
    /// four ray-traced rows (#8367) or Blend meshes into ground (#8607), on a Windows build not
    /// under Wine, the player's key not on, and the card the game will use one its rule may name.
    fn known_crash_hint(&self, key: &str) -> Option<String> {
        use nvf_settings_layout::known_crash;
        let key_on = self.current(known_crash::KEY).as_deref().and_then(nvf_settings_layout::parse_switch) == Some(true);
        let choice = self.current(nvf_settings_layout::gpu::KEY).unwrap_or_default();
        known_crash::hint_for(key, cfg!(windows), self.under_wine, key_on, &self.gpus, &choice)
    }

    fn current(&self, key: &str) -> Option<String> {
        self.edits.get(key).or_else(|| self.stored.get(key)).cloned()
    }

    /// The enabled plugins and enabled mod Data files that overlap one of NVForever's own
    /// features while it is on (nvf_settings_layout `mod_overlap`, #8682), from the plugin
    /// list, enabled mod folders, and the values on the Settings page now.
    fn mod_overlaps(&self) -> Vec<nvf_settings_layout::mod_overlap::Found> {
        let active_plugins: Vec<&str> = self
            .mods
            .as_ref()
            .map(|list| list.entries.iter().filter(|e| e.active).map(|e| e.name.as_str()).collect())
            .unwrap_or_default();
        let active_files: Vec<&str> = self
            .mod_rows
            .iter()
            .filter(|r| !r.separator && r.on)
            .filter_map(|r| self.folder_files.get(&r.name))
            .flat_map(|files| files.iter().map(String::as_str))
            .collect();
        nvf_settings_layout::mod_overlap::find_with_files(active_plugins, active_files, |key| self.row_overlap_on(key))
    }

    /// Whether settings row `key` is actively overriding/overlapping a mod: switches use
    /// [`Self::row_on`], while lists/sliders count only when moved off their default value
    /// (matching `docs/spec-notes/better-flashlight-ini.md`).
    fn row_overlap_on(&self, key: &str) -> bool {
        let Some(row) = self.rows.iter().find(|r| r.key == key) else {
            return self.row_on(key);
        };
        match row.kind.as_ref() {
            None | Some(menu::Kind::Switch) => self.row_on(key),
            Some(_) => value_moved_off_default(self.current(key).as_deref(), row.default.as_deref()),
        }
    }

    pub(in crate::app) fn refresh_cached_overlaps(&mut self) {
        self.cached_overlaps = self.mod_overlaps();
        self.recompute_compat();
    }

    pub(in crate::app) fn bump_mod_mutation(&mut self) {
        self.mod_mutation_gen = self.mod_mutation_gen.wrapping_add(1);
        self.jobs.cancel_mod_scan();
        self.origins = plugin_origins(&self.mod_rows, &self.row_plugins, &self.loose_plugins, &self.overwrite_plugins);
        self.refresh_cached_overlaps();
        self.row_cache_dirty = true;
    }

    /// The lines under row `key` for the overlaps found on it (`overlaps`: [`Self::mod_overlaps`]).
    fn mod_overlap_hints(overlaps: &[nvf_settings_layout::mod_overlap::Found], key: &str) -> Vec<String> {
        overlaps.iter().filter(|f| f.rows_on.contains(&key)).map(|f| f.row_hint()).collect()
    }

    /// Whether switch `key` is on as the page stands: its value now, else the game's default
    /// for it (its menu file). Not known: on, so an overlap is shown rather than missed (a
    /// line of advice, nothing is changed).
    fn row_on(&self, key: &str) -> bool {
        let default = || self.rows.iter().find(|r| r.key == key).and_then(|r| r.default.clone());
        self.current(key).or_else(default).as_deref().and_then(nvf_settings_layout::parse_switch).unwrap_or(true)
    }

    /// Whether the game's rule `rule` holds for the values on the page now (the INI's, or the
    /// changes not saved yet): its row on, or on one of its choices. As the game: a switch on,
    /// a list past its first choice; the input device from `[Controls]`. A parent the INI does
    /// not hold yet is the game's default for it (its menu file); with none known, the rule
    /// holds: the launcher neither greys nor hides a row on a guess the game may not share.
    fn holds(&self, rule: &menu::Rule) -> bool {
        let parent = self.rows.iter().find(|r| r.key == rule.parent);
        let value = if rule.parent == nvf_settings_layout::DEVICE_ROW {
            ini_get(&self.ini_text, "Controls", "Input Device").unwrap_or_default()
        } else {
            match self.current(&rule.parent).or_else(|| parent.and_then(|r| r.default.clone())) {
                Some(v) => v,
                None => return true,
            }
        };
        let kind = parent.and_then(|r| r.kind.as_ref());
        // The choice's name: the INI keeps some lists by another word (frame generation
        // `dlss`), which the launcher's own list names.
        let name = match kind {
            Some(menu::Kind::List { choices }) if choices.iter().any(|c| c.name == value) => value.clone(),
            _ => self.display_choices(&rule.parent).and_then(|l| l.into_iter().find(|c| c.stored == value)).map_or(value.clone(), |c| c.label),
        };
        rule_holds(rule, kind, value.trim(), name.trim())
    }

    /// The list for a Display row the game keeps as a choice (src/display.rs); `None` for
    /// the other rows, and for Monitor when the displays could not be asked.
    fn display_choices(&self, key: &str) -> Option<Vec<crate::display::Choice>> {
        use crate::display;
        match key {
            "monitor" if !self.monitors.is_empty() => Some(display::monitor_choices(&self.monitors)),
            "language" => Some(self.languages.clone()),
            k => display::common_choices(k),
        }
    }

    /// GPU (#6636): Auto, then this PC's cards (src/gpu.rs); a saved card that is not here is
    /// shown by its name, as the game then starts on Auto. The new value when it changed.
    fn gpu_control(&self, ui: &mut egui::Ui, v: &str, control_w: f32) -> Option<String> {
        let choices = crate::gpu::choices(&self.gpus);
        let at = crate::gpu::chosen(&self.gpus, v);
        let shown = at.map_or_else(|| crate::gpu::missing_label(v), |i| choices[i].label.clone());
        let mut picked = None;
        egui::ComboBox::from_id_salt(nvf_settings_layout::gpu::KEY).width(control_w - 8.0).selected_text(shown).show_ui(ui, |ui| {
            for (i, c) in choices.iter().enumerate() {
                if ui.add(theme::selectable(theme::Kind::Regular,at == Some(i), &c.label)).clicked() {
                    picked = Some(c.stored.clone());
                }
            }
        });
        picked.filter(|p| at.is_none_or(|i| &choices[i].stored != p))
    }

    /// Resolution: the window's size and full screen's, as two lists (the INI keeps both in
    /// one value). The sizes are those of the display chosen on the Monitor row.
    fn resolution_control(&mut self, ui: &mut egui::Ui, v: &str, width: f32) -> Option<String> {
        use crate::display;
        let (window, full) = display::split_resolution(v);
        let monitor_value = self.current("monitor");
        let m = display::chosen_monitor(&self.monitors, monitor_value.as_deref());
        let mut out = None;
        ui.allocate_ui_with_layout(Vec2::new(width, 0.0), Layout::top_down(Align::Max), |ui| {
            for (name, now, choices, is_window) in [("Window", &window, display::window_choices(m, &window), true), ("Full screen", &full, display::full_choices(m, &full), false)] {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let at = display::chosen("resolution", &choices, now);
                        let shown = at.map_or(now.clone(), |i| choices[i].label.clone());
                        egui::ComboBox::from_id_salt(("resolution", name)).width(width - 8.0).selected_text(shown).show_ui(ui, |ui| {
                            for (i, c) in choices.iter().enumerate() {
                                if ui.add(theme::selectable(theme::Kind::Regular,at == Some(i), &c.label)).clicked() && at != Some(i) {
                                    out = Some(if is_window { display::join_resolution(&c.stored, &full) } else { display::join_resolution(&window, &c.stored) });
                                }
                            }
                        });
                        ui.label(RichText::new(name).small().color(theme::p().weak));
                    });
                });
            }
        });
        out
    }

    fn apply_mods(&mut self) -> Result<(), String> {
        self.save_mods()?;
        self.mods_dirty = false;
        Ok(())
    }


    fn shared_paths(&self, name: &str) -> String {
        shared_paths_text(&self.clashes, name)
    }

    fn rename_mod_at(&mut self, index: usize) {
        let Some(from) = self.mod_rows.get(index).map(|r| r.name.clone()) else { return };
        let to = match Self::one_name(&self.mod_rename_text) {
            Ok(name) => name,
            Err(e) => {
                self.message = Some((e, true));
                return;
            }
        };
        // A folder by such a name is not listed as a mod, so the renamed mod would vanish.
        if fnv_install::plugins::not_a_mod_folder(&to) {
            self.message = Some((format!("{to} is a name the game uses for its own folders in the mods folder. Pick another name."), true));
            return;
        }
        if self.mod_rows.iter().enumerate().any(|(i, r)| i != index && !r.separator && r.name.eq_ignore_ascii_case(&to)) {
            self.message = Some((format!("The list already has a mod named {to}. Pick another name."), true));
            return;
        }
        let Some(home) = self.home.clone() else { return };
        // Windows does not rename a folder whose files are open [hypothesis: the game holds
        // mod files open while it runs]; refusing keeps a rename all-or-nothing.
        if self.running() {
            self.message = Some(("The game is running: rename the mod after it closes.".into(), true));
            return;
        }
        match Self::rename_mod_dir(&home.mods(), &from, &to) {
            Ok(()) => {
                // Its note, install source and installer choices follow it. If they cannot,
                // the folder gets its old name back, so nothing is split between two names.
                let recycle = home.root.join("recycle");
                if let Err(e) = crate::modlist::move_mod_meta(&home.root.join("mod-meta"), &recycle, &from, &to) {
                    let back = Self::rename_mod_dir(&home.mods(), &to, &from);
                    self.message = Some((
                        match back {
                            Ok(()) => format!("{from} was not renamed: its notes and install record could not move ({e})."),
                            Err(b) => format!("{from} was renamed to {to}, but its notes and install record could not move ({e}), and the old name could not be put back ({b})."),
                        },
                        true,
                    ));
                    return;
                }
                let not_rewritten = self.rename_in_saved_lists(&home, &from, &to);
                self.forget_mod_plugins(&from);
                self.mod_rows[index].name = to.clone();
                self.mod_selected.rename(&from, &to);
                if self.plugin_only_folder.as_deref() == Some(from.as_str()) {
                    self.plugin_only_folder = Some(to.clone());
                }
                if self.tags_for.as_deref() == Some(from.as_str()) {
                    self.tags_for = Some(to.clone());
                }
                self.mod_rename = None;
                self.bump_mod_mutation();
                self.mods_dirty = true;
                // The tags follow the folder, and the file is written now: a later scan of it
                // would otherwise find them under the old name.
                let had_tags = self.mod_tags.contains_key(&from.to_ascii_lowercase());
                rekey_tags(&mut self.mod_tags, &from, &to);
                let tags = if had_tags { self.write_mod_tags() } else { Ok(()) };
                self.refresh_plugin_notes();
                self.log_mod(&format!("renamed {from} to {to}"));
                let lists = if not_rewritten.is_empty() { String::new() } else { format!(" These lists could not be fully updated and may still name {from} (fix them by hand or rename back): {}.", not_rewritten.join(", ")) };
                match tags {
                    Ok(()) if not_rewritten.is_empty() => self.message = Some((format!("Renamed {from} to {to}."), false)),
                    Ok(()) => self.message = Some((format!("Renamed {from} to {to}.{lists}"), true)),
                    Err(e) => self.message = Some((format!("Renamed {from} to {to}, but its tags were not saved: {e}.{lists}"), true)),
                }
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    /// Writes the new name into every list kept on disk that names the old one: the home's
    /// `mod-order.txt` and `mod-locks.txt`, and each launcher profile's `modlist.txt` and
    /// `locks.txt` (an MO2 instance's profiles and the dated backups are left as they are).
    /// Otherwise a list opened later would show the old name as a missing mod.
    /// Returns the lists that could not be written. A list and its side file are two writes:
    /// when one of them fails the pair is reported, whichever it was, and nothing is undone
    /// (the folder and its `mod-meta` already carry the new name) [design].
    fn rename_in_saved_lists(&self, home: &EngineHome, from: &str, to: &str) -> Vec<String> {
        let mut failed = Vec::new();
        let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
        let mut write_pair = |list: PathBuf, locks: PathBuf, rows: Vec<fnv_install::mod_order::ModLine>| {
            if let Some((list_text, locks_text)) = crate::modlist::rename_in_list(rows, &read(&locks), from, to) {
                let lock_write = if locks_text.is_empty() && !locks.exists() { Ok(()) } else { std::fs::write(&locks, locks_text) };
                if std::fs::write(&list, list_text).is_err() || lock_write.is_err() {
                    failed.push(list.display().to_string());
                }
            }
        };
        let order = home.root.join("mod-order.txt");
        if order.is_file() {
            write_pair(order.clone(), home.root.join(HOME_LOCKS), fnv_install::mod_order::read_mod_order(&read(&order)));
        }
        let profiles = home.root.join("profiles");
        for entry in std::fs::read_dir(&profiles).into_iter().flatten().flatten() {
            let dir = entry.path();
            let list = dir.join("modlist.txt");
            if !dir.is_dir() || !list.is_file() || !self.profile_owned(&dir) {
                continue;
            }
            write_pair(list.clone(), dir.join(PROFILE_LOCKS), fnv_install::mod_order::read_modlist(&read(&list)));
        }
        failed
    }

    /// Drops a removed mod's plugins from [`crate::modlist::MOD_PLUGINS`].
    fn forget_mod_plugins(&mut self, name: &str) {
        let Some(home) = &self.home else { return };
        let path = home.root.join(crate::modlist::MOD_PLUGINS);
        let mut record = crate::modlist::read_mod_plugins(&std::fs::read_to_string(&path).unwrap_or_default());
        if record.remove(&name.to_ascii_lowercase()).is_none() || guard_write(&path, self.game().as_ref()).is_err() {
            return;
        }
        if let Err(e) = write_whole(&path, crate::modlist::mod_plugins_text(&record).as_bytes()) {
            self.message = Some((e.to_string(), true));
        }
    }

    fn recycle_mod_at(&mut self, index: usize) {
        let Some(row) = self.mod_rows.get(index) else { return };
        if row.separator {
            let name = row.name.clone();
            self.mod_rows.remove(index);
            self.mod_selected.remove(&name);
            self.mod_recycle = None;
            self.mods_dirty = true;
            return;
        }
        let name = row.name.clone();
        let Some(home) = self.home.clone() else { return };
        if self.mod_missing.contains(&name.to_ascii_lowercase()) {
            if std::fs::read_dir(home.mods().join(&name)).is_ok() {
                self.merge_found_mods(&home);
                self.mod_recycle = None;
                self.message = Some((format!("{name} is back in the mods folder, so nothing was removed."), false));
                return;
            }
            self.forget_mod_plugins(&name);
            self.mod_rows.remove(index);
            self.mod_selected.remove(&name);
            self.mod_recycle = None;
            self.mod_rename = None;
            self.mods_dirty = true;
            self.refresh_plugin_notes();
            self.drop_gone_plugins();
            self.log_mod(&format!("removed the missing mod {name} from the list"));
            self.message = Some((format!("Removed {name} from the list."), false));
            return;
        }
        let recycle = home.root.join("recycle");
        if self.game().as_ref().is_some_and(|g| self.dir_is_under(&home.root, &g.root))
            || Self::under_original_documents(&home.root)
            || self.dir_is_under(&home.root, &home.mods())
        {
            self.message = Some(("Recycle was not used. The home is in the game folder, the original game's documents, or the mods folder.".into(), true));
            return;
        }
        // The system's bin first, where the player can restore it; the launcher's own recycle
        // folder when the bin refuses (no Trash on that drive, a policy), never a deletion.
        let moved = match Self::trash_mod(&home.mods(), &name) {
            Ok(()) => Ok(format!("Moved {name} to {BIN}.")),
            Err(bin) => Self::move_mod_aside(&home.mods(), &recycle, &name).map(|dest| format!("Could not move {name} to {BIN} ({bin}). Moved it to {} instead.", dest.display())),
        };
        match moved {
            Ok(said) => {
                self.set_mod_on(index, false);
                if self.mod_rows.get(index).is_some_and(|r| r.name == name) {
                    self.mod_rows.remove(index);
                }
                if self.plugin_only_folder.as_deref() == Some(name.as_str()) {
                    self.plugin_only_folder = None;
                }
                self.mod_recycle = None;
                self.mod_rename = None;
                self.forget_mod_plugins(&name);
                self.refresh_plugin_notes();
                self.mod_selected.remove(&name);
                self.log_mod(&format!("removed {name}"));
                self.message = Some((said, false));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    fn plugin_row_menu(ui: &mut egui::Ui, name: &str, on: bool, base: bool, index: usize, has_origin: bool, act: &mut Option<PluginAct>) {
        let _ = on;
        if ui.add_enabled(!base, theme::button(theme::Kind::Regular, "Enable selected")).clicked() {
            *act = Some(PluginAct::Selected(true));
            ui.close();
        }
        if ui.add_enabled(!base, theme::button(theme::Kind::Regular, "Disable selected")).clicked() {
            *act = Some(PluginAct::Selected(false));
            ui.close();
        }
        if ui.add_enabled(!base, theme::button(theme::Kind::Regular, "Enable all")).on_hover_text("Turns on every plugin except FalloutNV.esm.").clicked() {
            *act = Some(PluginAct::All(true));
            ui.close();
        }
        if ui.add_enabled(!base, theme::button(theme::Kind::Regular, "Disable all")).on_hover_text("Turns off every plugin except FalloutNV.esm.").clicked() {
            *act = Some(PluginAct::All(false));
            ui.close();
        }
        if ui.add_enabled(has_origin, theme::button(theme::Kind::Regular, "Open Origin in Explorer")).on_hover_text("Opens the folder the Origin column names.").clicked() {
            *act = Some(PluginAct::Show(index));
            ui.close();
        }
        ui.separator();
        if ui.add(theme::button(theme::Kind::Regular, "Copy name")).clicked() {
            ui.ctx().copy_text(name.to_string());
            *act = Some(PluginAct::Copy(name.to_string()));
            ui.close();
        }
    }


    fn profile_owned(&self, dir: &Path) -> bool {
        let Some(home) = &self.home else { return false };
        Self::profile_is_under(dir, &home.root.join("profiles"))
    }


    fn picked_profile_dir(&self) -> Option<PathBuf> {
        let name = self.profile_pick.as_ref()?;
        self.profile_choices.iter().find(|(n, _)| n == name).map(|(_, p)| p.clone())
    }

    fn open_picked_profile(&mut self) {
        let Some(dir) = self.picked_profile_dir() else {
            self.message = Some(("Choose a profile.".into(), true));
            return;
        };
        if dir.is_dir() {
            launch::open_folder(&dir);
        } else {
            self.message = Some(("That profile folder was not found.".into(), true));
        }
    }

    fn duplicate_picked_profile(&mut self) {
        let Some(from) = self.picked_profile_dir() else {
            self.message = Some(("Choose a profile.".into(), true));
            return;
        };
        let Some(home) = self.home.clone() else { return };
        if !self.profile_owned(&from) {
            self.message = Some(("That profile is only read. It was not copied.".into(), true));
            return;
        }
        let current = self.profile_pick.clone().unwrap_or_default();
        let typed = Self::profile_folder_name(&self.profile_name).ok();
        let name = match typed.filter(|n| !n.eq_ignore_ascii_case(&current)) {
            Some(name) => name,
            None => match Self::profile_folder_name(&format!("{current} copy")) {
                Ok(name) => name,
                Err(_) => {
                    self.message = Some(("Type a new name for the copy.".into(), true));
                    return;
                }
            },
        };
        let dest = home.root.join("profiles").join(&name);
        if self.profile_dir_refused(&dest, &home) {
            return;
        }
        match Self::copy_profile_lists(&from, &dest) {
            Ok(()) => {
                let parent = home.root.join("profiles");
               self.profile_choices = Self::profile_folders(&parent);
                self.profile_pick = Some(name.clone());
                self.profile_name = name.clone();
                self.message = Some((format!("Copied the lists to {name}."), false));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    fn rename_picked_profile(&mut self) {
        let Some(from) = self.picked_profile_dir() else {
            self.message = Some(("Choose a profile.".into(), true));
            return;
        };
        let Some(home) = self.home.clone() else { return };
        if !self.profile_owned(&from) {
            self.message = Some(("That profile is only read. It was not renamed.".into(), true));
            return;
        }
        let name = match Self::profile_folder_name(&self.profile_name) {
            Ok(name) => name,
            Err(e) => {
                self.message = Some((e, true));
                return;
            }
        };
        let current = self.profile_pick.clone().unwrap_or_default();
        if name.eq_ignore_ascii_case(&current) {
            self.message = Some(("Type a new name first.".into(), true));
            return;
        }
        let dest = home.root.join("profiles").join(&name);
        if self.profile_dir_refused(&dest, &home) {
            return;
        }
        if dest.exists() {
            self.message = Some(("That profile is already there.".into(), true));
            return;
        }
        match std::fs::rename(&from, &dest) {
            Ok(()) => {
                let parent = home.root.join("profiles");
               self.profile_choices = Self::profile_folders(&parent);
                self.profile_pick = Some(name.clone());
                self.profile_name = name.clone();
                self.message = Some((format!("Renamed the profile to {name}."), false));
            }
            Err(e) => self.message = Some((format!("{}: {e}", from.display()), true)),
        }
    }

    fn delete_picked_profile(&mut self) {
        let Some(dir) = self.picked_profile_dir() else {
            self.profile_delete_ask = None;
            self.message = Some(("Choose a profile.".into(), true));
            return;
        };
        let Some(home) = self.home.clone() else { return };
        self.profile_delete_ask = None;
        if !self.profile_owned(&dir) {
            self.message = Some(("That profile is only read. It was not deleted.".into(), true));
            return;
        }
        if self.game().as_ref().is_some_and(|g| self.dir_is_under(&home.root, &g.root))
            || Self::under_original_documents(&home.root)
            || self.dir_is_under(&home.root, &home.mods())
        {
            self.message = Some(("Recycle was not used. The home is in the game folder, the original game's documents, or the mods folder.".into(), true));
            return;
        }
        let name = self.profile_pick.clone().unwrap_or_default();
        let profiles_root = home.root.join("profiles");
        let recycle = home.root.join("recycle").join("profiles");
        let moved = Self::remove_profile_dir(&dir, &profiles_root, &recycle, &name);
        match moved {
            Ok(said) => {
                self.profile_choices = Self::profile_folders(&profiles_root);
                self.profile_pick = None;
                self.message = Some((said, false));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }


    /// Lists profiles in the launcher's profiles folder, next to mods.
    fn refresh_owned_profiles(&mut self) {
        let Some(home) = self.home.clone() else { return };
        let parent = home.root.join("profiles");
        let _ = std::fs::create_dir_all(&parent);
        self.profile_choices = Self::profile_folders(&parent);
    }




    fn write_profile_side(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::write(dir.join("note.txt"), &self.profile_note).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut archives = self.profile_archives.clone();
        archives.sort();
        archives.dedup();
        let body = if archives.is_empty() { String::new() } else { format!("{}\n", archives.join("\n")) };
        std::fs::write(dir.join("archives.txt"), body).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(())
    }

    fn profile_dir_refused(&mut self, dir: &Path, home: &EngineHome) -> bool {
        let game_root = self.game().map(|g| g.root);
        if game_root.as_ref().is_some_and(|root| self.dir_is_under(dir, root)) || Self::under_original_documents(dir) || self.dir_is_under(dir, &home.mods()) {
            self.message = Some(("That profile would be written in the game folder, the original game's documents, or the mods folder. It was not written.".into(), true));
            return true;
        }
        false
    }



    fn load_chosen_profile(&mut self) {
        let Some(name) = self.profile_pick.clone() else {
            self.message = Some(("Choose a profile.".into(), true));
            return;
        };
        let Some(dir) = self.profile_choices.iter().find(|(n, _)| n == &name).map(|(_, p)| p.clone()) else {
            self.message = Some(("Choose a profile.".into(), true));
            return;
        };
        let mods_text = std::fs::read_to_string(dir.join("modlist.txt")).unwrap_or_default();
        let plugins_text = std::fs::read_to_string(dir.join("plugins.txt")).unwrap_or_default();
        let order_text = std::fs::read_to_string(dir.join("loadorder.txt")).unwrap_or_default();
        if mods_text.trim().is_empty() && plugins_text.trim().is_empty() && order_text.trim().is_empty() {
            self.message = Some(("That profile has no mod list and no load order.".into(), true));
            return;
        }
        // A profile load only puts the lists on the page. It does not link or copy mod files.
        let locks_text = std::fs::read_to_string(dir.join(PROFILE_LOCKS)).unwrap_or_default();
        let profile_mods = Self::profile_page_rows(&mods_text, &locks_text);
        let mut placed = Vec::new();
        let mut missing = 0usize;
        let home_mods = self.home.as_ref().map(|h| h.mods());
        for row in &profile_mods {
            if row.separator {
                placed.push(row.clone());
                continue;
            }
            if Self::find_mod_dir(&dir, &row.name, home_mods.as_deref()).is_none() && home_mods.as_ref().is_none_or(|mods| !mods.join(&row.name).is_dir()) {
                missing += 1;
            }
            placed.push(row.clone());
        }
        let folders = placed.iter().filter(|r| !r.separator).count();
        if !placed.is_empty() {
            let mut rows = Vec::new();
            for row in &self.mod_rows {
                if !placed.iter().any(|p| p.name.eq_ignore_ascii_case(&row.name)) {
                    rows.push(ModRow { name: row.name.clone(), on: row.on, separator: row.separator, locked: row.locked, colour: row.colour, collapsed: row.collapsed });
                }
            }
            rows.extend(placed);
            self.mod_rows = rows;
        }
        let active = Self::profile_plugin_names(&plugins_text);
        let mut order = Self::profile_plugin_names(&order_text);
        if order.is_empty() {
            order = active.clone();
        }
        let active_keys: HashSet<String> = active.iter().map(|n| n.to_ascii_lowercase()).collect();
        if !order.is_empty() || !active.is_empty() {
            let mut entries = Vec::new();
            let mut seen = HashSet::new();
            if !order.iter().any(|n| n.eq_ignore_ascii_case("FalloutNV.esm")) {
                entries.push(plugins::PluginEntry { name: "FalloutNV.esm".into(), active: true });
                seen.insert("falloutnv.esm".to_string());
            }
            for plugin in &order {
                let key = plugin.to_ascii_lowercase();
                if !seen.insert(key.clone()) {
                    continue;
                }
                let on = plugin.eq_ignore_ascii_case("FalloutNV.esm") || active_keys.contains(&key);
                entries.push(plugins::PluginEntry { name: plugin.clone(), active: on });
            }
            if let Some(list) = &self.mods {
                for entry in &list.entries {
                    if seen.insert(entry.name.to_ascii_lowercase()) {
                        entries.push(plugins::PluginEntry { name: entry.name.clone(), active: false });
                    }
                }
            }
            self.mods = Some(plugins::PluginList { entries });
        }
        // Clear index-based and cross-profile UI state so dialogs, undo, and filters never leak
        // across profiles.
        self.mod_rename = None;
        self.mod_recycle = None;
        self.drag_undo = None;
        self.mod_drag = None;
        self.mods_drag = None;
        self.mod_selected.clear();
        self.plugin_only_folder = None;
        self.mod_note_for = None;
        self.tags_for = None;
        self.sep_colour_for = None;
        self.separator_at = None;
        self.separator_edit = None;
        self.mod_jump_target = None;
        self.compat_tab_filter = None;
        self.bump_mod_mutation();
        self.mods_dirty = true;
        self.start_mod_scan(false);
        self.profile_note = std::fs::read_to_string(dir.join("note.txt")).unwrap_or_default();
        self.profile_archives = std::fs::read_to_string(dir.join("archives.txt")).unwrap_or_default().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        self.saved_lists = self.lists_text();
        self.mods_dirty = false;
        self.remember_profile(&name);
        self.log_mod(&format!("loaded profile {name}"));
        self.message = Some((format!("Loaded {name}: {folders} mods in the list, {missing} missing from the mods folder. Nothing was linked or copied."), false));
    }


    fn instance_subdir(instance: &Path, key: &str, default: &str) -> Option<PathBuf> {
        let rd = std::fs::read_dir(instance).ok()?;
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ini")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let Some(raw) = Self::ini_setting(&text, "Settings", key) else { continue };
            let raw = raw.replace("%BASE_DIR%", &instance.to_string_lossy());
            let dir = PathBuf::from(&raw);
            let dir = if dir.is_absolute() { dir } else { instance.join(dir) };
            if dir.is_dir() {
                return Some(dir);
            }
        }
        let fallback = instance.join(default);
        fallback.is_dir().then_some(fallback)
    }







    fn log_mod(&self, line: &str) {
        let Some(home) = &self.home else { return };
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = crate::modlist::append_log(&home.logs().join("mods.log"), &format!("{stamp} {line}"));
    }

    /// Copy an unpacked mod into the mods folder, off the UI thread. A folder of that name already
    /// there is moved to recycle first and put back when the copy fails or is stopped. The
    /// temporary folder goes either way.
    fn commit_tree(&mut self, name: String, from: PathBuf, temp: Option<PathBuf>, source: PathBuf) -> Result<(), String> {
        let (mods, recycle) = match self.place_dirs(&name) {
            Ok(dirs) => dirs,
            Err(e) => {
                crate::fomod::discard(&temp);
                return Err(e);
            }
        };
        self.bump_mod_mutation();
        let label = name.clone();
        let step = InstallStep::Place { from: PlaceFrom::Quick, source };
        self.spawn_install(label, step, move || {
            let placed = crate::fomod::replace_tree(&mods, &name, &from, &recycle);
            InstallDone::Placed(placed, crate::fomod::discard_checked(&temp).err())
        });
        Ok(())
    }

    /// [`commit_tree`] for an installer's plan.
    fn commit_plan(&mut self, plan: crate::fomod::Plan, source: PathBuf) -> Result<(), String> {
        let (mods, recycle) = match self.place_dirs(&plan.name) {
            Ok(dirs) => dirs,
            Err(e) => {
                crate::fomod::discard(&plan.temp);
                return Err(e);
            }
        };
        let label = plan.name.clone();
        let step = InstallStep::Place { from: PlaceFrom::Quick, source };
        self.spawn_install(label, step, move || {
            let placed = crate::fomod::replace_plan(&mods, &plan, &recycle);
            InstallDone::Placed(placed, crate::fomod::discard_checked(&plan.temp).err())
        });
        Ok(())
    }










    /// Unused from the page. The load-order button was removed. The rule stays for a later pass.
    #[allow(dead_code)]
    fn masters_first_plugins(&mut self) {
        let Some(list) = self.mods.clone() else { return };
        let names: Vec<String> = list.entries.iter().map(|e| e.name.clone()).collect();
        let locked: Vec<bool> = names.iter().map(|n| n.eq_ignore_ascii_case("FalloutNV.esm")).collect();
        let esm: Vec<bool> = names.iter().map(|n| n.to_ascii_lowercase().ends_with(".esm")).collect();
        let readable = names.iter().all(|name| self.plugin_file(name).is_some_and(|path| header_ok(&path)));
        match crate::modlist::masters_first(&names, &locked, &esm, readable) {
            Ok(order) => {
                let Some(list) = &mut self.mods else { return };
                let mut entries = std::mem::take(&mut list.entries);
                let mut next = Vec::new();
                for name in &order {
                    if let Some(i) = entries.iter().position(|e| &e.name == name) {
                        next.push(entries.remove(i));
                    }
                }
                next.append(&mut entries);
                list.entries = next;
                self.mods_dirty = true;
                self.message = Some(("Masters moved above the other unlocked plugins.".into(), false));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    fn plugin_file(&self, name: &str) -> Option<PathBuf> {
        if let Some(path) = self.overwrite_plugins.get(&name.to_ascii_lowercase()) {
            return Some(path.clone());
        }
        if let Some(folder) = self.plugin_home.get(&name.to_ascii_lowercase()) {
            if let Some(home) = &self.home {
                let root = home.mods().join(folder);
                let direct = root.join(name);
                if direct.is_file() {
                    return Some(direct);
                }
                if let Some((_, path)) = plugins::plugins_in_tree(&root).into_iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                    return Some(path);
                }
            }
        }
        self.game().and_then(|g| g.data_file(name))
    }


    /// Loose files in Overwrite become a mod under the row that was right-clicked.
    fn make_mod_below(&mut self, index: usize) {
        if index >= self.mod_rows.len() {
            return;
        }
        self.make_mod_from_overwrite(Some(index));
    }

    /// Moves the overwrite folder into a new mod under the row `below`, or at the bottom of the
    /// list (the highest priority, where its files win) when `below` is `None`.
    fn make_mod_from_overwrite(&mut self, below: Option<usize>) {
        let Some(dir) = self.overwrite_dir() else {
            self.message = Some(("Overwrite is not available.".into(), true));
            return;
        };
        let files = if dir.is_dir() { overwrite_files(&dir) } else { Vec::new() };
        if !files.iter().any(|(rel, _)| !is_overwrite_game_root_rel(rel)) {
            let msg = if files.is_empty() {
                "Overwrite is empty."
            } else {
                "Only GameRoot files are in Overwrite; they stay there because mods do not read GameRoot."
            };
            self.message = Some((msg.into(), true));
            return;
        }
        let Some(home) = self.home.clone() else { return };
        let name = self.free_mod_name(&home, "Overwrite");
        let dest = home.mods().join(&name);
        if let Err(e) = guard_write(&dest, self.game().as_ref()) {
            self.message = Some((e.to_string(), true));
            return;
        }
        if dest.exists() {
            self.message = Some(("That mod is already there.".into(), true));
            return;
        }
        let _ = std::fs::create_dir_all(home.mods());
        match move_overwrite_to_mod(&dir, &dest) {
            Ok(true) => {
                let at = crate::modlist::new_mod_position(self.mod_rows.len(), below);
                let bottom = at == self.mod_rows.len();
                self.mod_rows.insert(at, ModRow::module(name.clone(), true));
                self.overwrite_list = None;
                self.bump_mod_mutation();
                self.adopt_new_plugins();
                self.log_mod(&format!("installed {name} from overwrite"));
                let where_ = if bottom { "at the bottom of the list" } else { "under this row" };
                self.message = Some((format!("Made {name} {where_}. The game folder was not used. Rename it from the menu if you want another name."), false));
            }
            Ok(false) => self.message = Some(("Overwrite has no movable files outside GameRoot.".into(), true)),
            Err(e) => self.message = Some((format!("{}: {e}", dir.display()), true)),
        }
    }

    fn free_mod_name(&self, home: &EngineHome, base: &str) -> String {
        let mods = home.mods();
        for n in 1..1000 {
            let name = if n == 1 { base.to_string() } else { format!("{base} {n}") };
            let taken = mods.join(&name).exists() || self.mod_rows.iter().any(|r| r.name.eq_ignore_ascii_case(&name));
            if !taken && Self::one_name(&name).is_ok() {
                return name;
            }
        }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        format!("{base} {stamp}")
    }

    fn save_dated_backup(&mut self) {
        let Some(home) = self.home.clone() else { return };
        if self.mods.is_none() && self.mod_rows.is_empty() {
            self.message = Some(("Nothing to save.".into(), true));
            return;
        }
        let stamp = backup_stamp();
        let dir = backup_dir(&home).join(format!("lists-{stamp}"));
        if self.profile_dir_refused(&dir, &home) {
            return;
        }
        if let Err(e) = Self::write_profile_lists(&dir, &self.mod_rows, self.mods.as_ref()) {
            self.message = Some((e, true));
            return;
        }
        let (plugins_text, _) = Self::plugin_list_text(self.mods.as_ref());
        let path = backup_dir(&home).join(format!("plugins-{stamp}.txt"));
        if let Err(e) = std::fs::write(&path, plugins_text) {
            self.message = Some((format!("{}: {e}", path.display()), true));
            return;
        }
        prune_plugin_backups(&home, self.backup_max);
        self.backup_pick = Some(stamp.clone());
        self.message = Some((format!("Saved a backup of the mod list and the load order ({stamp})."), false));
    }

    fn load_dated_backup(&mut self) {
        let Some(label) = self.backup_pick.clone() else { return };
        let Some(home) = self.home.clone() else { return };
        let plugins_path = backup_dir(&home).join(format!("plugins-{label}.txt"));
        let plugins_text = match std::fs::read_to_string(&plugins_path) {
            Ok(text) => text,
            Err(e) => {
                self.message = Some((format!("{}: {e}", plugins_path.display()), true));
                return;
            }
        };
        let lists = backup_dir(&home).join(format!("lists-{label}"));
        let mods_text = if lists.join("modlist.txt").is_file() {
            std::fs::read_to_string(lists.join("modlist.txt")).unwrap_or_default()
        } else {
            Self::modlist_text(&self.mod_rows)
        };
        let locks_text = if lists.join("modlist.txt").is_file() {
            std::fs::read_to_string(lists.join(PROFILE_LOCKS)).unwrap_or_default()
        } else {
            Self::locks_text(&self.mod_rows)
        };
        let order_text = if lists.join("loadorder.txt").is_file() {
            std::fs::read_to_string(lists.join("loadorder.txt")).unwrap_or_default()
        } else {
            let parsed = plugins::PluginList::parse(&plugins_text);
            Self::plugin_list_text(Some(&parsed)).1
        };
        let name = Self::profile_folder_name(&format!("backup {label}")).unwrap_or_else(|_| "backup".into());
        let dir = home.root.join("profiles").join(&name);
        if self.profile_dir_refused(&dir, &home) {
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.message = Some((format!("{}: {e}", dir.display()), true));
            return;
        }
        for (file, body) in [("modlist.txt", mods_text), ("plugins.txt", plugins_text), ("loadorder.txt", order_text), (PROFILE_LOCKS, locks_text)] {
            if let Err(e) = std::fs::write(dir.join(file), body) {
                self.message = Some((format!("{}: {e}", dir.display()), true));
                return;
            }
        }
        let parent = home.root.join("profiles");
        self.profile_choices = Self::profile_folders(&parent);
        self.profile_pick = Some(name.clone());
        self.profile_name = name.clone();
        self.load_chosen_profile();
        self.message = Some((format!("Restored {label} into profile {name}. Nothing was linked."), false));
    }





    /// One folder name. Not a path.
    fn one_name(raw: &str) -> Result<String, String> {
        let name = raw.trim();
        let bad = name.is_empty()
            || name.len() > 120
            || name.starts_with('.')
            || name.ends_with('.')
            || name == ".."
            || crate::mod_archive::is_windows_reserved_name(name)
            || name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'));
        if bad {
            Err("That name cannot be used.".into())
        } else {
            Ok(name.to_string())
        }
    }



    /// Renames a mod folder inside `mods`. A link outside that folder is left alone.
    fn rename_mod_dir(mods: &Path, from: &str, to: &str) -> Result<(), String> {
        let from = Self::one_name(from)?;
        let to = Self::one_name(to)?;
        if to.to_ascii_lowercase().ends_with("_separator") {
            return Err(format!("{to} ends with _separator, which is reserved for mod list separators. Pick another name."));
        }
        if plugins::not_a_mod_folder(&to) || plugins::skip_plugin_dir(&to) {
            return Err(format!("{to} is a name the game uses for its own folders in the mods folder. Pick another name."));
        }
        if from.eq_ignore_ascii_case(&to) {
            return Err("That is already the name.".into());
        }
        let src = mods.join(&from);
        let dest = mods.join(&to);
        if dest.exists() {
            return Err("That folder is already in the mods folder.".into());
        }
        Self::mod_dir_is_inside(&src, mods)?;
        std::fs::rename(&src, &dest).map_err(|e| format!("{}: {e}", src.display()))
    }

    /// Moves a mod folder to the system's bin ([`BIN`]): the Recycle Bin on Windows, the
    /// freedesktop Trash on Linux, where the player can restore it.
    fn trash_mod(mods: &Path, name: &str) -> Result<(), String> {
        let name = Self::one_name(name)?;
        let src = mods.join(&name);
        Self::mod_dir_is_inside(&src, mods)?;
        trash::delete(&src).map_err(|e| e.to_string())
    }

    /// Moves a mod folder into `recycle`. A real file in the game folder is not touched.
    fn move_mod_aside(mods: &Path, recycle: &Path, name: &str) -> Result<PathBuf, String> {
        let name = Self::one_name(name)?;
        let src = mods.join(&name);
        Self::mod_dir_is_inside(&src, mods)?;
        std::fs::create_dir_all(recycle).map_err(|e| format!("{}: {e}", recycle.display()))?;
        let mut dest = recycle.join(&name);
        if dest.exists() {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            dest = recycle.join(format!("{name} {stamp}"));
        }
        if dest.exists() {
            return Err("That folder is already in recycle.".into());
        }
        std::fs::rename(&src, &dest).map_err(|e| format!("{}: {e}", src.display()))?;
        Ok(dest)
    }

    /// The mod folder is a direct child of `mods`. A link that points outside is refused.
    fn mod_dir_is_inside(src: &Path, mods: &Path) -> Result<(), String> {
        let meta = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
        if meta.file_type().is_symlink() {
            let target = std::fs::canonicalize(src).map_err(|e| format!("{}: {e}", src.display()))?;
            let mods = mods.canonicalize().map_err(|e| format!("{}: {e}", mods.display()))?;
            if target.starts_with(&mods) {
                return Ok(());
            }
            return Err("That folder is a link outside the mods folder. It was not moved.".into());
        }
        let src = src.canonicalize().map_err(|e| format!("{}: {e}", src.display()))?;
        let mods = mods.canonicalize().map_err(|e| format!("{}: {e}", mods.display()))?;
        if src.parent() == Some(mods.as_path()) {
            Ok(())
        } else {
            Err("That folder is not in the mods folder.".into())
        }
    }





    fn backup_row(&mut self, ui: &mut egui::Ui) {
        let Some(home) = self.home.clone() else { return };
        let files = plugin_backups(&home);
        control_row(ui, |ui| {
            // Close together: all of it on one line beside the mod list.
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.spacing_mut().button_padding.x = 4.0;
            ui.label(RichText::new("Backups").small().color(theme::p().weak)).on_hover_text("The most load-order copies to keep. Not how many exist now.");
            self.backup_max_picker(ui);
            let shown = self.backup_pick.clone().unwrap_or_else(|| if files.is_empty() { "no backups".into() } else { "choose a backup".into() });
            egui::ComboBox::from_id_salt("plugin-backup-which").selected_text(shown).show_ui(ui, |ui| {
                for path in &files {
                    let label = backup_label(path);
                    if ui.add(theme::selectable(theme::Kind::Regular,self.backup_pick.as_deref() == Some(label.as_str()), &label)).clicked() {
                        self.backup_pick = Some(label);
                    }
                }
            });
            ui.spacing_mut().button_padding.x = 7.0;
            // The two buttons stay beside each other: both on this row, or both on the next.
            let pad = ui.spacing().button_padding.x;
            let font = egui::TextStyle::Button.resolve(ui.style());
            let words: f32 = ["Load backup", "Save backup"].map(|t| ui.painter().layout_no_wrap(t.into(), font.clone(), Color32::WHITE).size().x).iter().sum();
            if ui.available_size_before_wrap().x < words + 4.0 * pad + ui.spacing().item_spacing.x {
                ui.end_row();
            }
            if ui.add_enabled(self.backup_pick.is_some(), theme::button(theme::Kind::Regular, "Load backup")).on_hover_text("Writes a profile from this backup. Nothing is linked into Data.").clicked() {
                self.load_dated_backup();
            }
            let can_backup = self.mods.is_some() || !self.mod_rows.is_empty();
            if ui.add_enabled(can_backup, theme::button(theme::Kind::Regular, "Save backup")).on_hover_text("Keeps a dated copy of the mod list and the load order.").clicked() {
                self.save_dated_backup();
            }
        });
    }

    fn set_backup_max(&mut self, n: u32) {
        let Some(home) = self.home.clone() else { return };
        match write_backup_max(&home, n) {
            Ok(()) => {
                self.backup_max = n;
                self.set_launcher_key("PluginBackups", &n.to_string());
                self.backup_pick = self.backup_pick.take().filter(|pick| plugin_backups(&home).iter().any(|p| backup_label(p) == *pick));
                self.message = Some((format!("At most {n} load-order backups are kept."), false));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    /// Asks before a start while enabled plugins would be left out for their masters.
    fn master_ask_window(&mut self, ctx: &egui::Context) {
        let Some(start) = self.master_ask.clone() else { return };
        let mut rows: Vec<(String, Vec<String>)> = Vec::new();
        for e in self.mods.iter().flat_map(|l| l.entries.iter()) {
            if let Some(crate::modlist::MasterCheck::Problems(problems)) = self.master_checks.get(&e.name.to_ascii_lowercase()) {
                rows.push((e.name.clone(), problems.iter().map(|p| p.line()).collect()));
            }
        }
        let mut open = true;
        let mut answer = None;
        egui::Window::new("Plugins left out")
            .collapsible(false)
            .resizable(false)
            .constrain(true)
            .max_size(fit_to_screen(ctx))
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(380.0);
                let n = rows.len();
                ui.label(if n == 1 { "1 enabled plugin will be left out by the game.".to_string() } else { format!("{n} enabled plugins will be left out by the game.") });
                ui.label(RichText::new("Their masters are missing, off or loaded after them. The game starts without them, and without any plugin that needs them.").small().color(theme::p().weak));
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    for (name, lines) in &rows {
                        ui.label(RichText::new(name).strong());
                        for line in lines {
                            ui.label(RichText::new(format!("  {line}")).small().color(theme::p().bad));
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui.add(theme::button(theme::Kind::Regular, "Play anyway")).clicked() {
                        answer = Some(true);
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                        answer = Some(false);
                    }
                });
            });
        match answer {
            Some(true) => {
                self.master_ask = None;
                self.masters_waved = true;
                self.start(ctx, start);
            }
            Some(false) => self.master_ask = None,
            None if !open => self.master_ask = None,
            None => {}
        }
    }

    /// Lowering the cap asks first. Yes deletes the oldest backups. No leaves the cap alone.
    fn backup_cut_window(&mut self, ctx: &egui::Context) {
        let Some(n) = self.backup_cut else { return };
        let extra = self.home.as_ref().map(|h| plugin_backups(h).len().saturating_sub(n as usize)).unwrap_or(0);
        let mut open = true;
        let mut answer = None;
        egui::Window::new("Fewer backups")
            .collapsible(false)
            .resizable(false)
            .constrain(true)
            .max_size(fit_to_screen(ctx))
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(340.0);
                ui.label(format!("Keep at most {n} backups?"));
                ui.label(RichText::new(format!("Delete the {extra} oldest backups? A backup is a copy of the mod list and the load order. The mods in the mods folder stay.")).small().color(theme::p().weak));
                ui.horizontal(|ui| {
                    if ui.add(theme::button(theme::Kind::Regular, "Delete oldest")).clicked() {
                        answer = Some(true);
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Don't delete")).clicked() {
                        answer = Some(false);
                    }
                });
            });
        if let Some(delete) = answer {
            self.answer_backup_cut(delete);
        } else if !open {
            self.backup_cut = None;
            self.message = Some(("The backup cap was left as it is. Nothing was deleted.".into(), false));
        }
    }

    fn answer_backup_cut(&mut self, delete: bool) {
        let Some(n) = self.backup_cut.take() else { return };
        if !delete {
            self.message = Some(("The backup cap was left as it is. Nothing was deleted.".into(), false));
            return;
        }
        let Some(home) = self.home.clone() else { return };
        let extra = plugin_backups(&home).len().saturating_sub(n as usize);
        match write_backup_max(&home, n) {
            Ok(()) => {
                self.backup_max = n;
                self.set_launcher_key("PluginBackups", &n.to_string());
                prune_plugin_backups(&home, n);
                self.backup_pick = self.backup_pick.take().filter(|pick| plugin_backups(&home).iter().any(|p| backup_label(p) == *pick));
                self.message = Some((format!("Deleted {extra} oldest backups. At most {n} are kept. The mods were not removed."), false));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }


    /// The start's Custom… window (#4288): a mod's own start quest and intro film, for a start
    /// that is neither TTW's nor the base game's. OK puts them on the NVForever.ini card, whose
    /// Save writes them (#4313); Cancel, Escape or a click outside leaves the card as it was.
    fn start_custom_window(&mut self, ctx: &egui::Context) {
        let Some(draft) = self.start_custom.as_mut() else { return };
        let mut done = None;
        let modal = egui::Modal::new(egui::Id::unique("start-custom")).frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20))).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new("Custom start").size(20.0).strong().color(theme::p().accent_text));
            ui.label(RichText::new("For a mod whose install guide gives its own start quest or intro film.").small().color(theme::p().weak));
            ui.add_space(8.0);
            egui::Grid::new("start_custom_fields").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                ui.label("Start quest");
                ui.add(theme::text_line(&mut draft.quest).hint_text("FormID or editor ID; 00102037 is New Vegas").desired_width(300.0));
                ui.end_row();
                ui.label("Intro film");
                ui.add_enabled(!draft.no_film, theme::text_line(&mut draft.film).hint_text(r"a .bik file in Data\Video").desired_width(300.0));
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut draft.no_film, "No intro film");
                ui.end_row();
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.add(gold_button("OK", true)).clicked() {
                    done = Some(true);
                }
                if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                    done = Some(false);
                }
            });
        });
        if modal.should_close() && done.is_none() {
            done = Some(false);
        }
        match done {
            Some(true) => self.ini.start = self.start_custom.take().unwrap_or_default(),
            Some(false) => self.start_custom = None,
            None => {}
        }
    }

    fn save_mods(&mut self) -> Result<(), String> {
        // The live plugins.txt is written here. A dated backup is only made when the
        // player presses Save backup. Turning a mod on or off does not make one.
        let (Some(home), Some(list)) = (&self.home, &self.mods) else { return Err("no plugin list".into()) };
        let path = home.plugins_file();
        let body = list.to_text();
        guard_write(&path, self.game().as_ref()).map_err(|e| e.to_string())?;
        write_whole(&path, body.as_bytes()).map_err(|e| e.to_string())?;
        self.plugins_file_missing = false;
        self.plugins_file_read_error = false;
        self.write_mod_order()
    }

    fn game_folders() -> Vec<(PathBuf, &'static str)> {
        fn add_game(path: &Path, store: &'static str, found: &mut Vec<(PathBuf, &'static str)>, seen: &mut HashSet<PathBuf>) {
            if GameInstall::open(path).is_err() {
                return;
            }
            let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            if seen.insert(key) {
                found.push((path.to_path_buf(), store));
            }
        }
        fn consider(path: &Path, store: &'static str, found: &mut Vec<(PathBuf, &'static str)>, seen: &mut HashSet<PathBuf>) {
            if !path.is_dir() {
                return;
            }
            if GameInstall::open(path).is_ok() {
                add_game(path, store, found, seen);
                return;
            }
            let Ok(rd) = std::fs::read_dir(path) else { return };
            for entry in rd.flatten() {
                let child = entry.path();
                if child.is_dir() {
                    add_game(&child, store, found, seen);
                }
            }
        }
        fn paths_in_json(text: &str) -> Vec<PathBuf> {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
            fn walk(value: &serde_json::Value, out: &mut Vec<PathBuf>) {
                match value {
                    serde_json::Value::Object(map) => {
                        for key in ["install_path", "installPath", "install_dir"] {
                            if let Some(serde_json::Value::String(path)) = map.get(key) {
                                if !path.is_empty() {
                                    out.push(PathBuf::from(path));
                                }
                            }
                        }
                        for child in map.values() {
                            walk(child, out);
                        }
                    }
                    serde_json::Value::Array(items) => {
                        for child in items {
                            walk(child, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut out = Vec::new();
            walk(&value, &mut out);
            out
        }
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        let Some(home_os) = std::env::var_os("HOME") else { return found };
        let home = PathBuf::from(home_os);
        let mut parents: Vec<(PathBuf, &'static str)> = Vec::new();
        for rel in [".steam/steam", ".local/share/Steam", ".var/app/com.valvesoftware.Steam/data/Steam"] {
            let steam = home.join(rel);
            if !steam.is_dir() {
                continue;
            }
            parents.push((steam.join("steamapps/common"), "Steam"));
            if let Ok(text) = std::fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")) {
                for line in text.lines() {
                    let Some(rest) = line.trim().strip_prefix("\"path\"") else { continue };
                    let rest = rest.trim().trim_matches('"');
                    if !rest.is_empty() {
                        parents.push((PathBuf::from(rest).join("steamapps/common"), "Steam"));
                    }
                }
            }
        }
        for rel in ["GOG Games", ".wine/drive_c/GOG Games", ".wine/drive_c/Program Files (x86)/GOG Galaxy/Games"] {
            parents.push((home.join(rel), "GOG"));
        }
        for rel in [".wine/drive_c/Program Files/Epic Games", ".wine/drive_c/Program Files (x86)/Epic Games"] {
            parents.push((home.join(rel), "Epic"));
        }
        for rel in ["Games", "Games/Heroic"] {
            let root = home.join(rel);
            let Ok(rd) = std::fs::read_dir(&root) else { continue };
            for entry in rd.flatten() {
                let child = entry.path();
                if !child.is_dir() {
                    continue;
                }
                let store = match child.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase() {
                    n if n.contains("epic") => "Epic",
                    n if n.contains("gog") => "GOG",
                    n if n.contains("steam") => "Steam",
                    _ => "Heroic",
                };
                parents.push((child, store));
            }
        }
        for (rel, store) in [
            (".config/legendary/installed.json", "Epic"),
            (".config/heroic/legendaryConfig/legendary/installed.json", "Epic"),
            (".var/app/com.heroicgameslauncher.hgl/config/heroic/legendaryConfig/legendary/installed.json", "Epic"),
            (".config/heroic/gog_store/installed.json", "GOG"),
            (".var/app/com.heroicgameslauncher.hgl/config/heroic/gog_store/installed.json", "GOG"),
            (".config/minigalaxy/config.json", "GOG"),
        ] {
            if let Ok(text) = std::fs::read_to_string(home.join(rel)) {
                for folder in paths_in_json(&text) {
                    parents.push((folder, store));
                }
            }
        }
        for (parent, store) in parents {
            consider(&parent, store, &mut found, &mut seen);
        }
        found
    }

    fn game_page(&mut self, ui: &mut egui::Ui) {
        skin_paint::heading(ui, "Game folder");
        ui.label(RichText::new("Your Fallout: New Vegas folder, the one holding Data. NVForever only reads it.").small().color(theme::p().weak));
        ui.add_space(8.0);
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // Browse… and Save everywhere; Find game folder off Windows too.
                let reserve = if cfg!(windows) { 190.0 } else { 450.0 };
                ui.add(theme::text_line(&mut self.game_edit).desired_width(ui.available_width() - reserve));
                if ui.add(theme::button(theme::Kind::Regular, "Browse…")).clicked() {
                    if cfg!(windows) {
                        if let Some(d) = pick_folder("Your Fallout: New Vegas folder") {
                            self.game_edit = d.display().to_string();
                        }
                    } else {
                        self.ask_path(PathBox::new("Your Fallout: New Vegas folder", PathKind::Folder, PathFor::GameFolder).with_text(&self.game_edit));
                    }
                }
                if !cfg!(windows) && ui.add(theme::button(theme::Kind::Regular, "Find game folder")).clicked() {
                    match Self::game_folders().as_slice() {
                        [] => self.message = Some(("No Fallout: New Vegas folder in Steam, GOG, or Epic.".into(), true)),
                        [one] => {
                            self.game_edit = one.0.display().to_string();
                            self.message = Some((format!("Filled in {} from {}.", one.0.display(), one.1), false));
                        }
                        many => {
                            let pick = many.iter().find(|p| {
                                p.0.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                                    let n = n.to_ascii_lowercase();
                                    n.contains("vegas") || n.contains("fallout")
                                })
                            }).unwrap_or(&many[0]);
                            self.game_edit = pick.0.display().to_string();
                            self.message = Some((format!("Found {}. Filled in {} from {}.", many.len(), pick.0.display(), pick.1), false));
                        }
                    }
                }
                if ui.add(theme::button(theme::Kind::Regular, RichText::new("Save").strong())).clicked() {
                    self.save_game_folder();
                }
            });
            match GameInstall::open(self.game_edit.trim()) {
                Ok(g) => {
                    let missing = g.missing_files();
                    if missing.is_empty() {
                        ui.label(RichText::new("Every game file NVForever needs is there.").color(theme::p().good));
                    } else {
                        ui.label(RichText::new(format!("Missing from Data: {}", missing.join(", "))).color(theme::p().bad));
                    }
                    let addons = g.addon_masters();
                    ui.label(RichText::new(format!("Add-ons found: {}", if addons.is_empty() { "none".to_string() } else { addons.join(", ") })).small().color(theme::p().weak));
                }
                Err(e) if !self.game_edit.trim().is_empty() => {
                    ui.label(RichText::new(e.to_string()).color(theme::p().bad));
                }
                Err(_) => {}
            }
        });
        let section_gap = if skin_paint::metrics(ui).is_some() { 12.0 } else { 4.0 };
        ui.add_space(section_gap);
        skin_paint::section(ui, "PROGRAM");
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            control_row(ui, |ui| {
                match &self.exe {
                    // The mount path goes away at exit: name the AppImage file instead (#6630).
                    Some(p) => match (&self.appimage, &self.appimage_mount) {
                        (Some(update::AppImage::Mounted(f)), Some(m)) if in_tree(p, m) => ui.label(format!("Starts the game inside {}", f.display())),
                        _ => ui.label(format!("Starts {}", p.display())),
                    },
                    None => skin_paint::warning(ui, &format!("{} was not found beside the launcher.", launch::GAME_EXE)),
                };
                if ui.add(theme::button(theme::Kind::Regular, "Choose the game program…")).clicked() {
                    if cfg!(windows) {
                        if let Some(f) = pick_file("nvforever") {
                            self.set_launcher_key("Exe", &f.display().to_string());
                        }
                    } else {
                        // The AppImage's own game is not offered: its mount path cannot be stored.
                        let stored = self.exe.as_ref().filter(|p| mounted_exe_refusal(p, self.appimage_mount.as_deref()).is_none());
                        let shown = stored.map(|p| p.display().to_string()).unwrap_or_default();
                        self.ask_path(PathBox::new("Game program", PathKind::File, PathFor::LauncherExe).with_text(&shown));
                    }
                }
            });
        });
        ui.add_space(section_gap);
        skin_paint::section(ui, "NVFOREVER.INI");
        self.ini_card(ui);
        ui.add_space(section_gap);
        skin_paint::section(ui, "VERSION");
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            let ver_text = format!("NVForever {}", shown_version(version()));
            if Channel::this() == Channel::Nightly {
                ui.label(RichText::new(ver_text).strong().color(theme::p().accent_text)).on_hover_text(NIGHTLY_HOVER);
            } else {
                ui.label(ver_text);
            }
            self.channel_row(ui);
            let install = self.place();
            let kept = install.as_ref().ok().and_then(|p| p.previous_version(version()));
            match (&install, kept) {
                (Ok(place), Some(v)) => {
                    let busy = !matches!(self.upd, Upd::Idle | Upd::Failed(_));
                    let b = ui.add_enabled(!busy, theme::button(theme::Kind::Regular, format!("Roll back to {}", shown_version(&v))));
                    if b.on_hover_text("Put the version the last update replaced back (this one is kept in its place). Saves, settings and mods are not touched.").clicked() {
                        self.roll_back(place.clone(), ui.ctx());
                    }
                }
                (Ok(_), None) => {
                    ui.label(RichText::new("No earlier version is kept: an update keeps the one it replaces, to roll back to.").small().color(theme::p().weak));
                }
                (Err(e), _) => {
                    ui.label(RichText::new(format!("Updates: {e}")).small().color(theme::p().weak));
                }
            }
            if Channel::this() == Channel::Nightly && install.is_ok() {
                let busy = !matches!(self.upd, Upd::Idle | Upd::Failed(_));
                let b = ui.add_enabled(!busy, theme::button(theme::Kind::Regular, "Choose a nightly…"));
                if b.on_hover_text("Any nightly still published (the newest 7): download it and run it in place of this one.").clicked() {
                    self.open_pick();
                }
            }
        });
        ui.add_space(section_gap);
        skin_paint::section(ui, "HOME FOLDER");
        self.home_card(ui);
        ui.add_space(section_gap);
        skin_paint::section(ui, "FOLDERS");
        if let Some(h) = self.home.clone() {
            ui.horizontal_wrapped(|ui| {
                for (name, dir) in [("Saves", h.saves()), ("Logs", h.logs()), ("Screenshots", h.screenshots()), ("Settings", h.root.clone())] {
                    if ui.add(theme::button(theme::Kind::Regular, name)).clicked() {
                        let _ = std::fs::create_dir_all(&dir);
                        launch::open_folder(&dir);
                    }
                }
            });
        }
        // The profile row is on the Mods page's Profile tab (#4659); the new game's start is in
        // the NVForever.ini card above (#4313).
    }

    /// The Home folder row (#6080): where NVForever's settings, load order, saves, logs, mods
    /// and screenshots are, where that comes from, and Change… / Reset to default.
    fn home_card(&mut self, ui: &mut egui::Ui) {
        let Some(choice) = fnv_install::home_location::current() else {
            card(ui, |ui| {
                ui.label(RichText::new("No home folder could be found for this user.").color(theme::p().bad));
            });
            return;
        };
        let busy = self.home_job.is_some();
        let mut act: Option<HomeAct> = None;
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Where NVForever keeps its settings, load order, saves, logs, mods and screenshots.").small().color(theme::p().weak));
            if let Some(m) = home_folder::missing_line(&choice) {
                ui.label(RichText::new(m).color(theme::p().bad));
            }
            let env = choice.source == fnv_install::home_location::HomeSource::Env;
            control_row(ui, |ui| {
                ui.label(home_folder::source_line(&choice));
                if ui.add_enabled(!env && !busy, theme::button(theme::Kind::Regular, "Change…")).clicked() {
                    act = Some(HomeAct::Change);
                }
                let reset = choice.source == fnv_install::home_location::HomeSource::Chosen || choice.missing.is_some();
                if ui.add_enabled(!env && !busy && reset, theme::button(theme::Kind::Regular, "Reset to default")).clicked() {
                    act = Some(HomeAct::Reset);
                }
            });
            if let Some((to, _)) = &self.home_job {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Moving the home folder to {}…", to.display()));
                });
            }
            if let Some(p) = &mut self.home_pending {
                ui.add_space(6.0);
                ui.label(RichText::new(format!("Move the home folder to {}?", p.to.display())).strong());
                ui.radio_value(&mut p.copy, true, "Copy my settings, load order, saves and mods there (files already there are kept; the old folder is left as it is)");
                ui.radio_value(&mut p.copy, false, "Start empty there");
                ui.horizontal(|ui| {
                    if ui.add_enabled(!busy, theme::button(theme::Kind::Regular, RichText::new("Move").strong())).clicked() {
                        act = Some(HomeAct::Move);
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                        act = Some(HomeAct::Cancel);
                    }
                });
                ui.label(RichText::new("The launcher starts again on the new folder when the move is done.").small().color(theme::p().weak));
            }
        });
        match act {
            Some(HomeAct::Change) => {
                if cfg!(windows) {
                    if let Some(d) = pick_folder("NVForever's home folder") {
                        self.home_pending = Some(home_folder::Pending { to: d, copy: true });
                    }
                } else {
                    let shown = choice.root.display().to_string();
                    self.ask_path(PathBox::new("NVForever's home folder", PathKind::Folder, PathFor::HomeFolder).with_text(&shown));
                }
            }
            Some(HomeAct::Reset) if choice.source == fnv_install::home_location::HomeSource::Chosen => {
                // Back to the default is a move like any other: copy or start empty there.
                match fnv_install::home_location::default_home() {
                    Some(d) => self.home_pending = Some(home_folder::Pending { to: d, copy: true }),
                    None => self.message = Some(("No default home folder could be found for this user.".into(), true)),
                }
            }
            Some(HomeAct::Reset) => {
                // The chosen folder is gone and the default is in use already: forget the choice.
                let r = fnv_install::home_location::location_file()
                    .ok_or_else(|| "no local data folder".to_string())
                    .and_then(|f| fnv_install::home_location::store_choice(&f, None, None).map_err(|e| e.to_string()));
                self.message = Some(match r {
                    Ok(()) => ("The home folder is back to the default.".into(), false),
                    Err(e) => (format!("The home folder could not be reset: {e}"), true),
                });
            }
            Some(HomeAct::Move) => self.begin_home_move(&choice, ui.ctx()),
            Some(HomeAct::Cancel) => self.home_pending = None,
            None => {}
        }
    }

    /// Checks the pending move and starts its copy (#6080).
    fn begin_home_move(&mut self, choice: &fnv_install::home_location::HomeChoice, ctx: &egui::Context) {
        let Some(p) = self.home_pending.clone() else { return };
        let running = self.running() || self.install_running();
        let game = self.game();
        if let Some(why) = home_folder::refusal(&p.to, choice, game.as_ref(), running) {
            self.message = Some((why, true));
            return;
        }
        let c = ctx.clone();
        match home_folder::start(choice.root.clone(), p.clone(), game, move || c.request_repaint()) {
            Ok(rx) => {
                self.home_pending = None;
                self.home_job = Some((p.to, rx));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    /// A finished home move: say how it went, and start the launcher again on the new home.
    fn poll_home_move(&mut self, ctx: &egui::Context) {
        let Some((to, rx)) = &self.home_job else { return };
        let Ok(r) = rx.try_recv() else { return };
        let to = to.clone();
        self.home_job = None;
        match r {
            Ok(report) => {
                self.message = Some((home_folder::done_line(&to, &report), false));
                let again = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg(home_folder::MOVED_ARG).spawn().map(|_| ()));
                match again {
                    Ok(()) => self.close_self(ctx, "The launcher has started again on the new home folder, so this one closes.", true),
                    Err(e) => self.message = Some((format!("{} Start the launcher again to use it ({e}).", home_folder::done_line(&to, &report)), false)),
                }
            }
            Err(e) => self.message = Some((format!("The home folder was not moved: {e}. The current one is still in use."), true)),
        }
    }

    fn save_game_folder(&mut self) {
        let dir = PathBuf::from(self.game_edit.trim());
        let r = match GameInstall::open(&dir) {
            Ok(_) => self.write_ini(|t| {
                Config {
                    game_dir: Some(dir.clone()),
                    ..Config::default()
                }
                .to_ini(&t)
            }),
            Err(e) => Err(e.to_string()),
        };
        // The NVForever.ini card's changes not saved yet stay, as its Save keeps this box's.
        let pending = self.ini.clone();
        let ok = r.is_ok();
        self.after_write(r, Some("Game folder saved."));
        if ok {
            self.ini = pending;
        }
    }
}

/// The folder the launcher runs from.
fn launcher_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe.parent().ok_or("the launcher's folder is unknown")?.to_path_buf())
}

/// The folder the launcher runs from, when the updater may change it ([`update::check_install`]).
fn install_dir(game: Option<&GameInstall>) -> Result<PathBuf, String> {
    let dir = launcher_dir()?;
    update::check_install(&dir, game)?;
    Ok(dir)
}

fn megabytes(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

/// Why the Stable / Nightly switch is off in an unpacked AppImage (docs/linux-appimage.md).
const EXTRACTED_NO_NIGHTLY: &str = "An unpacked AppImage cannot switch. The AppImage file and the .tar.gz from the release page can; all use the same settings and mods.";

/// Where the first nightly goes, in words for the switch's window.
fn nightly_place(here: &chan::Here) -> String {
    let place = match &here.image {
        Some(_) => format!("The nightly is not an AppImage: it is unpacked into {}, and the AppImage stays as it is.", here.nightly().display()),
        None => "The nightly is installed beside this one, in its own folder; Stable stays as it is.".into(),
    };
    format!("{place} You can switch back on this page at any time. Its saves are kept apart from Stable's. Settings and mods are shared.")
}

/// Hover text on the version label in a nightly build (docs/design/nightly-channel.md §7).
const NIGHTLY_HOVER: &str = "An experimental build of the newest code, made every day and checked only by the automatic tests.";

/// The version label at the left of the bottom bar: muted on Stable, accented with a hover
/// explanation on Nightly (docs/design/nightly-channel.md §7).
fn bottom_version(ui: &mut egui::Ui, ground: &str, bar_h: f32, ver: &str, channel: Channel) -> egui::Response {
    let p = theme::p();
    let wish = if channel == Channel::Nightly { p.accent_text } else { p.weak };
    let resp = skin_paint::words(ui, ground, p.panel, wish, p.text, |ui, ink| {
        ui.label(RichText::new(shown_version(ver)).size((bar_h * 0.42).clamp(10.0, 22.0)).strong().color(ink))
    });
    if channel == Channel::Nightly {
        resp.on_hover_text(NIGHTLY_HOVER)
    } else {
        resp
    }
}

// ---- The Stable / Nightly switch (crate::channel, docs/design/nightly-channel.md §5-§7) ----

impl App {
    /// Where this launcher and the other build are, when it is a release the switch can work with.
    fn here(&self) -> Result<chan::Here, String> {
        let dir = match &self.appimage {
            // Its programs are a read-only mount; the nightly goes elsewhere.
            Some(update::AppImage::Mounted(_)) => launcher_dir()?,
            _ => install_dir(self.game().as_ref())?,
        };
        chan::Here::new(dir, self.appimage.as_ref())
    }

    /// The Version card's Build row: Stable / Nightly (experimental), and Remove Nightly.
    fn channel_row(&mut self, ui: &mut egui::Ui) {
        let this = Channel::this();
        let here = self.here();
        let nightly_installed = this == Channel::Stable && here.as_ref().is_ok_and(|h| chan::installed(&h.nightly()));
        let busy = !matches!(self.upd, Upd::Idle | Upd::Failed(_));
        ui.horizontal(|ui| {
            ui.label("Build:");
            ui.add_enabled_ui(here.is_ok() && !busy, |ui| {
                let mut pick = this;
                ui.radio_value(&mut pick, Channel::Stable, "Stable");
                ui.radio_value(&mut pick, Channel::Nightly, "Nightly (experimental)")
                    .on_hover_text("The newest code, built every day. It may crash or break saves; its saves are kept apart from Stable's.");
                if pick != this {
                    if pick == Channel::Nightly && !nightly_installed {
                        self.open_switch(ui.ctx());
                    } else {
                        self.switch_channel(pick, ui.ctx());
                    }
                }
            });
        });
        if let Err(e) = &here {
            // An unpacked AppImage says why it does not switch; why it does not update stands below.
            let extracted = matches!(self.appimage, Some(update::AppImage::Extracted(_)));
            let why = if extracted { EXTRACTED_NO_NIGHTLY } else { e.as_str() };
            ui.label(RichText::new(format!("Switching builds: {why}")).small().color(theme::p().weak));
        }
        if nightly_installed {
            let b = ui.add_enabled(!busy, theme::button(theme::Kind::Regular, "Remove Nightly"));
            if b.on_hover_text(if cfg!(windows) { "Delete the nightly build and its cache. Its saves stay in saves\\Nightly." } else { "Delete the nightly build and its cache. Its saves stay in saves/Nightly." }).clicked() {
                self.remove_nightly_ask = true;
            }
        }
    }

    /// Write `[Launcher] Channel` and restart into that channel's launcher (installed).
    fn switch_channel(&mut self, to: Channel, ctx: &egui::Context) {
        if self.running() {
            self.message = Some(("Close the game first, then switch builds.".into(), true));
            return;
        }
        let here = match self.here() {
            Ok(h) => h,
            Err(e) => {
                self.message = Some((e, true));
                return;
            }
        };
        let Some(build) = here.other().filter(chan::Build::installed) else {
            self.message = Some((here.why_not(to), true));
            return;
        };
        // Without the note the nightly could not come back to the AppImage.
        let r = here.remember().and_then(|()| self.write_ini(|t| ini_set(&t, LAUNCHER, chan::KEY, to.ini_value())));
        if let Err(e) = r {
            self.message = Some((format!("The switch could not be saved: {e}"), true));
            return;
        }
        const WHY: &str = "The other build's launcher is open, so this one closes.";
        match &build {
            chan::Build::Folder(dir) if !here.with_appimage() => match self.restart_launcher(dir, chan::HANDOFF_ARG) {
                Ok(()) => self.close_self(ctx, WHY, true),
                Err(e) => self.message = Some((format!("Switched; start the launcher in {} ({e}).", dir.display()), true)),
            },
            // From the AppImage or to it: watched, as after the AppImage's own update.
            _ => {
                self.inbox = None;
                match update::start(&build.program(), [chan::HANDOFF_ARG]) {
                    Ok(child) => {
                        self.started = Some(Started { child, at: std::time::Instant::now(), what: Starting::Switched(to), why: WHY });
                        self.upd = Upd::Starting;
                        ctx.request_repaint();
                    }
                    Err(e) => self.switch_failed(to, &e.to_string()),
                }
            }
        }
    }

    /// The other build does not start here: the INI asks for this one again, and this window
    /// goes on.
    fn switch_failed(&mut self, to: Channel, e: &str) {
        self.inbox = self.home.as_ref().and_then(crate::protocol::reacquire);
        self.upd = Upd::Idle;
        let this = Channel::this().ini_value();
        let back = self.write_ini(|t| ini_set(&t, LAUNCHER, chan::KEY, this));
        self.message = Some((
            match back {
                Ok(()) => format!("The {} build did not start ({e}), so this is still {this}.", to.ini_value()),
                Err(b) => format!("The {} build did not start ({e}), and the switch could not be undone ({b}).", to.ini_value()),
            },
            true,
        ));
    }

    /// The first switch to Nightly: open its dialog and look up the newest nightly.
    fn open_switch(&mut self, ctx: &egui::Context) {
        self.switch_open = true;
        self.upd_open = false;
        if self.nightly_latest.is_none() && self.nightly_rx.is_none() {
            self.nightly_error = None;
            let (tx, rx) = channel();
            let c = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(news::fetch_nightly_latest());
                c.request_repaint();
            });
            self.nightly_rx = Some(rx);
        }
    }

    /// The first switch's dialog: what nightlies are, the saves copy, the size, Install / Cancel,
    /// then the download's progress (the updater's, into [`chan::Here::nightly`]).
    fn switch_window(&mut self, ctx: &egui::Context) {
        if !self.switch_open {
            return;
        }
        let mut open = true;
        let width = (ctx.content_rect().width() - 160.0).clamp(320.0, 560.0);
        let modal = egui::Modal::new(egui::Id::unique("nightly-switch")).frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20))).show(ctx, |ui| {
                ui.set_width(width);
                ui.label(RichText::new("Nightly build").size(20.0).strong().color(theme::p().accent_text));
                ui.label(RichText::new("Experimental: built every day from the newest code.").small().color(theme::p().weak));
                ui.add_space(8.0);
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 8.0);
                ui.label("Nightly builds are made every day from the newest code. They are checked only by the automatic tests, not played through, so they may crash or break saves.");
                if let Ok(here) = self.here() {
                    ui.label(nightly_place(&here));
                }
                let latest = self.nightly_latest.clone();
                let size = latest.as_ref().and_then(|l| update::target().and_then(|t| update::choose_asset(&l.assets, &l.tag, t))).map(|(a, _)| a.size);
                match (&latest, &self.nightly_error) {
                    (Some(l), _) => {
                        ui.label(RichText::new(format!("{}{}", shown_version(&l.version), size.map_or(String::new(), |s| format!(" · download {}", megabytes(s))))).strong());
                    }
                    (None, Some(e)) => {
                        ui.label(RichText::new(e.clone()).color(theme::p().bad));
                    }
                    (None, None) => {
                        ui.add(egui::Spinner::new());
                    }
                }
                match &self.upd {
                    Upd::Idle => {
                        ui.checkbox(&mut self.switch_copy_saves, "Copy my saves to Nightly (the originals stay where they are)");
                        ui.horizontal(|ui| {
                            let ready = latest.is_some() && size.is_some();
                            if ui.add_enabled(ready, gold_button("Install", ready)).clicked() {
                                self.upd_new_nightly = true;
                                self.start_update(ui.ctx());
                            }
                            if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                                self.switch_open = false;
                            }
                        });
                    }
                    Upd::Working { phase, done, total } => {
                        let (phase, done, total) = (*phase, *done, *total);
                        let bar = if phase == Phase::Downloading && total > 0 {
                            egui::ProgressBar::new(done as f32 / total as f32).text(format!("{} {} of {}", phase.words(), megabytes(done), megabytes(total)))
                        } else {
                            egui::ProgressBar::new(0.0).animate(true).text(phase.words())
                        };
                        ui.add(bar);
                        if phase == Phase::Downloading && ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                            self.upd_cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    Upd::Ready(_) => {
                        ui.label(RichText::new("Downloaded. It installs as soon as the game is closed.").color(theme::p().good));
                    }
                    Upd::Installing | Upd::Starting | Upd::Closing => {
                        ui.add(egui::ProgressBar::new(1.0).animate(true).text(Phase::Installing.words()));
                    }
                    Upd::Failed(e) => {
                        ui.label(RichText::new(format!("The nightly was not installed: {e}")).color(theme::p().bad));
                        if ui.add(theme::button(theme::Kind::Regular, "Close")).clicked() {
                            self.switch_open = false;
                        }
                    }
                }
            });
        if modal.should_close() {
            open = false;
        }
        if !open {
            self.switch_open = false;
        }
        if !self.switch_open && self.upd_new_nightly && matches!(self.upd, Upd::Working { .. }) {
            // Closed while downloading: stop it.
            self.upd_cancel.store(true, Ordering::Relaxed);
        }
        if !self.switch_open && matches!(self.upd, Upd::Failed(_) | Upd::Idle) && self.upd_new_nightly {
            self.upd_new_nightly = false;
            self.upd = Upd::Idle;
        }
    }

    /// Remove Nightly's question, then the removal: the nightly folder and its cache. Its saves
    /// stay (§5).
    fn remove_nightly_window(&mut self, ctx: &egui::Context) {
        if !self.remove_nightly_ask {
            return;
        }
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("nightly-remove")).frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20))).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new("Remove Nightly").size(20.0).strong().color(theme::p().accent_text));
                ui.label(RichText::new("Its saves stay in the saves folder's Nightly folder.").small().color(theme::p().weak));
                ui.add_space(8.0);
                ui.label("Delete the nightly build and its cache?");
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.add(gold_button("Remove", true)).clicked() {
                        answer = Some(true);
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                        answer = Some(false);
                    }
                });
            });
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        match answer {
            Some(true) => {
                self.remove_nightly_ask = false;
                self.remove_nightly();
            }
            Some(false) => self.remove_nightly_ask = false,
            None => {}
        }
    }

    /// The nightly picker (#8081): fetch the published nightlies and open the window.
    fn open_pick(&mut self) {
        self.pick_open = true;
        if self.pick_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(news::fetch_nightly_list());
        });
        self.pick_rx = Some(rx);
        self.pick_list = None;
    }

    /// Every nightly still published, newest first: this one marked, the one kept on disk rolled
    /// back to at once, any other downloaded and installed through the update dialog (the
    /// version it replaces is kept, as an update keeps it).
    fn pick_window(&mut self, ctx: &egui::Context) {
        if !self.pick_open {
            return;
        }
        if let Some(r) = self.pick_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.pick_rx = None;
            self.pick_list = Some(r);
        }
        let install = self.place();
        let kept = install.as_ref().ok().and_then(|p| p.previous_version(version()));
        let mut open = true;
        let mut chosen: Option<news::Latest> = None;
        let mut back = false;
        let modal = egui::Modal::new(egui::Id::unique("nightly-pick")).frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20))).show(ctx, |ui| {
                ui.set_width(440.0);
                ui.label(RichText::new("Choose a nightly").size(20.0).strong().color(theme::p().accent_text));
                ui.label(RichText::new("The nightlies still published, newest first.").small().color(theme::p().weak));
                ui.add_space(8.0);
                ui.label("Your saves, settings and mods are not touched, and the one you run now is kept, to roll back to.");
                ui.add_space(8.0);
                match &self.pick_list {
                    None => {
                        ui.add(egui::Spinner::new());
                        ctx.request_repaint_after(std::time::Duration::from_millis(200));
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(format!("The list could not be fetched: {e}")).color(theme::p().bad));
                    }
                    Some(Ok(list)) if list.is_empty() => {
                        ui.label(RichText::new("No nightly is published yet.").color(theme::p().weak));
                    }
                    Some(Ok(list)) => {
                        egui::Grid::new("nightly-pick").num_columns(3).spacing([16.0, 8.0]).show(ui, |ui| {
                            for l in list {
                                ui.label(shown_version(&l.version));
                                ui.label(RichText::new(&l.version).small().monospace().color(theme::p().weak));
                                if l.version == version() {
                                    ui.label(RichText::new("Running now").small().color(theme::p().good));
                                } else if kept.as_deref() == Some(l.version.as_str()) {
                                    if ui.add(theme::button(theme::Kind::Regular, "Roll back")).on_hover_text("Kept on this computer: no download.").clicked() {
                                        back = true;
                                    }
                                } else if ui.add(theme::button(theme::Kind::Regular, "Install")).clicked() {
                                    chosen = Some(l.clone());
                                }
                                ui.end_row();
                            }
                        });
                    }
                }
                ui.add_space(12.0);
                if ui.add(theme::button(theme::Kind::Regular, "Close")).clicked() {
                    open = false;
                }
            });
        if modal.should_close() {
            open = false;
        }
        if back {
            open = false;
            if let Ok(place) = install.clone() {
                self.roll_back(place, ctx);
            }
        }
        if let Some(l) = chosen {
            open = false;
            self.upd_pick = Some(l);
            self.upd = Upd::Idle;
            self.upd_open = true;
        }
        if !open {
            self.pick_open = false;
        }
    }

    fn remove_nightly(&mut self) {
        let game = self.game();
        if let Err(e) = self.here().and_then(|h| h.remove_nightly(self.home.as_ref(), game.as_ref())) {
            self.message = Some((e, true));
            return;
        }
        let r = self.write_ini(|t| ini_set(&t, LAUNCHER, chan::KEY, Channel::Stable.ini_value()));
        self.after_write(r, Some("Nightly removed. Its saves are still in the saves folder's Nightly folder."));
    }
}

// ---- The updater ----

impl App {
    /// What an update of this launcher replaces, when it may: the AppImage it runs from, else
    /// its folder.
    fn place(&self) -> Result<Place, String> {
        let game = self.game();
        match &self.image {
            Some(i) => i.check(game.as_ref()).map(|()| Place::Image(i.clone())),
            None => install_dir(game.as_ref()).map(Place::Folder),
        }
    }

    /// Download and check the newest release in the background.
    fn start_update(&mut self, ctx: &egui::Context) {
        // The first nightly downloads into the nightly's cache (§6), from the nightly repository.
        let latest = if self.upd_new_nightly { self.nightly_latest.clone() } else { self.upd_pick.clone().or_else(|| self.latest.clone()) };
        let home = self.home.as_ref().map(|h| if self.upd_new_nightly { h.for_channel(nvf_build::Channel::Nightly) } else { h.clone() });
        let (Some(latest), Some(home)) = (latest, home) else { return };
        // The first nightly is an archive unpacked into a folder, for the AppImage too.
        let place = if self.upd_new_nightly { self.here().map(|h| Place::Folder(h.nightly())) } else { self.place() };
        let place = match place {
            Ok(p) => p,
            Err(e) => {
                self.upd = Upd::Failed(e);
                return;
            }
        };
        let game = self.game();
        let (tx, rx) = channel();
        self.upd_cancel = Arc::new(AtomicBool::new(false));
        let (cancel, c) = (self.upd_cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let send = |m: Msg| {
                let _ = tx.send(m);
                c.request_repaint();
            };
            let r = update::prepare(&latest, &place, &home.cache(), game.as_ref(), &send, &cancel);
            send(Msg::Ready(r));
        });
        self.upd_rx = Some(rx);
        self.upd = Upd::Working { phase: Phase::Checking, done: 0, total: 0 };
    }

    fn start_install(&mut self, ctx: &egui::Context, ready: update::Ready) {
        let game = self.game();
        let place = if self.upd_new_nightly { self.here().map(|h| Place::Folder(h.nightly())) } else { self.place() };
        let place = match place {
            Ok(p) => p,
            Err(e) => {
                self.upd = Upd::Failed(e);
                return;
            }
        };
        let (tx, rx) = channel();
        let c = ctx.clone();
        if let (true, Place::Folder(dir)) = (self.upd_new_nightly, &place) {
            let dir = dir.clone();
            // The first nightly: into its own folder, then the saves copied if asked (§5, §6).
            let copy = self.switch_copy_saves.then(|| self.home.as_ref().map(|h| (h.for_channel(nvf_build::Channel::Stable).saves(), h.for_channel(nvf_build::Channel::Nightly).saves()))).flatten();
            std::thread::spawn(move || {
                let r = update::install_new(&dir, &ready, game.as_ref()).and_then(|v| match &copy {
                    Some((from, to)) => chan::copy_saves(from, to).map(|_| v).map_err(|e| format!("the nightly is installed, but the saves could not be copied: {e}")),
                    None => Ok(v),
                });
                let _ = tx.send(Msg::Installed(r));
                c.request_repaint();
            });
            self.upd_rx = Some(rx);
            self.upd = Upd::Installing;
            return;
        }
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Installed(place.install(&ready, version(), game.as_ref())));
            c.request_repaint();
        });
        self.upd_rx = Some(rx);
        self.upd = Upd::Installing;
    }

    fn roll_back(&mut self, place: Place, ctx: &egui::Context) {
        if self.running() {
            let first = if self.bench.is_some() { "Wait for the benchmark to finish" } else { "Close the game first" };
            self.message = Some((format!("{first}, then roll back."), true));
            return;
        }
        const WHY: &str = "The older version is back and its launcher is open, so this one closes.";
        match place.roll_back(version(), self.game().as_ref()) {
            Ok(v) => match &place {
                Place::Folder(dir) => match self.restart_launcher(dir, "--rolled-back") {
                    Ok(()) => self.close_self(ctx, WHY, true),
                    Err(e) => self.message = Some((format!("Rolled back to {}; start the launcher again ({e}).", shown_version(&v)), false)),
                },
                Place::Image(image) => {
                    self.start_image(image, &v, "--rolled-back", WHY);
                    self.watch_start(ctx);
                }
            },
            Err(e) => self.message = Some((format!("Roll back failed, nothing was changed: {e}"), true)),
        }
    }

    fn poll_update(&mut self, ctx: &egui::Context, running: bool) {
        self.watch_start(ctx);
        while let Some(m) = self.upd_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match m {
                Msg::Phase(p) => {
                    if let Upd::Working { phase, .. } = &mut self.upd {
                        *phase = p;
                    }
                }
                Msg::Bytes(n, t) => {
                    if let Upd::Working { done, total, .. } = &mut self.upd {
                        (*done, *total) = (n, t);
                    }
                }
                Msg::Ready(Ok(r)) => self.upd = Upd::Ready(r),
                Msg::Ready(Err(e)) => self.upd = Upd::Failed(e),
                Msg::Installed(Ok(_)) if self.upd_new_nightly => {
                    self.upd_rx = None;
                    self.upd_new_nightly = false;
                    self.upd = Upd::Idle;
                    self.switch_open = false;
                    self.switch_channel(Channel::Nightly, ctx);
                    return;
                }
                Msg::Installed(Ok(v)) => {
                    self.upd_rx = None;
                    const WHY: &str = "The update is in and the new launcher is open, so this one closes.";
                    if let Some(image) = self.image.clone() {
                        self.start_image(&image, &v, "--updated", WHY);
                        self.watch_start(ctx);
                        return;
                    }
                    let restarted = install_dir(self.game().as_ref()).and_then(|d| self.restart_launcher(&d, "--updated").map_err(|e| e.to_string()));
                    self.upd = Upd::installed(&restarted);
                    match restarted {
                        Ok(()) => self.close_self(ctx, WHY, true),
                        Err(e) => {
                            self.latest = None;
                            self.message = Some((format!("Updated to {}; start the launcher again ({e}).", shown_version(&v)), false));
                        }
                    }
                    return;
                }
                Msg::Installed(Err(e)) => self.upd = Upd::Failed(e),
            }
        }
        // The new launcher does not start while an install writes into the mods folder.
        if matches!(self.upd, Upd::Ready(_)) && !running && !self.install_running() {
            if let Upd::Ready(r) = std::mem::replace(&mut self.upd, Upd::Idle) {
                self.start_install(ctx, r);
            }
        }
    }

    /// The update dialog: what is new, Update now / Later, then the progress.
    fn update_window(&mut self, ctx: &egui::Context, running: bool) {
        if !self.upd_open {
            return;
        }
        let picked = self.upd_pick.is_some();
        let Some(l) = self.upd_pick.clone().or_else(|| self.latest.clone()) else { return };
        let size = update::download_of(&l, self.appimage.is_some()).map(|a| a.size);
        let mut open = true;
        // A set width (most of the launcher's, at most 760): a window left to size itself
        // shrinks to its text and wraps the notes into a narrow column.
        let width = (ctx.content_rect().width() - 160.0).clamp(320.0, 760.0);
        let notes_h = (ctx.viewport_rect().height() * 0.4).clamp(80.0, 320.0);
        egui::Window::new(format!("NVForever {}", shown_version(&l.version)))
            .collapsible(false)
            .resizable(false)
            .constrain(true)
            .min_width(width)
            .max_width(width)
            .max_height((ctx.viewport_rect().height() - 48.0).max(200.0))
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            // Room around the text and between the rows: the default window margin is tight.
            .frame(Frame::window(&ctx.global_style()).inner_margin(Margin::symmetric(24, 20)))
            // Our own heading and close button: egui's title bar does not reach across the
            // wider margin.
            .title_bar(false)
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("NVForever {}", shown_version(&l.version))).size(22.0).strong().color(theme::p().accent_text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(theme::button(theme::Kind::Regular, RichText::new("×").size(24.0).color(theme::p().weak)).frame(false)).on_hover_text("Close").clicked() {
                            open = false;
                        }
                    });
                });
                ui.separator();
                ui.add_space(4.0);
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 8.0);
                ui.spacing_mut().button_padding = Vec2::new(14.0, 6.0);
                let download = size.map_or(String::new(), |s| format!(" Download: {}.", megabytes(s)));
                if picked {
                    ui.label(format!("Run {} in place of {}.{download}", shown_version(&l.version), shown_version(version())));
                } else {
                    ui.label(format!("{} is out; this is {}.{download}", shown_version(&l.version), shown_version(version())));
                }
                if !l.notes.trim().is_empty() {
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(notes_h).auto_shrink([false, true]).show(ui, |ui| {
                        CommonMarkViewer::new().show(ui, &mut self.md, &l.notes);
                    });
                }
                ui.add_space(14.0);
                let install = match (&self.image, update::no_appimage(&l.assets, &shown_version(&l.version))) {
                    (Some(_), Some(none)) => Err(none),
                    _ => self.place(),
                };
                match &self.upd {
                    Upd::Idle => {
                        let note = match &install {
                            Ok(_) => "Your saves, settings and mods are not touched. The version you have now is kept, to roll back to from the Game folder page.".to_string(),
                            Err(e) => e.clone(),
                        };
                        ui.label(RichText::new(note).small().color(theme::p().weak));
                        ui.horizontal(|ui| {
                            let go = if picked { "Install it" } else { "Update now" };
                            if install.is_ok() && (ui.add(theme::button(theme::Kind::Regular, RichText::new(go).strong())).clicked() || (!picked && std::mem::take(&mut self.upd_auto))) {
                                self.start_update(ui.ctx());
                            }
                            if ui.add(theme::button(theme::Kind::Regular, "Later")).clicked() {
                                self.upd_open = false;
                            }
                            if ui.add(theme::button(theme::Kind::Regular, "Release page")).clicked() {
                                launch::open_url(&l.url);
                            }
                        });
                    }
                    Upd::Working { phase, done, total } => {
                        let (phase, done, total) = (*phase, *done, *total);
                        let bar = if phase == Phase::Downloading && total > 0 {
                            egui::ProgressBar::new(done as f32 / total as f32).text(format!("{} {} of {}", phase.words(), megabytes(done), megabytes(total)))
                        } else {
                            egui::ProgressBar::new(0.0).animate(true).text(phase.words())
                        };
                        ui.add(bar);
                        if phase == Phase::Downloading && ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                            self.upd_cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    Upd::Ready(_) => {
                        ui.label(RichText::new(match (running, self.bench.is_some()) {
                            (true, true) => "Downloaded. It installs as soon as the benchmark has finished.",
                            (true, false) => "Downloaded. It installs as soon as the game is closed.",
                            _ => "Downloaded.",
                        }).color(theme::p().good));
                    }
                    Upd::Installing | Upd::Starting | Upd::Closing => {
                        ui.add(egui::ProgressBar::new(1.0).animate(true).text(Phase::Installing.words()));
                    }
                    Upd::Failed(e) => {
                        ui.label(RichText::new(format!("The update did not go in: {e}")).color(theme::p().bad));
                        ui.label(RichText::new("Try again, or download it from the release page.").small().color(theme::p().weak));
                        ui.horizontal(|ui| {
                            if install.is_ok() && ui.add(theme::button(theme::Kind::Regular, "Try again")).clicked() {
                                self.start_update(ui.ctx());
                            }
                            if ui.add(theme::button(theme::Kind::Regular, "Release page")).clicked() {
                                launch::open_url(&l.url);
                            }
                        });
                    }
                }
            });
        // Closing the window while it works lets the download carry on; the Update button
        // shows it again.
        if !open {
            self.upd_open = false;
            if matches!(self.upd, Upd::Failed(_)) {
                self.upd = Upd::Idle;
            }
        }
        // A picked nightly not yet under way goes back to being the newest's dialog.
        if !self.upd_open && picked && matches!(self.upd, Upd::Idle) {
            self.upd_pick = None;
        }
    }
}

#[cfg(windows)]
fn pick_folder(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_folder()
}

#[cfg(windows)]
fn pick_file(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_file()
}

/// No picker library off Windows (Cargo.toml): the buttons start the desktop's file dialog
/// (`system_dialog.rs`), or open the path box (`path_box.rs`) when there is none.
#[cfg(not(windows))]
fn pick_folder(_: &str) -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
fn pick_file(_: &str) -> Option<PathBuf> {
    None
}

/// A save's place as the Continue button shows it: the cell's name when the save holds one
/// ("The Tops Presidential Suite"), else nothing. The game writes the cell's FULL name, else
/// its Editor ID (`StripFSGate`), else its worldspace and grid (`WastelandNV (-15, -13)`)
/// (`place_name` in engine/nvf-play/src/console.rs); the launcher has no data files to look
/// the last two up in, and an Editor ID is no name to show a player.
fn shown_place(location: &str) -> Option<&str> {
    let l = location.trim();
    let grid = l.ends_with(')') && l.rfind(" (").is_some_and(|i| l[i + 2..l.len() - 1].split(',').all(|n| n.trim().parse::<i32>().is_ok()));
    let editor_id = !l.contains(' ');
    (!l.is_empty() && !grid && !editor_id).then_some(l)
}

/// The gap a dragged row would drop into: the number of rows whose middle is above `y`
/// (0 = before the first row, `centers.len()` = after the last).
fn header_ok(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut head = [0u8; 4];
    std::io::Read::read_exact(&mut file, &mut head).is_ok() && &head == b"TES4"
}

/// A mod's tags moved to its new name, so a rename keeps them. Names are compared without
/// case; tags the new name already has are kept.
fn rekey_tags(all: &mut HashMap<String, Vec<String>>, from: &str, to: &str) {
    let (from, to) = (from.to_ascii_lowercase(), to.to_ascii_lowercase());
    if from == to {
        return;
    }
    if let Some(tags) = all.remove(&from) {
        all.entry(to).or_insert(tags);
    }
}

/// `body` cut after the paragraph that passes [`PREVIEW_CHARS`], unless `open`; whether it
/// was long enough to cut.
fn preview(body: &str, open: bool) -> (&str, bool) {
    if body.len() <= PREVIEW_CHARS {
        return (body, false);
    }
    // A byte count can fall inside a character (`·`, `—`); start at the next whole one.
    let from = (PREVIEW_CHARS..=body.len()).find(|&i| body.is_char_boundary(i)).unwrap_or(body.len());
    let at = body[from..].find("\n\n").map(|i| i + from);
    match at {
        Some(at) if !open => (&body[..at], true),
        Some(_) => (body, true),
        None => (body, false),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use super::mods::{fold_all, folded_below, move_group, reorder_mods};

    #[test]
    fn a_listed_mod_without_a_folder_keeps_its_row_and_a_new_folder_starts_off() {
        let root = std::env::temp_dir().join(format!("nvf-missing-rows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = fnv_install::EngineHome::new(&root);
        std::fs::create_dir_all(home.mods().join("Here")).unwrap();
        let seen = |home: &fnv_install::EngineHome| super::load_mod_rows(home).into_iter().map(|r| (r.name, r.on)).collect::<Vec<_>>();
        assert_eq!(seen(&home), [("Here".to_string(), true)], "no list yet: on");
        std::fs::write(root.join("mod-order.txt"), "+Here\r\n+Gone\r\n").unwrap();
        std::fs::create_dir_all(home.mods().join("Added")).unwrap();
        assert_eq!(seen(&home), [("Gone".to_string(), true), ("Here".to_string(), true), ("Added".to_string(), false)]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_rename_that_changes_only_the_case_is_refused() {
        let t = std::env::temp_dir().join(format!("nvf-app-rename-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(t.join("Some Mod")).unwrap();
        assert!(App::rename_mod_dir(&t, "Some Mod", "some mod").is_err());
        assert!(t.join("Some Mod").is_dir());
        // A real rename moves the folder.
        App::rename_mod_dir(&t, "Some Mod", "Other Mod").unwrap();
        assert!(t.join("Other Mod").is_dir() && !t.join("Some Mod").exists());
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn a_removed_tool_row_moves_the_rows_below_it_up() {
        assert_eq!(row_after_remove(0, 2), Some(0));
        assert_eq!(row_after_remove(2, 2), None);
        assert_eq!(row_after_remove(3, 2), Some(2));
        assert_eq!(row_after_remove(1, 0), Some(0));
    }

    #[test]
    fn mo2s_meta_ini_at_the_top_is_not_a_mod_file() {
        let t = std::env::temp_dir().join(format!("nvf-app-metaini-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(t.join("sound").join("fx")).unwrap();
        std::fs::create_dir_all(t.join("fomod")).unwrap();
        std::fs::write(t.join("meta.ini"), "[General]\n").unwrap();
        std::fs::write(t.join("sound").join("fx").join("meta.ini"), "").unwrap();
        std::fs::write(t.join("fomod").join("info.xml"), "").unwrap();
        std::fs::write(t.join("readme.txt"), "").unwrap();
        assert_eq!(mod_file_keys(&t), ["fomod/info.xml", "readme.txt", "sound/fx/meta.ini"]);
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn a_dot_folder_in_the_mods_folder_is_not_searched_for_mods() {
        let t = std::env::temp_dir().join(format!("nvf-app-dotdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let mods = t.join("mods");
        std::fs::create_dir_all(mods.join(crate::fomod::STAGING).join("Mod")).unwrap();
        let profile = t.join("profiles").join("Default");
        std::fs::create_dir_all(&profile).unwrap();
        assert_eq!(App::find_mod_dir(&profile, "Mod", Some(&mods)), None);
        std::fs::create_dir_all(mods.join("Group").join("Mod")).unwrap();
        assert_eq!(App::find_mod_dir(&profile, "Mod", Some(&mods)), Some(mods.join("Group").join("Mod")));
        let _ = std::fs::remove_dir_all(&t);
    }

    /// #7242 review: a `mod-order.txt` line left out as not a mod is logged only when its
    /// folder is in the mods folder (matched ignoring ASCII case), and only once.
    #[test]
    fn a_left_out_line_is_logged_only_when_its_folder_exists() {
        let t = std::env::temp_dir().join(format!("nvf-app-leftout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let mods = t.join("mods");
        std::fs::create_dir_all(mods.join("config")).unwrap();
        std::fs::create_dir_all(mods.join("MyMod")).unwrap();
        std::fs::write(mods.join("meshes"), b"").unwrap();
        let listed = "+Config\n+MyMod\n-Textures\n+Meshes\n";
        let none = HashSet::new();
        assert_eq!(App::left_out_folders(&mods, listed, &none), vec!["Config".to_string()]);
        let logged: HashSet<String> = ["config".to_string()].into();
        assert!(App::left_out_folders(&mods, listed, &logged).is_empty());
        assert!(App::left_out_folders(&t.join("no-mods"), listed, &none).is_empty());
        let _ = std::fs::remove_dir_all(&t);
    }

    /// Azza's review of #3723 item 10: Play Co-Op starts the plain game, as Play's main
    /// menu start does, with no co-op program and no co-op arguments.
    #[test]
    fn play_coop_starts_the_plain_game_at_its_main_menu() {
        assert_eq!(COOP_START.args(), Start::MainMenu.args());
        assert!(COOP_START.args().iter().all(|a| !a.contains("coop") && a != "--host" && a != "--join"));
        assert!(launch::GAME_EXE == "nvforever.exe" || launch::GAME_EXE == "nvforever");
    }

    /// #8237 review: Play lists hand-copied folders off, so it says so instead of starting
    /// quietly with them unloaded.
    #[test]
    fn new_folders_listed_message_names_the_count() {
        assert_eq!(new_folders_listed_message(0), None);
        assert_eq!(new_folders_listed_message(1).as_deref(), Some("1 new mod folder was added to the list, off: tick it on the Mods page to load it."));
        assert_eq!(new_folders_listed_message(2).as_deref(), Some("2 new mod folders were added to the list, off: tick them on the Mods page to load them."));
    }

    /// The page names the game's own menu entries, so a renamed entry shows up here.
    #[test]
    fn coop_page_names_the_games_menu_entries() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../engine/nvf-play/src/");
        let lobby = std::fs::read_to_string(format!("{root}lobby.rs")).unwrap();
        let menu = std::fs::read_to_string(format!("{root}main_menu.rs")).unwrap();
        for name in ["Create Lobby", "Join Lobby"] {
            assert!(COOP_ABOUT.contains(name) && (lobby.contains(&format!("\"{name}\"")) || menu.contains(&format!("\"{name}\""))), "{name}");
        }
        assert!(lobby.contains("const TITLE: &str = \"Co-op\";") && lobby.contains("key: COOP_KEY") && lobby.contains("label: \"Co-op\"") && lobby.contains("pub const COOP_KEY: &str = \"coop\";"));
        assert!(COOP_ABOUT.contains(nvf_settings_layout::COOP_TAB) && COOP_ABOUT.contains("Settings"));
        assert!(nvf_settings_layout::SECTIONS.iter().any(|s| s.placement.tab == nvf_settings_layout::COOP_TAB && s.keys.contains(&"coop")));
    }

    /// #5085: the Benchmark page names TTW only when it runs TTW's scenes, and its fixed look's
    /// window is the engine's benchmark window (`--size`'s default).
    #[test]
    fn countdown_pill_avoids_overlap() {
        // Wide bar (1216 pt): stays centred at 608.
        assert_eq!(countdown_pill_x(608.0, 320.0, 1000.0, 260.0), Some(608.0));
        // Tight bar (900 pt) where centred would touch the left side: shifts right without touching right.
        let cx = countdown_pill_x(450.0, 360.0, 700.0, 260.0).unwrap();
        assert!(cx - 130.0 >= 368.0 && cx + 130.0 <= 692.0, "{cx}");
        // Too narrow at 900 pt with wide controls: skipped rather than overlapping.
        assert_eq!(countdown_pill_x(450.0, 360.0, 620.0, 260.0), None);
    }

    #[test]
    fn benchmark_page_words() {
        assert_eq!(bench_scenes_line(false), "The 8 New Vegas scenes.");
        assert!(!bench_scenes_line(false).contains("Tale of Two") && !bench_scenes_line(false).contains("TTW"));
        assert_eq!(bench_scenes_line(true), "The 8 New Vegas scenes, then the 3 Tale of Two Wastelands scenes: two runs, one after the other.");
        let cli = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../engine/nvf-cli/src/lib.rs")).unwrap().replace("\r\n", "\n");
        let size = cli.split_once("\n    pub size: String,").and_then(|(before, _)| before.lines().last()).and_then(|l| l.split('"').nth(1)).unwrap();
        assert!(size.contains('x') && BENCH_FIXED.contains(&size.replace('x', "×")), "{size}");
        assert!(BENCH_TIME.contains("{n}"));
        // The Quality choice names the game's own row, where it is, and the files the engine reads.
        let quality = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../engine/nvf-platform/src/quality.rs")).unwrap();
        assert!(quality.contains("label: \"Quality preset\",") && BENCH_QUALITY.contains("Quality preset row") && BENCH_QUALITY.contains("Settings › Graphics"));
        for t in [crate::bench::Tier::Low, crate::bench::Tier::VeryHigh] {
            assert!(BENCH_QUALITY.contains(t.file()) && BENCH_NO_QUALITY.contains(t.file()), "{}", t.file());
        }
        // Where reports are turned on: the Settings page's Gameplay tab, its Bug Reports rows.
        let layout = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../nvf-settings-layout/src/lib.rs")).unwrap();
        assert!(layout.contains("section(\"Gameplay\", Some(\"Bug Reports\"), &[\"send-reports\""));
        assert!(layout.contains("section(\"Graphics\", Some(\"Quality\"), &[\"quality\"])"));
        assert!(BENCH_UPLOAD_OFF.contains("Settings › Gameplay › Bug Reports"));
        // The box shows with `[Reports] Send=1` only.
        assert!(reports_on("[Reports]\nSend=1\n") && !reports_on("[Reports]\nSend=0\n") && !reports_on("") && !reports_on("[Settings]\nSend=1\n"));
    }

    /// #3117: the close guard holds the window only during the swap; once the new launcher
    /// was started the old one's own close goes through.
    #[test]
    fn the_update_aid_presses_update_now_once_and_not_in_the_new_launcher() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>().into_iter();
        assert!(auto_update(Some("now"), true, args(&[])));
        assert!(!auto_update(Some("now"), false, args(&[])), "never in a release's launcher");
        assert!(!auto_update(None, true, args(&[])));
        assert!(!auto_update(Some("later"), true, args(&[])));
        assert!(!auto_update(Some("now"), true, args(&["--updated"])), "the started launcher does not update again");
        assert!(!auto_update(Some("now"), true, args(&["--rolled-back"])));
        assert!(after_a_swap(args(&["--updated"])) && after_a_swap(args(&["--rolled-back"])));
        assert!(!after_a_swap(args(&[])) && !after_a_swap(args(&["--channel"])));
    }

    #[test]
    fn the_window_closes_once_the_new_launcher_started() {
        assert!(Upd::Installing.refuses_close());
        let after = Upd::installed(&Ok(()));
        assert!(matches!(after, Upd::Closing));
        assert!(!after.refuses_close());
        // The new launcher did not start: the window stays, usable and closable by hand.
        let after = Upd::installed(&Err("no such file".into()));
        assert!(matches!(after, Upd::Idle));
        assert!(!after.refuses_close());
        // An AppImage just started is watched until it is up: this window can still put the
        // version before back, so it stays.
        assert!(Upd::Starting.refuses_close());
        for u in [Upd::Idle, Upd::Working { phase: Phase::Checking, done: 0, total: 0 }, Upd::Failed(String::new())] {
            assert!(!u.refuses_close());
        }
    }

    /// #3483: the Game folder page's NVForever.ini card writes only the keys it changed, keeps
    /// every other line (`[Game] Path` among them), and checks only a changed program, so a
    /// saved one that went missing does not stop the other keys being saved.
    #[test]
    fn the_ini_card_writes_only_what_changed() {
        let text = "; mine\n[Game]\nPath=F:\\FNV\n\n[Launcher]\nExe=D:\\gone\\nvforever.exe\n\n[Settings]\nhud-colour=Amber\n";
        let was = IniForm::read(text);
        assert_eq!(was, IniForm { start: crate::start::Fields::original(), exe: "D:\\gone\\nvforever.exe".into(), news: true, close: false });
        let no = |_: &str| false;
        let yes = |_: &str| true;
        // Nothing changed: nothing checked, the text as it was.
        assert!(was.check(&was, no, None).is_ok());
        assert_eq!(was.apply(&was, text), text);
        // CloseOnPlay alone, though the saved program is not there now.
        let close = IniForm { close: true, ..was.clone() };
        assert!(close.check(&was, no, None).is_ok());
        assert_eq!(
            close.apply(&was, text),
            "; mine\n[Game]\nPath=F:\\FNV\n\n[Launcher]\nExe=D:\\gone\\nvforever.exe\nCloseOnPlay=1\n\n[Settings]\nhud-colour=Amber\n"
        );
        // A changed program must be a file; an empty one clears the key.
        let exe = IniForm { exe: " C:\\NVF\\nvforever.exe ".into(), ..was.clone() };
        assert!(exe.check(&was, no, None).is_err());
        assert!(exe.check(&was, yes, None).is_ok());
        assert!(exe.apply(&was, text).contains("\nExe=C:\\NVF\\nvforever.exe\n"));
        let cleared = IniForm { exe: String::new(), ..was.clone() };
        assert!(cleared.check(&was, no, None).is_ok());
        assert!(cleared.apply(&was, text).contains("\nExe=\n"));
        // A program inside the running AppImage's mount is refused; elsewhere it is not (#6630).
        let mount = Path::new("/tmp/.mount_NVForeABC");
        let mounted = IniForm { exe: "/tmp/.mount_NVForeABC/usr/lib/nvforever/nvforever".into(), ..was.clone() };
        assert!(mounted.check(&was, yes, Some(mount)).unwrap_err().contains("inside the running AppImage"));
        assert!(mounted.check(&was, yes, None).is_ok());
        assert!(exe.check(&was, yes, Some(mount)).is_ok());
        // The "Choose the game program…" box asks the same question before it stores a path.
        assert!(mounted_exe_refusal(Path::new(&mounted.exe), Some(mount)).is_some());
        assert!(mounted_exe_refusal(Path::new(&mounted.exe), None).is_none());
        assert!(mounted_exe_refusal(Path::new("/opt/nvf/nvforever"), Some(mount)).is_none());
        #[cfg(unix)]
        {
            let dir = std::env::temp_dir().join(format!("nvf-in-tree-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let tree = dir.join(".mount_real");
            let prog = tree.join("usr/lib/nvforever/nvforever");
            std::fs::create_dir_all(prog.parent().unwrap()).unwrap();
            std::fs::write(&prog, b"").unwrap();
            let link = dir.join("mount-link");
            std::os::unix::fs::symlink(&tree, &link).unwrap();
            assert!(in_tree(&prog, &link));
            assert!(in_tree(&link.join("usr/lib/nvforever/nvforever"), &tree));
            assert!(!in_tree(&dir.join("outside"), &link));
            let _ = std::fs::remove_dir_all(&dir);
        }
        // A file without a [Launcher] section gets one at the end.
        let bare = "[Game]\nPath=F:\\FNV\n";
        let was = IniForm::read(bare);
        assert_eq!(IniForm { news: false, ..was.clone() }.apply(&was, bare), "[Game]\nPath=F:\\FNV\n\n[Launcher]\nNews=0\n");
    }

    /// A size reads in bytes below 1 KB, then KB, MB and GB with one decimal.
    #[test]
    fn a_size_reads_in_bytes_kb_mb_and_gb() {
        assert_eq!(byte_size(3), "3 B");
        assert_eq!(byte_size(1536), "1.5 KB");
        assert_eq!(byte_size(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(byte_size(3 * 1024 * 1024 * 1024 + 512 * 1024 * 1024), "3.5 GB");
    }

    /// The Overwrite tab lists every file below the folder with its size, in path order, and says
    /// where the bytes are that it counted.
    #[test]
    fn the_overwrite_tab_lists_paths_and_sizes() {
        let dir = std::env::temp_dir().join(format!("nvforever-overwrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Textures/Set")).unwrap();
        std::fs::write(dir.join("Mine.esp"), b"esp").unwrap();
        std::fs::write(dir.join("Textures/Set/Rock.dds"), vec![0u8; 2048]).unwrap();
        assert_eq!(
            overwrite_files(&dir),
            vec![("Mine.esp".to_string(), 3), ("Textures/Set/Rock.dds".to_string(), 2048)]
        );
        // A folder that is not there yet lists nothing rather than failing.
        assert!(overwrite_files(&dir.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A start before the Mods page was opened checks masters from disk: a master in the
    /// game's `Data` is found there, so the plugin is not left out; without the Data scan
    /// (the empty page caches a start used to check against) it would be.
    #[test]
    fn a_start_checks_masters_against_data_from_disk() {
        fn plugin(masters: &[&str]) -> Vec<u8> {
            let mut body = Vec::new();
            for m in masters {
                body.extend_from_slice(b"MAST");
                body.extend_from_slice(&((m.len() + 1) as u16).to_le_bytes());
                body.extend_from_slice(m.as_bytes());
                body.push(0);
            }
            let mut out = b"TES4".to_vec();
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&[0u8; 16]);
            out.extend(body);
            out
        }
        let root = std::env::temp_dir().join(format!("nvforever-master-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (mods, data) = (root.join("mods"), root.join("Data"));
        std::fs::create_dir_all(mods.join("ModA")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(mods.join("ModA").join("ModA.esp"), plugin(&["FalloutNV.esm"])).unwrap();
        std::fs::write(data.join("FalloutNV.esm"), plugin(&[])).unwrap();
        std::fs::write(data.join("readme.txt"), b"not a plugin").unwrap();
        let data_files = data_plugin_files(&data);
        assert_eq!(data_files.keys().collect::<Vec<_>>(), vec!["falloutnv.esm"]);
        let rows = vec![ModRow::module("ModA", true)];
        let order = vec![("FalloutNV.esm".to_string(), true), ("ModA.esp".to_string(), true)];
        let check = |data: &HashMap<String, PathBuf>| {
            let files = master_sources(Some(&mods), &rows, data);
            let masters: HashMap<String, plugins::Masters> = files.iter().map(|(k, p)| (k.clone(), plugins::read_masters(p))).collect();
            let present: HashSet<String> = files.into_keys().collect();
            crate::modlist::plugins_left_out(&crate::modlist::check_masters(&order, &present, &masters))
        };
        assert_eq!(check(&data_files), 0);
        assert_eq!(check(&HashMap::new()), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The Downloads tab lists the archives kept in the folder, in name order, and reads an
    /// install record's archive name back out of its line.
    #[test]
    fn the_library_lists_kept_archives() {
        let dir = std::env::temp_dir().join(format!("nvforever-downloads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("Two.7z"), b"seven").unwrap();
        std::fs::write(dir.join("one.zip"), b"zip").unwrap();
        std::fs::write(dir.join("sub/inner.zip"), b"nested").unwrap();
        std::fs::write(dir.join("Big.7z.part"), b"cut").unwrap();
        assert_eq!(download_files(&dir), vec![("one.zip".to_string(), 3), ("Two.7z".to_string(), 5)]);
        assert!(download_files(&dir.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(source_file("from Quests.7z · 2026-11-27-101010"), Some("Quests.7z"));
        assert_eq!(source_file("from a · b · c"), Some("a"));
        assert_eq!(source_file("Quests.7z"), None);
    }

    /// #4313: the card's Save writes the new game's start only when it changed, as its other
    /// keys, and keeps every other line; switching TTW on and back off before Save writes nothing.
    #[test]
    fn the_ini_card_writes_the_start_only_when_it_changed() {
        use crate::start::Fields;
        let text = "[General]\nsCharGenQuest=001FFFF8\nsIntroMovie=\n\n[Launcher]\nNews=0\n\n[Settings]\nhud-colour=Amber\n";
        let was = IniForm::read(text);
        assert!(was.start.is_ttw());
        // TTW off: the base game's two lines, nothing else changed.
        let off = IniForm { start: Fields::original(), ..was.clone() };
        assert!(off.check(&was, |_| false, None).is_ok());
        assert_eq!(off.apply(&was, text), "[General]\nsCharGenQuest=00102037\nsIntroMovie=FNVIntro.bik\n\n[Launcher]\nNews=0\n\n[Settings]\nhud-colour=Amber\n");
        assert_eq!(IniForm::read(&off.apply(&was, text)), off);
        // Another mod's start, from the Custom… window.
        let custom = IniForm { start: Fields { quest: "MyStart".into(), film: "Mine.bik".into(), no_film: false }, ..was.clone() };
        let out = custom.apply(&was, text);
        assert_eq!(ini_get(&out, "General", "sCharGenQuest").as_deref(), Some("MyStart"));
        assert_eq!(ini_get(&out, "General", "sIntroMovie").as_deref(), Some("Mine.bik"));
        // News alone leaves the start's lines as they are.
        let news = IniForm { news: true, ..was.clone() };
        assert_eq!(news.apply(&was, text), "[General]\nsCharGenQuest=001FFFF8\nsIntroMovie=\n\n[Launcher]\nNews=1\n\n[Settings]\nhud-colour=Amber\n");
        // On and back off before Save: the form is as read, nothing to write.
        let back = IniForm { start: Fields::ttw(), ..was.clone() };
        assert_eq!(back, was);
        assert_eq!(back.apply(&was, text), text);
    }

    #[test]
    fn parts_as_the_ini_keeps_them() {
        assert_eq!(part_text(0.5), "0.50");
        assert_eq!(part_text(1.0 / 3.0), "0.333");
        assert_eq!(part_text(1.2), "1.00");
        assert_eq!(part_text(0.25), "0.25");
    }

    /// The launcher's controls drawn with no window (egui headless), the pointer driven by
    /// events as a player's mouse would: what each frame's control returned and where its
    /// words were drawn.
    struct Headless {
        ctx: egui::Context,
        time: f64,
    }

    type Words = Vec<(String, egui::Pos2)>;

    impl Headless {
        fn new() -> Headless {
            Headless { ctx: egui::Context::default(), time: 0.0 }
        }

        /// One frame with `events`: the control's answer and the frame's words with their middles.
        fn frame(&mut self, events: Vec<egui::Event>, kind: &menu::Kind, v: &str) -> (Option<String>, Words) {
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 600.0))),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            };
            let mut got = None;
            let out = self.ctx.run_ui(input, |ui| got = menu_control(ui, "row", kind, v, 260.0));
            let mut words = Vec::new();
            for c in &out.shapes {
                collect_words(&c.shape, &mut words);
            }
            out.drop_without_applying_deltas();
            (got, words)
        }

        /// Frames with no input until the layout settles; every answer they gave.
        fn idle(&mut self, kind: &menu::Kind, v: &str) -> Vec<String> {
            (0..3).filter_map(|_| self.frame(Vec::new(), kind, v).0).collect()
        }

        /// A press at `from`, a move to `to`, a release: every answer on the way.
        fn drag(&mut self, kind: &menu::Kind, v: &str, from: egui::Pos2, to: egui::Pos2) -> Vec<String> {
            let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            let steps = [
                vec![egui::Event::PointerMoved(from)],
                vec![press(from, true)],
                vec![egui::Event::PointerMoved(from.lerp(to, 0.5))],
                vec![egui::Event::PointerMoved(to)],
                vec![press(to, false)],
                vec![],
            ];
            steps.into_iter().filter_map(|e| self.frame(e, kind, v).0).collect()
        }

        fn click(&mut self, kind: &menu::Kind, v: &str, at: egui::Pos2) -> Vec<String> {
            self.drag(kind, v, at, at)
        }

        /// The middle of the words `w` as drawn now.
        fn find(&mut self, kind: &menu::Kind, v: &str, w: &str) -> egui::Pos2 {
            let (_, words) = self.frame(Vec::new(), kind, v);
            words.iter().filter(|(t, _)| t == w).map(|(_, p)| *p).max_by(|a, b| a.y.total_cmp(&b.y)).unwrap_or_else(|| panic!("{w:?} not drawn: {words:?}"))
        }
    }

    fn collect_words(s: &egui::Shape, out: &mut Words) {
        match s {
            egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.pos + t.galley.rect.center().to_vec2())),
            egui::Shape::Vec(v) => v.iter().for_each(|s| collect_words(s, out)),
            _ => {}
        }
    }

    fn slider(min: f32, step: f32, words: &[&str]) -> menu::Kind {
        let steps = words.iter().enumerate().map(|(i, w)| menu::Step { value: min + i as f32 * step, label: w.to_string() }).collect();
        menu::Kind::Slider { min, step, steps }
    }

    fn kill_camera() -> menu::Kind {
        let c = |name: &str, label: &str| menu::Choice { name: name.into(), label: label.into() };
        menu::Kind::List { choices: vec![c("Last enemy", "Last Enemy"), c("Every kill", "Every Kill"), c("Off", "Off")] }
    }

    /// Opening a tab changes nothing: no row's control answers without the player.
    #[test]
    fn a_drawn_row_changes_nothing() {
        let cases = [
            (menu::Kind::Switch, "1"),
            (menu::Kind::Switch, "0"),
            // Off the slider's own grid but on the game's (steps from 0): the bug of ee6450871.
            (menu::Kind::Slider { min: 0.1, step: 0.05, steps: vec![] }, "0.35"),
            (menu::Kind::Slider { min: 0.05, step: 1.0 / 30.0, steps: vec![] }, "0.333"),
            // Out of the range (an older build's value): kept, not clamped by drawing it.
            (menu::Kind::Slider { min: 0.2, step: 0.1, steps: vec![] }, "0.10"),
            (menu::Kind::Slider { min: 0.0, step: 0.1, steps: vec![] }, "1.50"),
            (slider(0.0, 0.25, &["Very Easy", "Easy", "Normal", "Hard", "Very Hard"]), "0.75"),
            (kill_camera(), "Last enemy"),
        ];
        for (kind, v) in cases {
            assert_eq!(Headless::new().idle(&kind, v), Vec::<String>::new(), "{kind:?} at {v}");
        }
    }

    #[test]
    fn a_slider_dragged_to_its_ends_is_the_games_first_and_last_value() {
        let kind = menu::Kind::Slider { min: 0.1, step: 0.05, steps: vec![] };
        let rail = egui::Pos2::new(20.0, 10.0);
        let mut h = Headless::new();
        h.idle(&kind, "0.35");
        assert_eq!(h.drag(&kind, "0.35", rail, egui::Pos2::new(2000.0, 10.0)).last().map(String::as_str), Some("1.00"));
        let mut h = Headless::new();
        h.idle(&kind, "0.35");
        assert_eq!(h.drag(&kind, "0.35", rail, egui::Pos2::new(-500.0, 10.0)).last().map(String::as_str), Some("0.10"), "its start, not 0");
        // Moved part of the way: onto a step of the game's (from 0), to the thousandth.
        let mut h = Headless::new();
        h.idle(&kind, "0.35");
        let got = h.drag(&kind, "0.35", rail, egui::Pos2::new(63.0, 10.0));
        let last = got.last().expect("moved");
        let v: f32 = last.parse().unwrap();
        assert!((0.1..=1.0).contains(&v) && ((v / 0.05).round() * 0.05 - v).abs() < 1e-4, "{last} is not on a step of 0.05");
    }

    #[test]
    fn a_slider_shows_the_games_words_for_its_steps() {
        let kind = slider(0.0, 0.25, &["Very Easy", "Easy", "Normal", "Hard", "Very Hard"]);
        let mut h = Headless::new();
        h.idle(&kind, "0.75");
        h.find(&kind, "0.75", "Hard");
        let got = h.drag(&kind, "0.75", egui::Pos2::new(20.0, 10.0), egui::Pos2::new(-500.0, 10.0));
        assert_eq!(got.last().map(String::as_str), Some("0.00"));
        h.find(&kind, "0.00", "Very Easy");
    }

    #[test]
    fn a_list_shows_the_games_words_and_keeps_the_choices_name() {
        let kind = kill_camera();
        let mut h = Headless::new();
        h.idle(&kind, "Last enemy");
        let shown = h.find(&kind, "Last enemy", "Last Enemy");
        assert!(h.click(&kind, "Last enemy", shown).is_empty(), "opening the list changes nothing");
        let every = h.find(&kind, "Last enemy", "Every Kill");
        assert_eq!(h.click(&kind, "Last enemy", every), ["Every kill"], "the INI keeps the name, not the words");
        // The chosen one picked again: no change.
        let mut h = Headless::new();
        h.idle(&kind, "Last enemy");
        let shown = h.find(&kind, "Last enemy", "Last Enemy");
        h.click(&kind, "Last enemy", shown);
        let item = h.find(&kind, "Last enemy", "Last Enemy");
        assert!(item.y > shown.y, "the open list's own line");
        assert!(h.click(&kind, "Last enemy", item).is_empty(), "the chosen one picked again");
    }

    #[test]
    fn a_switch_clicked_flips() {
        for (from, to) in [("0", "1"), ("1", "0")] {
            let mut h = Headless::new();
            h.idle(&menu::Kind::Switch, from);
            assert_eq!(h.click(&menu::Kind::Switch, from, egui::Pos2::new(20.0, 10.0)), [to]);
        }
    }

    /// A menu file the game did not write as it should (a hand edit, a broken write) draws
    /// and answers without a panic, and a moved slider stays a value the game reads.
    #[test]
    fn odd_rows_draw_and_answer_without_a_panic() {
        let c = |n: &str| menu::Choice { name: n.into(), label: n.into() };
        let kinds = [
            menu::Kind::Slider { min: 2.0, step: 0.1, steps: vec![] },
            menu::Kind::Slider { min: -1.0, step: -0.5, steps: vec![] },
            menu::Kind::Slider { min: 0.0, step: 0.0, steps: vec![] },
            menu::Kind::Slider { min: 0.0, step: 0.5, steps: vec![menu::Step { value: 0.0, label: String::new() }] },
            menu::Kind::List { choices: vec![] },
            menu::Kind::List { choices: vec![c("A"), c("A"), c("")] },
        ];
        for kind in &kinds {
            for v in ["0.5", "abc", "", "A", "1e9", "-3"] {
                let mut h = Headless::new();
                h.idle(kind, v);
                let got = h.drag(kind, v, egui::Pos2::new(20.0, 10.0), egui::Pos2::new(2000.0, 10.0));
                if let (menu::Kind::Slider { .. }, Some(n)) = (kind, got.last()) {
                    let x: f32 = n.parse().unwrap_or_else(|_| panic!("{kind:?} at {v}: {n} is not a number"));
                    assert!(x.is_finite() && (0.0..=1.0).contains(&x), "{kind:?} at {v}: {n} out of 0..1");
                }
            }
        }
    }

    #[test]
    fn the_games_rules_hold_as_the_game_has_them() {
        let rule = |parent: &str, choices: &[&str]| menu::Rule { parent: parent.into(), choices: choices.iter().map(|c| c.to_string()).collect(), why: String::new() };
        let c = |n: &str| menu::Choice { name: n.into(), label: n.into() };
        let shadows = menu::Kind::List { choices: vec![c("Off"), c("Performance"), c("Quality")] };
        // A row it needs on: a switch on, a list past its first choice.
        assert!(rule_holds(&rule("glow", &[]), Some(&menu::Kind::Switch), "1", "1"));
        assert!(!rule_holds(&rule("glow", &[]), Some(&menu::Kind::Switch), "0", "0"));
        assert!(!rule_holds(&rule("sun-shadows", &[]), Some(&shadows), "Off", "Off"));
        assert!(rule_holds(&rule("sun-shadows", &[]), Some(&shadows), "Quality", "Quality"));
        // Built in (no kind): by the value.
        assert!(!rule_holds(&rule("sun-shadows", &[]), None, "Off", "Off"));
        assert!(!rule_holds(&rule("glow", &[]), None, "", ""));
        assert!(rule_holds(&rule("glow", &[]), None, "1", "1"));
        // On one of its choices, by name (the frame generation's `dlss` named DLSS).
        assert!(rule_holds(&rule("frame-generation", &["DLSS"]), None, "dlss", "DLSS"));
        assert!(!rule_holds(&rule("upscaler", &["FSR 3.1", "DLSS"]), None, "Off", "Off"));
        assert!(rule_holds(&rule(nvf_settings_layout::DEVICE_ROW, &["Controller"]), None, "controller", "controller"));
        // A switch on one of its choices, On or Off, as the game names them (#3009).
        assert!(rule_holds(&rule("physical-pbr", &["Off"]), Some(&menu::Kind::Switch), "0", "0"));
        assert!(!rule_holds(&rule("physical-pbr", &["Off"]), Some(&menu::Kind::Switch), "1", "1"));
        assert!(rule_holds(&rule("physical-pbr", &["Off"]), None, "0", "0"));
        assert!(!rule_holds(&rule("physical-pbr", &["Off"]), None, "1", "1"));
        assert!(rule_holds(&rule("physical-pbr", &["On"]), None, "1", "1"));
        // A built-in switch written by hand as the game also reads it (true/false, on/off,
        // yes/no, any case): a switch all the same.
        for on in ["true", "On", "yes"] {
            assert!(!rule_holds(&rule("physical-pbr", &["Off"]), None, on, on), "{on}");
            assert!(rule_holds(&rule("physical-pbr", &["On"]), None, on, on), "{on}");
            assert!(rule_holds(&rule("glow", &[]), None, on, on), "{on}");
        }
        for off in ["false", "no", "FALSE"] {
            assert!(rule_holds(&rule("physical-pbr", &["Off"]), None, off, off), "{off}");
            assert!(!rule_holds(&rule("glow", &[]), None, off, off), "{off}");
            assert!(!rule_holds(&rule("glow", &[]), Some(&menu::Kind::Switch), off, off), "{off}");
        }
        // The shared rules of #3009's rows under Physical lighting (built in, by the value): the
        // lamp shadows and the bounce light outdoors greyed, the look not (it sets the bounce's
        // gain there).
        let live_under_physical = |key: &str| nvf_settings_layout::needs(key).into_iter().filter(|r| r.parent == "physical-pbr").all(|r| rule_holds(&menu::Rule::of(r, |w| w.to_string()), None, "1", "1"));
        assert!(!live_under_physical("rt-lamp-shadows"), "greyed under Physical lighting");
        assert!(!live_under_physical("rt-bounce-light-outdoors"), "greyed under Physical lighting");
        let live_without_physical = |key: &str| nvf_settings_layout::needs(key).into_iter().filter(|r| r.parent == "physical-pbr").all(|r| rule_holds(&menu::Rule::of(r, |w| w.to_string()), None, "0", "0"));
        assert!(live_without_physical("rt-lamp-shadows") && live_without_physical("rt-bounce-light-outdoors"), "live with Physical lighting off");
        assert!(live_under_physical("rt-bounce-look"), "live under Physical lighting");
        // A switch on one of its choices, On or Off, as the INI keeps it (#5135).
        for kind in [Some(&menu::Kind::Switch), None] {
            assert!(rule_holds(&rule("terrain-anti-tiling", &["Off"]), kind, "0", "0"));
            assert!(rule_holds(&rule("terrain-anti-tiling", &["Off"]), kind, "", ""), "not in the INI: off");
            assert!(!rule_holds(&rule("terrain-anti-tiling", &["Off"]), kind, "1", "1"));
            assert!(rule_holds(&rule("terrain-anti-tiling", &["On"]), kind, "1", "1"));
        }
        // Typed into a slider of words: the word's part, else a number.
        let words: Vec<String> = ["Low", "Medium", "High"].map(String::from).to_vec();
        assert_eq!((word_part(&words, " high "), word_part(&words, "medium"), word_part(&words, "0.25")), (Some(1.0), Some(0.5), Some(0.25)));
        assert_eq!((word_part(&words, "Ultra"), word_part(&["Only".to_string()], "only")), (None, Some(0.0)));
        // Issue #6632: a number typed where the words show numbers is the word showing the
        // nearest, held to the ends; a percentage slider takes "75" or "75%".
        let grid: Vec<String> = ["Off", "5 x 5", "7 x 7", "9 x 9"].map(String::from).to_vec();
        assert_eq!((word_part(&grid, "6"), word_part(&grid, "20"), word_part(&grid, "off")), (Some(f64::from(1.0f32 / 3.0)), Some(1.0), Some(0.0)));
        assert_eq!((menu::typed_percent("75"), menu::typed_percent(" 75 % "), menu::typed_percent("lots")), (Some(0.75), Some(0.75), None));
        assert_eq!(finish_frame_cap_edit("Off", "60", "60", false), ("Off".into(), Some("Off".into())));
        assert_eq!(finish_frame_cap_edit("0", "60", "60", false), ("Off".into(), Some("Off".into())));
        assert_eq!(finish_frame_cap_edit("165", "60", "60", false), ("165".into(), Some("165".into())));
        assert_eq!(finish_frame_cap_edit("1", "60", "60", false), ("15".into(), Some("15".into())), "typed 1 clamps to 15");
        assert_eq!(finish_frame_cap_edit("60", "60", "60", false), ("60".into(), None), "unchanged value does not rewrite");
        // Cancel (Escape) and invalid blur restore the original committed value without mutating settings.
        assert_eq!(finish_frame_cap_edit("165", "60", "60", true), ("60".into(), None), "Escape cancels draft");
        assert_eq!(finish_frame_cap_edit("165x", "60", "60", false), ("60".into(), None), "invalid blur restores committed FPS");
        assert_eq!(finish_frame_cap_edit("abc", "60", "60", false), ("60".into(), None));
        assert_eq!(finish_frame_cap_edit("", "60", "60", false), ("60".into(), None));
        // Legacy stored "1" decodes as 144 and restores cleanly on cancel.
        let legacy = menu::parse_stored_frame_cap("1").map(menu::format_frame_cap).unwrap();
        assert_eq!(legacy, "144");
        assert_eq!(finish_frame_cap_edit("165", &legacy, "1", true), ("144".into(), None));
        assert_eq!(finish_frame_cap_edit("144", &legacy, "1", false), ("144".into(), Some("144".into())));
    }

    #[test]
    fn frame_cap_control_defers_commits_until_enter_or_valid_blur() {
        struct CapDriver {
            ctx: egui::Context,
            time: f64,
        }

        impl CapDriver {
            fn new() -> Self {
                Self { ctx: egui::Context::default(), time: 0.0 }
            }

            fn frame(&mut self, events: Vec<egui::Event>, v: &str) -> (Option<String>, Words) {
                self.time += 0.5;
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 600.0))),
                    time: Some(self.time),
                    focused: true,
                    events,
                    ..Default::default()
                };
                let mut got = None;
                let out = self.ctx.run_ui(input, |ui| got = frame_cap_control(ui, v, 260.0));
                let mut words = Vec::new();
                for c in &out.shapes {
                    collect_words(&c.shape, &mut words);
                }
                out.drop_without_applying_deltas();
                (got, words)
            }

            fn draft(&self) -> String {
                self.ctx
                    .data(|d| d.get_temp::<(String, String)>(egui::Id::unique("frame-cap-draft")))
                    .map(|(_, s)| s)
                    .unwrap_or_default()
            }

            fn click(&mut self, pos: egui::Pos2, v: &str) -> Vec<String> {
                let press = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                [
                    vec![egui::Event::PointerMoved(pos)],
                    vec![press(true)],
                    vec![press(false)],
                    vec![],
                ]
                .into_iter()
                .filter_map(|e| self.frame(e, v).0)
                .collect()
            }
        }

        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let replace_with = |text: &str| {
            vec![
                key(egui::Key::End),
                key(egui::Key::Backspace),
                key(egui::Key::Backspace),
                egui::Event::Text(text.into()),
            ]
        };

        let mut d = CapDriver::new();
        let (got, words) = d.frame(Vec::new(), "60");
        assert_eq!(got, None);
        assert_eq!(d.draft(), "60");
        // Leftmost "60" belongs to the TextEdit; ComboBox sits to its right.
        let edit_pos = words
            .iter()
            .filter(|(t, _)| t == "60")
            .map(|(_, p)| *p)
            .min_by(|a, b| a.x.total_cmp(&b.x))
            .expect("frame-cap text input drawn");
        let outside = egui::pos2(800.0, 500.0);

        // 1. Focus and type "165" across frames: no intermediate commits while typing.
        assert!(d.click(edit_pos, "60").is_empty());
        let (got, _) = d.frame(replace_with("1"), "60");
        assert_eq!(got, None);
        assert_eq!(d.draft(), "1");
        let (got, _) = d.frame(vec![egui::Event::Text("6".into())], "60");
        assert_eq!(got, None);
        assert_eq!(d.draft(), "16");
        let (got, _) = d.frame(vec![egui::Event::Text("5".into())], "60");
        assert_eq!(got, None, "valid intermediate FPS must not commit while typing");
        assert_eq!(d.draft(), "165");

        // 2. Press Escape: no commit and draft restores "60".
        let (got, _) = d.frame(vec![key(egui::Key::Escape)], "60");
        assert_eq!(got, None, "Escape cancels draft without committing");
        assert_eq!(d.draft(), "60");
        assert_eq!(d.frame(Vec::new(), "60").0, None);
        assert_eq!(d.draft(), "60");

        // 3. Type invalid "165x" and blur: no commit and draft restores "60".
        assert!(d.click(edit_pos, "60").is_empty());
        let (got, _) = d.frame(replace_with("165x"), "60");
        assert_eq!(got, None);
        assert_eq!(d.draft(), "165x");
        assert!(d.click(outside, "60").is_empty(), "invalid blur must not commit");
        assert_eq!(d.draft(), "60");

        // 4. Type "165" and press Enter: commits Some("165").
        assert!(d.click(edit_pos, "60").is_empty());
        let (got, _) = d.frame(replace_with("165"), "60");
        assert_eq!(got, None);
        assert_eq!(d.draft(), "165");
        let (got, _) = d.frame(vec![key(egui::Key::Enter)], "60");
        assert_eq!(got, Some("165".into()), "Enter commits valid draft");
        assert_eq!(d.draft(), "165");
        assert_eq!(d.frame(Vec::new(), "165").0, None);
        assert_eq!(d.draft(), "165");
    }

    #[test]
    fn a_moved_slider_is_fitted_as_the_game_fits_it() {
        // Steps from 0 as the game counts them, not from the slider's start.
        assert_eq!(part_text(game_fit(0.52, 0.1, 0.05)), "0.50");
        assert_eq!(part_text(game_fit(0.01, 0.1, 0.05)), "0.10", "not below the start");
        assert_eq!(part_text(game_fit(0.34, 0.0, 1.0 / 30.0)), "0.333");
        assert_eq!(part_text(game_fit(2.0, 0.0, 0.25)), "1.00");
    }

    #[test]
    fn only_real_place_names_are_shown() {
        assert_eq!(shown_place("The Kegs Presidential Suite"), Some("The Kegs Presidential Suite"));
        assert_eq!(shown_place("Goodsprings"), None);
        assert_eq!(shown_place("StripFSGate"), None);
        assert_eq!(shown_place("WastelandNV (-15, -13)"), None);
        assert_eq!(shown_place(""), None);
        assert_eq!(shown_place("Pathfinder Saloon"), Some("Pathfinder Saloon"));
    }

    #[test]
    fn links_are_taken_from_egui() {
        let ctx = egui::Context::default();
        let mut taken = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.ctx().open_url(egui::OpenUrl::new_tab("https://nv-forever.com"));
            ui.ctx().copy_text("kept".into());
            taken = take_links(ui.ctx());
        });
        assert_eq!(taken, ["https://nv-forever.com"]);
        assert!(!out.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::OpenUrl(_))));
        assert!(out.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_))));
        // The test never draws, so the font atlas is unused. egui panics if it is dropped dirty.
        out.textures_delta.clear();
    }

    /// The plate over a theme's button picture is only as solid as the button's label needs, so
    /// both lines of a big button have to read on it, not only the first (#7134).
    #[test]
    fn both_lines_of_a_big_button_read_over_a_picture() {
        use crate::button_look::{self as look, Look, Pic};
        let range = crate::theme_picture::Range { lo: [0; 3], hi: [255; 3], alpha_lo: 255, alpha_hi: 255 };
        let dressed = Look { normal: Pic { id: egui::TextureId::Managed(7), range, slice: None, ink: None }, hover: None, pressed: None, selected: None, disabled: None, on_page: true };
        for t in theme::THEMES {
            theme::set_palette(t.palette);
            for primary in [true, false] {
                look::set([Some(dressed); 3]);
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(600.0, 200.0))),
                    ..Default::default()
                };
                let mut out = egui::Context::default().run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| big_button(ui, "Play", "new game", primary, 58.0));
                });
                look::set([None; 3]);
                out.textures_delta.clear();
                let (plate, ink) = if primary { (t.palette.gold, t.palette.on_gold) } else { (t.palette.button, t.palette.text) };
                let (dark, light) = look::shown_bounds(range, None);
                let alpha = look::plate_alpha(dark, light, plate, ink);
                let lines: Vec<Color32> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(line) => Some(line.galley.job.sections[0].format.color),
                        _ => None,
                    })
                    .collect();
                assert_eq!(lines.len(), 2, "{}: a big button has two lines", t.id);
                for (n, line) in lines.into_iter().enumerate() {
                    for back in [dark, light] {
                        let under = crate::readable::over(back, plate, alpha);
                        let ratio = theme::contrast(under.blend(line), under);
                        assert!(ratio >= look::TEXT_RATIO, "{} primary {primary} line {}: {ratio} over {under:?}", t.id, n + 1);
                    }
                }
            }
        }
    }

    /// The shapes of one frame of `add` in a panel whose buttons wear a cut picture of 200 x 60 in the
    /// colours `range`, framed by 10; `selected` in one of those colours of its own.
    fn dressed(range: crate::theme_picture::Range, add: impl Fn(&mut egui::Ui) -> egui::Response) -> (egui::Rect, Vec<egui::Shape>) {
        use crate::button_look::{self as look, Look, Pic};
        use crate::skin_geometry::{EdgeMode, Insets, Slice};
        let slice = Slice { size: [200, 60], insets: Insets::new(10, 10, 10, 10), text: Insets::new(12, 8, 12, 8), face: Insets::new(12, 8, 12, 8), corner: 0, density: 1, edge: EdgeMode::Stretch };
        let pic = |id| Pic { id: egui::TextureId::Managed(id), range, slice: Some(slice), ink: None };
        look::set([Some(Look { normal: pic(7), hover: None, pressed: None, selected: Some(pic(8)), disabled: None, on_page: true }); 3]);
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(600.0, 200.0))), ..Default::default() };
        let mut at = egui::Rect::NOTHING;
        let mut out = egui::Context::default().run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| at = add(ui).rect);
        });
        look::set([None; 3]);
        out.textures_delta.clear();
        let mut shapes = Vec::new();
        for s in out.shapes {
            match s.shape {
                egui::Shape::Vec(v) => shapes.extend(v),
                s => shapes.push(s),
            }
        }
        (at, shapes)
    }

    fn lines(shapes: &[egui::Shape]) -> Vec<(egui::Rect, f32, Color32)> {
        shapes
            .iter()
            .filter_map(|s| match s {
                egui::Shape::Text(t) => {
                    let format = &t.galley.job.sections[0].format;
                    Some((t.visual_bounding_rect(), format.font_id.size, if format.color == Color32::PLACEHOLDER { t.fallback_color } else { format.color }))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_big_button_in_a_cut_picture_has_its_lines_in_the_middle() {
        theme::set_palette(theme::builtin("mojave").palette);
        let gold = crate::theme_picture::Range { lo: [200, 160, 80], hi: [240, 200, 120], alpha_lo: 255, alpha_hi: 255 };
        for height in [48.0, 58.0] {
            let (rect, shapes) = dressed(gold, |ui| big_button(ui, "Play", "new game", true, height));
            assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Path(_))), "no triangle");
            let [title, sub] = lines(&shapes)[..] else { panic!("two lines") };
            for line in [title, sub] {
                assert!((line.0.center().x - rect.center().x).abs() <= 1.5, "{line:?} in {rect:?}");
                assert!(rect.shrink2(Vec2::new(12.0, 8.0)).expand(0.1).contains_rect(line.0), "{line:?} in {rect:?}");
            }
            assert!(title.0.max.y <= sub.0.min.y, "{title:?} {sub:?}");
            assert!(title.1 > sub.1 && sub.1 >= 11.0, "{} and {}", title.1, sub.1);
            let above = title.0.min.y - rect.min.y;
            let below = rect.max.y - sub.0.max.y;
            assert!((above - below).abs() <= 4.0, "{above} above, {below} below");
        }
        // As low as the bottom bar can be dragged: both lines still clear of the frame.
        for (title, sub) in [("Play", "new game"), ("Continue", "Courier · Level 12 · Test Place · 12 h played")] {
            let (rect, shapes) = dressed(gold, |ui| big_button(ui, title, sub, true, 36.0));
            let [title, sub] = lines(&shapes)[..] else { panic!("two lines") };
            for line in [title, sub] {
                assert!(rect.shrink2(Vec2::new(12.0, 8.0)).expand(0.5).contains_rect(line.0), "{line:?} in {rect:?}");
            }
            assert!(title.0.max.y <= sub.0.min.y + 0.5, "{title:?} {sub:?}");
        }
        // A long line shrinks to stay on the plate.
        let (rect, shapes) = dressed(gold, |ui| big_button(ui, "Continue", "A save with a long name in the Mojave Outpost · level 12", true, 48.0));
        assert!(lines(&shapes).iter().all(|l| rect.shrink2(Vec2::new(12.0, 0.0)).expand(0.5).contains_rect(l.0)));
    }

    #[test]
    fn a_style_can_keep_plays_triangle() {
        use crate::skin::{self, tests as skins};
        theme::set_palette(theme::builtin("mojave").palette);
        let red = crate::theme_picture::Range { lo: [100, 30, 15], hi: [140, 50, 30], alpha_lo: 255, alpha_hi: 255 };
        let json = r#"{"format":1,"author":"A","main_button":{"normal":{"file":"b.png","insets":[4,4,4,4],"mark":true}}}"#;
        let (s, _ctx) = skins::load(skins::styles(&[("s", json, &[("b.png", skins::framed(40, 20, 4, 9))])]), "s");
        let draw = |title: &str, sub: &str, primary: bool, height: f32| {
            skin::set(s.worn());
            let (rect, shapes) = dressed(red, |ui| big_button(ui, title, sub, primary, height));
            skin::set(None);
            let marks: Vec<_> = shapes.iter().filter_map(|s| if let egui::Shape::Path(p) = s { Some((p.visual_bounding_rect(), p.fill)) } else { None }).collect();
            (rect, marks, lines(&shapes))
        };
        for (height, title, sub) in [(36.0, "Play", "new game"), (52.0, "Play", "new game from the main menu"), (58.0, "Continue", "A save with a long name in the Mojave Outpost · level 12")] {
            let (rect, marks, said) = draw(title, sub, true, height);
            let plate = rect.shrink2(Vec2::new(12.0, 8.0)).expand(0.5);
            let ([(mark, fill)], [title, sub]) = (&marks[..], &said[..]) else { panic!("the triangle and two lines: {marks:?} {said:?}") };
            assert!(plate.contains_rect(*mark) && (mark.center().y - rect.center().y).abs() < 0.5, "{mark:?} in {rect:?}");
            assert_eq!(*fill, title.2, "in the colour of the words");
            for line in [title, sub] {
                assert!(line.0.left() >= mark.right() + 3.0 && plate.contains_rect(line.0), "{line:?} right of {mark:?} in {rect:?}");
            }
            assert!((title.0.left() - sub.0.left()).abs() <= 2.0, "{title:?} over {sub:?}");
        }
        assert!(draw("Main menu", "load a game", false, 52.0).1.is_empty(), "only Play has it");
    }

    #[test]
    fn an_open_settings_tab_reads_on_its_picture() {
        let p = theme::builtin("mojave").palette;
        theme::set_palette(p);
        let dark = crate::theme_picture::Range { lo: [40, 30, 15], hi: [70, 55, 30], alpha_lo: 255, alpha_hi: 255 };
        let (rect, shapes) = dressed(dark, |ui| settings_tab(ui, "Gameplay", true));
        assert_eq!(lines(&shapes)[0].2, p.text);
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Mesh(m) if m.texture_id == egui::TextureId::Managed(8))));
        // No patch in the theme's gold, and no glow round it: the picture shows that it is open.
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r) if rect.expand(8.0).contains_rect(r.rect) && (r.fill.a() > 0 || !r.stroke.is_empty()))), "{shapes:?}");
    }

    #[test]
    fn a_saved_profile_reads_back_in_page_order() {
        let dir = std::env::temp_dir().join(format!("nvforever-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rows = vec![
            super::ModRow::module("A", false),
            super::ModRow::module("B", true),
            super::ModRow::module("C", true),
        ];
        let list = fnv_install::plugins::PluginList {
            entries: vec![
                fnv_install::plugins::PluginEntry { name: "FalloutNV.esm".into(), active: true },
                fnv_install::plugins::PluginEntry { name: "Off.esp".into(), active: false },
                fnv_install::plugins::PluginEntry { name: "On.esp".into(), active: true },
            ],
        };
        let saved = dir.join("Road");
        super::App::write_profile_lists(&saved, &rows, Some(&list)).unwrap();
        std::fs::write(saved.join("notes.txt"), "keep").unwrap();
        let replaced = super::App::write_profile_lists(&saved, &rows, Some(&list)).unwrap();
        assert!(replaced);
        assert_eq!(std::fs::read_to_string(saved.join("notes.txt")).unwrap(), "keep");
        let mods = std::fs::read_to_string(saved.join("modlist.txt")).unwrap();
        let plugins_text = std::fs::read_to_string(saved.join("plugins.txt")).unwrap();
        let order = std::fs::read_to_string(saved.join("loadorder.txt")).unwrap();
        assert_eq!(
            super::App::profile_mod_rows(&mods),
            vec![("A".into(), false), ("B".into(), true), ("C".into(), true)]
        );
        assert_eq!(super::App::profile_plugin_names(&order), vec!["FalloutNV.esm", "Off.esp", "On.esp"]);
        assert_eq!(super::App::profile_plugin_names(&plugins_text), vec!["FalloutNV.esm", "On.esp"]);
        assert!(mods.lines().next().unwrap().starts_with("+C"));
        assert!(super::App::profile_folder_name("").is_err());
        assert!(super::App::profile_folder_name("a/b").is_err());
        assert_eq!(super::App::profile_folder_name(" Road ").unwrap(), "Road");
        assert!(super::App::under_original_documents(std::path::Path::new("/home/me/Documents/My Games/FalloutNV/saves")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_profile_menu_copies_lists_and_a_mod_moves_aside() {
        let root = std::env::temp_dir().join(format!("nvforever-menu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let profiles = root.join("profiles");
        let saved = profiles.join("Road");
        std::fs::create_dir_all(&saved).unwrap();
        std::fs::write(saved.join("modlist.txt"), "+A\n").unwrap();
        std::fs::write(saved.join("plugins.txt"), "*On.esp\n").unwrap();
        std::fs::write(saved.join("loadorder.txt"), "On.esp\n").unwrap();
        std::fs::write(saved.join("notes.txt"), "keep").unwrap();
        let copy = profiles.join("Road copy");
        super::App::copy_profile_lists(&saved, &copy).unwrap();
        assert_eq!(std::fs::read_to_string(copy.join("modlist.txt")).unwrap(), "+A\n");
        assert!(!copy.join("notes.txt").exists());
        assert!(super::App::copy_profile_lists(&saved, &copy).is_err());
        assert!(super::App::profile_is_under(&saved, &profiles));
        assert!(!super::App::profile_is_under(&profiles, &profiles));
        assert!(super::App::one_name("a/b").is_err());
        let mods = root.join("mods");
        assert!(super::App::trash_mod(&mods, "a/b").is_err());
        assert!(super::App::trash_mod(&mods, "..").is_err());
        let recycle = root.join("recycle");
        std::fs::create_dir_all(mods.join("Bag")).unwrap();
        std::fs::write(mods.join("Bag").join("a.txt"), "x").unwrap();
        let dest = super::App::move_mod_aside(&mods, &recycle, "Bag").unwrap();
        assert!(dest.join("a.txt").is_file());
        assert!(!mods.join("Bag").exists());
        std::fs::create_dir_all(mods.join("Old")).unwrap();
        super::App::rename_mod_dir(&mods, "Old", "New").unwrap();
        assert!(mods.join("New").is_dir());
        #[cfg(unix)]
        {
            let outside = root.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, mods.join("Linked")).unwrap();
            assert!(super::App::move_mod_aside(&mods, &recycle, "Linked").is_err());
            assert!(mods.join("Linked").exists());
            // Refused before the bin is asked (the tests never write to the system's bin).
            assert!(super::App::trash_mod(&mods, "Linked").is_err());
            assert!(mods.join("Linked").exists());
            std::os::unix::fs::symlink(&saved, profiles.join("LinkedProfile")).unwrap();
            assert!(super::App::trash_profile_dir(&profiles.join("LinkedProfile"), &profiles).is_err());
        }
        // Outside-profiles and root paths are refused before asking the system bin.
        assert!(super::App::trash_profile_dir(&profiles, &profiles).is_err());
        assert!(super::App::trash_profile_dir(&outside_check(&root), &profiles).is_err());
        std::fs::create_dir_all(copy.join("saves").join(fnv_install::NIGHTLY_SAVES)).unwrap();
        std::fs::create_dir_all(copy.join("saves").join(fnv_install::PROFILER_SAVES)).unwrap();
        std::fs::write(copy.join("saves").join("one.nvfsave"), b"1").unwrap();
        std::fs::write(copy.join("saves").join("ignore.txt"), b"x").unwrap();
        std::fs::write(copy.join("saves").join(fnv_install::NIGHTLY_SAVES).join("TWO.NVFSAVE"), b"2").unwrap();
        std::fs::write(copy.join("saves").join(fnv_install::PROFILER_SAVES).join("three.nvfsave"), b"3").unwrap();
        assert_eq!(super::App::count_profile_saves(&copy), 3);
        assert_eq!(super::App::count_profile_saves(&saved), 0);
        assert_eq!(super::App::profile_delete_prompt("Road", 0, false), format!("Move profile Road to {}?", super::BIN));
        assert_eq!(super::App::profile_delete_prompt("Road", 0, true), "Move profile Road to recycle/profiles?");
        assert_eq!(super::App::profile_delete_prompt("Road", 1, true), "Move profile Road to recycle/profiles? It holds 1 save.");
        assert_eq!(super::App::profile_delete_prompt("Road", 3, true), "Move profile Road to recycle/profiles? It holds 3 saves.");
        #[cfg(unix)]
        {
            let link_saves = profiles.join("LinkSaves");
            std::fs::create_dir_all(&link_saves).unwrap();
            std::os::unix::fs::symlink(copy.join("saves"), link_saves.join("saves")).unwrap();
            assert_eq!(super::App::count_profile_saves(&link_saves), 0);
        }
        // A profile with saves goes straight to recycle/profiles without calling the system bin.
        let recycle_profiles = recycle.join("profiles");
        let said = super::App::remove_profile_dir(&copy, &profiles, &recycle_profiles, "Road copy").unwrap();
        assert!(said.contains(&recycle_profiles.display().to_string()), "{said}");
        let moved = recycle_profiles.join("Road copy");
        assert!(!copy.exists());
        assert!(moved.join("saves").join("one.nvfsave").is_file());
        assert!(moved.join("saves").join(fnv_install::NIGHTLY_SAVES).join("TWO.NVFSAVE").is_file());
        assert!(moved.join("saves").join(fnv_install::PROFILER_SAVES).join("three.nvfsave").is_file());
        // A profile whose saves/ folder holds only a .fos file (0 .nvfsave count) also bypasses the bin.
        let fos_profile = profiles.join("OldFos");
        std::fs::create_dir_all(fos_profile.join("saves")).unwrap();
        std::fs::write(fos_profile.join("saves").join("save1.fos"), b"fos").unwrap();
        assert_eq!(super::App::count_profile_saves(&fos_profile), 0);
        assert!(super::App::profile_has_saves_dir(&fos_profile));
        let fos_said = super::App::remove_profile_dir(&fos_profile, &profiles, &recycle_profiles, "OldFos").unwrap();
        assert!(fos_said.contains(&recycle_profiles.display().to_string()), "{fos_said}");
        assert!(!fos_profile.exists());
        assert!(recycle_profiles.join("OldFos").join("saves").join("save1.fos").is_file());
        assert!(saved.join("notes.txt").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    fn outside_check(root: &Path) -> PathBuf {
        let p = root.join("not-a-profile");
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn dragging_a_row() {
        let centers = [10.0, 30.0, 50.0, 70.0];
        assert_eq!(insertion_index(&centers, 0.0), 0);
        assert_eq!(insertion_index(&centers, 31.0), 2);
        assert_eq!(insertion_index(&centers, 99.0), 4);
        // Row 1 dropped below row 3 (gap 4) ends last; dropped at its own gaps it stays.
        assert_eq!(move_target(1, 4), 3);
        assert_eq!(move_target(1, 1), 1);
        assert_eq!(move_target(1, 2), 1);
        // Row 3 dropped into gap 1 ends second.
        assert_eq!(move_target(3, 1), 1);
        // The same move on a list.
        let mut v = vec!["a", "b", "c", "d"];
        let (from, to) = (0, move_target(0, insertion_index(&centers, 60.0)));
        let x = v.remove(from);
        v.insert(to, x);
        assert_eq!(v, ["b", "c", "a", "d"]);
    }

    #[test]
    fn a_locked_row_stays_put_and_a_separator_round_trips() {
        let rows = vec![
            super::ModRow { name: "A".into(), on: true, separator: false, locked: true, colour: None, collapsed: false },
            super::ModRow::module("B", true),
            super::ModRow { name: "Quests".into(), on: false, separator: true, locked: false, colour: None, collapsed: false },
            super::ModRow::module("C", false),
        ];
        let moved = reorder_mods(&rows, 3, 0);
        assert_eq!(moved[0].name, "A");
        assert!(moved[0].locked);
        assert!(moved.iter().any(|r| r.separator && r.name == "Quests"));
        let text = super::App::modlist_text(&rows);
        assert!(text.lines().all(|l| l.starts_with('+') || l.starts_with('-')), "only MO2's prefixes: {text:?}");
        assert!(text.contains("-Quests_separator"));
        let back = super::App::profile_page_rows(&text, &super::App::locks_text(&rows));
        assert!(back.iter().any(|r| r.separator && r.name == "Quests"));
        assert!(back.iter().any(|r| r.locked && r.name == "A"));
        assert_eq!(back.iter().filter(|r| !r.separator).map(|r| r.name.as_str()).collect::<Vec<_>>(), ["A", "B", "C"]);
    }

    #[test]
    fn the_master_check_sees_the_files_the_game_opens() {
        let t = std::env::temp_dir().join(format!("nvf-master-sources-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let (mods, data) = (t.join("mods"), t.join("Data"));
        for (dir, file) in [("Low", "Shared.esm"), ("High", "Shared.esm"), ("Off", "OnlyOff.esm"), ("Packed/Data", "Packed.esm")] {
            std::fs::create_dir_all(mods.join(dir)).unwrap();
            std::fs::write(mods.join(dir).join(file), dir).unwrap();
        }
        std::fs::write(mods.join("Loose.esp"), "top").unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("FalloutNV.esm"), "base").unwrap();
        let rows = vec![super::ModRow::module("Low", true), super::ModRow::module("High", true), super::ModRow::module("Off", false), super::ModRow::module("Packed", true)];
        let data_plugins: HashMap<String, PathBuf> = [("falloutnv.esm".to_string(), data.join("FalloutNV.esm"))].into_iter().collect();
        let files = super::master_sources(Some(&mods), &rows, &data_plugins);
        // The higher folder's copy, a mod's Data folder, the loose one, and Data.
        assert_eq!(files.get("shared.esm"), Some(&mods.join("High/Shared.esm")));
        assert_eq!(files.get("packed.esm"), Some(&mods.join("Packed/Data/Packed.esm")));
        assert_eq!(files.get("loose.esp"), Some(&mods.join("Loose.esp")));
        assert_eq!(files.get("falloutnv.esm"), Some(&data.join("FalloutNV.esm")));
        // A master only in a folder that is off is not a file the game opens: missing.
        assert!(!files.contains_key("onlyoff.esm"));
        // Turn that folder on: it is.
        let mut on = rows.clone();
        on[2].on = true;
        assert!(super::master_sources(Some(&mods), &on, &data_plugins).contains_key("onlyoff.esm"));
        let _ = std::fs::remove_dir_all(&t);
    }

    #[test]
    fn previews_cut_at_a_paragraph() {
        assert_eq!(preview("short", false), ("short", false));
        let long = format!("{}\n\nrest", "a".repeat(PREVIEW_CHARS + 5));
        assert_eq!(preview(&long, false).0.len(), PREVIEW_CHARS + 5);
        // Byte PREVIEW_CHARS inside a two-byte `·`: no panic, cut at the paragraph after it.
        let wide = format!("{}·b\n\nrest", "a".repeat(PREVIEW_CHARS - 1));
        assert!(!wide.is_char_boundary(PREVIEW_CHARS));
        assert_eq!(preview(&wide, false), (&wide[..wide.len() - 6], true));
        let wide_end = format!("{}—", "a".repeat(PREVIEW_CHARS - 1));
        assert_eq!(preview(&wide_end, false), (wide_end.as_str(), false));
        assert_eq!(preview(&long, true), (long.as_str(), true));
    }

    #[test]
    fn the_origin_column_asks_the_games_own_lookup() {
        let root = std::env::temp_dir().join(format!("nvforever-origin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mods = root.join("mods");
        let put = |rel: &str| {
            let path = mods.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        };
        put("Low/Shared.esp");
        put("Low/LowOnly.esp");
        put("High/Shared.esp");
        put("WithData/Data/meshes/a.nif");
        put("WithData/Beside.esp");
        put("Nested/sub/Deep.esp");
        put("Off/Shared.esp");
        put("Off/OffOnly.esp");
        put("Off/InData.esp");
        put("OffLow/OffOnly.esp");
        put("Loose.esp");
        put("Low/Loose.esp");
        put("High/UPPER.ESM");
        put("Low/upper.esm");
        let row = |name: &str, on: bool| ModRow { name: name.into(), on, separator: false, locked: false, colour: None, collapsed: false };
        let sep = ModRow { name: "Quests".into(), on: false, separator: true, locked: false, colour: None, collapsed: false };
        // Lowest priority first, as the page keeps them: a lower row wins.
        let mut rows = vec![row("Low", true), sep, row("High", true), row("WithData", true), row("Nested", true), row("OffLow", false), row("Off", false)];
        // The page's folder scan (`refresh_plugin_notes`): each folder as plugins_in_tree lists
        // it, whether it is on or not, and the loose plugins.
        let listed: HashMap<String, Vec<String>> = rows
            .iter()
            .filter(|r| !r.separator)
            .map(|r| (r.name.clone(), plugins::plugins_in_tree(&mods.join(&r.name)).into_iter().map(|(n, _)| n.to_ascii_lowercase()).collect()))
            .collect();
        let loose = loose_plugins(&mods);
        assert_eq!(loose, HashSet::from(["loose.esp".to_string()]));
        // The game's own lookup opens every plugin from where the column says, and no other.
        let same_as_the_game = |rows: &[ModRow]| {
            let found = plugin_origins(rows, &listed, &loose, &HashMap::new());
            let mut layers: Vec<PathBuf> = rows.iter().filter(|r| r.on && !r.separator).map(|r| plugins::mod_content_root(&mods.join(&r.name))).collect();
            if let Some(root) = mods.parent() {
                layers.push(root.join("overwrite"));
            }
            let game = plugins::layered_plugin_files(&layers, Some(&mods));
            for (key, path) in &game {
                let rel = path.strip_prefix(&mods).unwrap();
                let first = rel.components().next().unwrap().as_os_str().to_string_lossy().into_owned();
                let want = if rel.components().count() == 1 { Origin::ModsFolder } else { Origin::Mod(first) };
                assert_eq!(found.get(key), Some(&want), "{key}");
            }
            assert_eq!(found.values().filter(|o| o.read()).count(), game.len());
            found
        };
        let found = same_as_the_game(&rows);
        assert_eq!(found.get("shared.esp"), Some(&Origin::Mod("High".into())), "the highest folder that is on wins, not the off one above it");
        assert_eq!(found.get("upper.esm"), Some(&Origin::Mod("High".into())), "names match whatever their case");
        assert_eq!(found.get("lowonly.esp"), Some(&Origin::Mod("Low".into())));
        assert_eq!(found.get("beside.esp"), Some(&Origin::Mod("WithData".into())), "a plugin beside a mod's Data folder");
        assert_eq!(found.get("deep.esp"), Some(&Origin::Mod("Nested".into())), "a plugin in a subfolder of a mod");
        assert_eq!(found.get("loose.esp"), Some(&Origin::Mod("Low".into())), "a mod folder that is on beats the top of the mods folder");
        assert_eq!(found.get("offonly.esp"), Some(&Origin::Off("Off".into())), "a folder that is off is not a layer; the highest one off is named");

        assert_eq!(origin_of("offonly.esp", &found, false), Some(Origin::Off("Off".into())));
        assert_eq!(origin_of("indata.esp", &found, true), Some(Origin::Data), "Data comes before a folder that is off");
        assert_eq!(origin_of("shared.esp", &found, true), Some(Origin::Mod("High".into())), "a layer comes before Data");
        assert_eq!(origin_of("ghost.esp", &found, true), Some(Origin::Data));
        assert_eq!(origin_of("ghost.esp", &found, false), None);

        // Turning High off hands Shared.esp to Low; turning Low off too leaves Loose.esp to the top
        // of the mods folder, and Shared.esp only in folders that are off. Moving Low above High
        // hands it Shared.esp. The scan is not redone for any of these.
        rows[2].on = false;
        assert_eq!(same_as_the_game(&rows).get("shared.esp"), Some(&Origin::Mod("Low".into())));
        rows[0].on = false;
        let found = same_as_the_game(&rows);
        assert_eq!(found.get("loose.esp"), Some(&Origin::ModsFolder));
        assert_eq!(found.get("shared.esp"), Some(&Origin::Off("Off".into())));
        let moved = vec![row("High", true), row("Low", true)];
        assert_eq!(same_as_the_game(&moved).get("shared.esp"), Some(&Origin::Mod("Low".into())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sorting_by_origin_changes_only_the_view() {
        let origins = vec![Some(Origin::Data), Some(Origin::Mod("b".into())), None, Some(Origin::Mod("A".into())), Some(Origin::Data), Some(Origin::Off("a".into()))];
        assert_eq!(plugin_view_order(&origins, PluginSort::Load), [0, 1, 2, 3, 4, 5]);
        // Case does not matter; the same origin keeps load order; no origin is last either way.
        assert_eq!(plugin_view_order(&origins, PluginSort::OriginUp), [3, 5, 1, 0, 4, 2]);
        assert_eq!(plugin_view_order(&origins, PluginSort::OriginDown), [0, 4, 1, 5, 3, 2]);
        assert_eq!(PluginSort::Load.next().next().next(), PluginSort::Load);
        assert_eq!(Origin::Off("Armor".into()).label(), "Armor (off)");
        assert!(!Origin::Off("Armor".into()).read() && Origin::ModsFolder.read() && Origin::Data.read());
    }

    #[test]
    fn a_plugin_the_game_still_reads_keeps_its_tick() {
        let owned = |pairs: &[(&str, &str)]| pairs.iter().map(|(p, f)| (p.to_string(), f.to_string())).collect::<HashMap<String, String>>();
        // The highest folder holding each plugin (`plugin_home`); "Old Weapons" is off.
        let home = owned(&[("shared.esp", "Old Weapons"), ("oldonly.esp", "Old Weapons"), ("loose.esp", "Old Weapons"), ("indata.esp", "Old Weapons"), ("weapons.esp", "Weapons")]);
        let off: HashSet<String> = HashSet::from(["Old Weapons".to_string()]);
        // Weapons is on and has Shared.esp too, lower than Old Weapons.
        let on: HashMap<String, Vec<String>> = [("shared.esp", "Weapons"), ("weapons.esp", "Weapons")].iter().map(|(p, f)| (p.to_string(), vec![f.to_string()])).collect();
        let elsewhere = |plugin: &str| plugin == "loose.esp" || plugin == "indata.esp";
        assert_eq!(only_in_off_folders(&home, &off, &on, elsewhere), HashSet::from(["oldonly.esp".to_string()]));
        // With nothing else serving them, every plugin of a folder that is off is unticked.
        assert_eq!(only_in_off_folders(&home, &off, &HashMap::new(), |_| false).len(), 4);
    }

    /// #5395: on start, the `.part` files of copies cut short go: a gone launcher's and old
    /// plain ones; a running launcher's, this one's, archives, folders and subfolders stay.
    #[test]
    fn sweep_parts_removes_only_cut_short_copies() {
        assert_eq!(part_owner("Mod.7z.nvf42.part"), Some(Some(42)));
        assert_eq!(part_owner("Mod.7z.part"), Some(None));
        assert_eq!(part_owner("Mod.nvf.part"), Some(None));
        assert_eq!(part_owner("Mod.nvfx1.part"), Some(None));
        assert_eq!(part_owner("Mod.7z"), None);
        assert_eq!(part_owner("Mod.part.7z"), None);
        let mine = part_path(Path::new("Mine.7z"));
        assert_eq!(part_owner(mine.to_str().unwrap()), Some(Some(std::process::id())));
        let dir = crate::fomod::make_temp().unwrap();
        let me = std::process::id();
        for name in ["Gone.7z.nvf7.part", "Old.7z.part", "Running.7z.nvf8.part", "Kept.7z", &format!("Mine.7z.nvf{me}.part")] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        std::fs::create_dir_all(dir.join("Folder.part")).unwrap();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("Deep.7z.part"), b"x").unwrap();
        let mut removed: Vec<String> = sweep_parts(&dir, |pid| pid == 8).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        removed.sort();
        assert_eq!(removed, ["Gone.7z.nvf7.part", "Old.7z.part"]);
        for kept in ["Running.7z.nvf8.part", "Kept.7z", &format!("Mine.7z.nvf{me}.part"), "Folder.part", "sub/Deep.7z.part"] {
            assert!(dir.join(kept).exists(), "{kept}");
        }
        assert!(sweep_parts(&dir.join("missing"), |_| false).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #4589 (STRCMP-003): a profile folder not made yet is judged by its nearest existing
    /// folder, and one that climbs out with `..` counts as inside, so the write is refused.
    #[test]
    fn dir_is_under_judges_folders_not_made_yet() {
        let dir = crate::fomod::make_temp().unwrap();
        let game = dir.join("Game");
        let elsewhere = dir.join("Home");
        std::fs::create_dir_all(game.join("Data")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        assert!(dir_is_under(&game, &game));
        assert!(dir_is_under(&game.join("Data"), &game));
        assert!(dir_is_under(&game.join("new").join("profile"), &game), "not made yet, still inside");
        assert!(!dir_is_under(&elsewhere.join("new").join("profile"), &game));
        assert!(dir_is_under(&elsewhere.join("new").join("..").join("..").join("Game"), &game), "climbs out: refused");
        assert!(!dir_is_under(&game, Path::new("")));
        assert!(dir_is_under(&dir.join("Gone").join("x"), &dir.join("Gone")), "root missing: judged as written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review of #5315: a Downloads copy goes through `.part`, skips a kept file of the same
    /// size, replaces one of another size, and leaves no `.part` when it fails.
    #[test]
    fn keep_copy_writes_through_part_and_cleans_up() {
        let dir = crate::fomod::make_temp().unwrap();
        let src = dir.join("Mod.7z");
        let dest = dir.join("downloads").join("Mod.7z");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&src, b"first").unwrap();
        let done = AtomicU64::new(0);
        assert_eq!(keep_copy(&src, &dest, &done), Ok(true), "a new archive is copied");
        assert_eq!(done.load(Ordering::Relaxed), 5, "every byte copied is counted");
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        assert!(!part_path(&dest).exists());
        std::fs::write(&src, b"again").unwrap();
        assert_eq!(keep_copy(&src, &dest, &done), Ok(false), "same size: taken as the same archive");
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        std::fs::write(&src, b"a newer one").unwrap();
        assert_eq!(keep_copy(&src, &dest, &done), Ok(true), "another size replaces it");
        assert_eq!(std::fs::read(&dest).unwrap(), b"a newer one");
        let missing = dir.join("gone.7z");
        let gone_dest = dir.join("downloads").join("gone.7z");
        assert!(keep_copy(&missing, &gone_dest, &done).is_err());
        assert!(!part_path(&gone_dest).exists(), "a failed copy leaves no .part");
        assert!(!gone_dest.exists());
        let big: Vec<u8> = (0..(3 << 20) + 17).map(|i| (i % 251) as u8).collect();
        let big_src = dir.join("Big.7z");
        let big_dest = dir.join("downloads").join("Big.7z");
        std::fs::write(&big_src, &big).unwrap();
        let counted = AtomicU64::new(0);
        assert_eq!(keep_copy(&big_src, &big_dest, &counted), Ok(true), "an archive of several pieces is copied");
        assert_eq!(std::fs::read(&big_dest).unwrap(), big, "piece by piece, byte for byte");
        assert_eq!(counted.load(Ordering::Relaxed), big.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// TOCTOU-001: dropped bytes go into a new private folder, not one whose name another user
    /// could guess and make first.
    #[test]
    fn dropped_bytes_go_into_a_new_private_folder() {
        let a = write_dropped_bytes("Mod.zip", b"PK").unwrap();
        let b = write_dropped_bytes("Mod.zip", b"PK").unwrap();
        let (da, db) = (a.parent().unwrap().to_path_buf(), b.parent().unwrap().to_path_buf());
        assert_ne!(da, db, "each drop gets its own folder");
        assert!(da.file_name().unwrap().to_string_lossy().starts_with("nvforever-import-"), "{}", da.display());
        assert_eq!(std::fs::read(&a).unwrap(), b"PK");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&da).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let _ = std::fs::remove_dir_all(&da);
        let _ = std::fs::remove_dir_all(&db);
    }

    #[test]
    fn the_split_leaves_each_side_its_floor() {
        // A wide page shows the share that was asked for.
        assert!((split_width(1000.0, 0.55) - 550.0).abs() < 0.01);
        // Each side keeps 240 points: a smaller share grows, a larger one shrinks.
        assert_eq!(split_width(1000.0, 0.1), 240.0);
        assert_eq!(split_width(1000.0, 0.95), 760.0);
        // A narrow page cannot fit 240 twice, so each side gets half of it.
        assert_eq!(split_width(400.0, 0.5), 200.0);
    }

    #[test]
    fn a_bad_split_key_is_the_default() {
        assert_eq!(split_from_ini(None), MODS_SPLIT_DEFAULT);
        assert!((split_from_ini(Some("55")) - 0.55).abs() < 0.001);
        assert_eq!(split_from_ini(Some("5")), MODS_SPLIT_MIN);
        assert_eq!(split_from_ini(Some("95")), MODS_SPLIT_MAX);
        // A value that is not a finite number is the default, never a NaN width.
        assert_eq!(split_from_ini(Some("NaN")), MODS_SPLIT_DEFAULT);
        assert_eq!(split_from_ini(Some("inf")), MODS_SPLIT_DEFAULT);
        assert_eq!(split_from_ini(Some("half")), MODS_SPLIT_DEFAULT);
    }

    #[test]
    fn a_rename_carries_the_mods_tags() {
        let mut tags = std::collections::HashMap::from([("weapons".to_string(), vec!["guns".to_string()])]);
        rekey_tags(&mut tags, "Weapons", "Firearms");
        assert_eq!(tags.len(), 1);
        assert_eq!(tags.get("firearms"), Some(&vec!["guns".to_string()]));
        // Only the case changed: the entry stays as it is.
        rekey_tags(&mut tags, "FIREARMS", "Firearms");
        assert_eq!(tags.get("firearms"), Some(&vec!["guns".to_string()]));
        // A rename of a mod with no tags writes nothing.
        rekey_tags(&mut tags, "Plain", "Plain2");
        assert_eq!(tags.len(), 1);
    }

    #[test]
    fn a_mods_files_suggest_its_tags() {
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(suggested_tags("data", &names(&["meshes/a.nif"]), &names(&["meshes"])), Vec::<&str>::new());
        assert_eq!(suggested_tags("game-root", &[], &names(&["nvse_loader.exe"])), ["root", "engine"]);
        assert_eq!(suggested_tags("data+game-root", &names(&["config.ini"]), &names(&["d3d9.dll", "Data"])), ["root", "ini", "engine"]);
        assert!(suggested_tags("data", &names(&["meshes/a.nif"]), &names(&["meshes", "meta.ini"])).is_empty());
    }

    #[test]
    fn a_separator_takes_its_group_and_folds_it() {
        let sep = |name: &str, folded: bool| ModRow { name: name.into(), on: false, separator: true, locked: false, colour: None, collapsed: folded };
        let rows = vec![sep("Top", false), ModRow::module("A", true), ModRow::module("B", true), sep("Next", true), ModRow::module("C", true)];
        // Above C: the whole Top group lands between Next and C.
        let moved = move_group(&rows, 0, 4);
        assert_eq!(moved.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Next", "Top", "A", "B", "C"]);
        // Dropped inside its own group, or a mod rather than a separator: no move.
        assert_eq!(move_group(&rows, 0, 1), rows);
        assert_eq!(move_group(&rows, 1, 4), rows);
        // Next's group is folded: C is hidden, and only the rows above it are not.
        assert!(folded_below(&rows, 4));
        assert!(!folded_below(&rows, 3));
        assert!(!folded_below(&rows, 0));
        let shown = vec![sep("Top", false), ModRow::module("A", true), sep("Next", false), ModRow::module("C", true)];
        assert!(!folded_below(&shown, 3));
    }

    #[test]
    fn collapse_and_expand_all_touch_only_separators() {
        let sep = |name: &str, folded: bool| ModRow { name: name.into(), on: false, separator: true, locked: false, colour: None, collapsed: folded };
        // No separators: nothing to do either way.
        let mut mods = vec![ModRow::module("A", true), ModRow::module("B", false)];
        let before = mods.clone();
        assert!(!fold_all(&mut mods, true));
        assert!(!fold_all(&mut mods, false));
        assert_eq!(mods, before);
        // Mixed: collapse all changes only the open separator, mods and order stay.
        let mut rows = vec![sep("Top", false), ModRow::module("A", true), sep("Next", true), ModRow::module("C", false)];
        let before = rows.clone();
        assert!(fold_all(&mut rows, true));
        assert!(rows.iter().filter(|r| r.separator).all(|r| r.collapsed));
        assert_eq!(rows.iter().map(|r| (r.name.as_str(), r.on, r.locked)).collect::<Vec<_>>(), before.iter().map(|r| (r.name.as_str(), r.on, r.locked)).collect::<Vec<_>>());
        assert!(rows.iter().filter(|r| !r.separator).all(|r| !r.collapsed));
        // Already all collapsed: no change. Expand all then opens every one.
        assert!(!fold_all(&mut rows, true));
        assert!(fold_all(&mut rows, false));
        assert!(rows.iter().all(|r| !r.collapsed));
        assert!(!fold_all(&mut rows, false));
    }

    #[test]
    fn a_mods_conflicts_count_other_mods_and_files() {
        let notes = vec![
            Clash { other: "Low".into(), files: vec!["a.dds".into(), "b.dds".into()], wins: true },
            Clash { other: "High".into(), files: vec!["c.dds".into()], wins: false },
        ];
        assert_eq!(conflict_counts(&notes), (1, 1, 2, 1));
        assert_eq!(conflict_counts(&[]), (0, 0, 0, 0));
    }

    #[test]
    fn the_log_tail_keeps_the_newest_lines() {
        assert_eq!(log_tail("a\nb\nc", 2), "b\nc");
        assert_eq!(log_tail("a\nb\nc", 10), "a\nb\nc");
        assert_eq!(log_tail("", 3), "");
        assert_eq!(log_tail("a\nb", 0), "");
    }
}

#[allow(clippy::items_after_test_module)]
/// The mod list's share of the page from `[Launcher] ModsSplit` (a percent of the width): the
/// default when the key is missing, not a number, or not finite, and never past the limits.
fn split_from_ini(value: Option<&str>) -> f32 {
    value
        .and_then(|text| text.parse::<f32>().ok())
        .filter(|share| share.is_finite())
        .map(|share| share / 100.0)
        .unwrap_or(MODS_SPLIT_DEFAULT)
        .clamp(MODS_SPLIT_MIN, MODS_SPLIT_MAX)
}

/// The width of the mod list for a page `total` wide and a share `split`, leaving each side
/// at least 240 points when the page has room for both.
fn split_width(total: f32, split: f32) -> f32 {
    let floor = 240.0_f32.min(total * 0.5);
    (total * split).clamp(floor, (total - floor).max(floor))
}



const BACKUP_MAX: &[u32] = &[1, 3, 5, 10, 20];
const BACKUP_MAX_DEFAULT: u32 = 5;

fn backup_dir(home: &EngineHome) -> PathBuf {
    home.root.join("plugin-backups")
}

fn backup_label(path: &std::path::Path) -> String {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("backup").trim_start_matches("plugins-").trim_end_matches(".txt").to_string()
}

fn read_backup_max(home: Option<&EngineHome>) -> u32 {
    let Some(home) = home else { return BACKUP_MAX_DEFAULT };
    std::fs::read_to_string(backup_dir(home).join("max")).ok().and_then(|t| t.trim().parse().ok()).filter(|n| BACKUP_MAX.contains(n)).unwrap_or(BACKUP_MAX_DEFAULT)
}

fn write_backup_max(home: &EngineHome, max: u32) -> Result<(), String> {
    let dir = backup_dir(home);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("max");
    guard_write(&path, None).map_err(|e| e.to_string())?;
    write_whole(&path, max.to_string().as_bytes()).map_err(|e| e.to_string())
}

fn plugin_backups(home: &EngineHome) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(backup_dir(home)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("plugins-") && n.ends_with(".txt"))).collect();
    files.sort();
    files
}

fn prune_plugin_backups(home: &EngineHome, max: u32) {
    let files = plugin_backups(home);
    let keep = max as usize;
    if files.len() > keep {
        for path in &files[..files.len() - keep] {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn backup_stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400) as u32;
    let (h, min, sec) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 { y += 1; }
    format!("{y:04}-{m:02}-{d:02}-{h:02}{min:02}{sec:02}")
}

/// The left column's pages, in order. The CODE MODS page shows for everyone since #8194
/// (it was behind `NVF_LAUNCHER_CODEMODS_UI` until code mods ran in the game, #5957).
fn nav_pages() -> Vec<(Page, &'static str)> {
    vec![
        (Page::Home, "HOME"),
        (Page::Settings, "SETTINGS"),
        (Page::Mods, "MODS"),
        (Page::CodeMods, "CODE MODS"),
        (Page::Game, "GAME FOLDER"),
        (Page::Coop, "CO-OP"),
        (Page::Benchmark, "BENCHMARK"),
    ]
}

/// What stands under the pages in the left column.
#[derive(Clone, Copy)]
enum NavLink {
    Website,
    GitHub,
    Introduction,
}

const NAV_LINKS: [(NavLink, &str); 3] = [(NavLink::Website, "WEBSITE"), (NavLink::GitHub, "GITHUB"), (NavLink::Introduction, "INTRODUCTION")];

/// The key of a side bar button's picture in a style (`skin_geometry::ICON_KEYS`). One without a key is
/// drawn like the others, without a picture.
fn nav_icon(name: &str) -> Option<&'static str> {
    Some(match name {
        "HOME" => "home",
        "SETTINGS" => "settings",
        "MODS" => "mods",
        "CODE MODS" => "code_mods",
        "GAME FOLDER" => "game",
        "CO-OP" => "coop",
        "BENCHMARK" => "benchmark",
        "WEBSITE" => "website",
        "GITHUB" => "github",
        "INTRODUCTION" => "introduction",
        _ => return None,
    })
}

#[cfg(test)]
mod nav_tests {
    use super::*;
    use crate::button_look::{self, Look, Pic};
    use crate::skin_geometry::{EdgeMode, Insets, Slice, ICON_KEYS};
    use crate::theme_picture::Range;

    /// The entries of the left column that the styles have no picture for yet.
    const WITHOUT_PICTURE: [&str; 0] = [];

    #[test]
    fn nav_icons_have_a_key_each() {
        let names = nav_pages().into_iter().map(|(_, n)| n).chain(NAV_LINKS.map(|(_, n)| n)).filter(|n| !WITHOUT_PICTURE.contains(n));
        let missing = "has no picture in the styles: give it a key in `nav_icon` and `ICON_KEYS` and a picture in every style, or put it into `WITHOUT_PICTURE`";
        let mut keys: Vec<_> = names.map(|n| nav_icon(n).unwrap_or_else(|| panic!("{n} {missing}"))).collect();
        keys.sort_unstable();
        let mut all = ICON_KEYS.to_vec();
        all.sort_unstable();
        assert_eq!(keys, all);
    }

    /// A page that is added before a style has a picture for it.
    #[test]
    fn a_new_entry_stands_in_line_with_the_others_and_fits() {
        use crate::skin::{self, tests as skins};
        theme::set_palette(theme::builtin("mojave").palette);
        const NEW: &str = "KEYBOARD AND CONTROLLER PROFILES";
        assert!(nav_icon(NEW).is_none());
        let left = |style: Option<&str>, name: &str| {
            let (worn, ctx) = match style.map(|id| skins::load(skin::STYLES, id)) {
                Some((s, ctx)) => (Some(s.worn().expect("it loads")), ctx),
                None => (None, egui::Context::default()),
            };
            button_look::set(worn.as_ref().map_or([None; 3], |w| w.looks));
            skin::set(worn);
            let (mut tab, mut words) = (egui::Rect::NOTHING, None);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::Panel::left("nav").exact_size(180.0).show(ui, |ui| tab = nav_button(ui, name, false).rect);
            });
            skin::set(None);
            button_look::set([None; 3]);
            out.textures_delta.clear();
            fn text(s: &egui::Shape, at: &mut Option<(egui::Rect, usize)>) {
                match s {
                    egui::Shape::Text(t) => *at = Some((t.visual_bounding_rect(), t.galley.rows.len())),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| text(s, at)),
                    _ => {}
                }
            }
            out.shapes.iter().for_each(|s| text(&s.shape, &mut words));
            let (words, rows) = words.expect("its words");
            assert_eq!(rows, 1, "{style:?}: {name}");
            assert!(tab.width() <= 180.0 && tab.contains_rect(words), "{style:?}: {name} at {words:?} in {tab:?}");
            words.left() - tab.left()
        };
        for style in skin::STYLES.iter().map(|s| Some(s.id)).chain([None]) {
            let (old, new) = (left(style, "MODS"), left(style, NEW));
            assert!((old - new).abs() <= 1.0, "{style:?}: {old} and {new}");
        }
    }

    /// The boxes a page button that is on draws beside its words and picture.
    fn boxes(look: Option<Look>) -> usize {
        let mut p = theme::builtin("mojave").palette;
        p.glow = true;
        theme::set_palette(p);
        button_look::set([look; 3]);
        let ctx = egui::Context::default();
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().frame(Frame::new()).show(ui, |ui| drop(nav_button(ui, "MODS", true)));
        });
        button_look::set([None; 3]);
        let n = out.shapes.iter().filter(|c| matches!(&c.shape, egui::Shape::Rect(r) if r.fill == p.gold || !r.stroke.is_empty())).count();
        out.drop_without_applying_deltas();
        n
    }

    #[test]
    fn an_open_tab_with_its_own_picture_has_no_bar_or_glow() {
        let slice = Some(Slice { size: [16, 16], insets: Insets::new(4, 4, 4, 4), text: Insets::new(4, 3, 4, 3), face: Insets::new(4, 3, 4, 3), corner: 0, edge: EdgeMode::Stretch, density: 1 });
        let dark = Range { lo: [20; 3], hi: [20; 3], alpha_lo: 255, alpha_hi: 255 };
        let pic = |id| Pic { id: egui::TextureId::Managed(id), range: dark, slice, ink: None };
        let plain = Look { normal: pic(7), hover: None, pressed: None, selected: None, disabled: None, on_page: true };
        assert!(boxes(None) >= 4, "the glow and the bar");
        assert!(boxes(Some(plain)) >= 4, "a picture that does not show it is open keeps them");
        assert_eq!(boxes(Some(Look { selected: Some(pic(8)), ..plain })), 0);
    }

    #[test]
    fn a_dark_tab_under_the_mouse_in_a_light_theme_has_no_pale_box() {
        let own = (Color32::from_rgb(28, 19, 10), Color32::from_rgb(240, 224, 192));
        let slice = Some(Slice { size: [16, 16], insets: Insets::new(4, 4, 4, 4), text: Insets::new(4, 3, 4, 3), face: Insets::new(4, 3, 4, 3), corner: 0, edge: EdgeMode::Stretch, density: 1 });
        // The pale words read on it at rest, and no more when the mouse lights it.
        let art = Range { lo: [40; 3], hi: [95; 3], alpha_lo: 255, alpha_hi: 255 };
        let look = Look { normal: Pic { id: egui::TextureId::Managed(7), range: art, slice, ink: Some(own) }, hover: None, pressed: None, selected: None, disabled: None, on_page: true };
        theme::set_palette(crate::skin_paint::tests::parchment());
        for tab in [nav_button, settings_tab] {
            button_look::set([Some(look); 3]);
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            let at = std::cell::Cell::new(egui::Rect::NOTHING);
            let frame = |events| {
                let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 200.0))), events, ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().frame(Frame::new()).show(ui, |ui| at.set(tab(ui, "MODS", false).rect));
                });
                let shapes = std::mem::take(&mut out.shapes);
                out.drop_without_applying_deltas();
                shapes
            };
            frame(vec![]);
            let mut shapes = frame(vec![egui::Event::PointerMoved(at.get().center())]);
            // The light comes up in a moment.
            for _ in 0..30 {
                shapes = frame(vec![]);
            }
            button_look::set([None; 3]);
            let fills: Vec<_> = shapes.iter().flat_map(|c| fills_of(&c.shape)).collect();
            assert!(!fills.is_empty(), "the lit picture needs a backing");
            assert!(fills.iter().all(|f| theme::luminance(*f) < 0.05), "{fills:?}");
        }
    }

    /// The boxes to be seen that `add` draws without a style, one frame after the other: the mouse is where `mouse` says.
    fn frames(count: usize, mouse: Option<egui::Pos2>, add: impl Fn(usize, &mut egui::Ui)) -> Vec<Vec<egui::epaint::RectShape>> {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let boxes = |i: usize| {
            let events = mouse.map(egui::Event::PointerMoved).into_iter().collect();
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(180.0, 34.0)));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                egui::CentralPanel::default().frame(Frame::new()).show(ui, |ui| {
                    ui.spacing_mut().interact_size.y = NAV_BUTTON;
                    add(i, ui);
                });
            });
            out.textures_delta.clear();
            let shapes = std::mem::take(&mut out.shapes);
            let boxes = shapes.into_iter().filter_map(|c| if let egui::Shape::Rect(r) = c.shape { Some(r) } else { None });
            boxes.filter(|r| r.fill.a() > 0 || !r.stroke.is_empty()).collect()
        };
        (0..count).map(boxes).collect()
    }

    /// egui leaves a tab alone under the mouse, since it brings its own colours: the launcher does not.
    #[test]
    fn a_closed_tab_lights_up_and_the_open_one_stays() {
        let p = theme::builtin("mojave").palette;
        theme::set_palette(p);
        let mouse = Some(egui::pos2(60.0, 17.0));
        let ground = |boxes: &[egui::epaint::RectShape]| boxes.iter().rev().find(|r| r.rect.width() > 100.0 && r.fill.a() > 0).unwrap().fill;
        let closed = frames(30, mouse, |_, ui| drop(nav_button(ui, "MODS", false)));
        assert_eq!((ground(&closed[0]), ground(&closed[29])), (p.button, p.button_hover));
        let open = |mouse| frames(30, mouse, |_, ui| drop(nav_button(ui, "MODS", true))).pop();
        assert_eq!(open(None), open(mouse));
        let settings = frames(30, mouse, |_, ui| drop(settings_tab(ui, "Graphics", false)));
        assert!(settings[29].iter().any(|r| r.fill == p.button_hover), "{:?}", settings[29]);
    }

    #[test]
    fn a_tab_fades_open() {
        let p = theme::builtin("mojave").palette;
        theme::set_palette(p);
        // Its mark at the edge, which opens from the middle.
        let mark = |boxes: &[egui::epaint::RectShape]| boxes.iter().find(|r| r.fill == p.gold && r.rect.width() == 3.0).map_or(0.0, |r| r.rect.height());
        let opening = frames(30, None, |i, ui| drop(nav_button(ui, "MODS", i > 0)));
        let marks: Vec<f32> = opening.iter().map(|b| mark(b)).collect();
        assert!(marks[0] == 0.0 && marks[1] < 9.0 && marks[29] == NAV_BUTTON - 16.0 && marks.is_sorted(), "{marks:?}");
        assert!(opening[29].iter().any(|r| r.fill == p.selected) && !opening[4].iter().any(|r| r.fill == p.selected), "{:?}", opening[4]);
        // And back.
        let closing = frames(40, None, |i, ui| drop(nav_button(ui, "MODS", i == 0)));
        assert!(mark(&closing[1]) > 9.0 && mark(&closing[39]) == 0.0);
        assert_eq!(closing[39], opening[0]);
    }

    #[test]
    fn play_lights_up_and_grows() {
        let p = theme::builtin("classic").palette;
        theme::set_palette(p);
        let draw = |mouse| frames(30, mouse, |_, ui| drop(big_button(ui, "Play", "new game", true, 30.0))).pop().unwrap();
        let (rest, lit) = (draw(None).pop().unwrap(), draw(Some(egui::pos2(60.0, 17.0))).pop().unwrap());
        assert_eq!((rest.fill, lit.fill, lit.rect), (p.gold, p.gold_hover, rest.rect.expand(1.0)));
    }

    fn fills_of(shape: &egui::Shape) -> Vec<Color32> {
        match shape {
            egui::Shape::Vec(v) => v.iter().flat_map(fills_of).collect(),
            egui::Shape::Rect(r) if r.fill.a() > 0 => vec![r.fill],
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod countdown_tests {
    use super::*;
    use crate::skin_paint::tests::{frame, grille, grille_of};

    fn words(shapes: &[egui::Shape]) -> Vec<(String, egui::Rect)> {
        shapes.iter().filter_map(|s| if let egui::Shape::Text(t) = s { Some((t.galley.text().to_string(), s.visual_bounding_rect())) } else { None }).collect()
    }

    fn time() -> Option<String> {
        Some("2d 03h 12m 05s".to_string())
    }

    #[test]
    fn the_countdown_stands_on_the_grille() {
        theme::set_palette(theme::builtin("mojave").palette);
        let (worn, ctx) = grille();
        let run = |left: f32, right: f32| {
            let shown = std::cell::Cell::new(false);
            let shapes = frame(&ctx, Some(worn.clone()), |ui| shown.set(draw_countdown(ui, "0.11.0", time(), Some((left, right)))));
            (shown.get(), words(&shapes), shapes)
        };
        let (shown, said, shapes) = run(100.0, 900.0);
        assert!(shown);
        assert_eq!(said.iter().map(|w| w.0.as_str()).collect::<Vec<_>>(), ["NVForever 0.11.0 releases in", "2d 03h 12m 05s"]);
        assert!(matches!(shapes[0], egui::Shape::Mesh(_)), "on the style's ground: {shapes:?}");
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == theme::p().selected)), "not on the launcher's own");
        // With less room it says less, and never leaves that room.
        for (left, right, first) in [(300.0, 560.0, "0.11.0 in"), (300.0, 490.0, "2d 03h 12m 05s")] {
            let (shown, said, _) = run(left, right);
            assert!(shown && said[0].0 == first, "{said:?}");
            assert!(said.iter().all(|(_, r)| r.left() > left && r.right() < right), "{said:?}");
        }
        let (shown, said, _) = run(300.0, 330.0);
        assert!(!shown && said.is_empty());
    }

    #[test]
    fn the_countdown_reads_on_a_light_ground() {
        let p = theme::builtin("mojave").palette;
        theme::set_palette(p);
        let (worn, ctx) = grille_of(120);
        let shapes = frame(&ctx, Some(worn), |ui| assert!(draw_countdown(ui, "0.11.0", time(), Some((100.0, 900.0)))));
        let said = words(&shapes);
        let backs: Vec<_> = shapes.iter().filter_map(|s| if let egui::Shape::Rect(r) = s { Some(r) } else { None }).collect();
        let [back] = backs[..] else { panic!("one backing behind both: {shapes:?}") };
        assert!(said.len() == 2 && said.iter().all(|(_, r)| back.rect.contains_rect(*r)), "{back:?} behind {said:?}");
        let under = egui::Color32::from_gray(120).blend(back.fill);
        for s in &shapes {
            if let egui::Shape::Text(t) = s {
                let ink = t.override_text_color.expect("the ground says which colour");
                assert!(theme::contrast(ink, under) >= 4.5, "{ink:?} on {under:?}");
            }
        }
    }

    #[test]
    fn without_a_grille_the_countdown_is_drawn_as_before() {
        theme::set_palette(theme::builtin("mojave").palette);
        let shapes = frame(&egui::Context::default(), None, |ui| assert!(draw_countdown(ui, "0.11.0", time(), None)));
        let [egui::Shape::Rect(pill), egui::Shape::Text(_), egui::Shape::Text(_)] = &shapes[..] else { panic!("the pill and its words: {shapes:?}") };
        assert_eq!((pill.fill, pill.rect.height(), pill.rect.center()), (theme::p().selected, 34.0, egui::pos2(500.0, 30.0)));
    }

    #[test]
    fn top_bar_waits_for_buttons_before_drawing_readout_or_pill() {
        theme::set_palette(theme::builtin("mojave").palette);
        // With a readout style: receives Some((left, right)), draws mesh readout and no plain pill.
        let (worn, ctx) = grille();
        let saw_room = std::cell::Cell::new(None);
        let shapes = frame(&ctx, Some(worn.clone()), |ui| {
            top_bar_middle(ui, 100.0, 900.0, |ui, room| {
                saw_room.set(room);
                draw_countdown(ui, "0.11.0", time(), room)
            });
        });
        assert_eq!(saw_room.get(), Some((100.0, 900.0)));
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Mesh(_))), "readout mesh must draw: {shapes:?}");
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == theme::p().selected)), "no plain pill on readout style: {shapes:?}");

        // With a readout style and too little room: countdown returns false so centre ornament may draw.
        let shown = std::cell::Cell::new(true);
        frame(&ctx, Some(worn), |ui| {
            top_bar_middle(ui, 300.0, 330.0, |ui, room| {
                let ok = draw_countdown(ui, "0.11.0", time(), room);
                shown.set(ok);
                ok
            });
        });
        assert!(!shown.get());

        // Without a readout style (unstyled / Riveted Metal): plain pill stays inside [left, right].
        let plain_ctx = egui::Context::default();
        let saw_room_plain = std::cell::Cell::new(None);
        let plain_shapes = frame(&plain_ctx, None, |ui| {
            top_bar_middle(ui, 360.0, 700.0, |ui, room| {
                saw_room_plain.set(room);
                draw_countdown(ui, "0.11.0", time(), room)
            });
        });
        assert_eq!(saw_room_plain.get(), Some((360.0, 700.0)));
        let Some(egui::Shape::Rect(pill)) = plain_shapes.iter().find(|s| matches!(s, egui::Shape::Rect(r) if r.fill == theme::p().selected)) else {
            panic!("expected plain pill: {plain_shapes:?}");
        };
        assert!(pill.rect.left() >= 360.0 && pill.rect.right() <= 700.0, "pill escaped room: {:?}", pill.rect);

        // Without a readout style and too little room: returns false rather than overlapping.
        let plain_shown = std::cell::Cell::new(true);
        frame(&plain_ctx, None, |ui| {
            top_bar_middle(ui, 360.0, 500.0, |ui, room| {
                let ok = draw_countdown(ui, "0.11.0", time(), room);
                plain_shown.set(ok);
                ok
            });
        });
        assert!(!plain_shown.get());
    }
}

#[cfg(test)]
mod bottom_version_tests {
    use super::*;
    use crate::skin_paint::tests::{frame, grille};

    fn text_shapes(shapes: &[egui::Shape]) -> Vec<(String, Color32)> {
        shapes.iter().filter_map(|s| {
            if let egui::Shape::Text(t) = s {
                let own = t.galley.job.sections.first().map_or(Color32::PLACEHOLDER, |sec| sec.format.color);
                let ink = t.override_text_color.unwrap_or(if own == Color32::PLACEHOLDER { t.fallback_color } else { own });
                Some((t.galley.text().to_string(), ink))
            } else {
                None
            }
        }).collect()
    }

    #[test]
    fn nightly_bottom_version_has_no_badge_and_does_not_stretch() {
        let p = theme::builtin("mojave").palette;
        theme::set_palette(p);
        let (worn, ctx) = grille();
        let h = std::cell::Cell::new(0.0);
        let shapes = frame(&ctx, Some(worn), |ui| {
            skin_paint::row(ui, true, |ui| {
                h.set(bottom_version(ui, "bottom_bar", 48.0, "20261229.1", Channel::Nightly).rect.height());
            });
        });
        let said = text_shapes(&shapes);
        assert_eq!(said.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["Nightly 29 Dec 2026"]);
        assert!(!said.iter().any(|(t, _)| t == "NIGHTLY"), "no separate NIGHTLY badge: {said:?}");
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == p.gold)), "no gold badge fill: {shapes:?}");
        assert!(h.get() > 0.0 && h.get() < 40.0, "label must hug text height, not stretch to bar height: {}", h.get());
    }

    #[test]
    fn unstyled_bottom_version_accents_nightly_and_mutes_stable() {
        let p = theme::builtin("mojave").palette;
        theme::set_palette(p);
        let ctx = egui::Context::default();
        let nightly = frame(&ctx, None, |ui| {
            bottom_version(ui, "bottom_bar", 48.0, "20261229.1", Channel::Nightly);
        });
        let stable = frame(&ctx, None, |ui| {
            bottom_version(ui, "bottom_bar", 48.0, "0.9.2", Channel::Stable);
        });
        let nightly_text = text_shapes(&nightly);
        let stable_text = text_shapes(&stable);
        assert_eq!(nightly_text, [("Nightly 29 Dec 2026".to_string(), p.accent_text)]);
        assert_eq!(stable_text, [("v0.9.2".to_string(), p.weak)]);
    }
}

#[cfg(test)]
mod codemods_gate_tests {
    use super::*;

    #[test]
    fn code_mods_page_is_in_the_left_column_for_everyone() {
        let nav = nav_pages();
        assert!(nav.contains(&(Page::CodeMods, "CODE MODS")), "no environment switch hides it (#8194)");
        let at = |p: Page| nav.iter().position(|(page, _)| *page == p).unwrap();
        assert_eq!(at(Page::CodeMods), at(Page::Mods) + 1, "CODE MODS follows MODS");
    }

    #[test]
    fn unreadable_plugins_txt_blocks_auto_sync_even_after_profile_load() {
        let dir = std::env::temp_dir().join(format!("nvf-plugins-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("plugins.txt");
        let raw = [0xFFu8, 0xFE, 0x00, 0x80];
        std::fs::write(&bad, raw).unwrap();

        let (mods, missing, read_error, err_msg) = load_plugins_file_state(&bad, true, false);
        assert!(mods.is_none());
        assert!(!missing);
        assert!(read_error);
        assert!(err_msg.is_some());
        assert!(!allow_auto_sync_plugins_file(read_error, missing, 5));
        assert_eq!(std::fs::read(&bad).unwrap(), raw);

        let fresh = dir.join("missing_plugins.txt");
        let (fresh_mods, fresh_missing, fresh_err, fresh_msg) = load_plugins_file_state(&fresh, true, false);
        assert!(fresh_mods.is_some());
        assert!(fresh_missing);
        assert!(!fresh_err);
        assert!(fresh_msg.is_none());
        assert!(allow_auto_sync_plugins_file(fresh_err, fresh_missing, 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_plugins_txt_stays_protected_across_transient_not_found() {
        let dir = std::env::temp_dir().join(format!("nvf-plugins-transient-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plugins.txt");
        let raw = [0xFFu8, 0xFE, 0x00, 0x80];
        std::fs::write(&path, raw).unwrap();

        let (mods, missing, read_error, _) = load_plugins_file_state(&path, true, false);
        assert!(mods.is_none());
        assert!(!missing);
        assert!(read_error);

        std::fs::remove_file(&path).unwrap();
        let (mods2, missing2, read_error2, _) = load_plugins_file_state(&path, true, read_error);
        assert!(mods2.is_none());
        assert!(!missing2);
        assert!(read_error2);

        std::fs::write(&path, raw).unwrap();
        assert!(!allow_auto_sync_plugins_file(read_error2, missing2, 5));
        assert_eq!(std::fs::read(&path).unwrap(), raw);

        std::fs::write(&path, "FalloutNV.esm\n").unwrap();
        let (mods3, missing3, read_error3, err3) = load_plugins_file_state(&path, true, read_error2);
        assert!(mods3.is_some());
        assert!(!missing3);
        assert!(!read_error3);
        assert!(err3.is_none());
        assert!(allow_auto_sync_plugins_file(read_error3, missing3, 1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_name_replacement_invalidates_in_flight_scan_despite_identical_rows() {
        let rows = vec![ModRow::module("ModA", true), ModRow::module("ModB", true)];
        let started_gen = 4u64;
        let started_key = scan::mod_rows_key(&rows);
        assert!(!scan_result_is_obsolete(started_gen, started_gen, started_key, &rows));
        let after_replace_gen = started_gen.wrapping_add(1);
        assert!(scan_result_is_obsolete(started_gen, after_replace_gen, started_key, &rows));
    }

    #[test]
    fn enter_mods_consumes_entry_refresh_even_when_initial_scan_finishes_early() {
        assert!(!should_queue_mods_entry_refresh(true, true, false));
        assert!(should_queue_mods_entry_refresh(true, false, false));
        assert!(!should_queue_mods_entry_refresh(true, false, true));
    }
}

/// Reads `plugins.txt` distinguishing `ErrorKind::NotFound` (fresh home) from unreadable /
/// invalid UTF-8 errors so automatic sync never overwrites an existing unreadable file.
pub(in crate::app) fn load_plugins_file_state(
    path: &Path,
    has_game: bool,
    prev_read_error: bool,
) -> (Option<plugins::PluginList>, bool, bool, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(t) => (Some(plugins::PluginList::parse(&t)), false, false, None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if prev_read_error {
                (None, false, true, None)
            } else {
                (has_game.then(plugins::PluginList::default), true, false, None)
            }
        }
        Err(e) => (None, false, true, Some(format!("{}: {e}", path.display()))),
    }
}

pub(in crate::app) fn allow_auto_sync_plugins_file(read_error: bool, file_missing: bool, added: usize) -> bool {
    !read_error && (file_missing || added > 0)
}

pub(in crate::app) fn scan_result_is_obsolete(started_gen: u64, current_gen: u64, started_rows_key: u64, current_rows: &[ModRow]) -> bool {
    started_gen != current_gen || started_rows_key != scan::mod_rows_key(current_rows)
}

pub(super) fn should_queue_mods_entry_refresh(on_mods: bool, was_mods: bool, mod_scan_active: bool) -> bool {
    on_mods && !was_mods && !mod_scan_active
}

/// Whether a non-switch settings row (slider or choice list, e.g. `better-flashlight-ini`)
/// has been moved off its default value (`mod_overlap::find_with_files` contract).
fn value_moved_off_default(current: Option<&str>, default: Option<&str>) -> bool {
    match (current, default) {
        (Some(cur), Some(def)) => cur.trim() != def.trim(),
        (Some(_), None) => true,
        (None, _) => false,
    }
}

#[cfg(test)]
mod overlap_default_tests {
    use super::value_moved_off_default;

    #[test]
    fn non_switch_row_counts_active_only_when_moved_off_default() {
        assert!(!value_moved_off_default(None, Some("1.0")));
        assert!(!value_moved_off_default(Some("1.0"), Some("1.0")));
        assert!(!value_moved_off_default(Some(" 1.0 "), Some("1.0")));
        assert!(value_moved_off_default(Some("1.5"), Some("1.0")));
        assert!(value_moved_off_default(Some("2.0"), None));
        assert!(!value_moved_off_default(None, None));
    }
}

#[cfg(test)]
mod overwrite_mod_tests {
    use super::*;

    #[test]
    fn move_overwrite_to_mod_leaves_gameroot_in_place() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("nvf-overwrite-mod-{}-{stamp}", std::process::id()));
        let overwrite = root.join("overwrite");
        let dest = root.join("mods/Overwrite");
        std::fs::create_dir_all(overwrite.join("Config")).unwrap();
        std::fs::create_dir_all(overwrite.join("GameRoot")).unwrap();
        std::fs::write(overwrite.join("Config/a.ini"), b"cfg").unwrap();
        std::fs::write(overwrite.join("Over.esp"), b"esp").unwrap();
        std::fs::write(overwrite.join("GameRoot/settings.txt"), b"stay").unwrap();

        assert!(move_overwrite_to_mod(&overwrite, &dest).unwrap());
        assert_eq!(std::fs::read(dest.join("Config/a.ini")).unwrap(), b"cfg");
        assert_eq!(std::fs::read(dest.join("Over.esp")).unwrap(), b"esp");
        assert!(!dest.join("GameRoot").exists());
        assert!(!overwrite.join("Config").exists());
        assert!(!overwrite.join("Over.esp").exists());
        assert_eq!(std::fs::read(overwrite.join("GameRoot/settings.txt")).unwrap(), b"stay");

        // GameRoot-only overwrite is a no-op and does not create dest.
        let dest2 = root.join("mods/Overwrite 2");
        assert!(!move_overwrite_to_mod(&overwrite, &dest2).unwrap());
        assert!(!dest2.exists());
        assert_eq!(std::fs::read(overwrite.join("GameRoot/settings.txt")).unwrap(), b"stay");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_and_one_name_refuse_reserved_and_non_mod_names() {
        let root = std::env::temp_dir().join(format!("nvf-rename-m0-{}", std::process::id()));
        let mods = root.join("mods");
        std::fs::create_dir_all(mods.join("ValidMod")).unwrap();
        for bad in ["CON", "NUL.txt", "COM1", "Textures.", "foo."] {
            assert!(App::one_name(bad).is_err(), "one_name must reject {bad}");
        }
        for bad in ["Textures", "GameRoot", "Config", "Foo_separator", "target", "mod.mohidden", "CON"] {
            assert!(App::rename_mod_dir(&mods, "ValidMod", bad).is_err(), "rename_mod_dir must reject {bad}");
        }
        assert!(mods.join("ValidMod").is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }
}
