//! Right-pane Mods tabs: Conflicts, Log, Overwrite, Downloads, Tools, Saves, and stubs.

use super::super::*;

/// The Tools tab's outside programs, in the launcher home.
pub(in crate::app) const TOOLS: &str = "tools.txt";

/// The tools whose first Run was confirmed, in the launcher home (`tools::read_acks`).
pub(in crate::app) const TOOL_ACKS: &str = "tools-ack.txt";

/// The Downloads tab's archives, in the launcher home: a copy of each installed archive.
pub(in crate::app) const DOWNLOADS: &str = "downloads";

/// What a click on a Tools tab row asked for. Applied after the rows are drawn.
pub(in crate::app) enum ToolAct {
    Run(usize),
    Locate(usize),
    Edit(usize),
    Remove(usize),
}

/// What the tool editor window ended a frame with.
pub(in crate::app) enum ToolEditAct {
    Save,
    Cancel,
}

/// Every file below the overwrite folder: its path with forward slashes and the case it has on
/// disk, and its size in bytes. Symlinks are left out, as in [`mod_file_keys`].
pub(in crate::app) fn overwrite_files(dir: &Path) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&folder) else { continue };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_symlink() {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(rel) = path.strip_prefix(dir) else { continue };
            let name = rel.to_string_lossy().replace('\\', "/");
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.push((name, size));
        }
    }
    out.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    out
}

/// One archive copy into the Downloads folder running off the UI thread (`keep_download`).
pub(in crate::app) struct KeepJob {
    /// The mod the archive was installed as, for the message when the copy fails.
    pub(in crate::app) mod_name: String,
    /// Where the copy goes: `<home>/downloads/<archive name>`.
    pub(in crate::app) dest: PathBuf,
    /// A different archive of that name was there before.
    pub(in crate::app) replaced: bool,
    /// The copy's result: true when copied, false when an archive of that size was there.
    pub(in crate::app) rx: Receiver<Result<bool, String>>,
    /// Bytes copied so far, written by the copy's thread.
    pub(in crate::app) done: Arc<AtomicU64>,
    /// The archive's size, for the progress shown while it copies.
    pub(in crate::app) total: u64,
}

/// `path` resolved as far as it exists: its nearest existing folder made canonical, with the
/// rest of the path after it. `None` when the rest climbs out (`..`) or nothing of it exists.
pub(in crate::app) fn resolve_existing(path: &Path) -> Option<PathBuf> {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            if rest.iter().any(|c: &std::path::Component| !matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
                return None;
            }
            return Some(rest.iter().rev().fold(real, |p, c| p.join(c)));
        }
        rest.push(at.components().next_back()?);
        at = at.parent()?;
    }
}

/// `<dest>.nvf<pid>.part`: where a Downloads copy is written before it is renamed into place.
/// The launcher's process id in the name tells [`sweep_parts`] whose copy it is.
pub(in crate::app) fn part_path(dest: &Path) -> PathBuf {
    let mut part = dest.as_os_str().to_owned();
    part.push(format!(".nvf{}.part", std::process::id()));
    PathBuf::from(part)
}

/// The launcher that writes a `.part` file: the pid in `<name>.nvf<pid>.part` ([`part_path`]),
/// `Some(None)` for a plain `<name>.part` (launchers before #5395's sweep), `None` for a name
/// that is no `.part` at all.
pub(in crate::app) fn part_owner(name: &str) -> Option<Option<u32>> {
    let stem = name.strip_suffix(".part")?;
    let pid = stem.rsplit_once(".nvf").map(|(_, pid)| pid).filter(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())).and_then(|pid| pid.parse().ok());
    Some(pid)
}

/// On start (#5395): removes the `.part` files of Downloads copies cut short, in `dir` only
/// (not its subfolders): those of a launcher that is gone (`alive` says no), and plain ones
/// from launchers before the pid was in the name. Never this launcher's own, never a folder
/// or a link. Returns what was removed; each one is also said in a line.
pub(in crate::app) fn sweep_parts(dir: &Path, alive: impl Fn(u32) -> bool) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut removed = Vec::new();
    for entry in rd.flatten() {
        let Some(owner) = entry.file_name().to_str().and_then(part_owner) else { continue };
        if owner.is_some_and(|pid| pid == std::process::id() || alive(pid)) {
            continue;
        }
        let path = entry.path();
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            eprintln!("launcher: removed a Downloads copy cut short: {}", path.display());
            removed.push(path);
        }
    }
    removed
}

/// Copies `src` to `dest` through `<dest>.part`, renamed into place once the copy is whole,
/// so a copy cut short is never taken for an archive; a failed copy's `.part` is removed.
/// A kept file of the same size is taken as the same archive: nothing is copied and the
/// result is false, even when its bytes differ. One of another size (a newer archive under
/// the same name) is replaced, so Install… installs what was installed last. The copy goes
/// 1 MiB at a time and adds each piece to `done`, so the window can show how far it is.
pub(in crate::app) fn keep_copy(src: &Path, dest: &Path, done: &AtomicU64) -> Result<bool, String> {
    let same = dest.metadata().ok().zip(src.metadata().ok()).is_some_and(|(kept, new)| kept.len() == new.len());
    if same {
        return Ok(false);
    }
    let part = part_path(dest);
    copy_counted(src, &part, done).and_then(|_| std::fs::rename(&part, dest)).map(|_| true).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("{}: {e}", dest.display())
    })
}

/// Copies `src` to a new `dest`, 1 MiB at a time, adding each piece's size to `done`.
pub(in crate::app) fn copy_counted(src: &Path, dest: &Path, done: &AtomicU64) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut from = std::fs::File::open(src)?;
    let mut to = std::fs::File::create(dest)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        to.write_all(&buf[..n])?;
        done.fetch_add(n as u64, Ordering::Relaxed);
    }
    to.sync_all()
}

/// Every file in a downloads folder, with its size, in name order. Only the folder itself is
/// read: a subfolder there is not an archive.
pub(in crate::app) fn download_files(dir: &Path) -> Vec<(String, u64)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, u64)> = rd
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            if name.to_ascii_lowercase().ends_with(".part") {
                return None; // a copy cut short (`keep_copy`), not an archive
            }
            let size = entry.metadata().ok().filter(|m| m.is_file())?.len();
            Some((name, size))
        })
        .collect();
    out.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    out
}

/// The file a mod's install record names: `from <file> · <when>` ([`scan::source_line`]).
pub(in crate::app) fn source_file(source: &str) -> Option<&str> {
    source.strip_prefix("from ")?.split(" · ").next()
}

/// A size in bytes, as the Overwrite and Downloads tabs show it.
pub(in crate::app) fn byte_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
    }
}

/// Where row `row` of a list is after row `removed` was taken out: one up when it was below,
/// gone when it was that row.
pub(in crate::app) fn row_after_remove(row: usize, removed: usize) -> Option<usize> {
    match row.cmp(&removed) {
        std::cmp::Ordering::Less => Some(row),
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(row - 1),
    }
}

/// The last `n` lines of `text`, in order.
pub(in crate::app) fn log_tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// A tab whose feature has not landed yet: what it will hold, and that it is coming.
pub(in crate::app) fn coming_tab(ui: &mut egui::Ui, what: &str) {
    ui.label(RichText::new(what).small().color(theme::p().weak));
    ui.label(RichText::new("Not built yet.").small().color(theme::p().weak));
}

impl App {
    /// Which mod wins each loose file both it and another enabled mod have. A lower mod wins.
    pub(in crate::app) fn conflicts_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Winner").small().color(theme::p().winner));
            ui.label(RichText::new("beats").small().color(theme::p().weak)).on_hover_text("A lower mod in the list wins a loose file it shares with a higher one. Expand a line for the files.");
            ui.label(RichText::new("losers").small().color(theme::p().loser));
            ui.checkbox(&mut self.conflicts_selected_only, "Selected mods only").on_hover_text("Only the mods selected in the list (Ctrl-click adds one, Shift-click picks a range).");
        });
        let order: Vec<&str> = self.mod_rows.iter().map(|r| r.name.as_str()).collect();
        let place = |m: &str| order.iter().position(|n| *n == m).unwrap_or(usize::MAX);
        let mut winners: Vec<&String> = self.clashes.iter().filter(|(_, notes)| notes.iter().any(|n| n.wins)).map(|(name, _)| name).collect();
        winners.sort_by_key(|m| place(m));
        let only: Option<HashSet<String>> = self.conflicts_selected_only.then(|| {
            self.mod_selected.selected.clone()
        });
        let mut copied: Option<String> = None;
        egui::ScrollArea::both().id_salt("conflict-rows").auto_shrink([false, false]).show(ui, |ui| {
            let mut shown = 0usize;
            for winner in winners {
                let notes = &self.clashes[winner];
                let losers: Vec<&Clash> = {
                    let mut l: Vec<_> = notes.iter().filter(|n| n.wins).collect();
                    l.sort_by_key(|n| place(&n.other));
                    l
                };
                if let Some(only) = &only {
                    if !only.contains(winner) && !losers.iter().any(|n| only.contains(&n.other)) {
                        continue;
                    }
                }
                shown += 1;
                let names: Vec<&str> = losers.iter().map(|n| n.other.as_str()).collect();
                let files: usize = losers.iter().flat_map(|n| n.files.iter()).collect::<HashSet<_>>().len();
                let title = RichText::new(format!("{winner}  beats  {}", names.join(", "))).color(theme::p().winner);
                let head = egui::CollapsingHeader::new(title).id_salt(("conflict", winner)).show(ui, |ui| {
                    for n in &losers {
                        for f in &n.files {
                            ui.label(RichText::new(format!("{f}  (also in {})", n.other)).small().color(theme::p().weak));
                        }
                    }
                });
                head.header_response.on_hover_text(format!("{files} shared files. The copies in {} are not used.", names.join(", "))).context_menu(|ui| {
                    if ui.add(theme::button(theme::Kind::Regular, "Copy file paths")).clicked() {
                        let paths: Vec<String> = losers.iter().flat_map(|n| n.files.iter().cloned()).collect();
                        copied = Some(paths.join("\n"));
                        ui.close();
                    }
                });
            }
            if shown == 0 {
                ui.label(RichText::new("No conflicts between enabled mods.").small().color(theme::p().weak));
            }
        });
        if let Some(text) = copied {
            ui.ctx().copy_text(text);
        }
    }

    /// The mod manager's log (`mods.log` in the logs folder), newest last.
    pub(in crate::app) fn log_tab(&mut self, ui: &mut egui::Ui) {
        if self.mod_log.is_none() {
            let text = self.home.as_ref().and_then(|h| std::fs::read_to_string(h.logs().join("mods.log")).ok()).unwrap_or_default();
            self.mod_log = Some(log_tail(&text, LOG_LINES));
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Mod manager log").small().color(theme::p().accent_text)).on_hover_text("Installs, removals and other changes this page made.");
            if ui.add(theme::button(theme::Kind::Regular, "Reload").small()).clicked() {
                self.mod_log = None;
            }
            if let Some(h) = &self.home {
                if ui.add(theme::button(theme::Kind::Regular, "Open logs folder").small()).clicked() {
                    launch::open_folder(&h.logs());
                }
            }
        });
        let text = self.mod_log.clone().unwrap_or_default();
        egui::ScrollArea::both().id_salt("mod-log").auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            if text.is_empty() {
                ui.label(RichText::new("Nothing logged yet.").small().color(theme::p().weak));
            } else {
                ui.label(RichText::new(text).small().monospace());
            }
        });
    }

    /// The overwrite folder: loose files the game or a tool wrote, outside any mod.
    pub(in crate::app) fn overwrite_tab(&mut self, ui: &mut egui::Ui) {
        let Some(dir) = self.overwrite_dir() else {
            ui.label(RichText::new("Overwrite is off: its folder would be inside the game folder or the original game's Documents folder.").small().color(theme::p().weak));
            return;
        };
        if self.overwrite_list.is_none() {
            self.overwrite_list = Some(overwrite_files(&dir));
        }
        let files = self.overwrite_list.clone().unwrap_or_default();
        let total: u64 = files.iter().map(|(_, size)| *size).sum();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Overwrite").small().color(theme::p().accent_text)).on_hover_text("The launcher's overwrite folder. Files here take precedence over installed mods. GameRoot stays here when you make a mod.");
            let count = if files.len() == 1 { "1 file".to_string() } else { format!("{} files", files.len()) };
            ui.label(RichText::new(count).small().color(theme::p().weak));
            if total > 0 {
                ui.label(RichText::new(byte_size(total)).small().color(theme::p().weak));
            }
            if ui.add(theme::button(theme::Kind::Regular, "Reload").small()).clicked() {
                self.overwrite_list = None;
            }
            if ui.add(theme::button(theme::Kind::Regular, "Open the folder").small()).clicked() {
                // Made on first use: the system opener refuses a folder that is not there.
                let _ = std::fs::create_dir_all(&dir);
                launch::open_folder(&dir);
            }
            let running = self.running();
            let has_movable = files.iter().any(|(rel, _)| !is_overwrite_game_root_rel(rel));
            let can_make = !running && has_movable;
            let make = ui.add_enabled(can_make, theme::button(theme::Kind::Regular, "Make a mod from it"));
            let make = if can_make {
                make.on_hover_text("Moves everything here except GameRoot into a new mod at the bottom of the list, where its files win.")
            } else if running {
                make.on_disabled_hover_text("The game is running.")
            } else if !files.is_empty() {
                make.on_disabled_hover_text("Nothing to move yet: only GameRoot files are in Overwrite, which stay there.")
            } else {
                make.on_disabled_hover_text("Nothing to move yet: Overwrite is empty.")
            };
            if make.clicked() {
                self.make_mod_from_overwrite(None);
            }
        });
        egui::ScrollArea::both().id_salt("overwrite-files").auto_shrink([false, false]).show(ui, |ui| {
            if files.is_empty() {
                ui.label(RichText::new("Nothing here. The game and tools do not write here yet: a file put in this folder can be made into a mod.").small().color(theme::p().weak));
                return;
            }
            egui::Grid::new("overwrite-grid").striped(true).num_columns(2).spacing([16.0, 2.0]).show(ui, |ui| {
                for (rel, size) in files.iter().take(OVERWRITE_LINES) {
                    ui.add(egui::Label::new(RichText::new(rel).small().monospace()).truncate()).on_hover_text(format!("{rel}: {}", byte_size(*size)));
                    ui.label(RichText::new(byte_size(*size)).small().color(theme::p().weak));
                    ui.end_row();
                }
            });
            if files.len() > OVERWRITE_LINES {
                ui.label(RichText::new(format!("…and {} more files.", files.len() - OVERWRITE_LINES)).small().color(theme::p().weak));
            }
        });
    }

    /// The Tools tab: outside programs the player sets (plan item 33), each with its own
    /// arguments and folder. A tool sees the game folder's Data as it is; the mod list's
    /// layers are not visible to it.
    pub(in crate::app) fn tools_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Programs started here see the game folder's Data as it is: files a mod adds are not visible to them yet.").small().color(theme::p().weak)).on_hover_text("Nothing is downloaded or bundled: every path is one the player picked.");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 190.0).max(80.0);
            ui.add(theme::text_line(&mut self.tool_name).hint_text("Name the tool").desired_width(width));
            let hover = if cfg!(windows) { "Pick a program, a .sh file or an AppImage. Nothing is copied." } else { "Pick a program, a .sh file or an AppImage in a file dialog, or type its path when the system has none. Nothing is copied." };
            if ui.add(theme::button(theme::Kind::Regular, "Add a tool…")).on_hover_text(hover).clicked() {
                if cfg!(windows) {
                    if let Some(path) = pick_file("Add a tool") {
                        self.add_tool(&path);
                    }
                } else {
                    self.ask_path(PathBox::new("Add a tool", PathKind::File, PathFor::AddTool));
                }
            }
        });
        ui.add_space(6.0);
        if self.tools.is_empty() {
            ui.label(RichText::new("No tools yet. FNVEdit, BSArch, bsatool and an archive tool can be added here; each keeps its own arguments and folder.").small().color(theme::p().weak));
            return;
        }
        let mut act: Option<ToolAct> = None;
        let game_root = self.game().map(|g| g.root);
        egui::ScrollArea::vertical().id_salt("tools-list").auto_shrink([false, false]).show(ui, |ui| {
            for (index, tool) in self.tools.iter().enumerate() {
                let path = tools::resolved_path(&tool.path, game_root.as_deref());
                let found = path.is_file();
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&tool.name).strong());
                    let shown = if tool.path.trim().is_empty() { path.display().to_string() } else { tool.path.clone() };
                    ui.add(egui::Label::new(RichText::new(shown).small().color(theme::p().weak)).truncate()).on_hover_text(path.display().to_string());
                    if !found {
                        ui.label(RichText::new("not found").small().color(theme::p().bad));
                    }
                    if ui.add_enabled(found, theme::button(theme::Kind::Regular, "Run")).on_hover_text("Starts the program with the arguments on its row.").clicked() {
                        act = Some(ToolAct::Run(index));
                    }
                    let locate = if found { None } else { Some(ui.add(theme::button(theme::Kind::Regular, "Locate…"))) };
                    let locate = if cfg!(windows) { locate } else { locate.map(|b| b.on_hover_text("Pick where the program is now in a file dialog, or type its path when the system has none.")) };
                    if locate.is_some_and(|b| b.clicked()) {
                        act = Some(ToolAct::Locate(index));
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Edit…")).clicked() {
                        act = Some(ToolAct::Edit(index));
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Remove")).clicked() {
                        act = Some(ToolAct::Remove(index));
                    }
                });
                let mut parts = Vec::new();
                if !tool.args.trim().is_empty() {
                    parts.push(tool.args.trim().to_string());
                }
                if !tool.workdir.trim().is_empty() {
                    parts.push(format!("in {}", tool.workdir.trim()));
                }
                if tool.close {
                    parts.push("closes the launcher".to_string());
                }
                if !parts.is_empty() {
                    ui.label(RichText::new(parts.join(" · ")).small().color(theme::p().weak));
                }
                ui.separator();
            }
        });
        match act {
            Some(ToolAct::Run(index)) => self.ask_or_run_tool(ui.ctx(), index),
            Some(ToolAct::Locate(index)) => {
                if cfg!(windows) {
                    if let Some(path) = pick_file("Locate the tool") {
                        self.set_tool_path(index, &path);
                    }
                } else {
                    let stored = self.tools.get(index).map(|t| t.path.trim().to_string()).unwrap_or_default();
                    self.ask_path(PathBox::new("Locate the tool", PathKind::File, PathFor::LocateTool(index, stored)));
                }
            }
            Some(ToolAct::Edit(index)) => self.begin_tool_edit(index),
            Some(ToolAct::Remove(index)) => self.remove_tool(index),
            None => {}
        }
        self.tool_ask_window(ui.ctx());
    }

    /// The tool editor, its own window while a tool's Edit… is open: Name, Program, Arguments,
    /// Start in and the close box, with Save and Cancel at the bottom. Escape or
    /// the close button is Cancel (Escape only while no path box is open over it).
    pub(in crate::app) fn tool_edit_window(&mut self, ctx: &egui::Context) {
        let Some(index) = self.tool_edit else { return };
        if index >= self.tools.len() {
            self.tool_edit = None;
            return;
        }
        let game_root = self.game().map(|g| g.root);
        let mut open = true;
        let mut act: Option<ToolEditAct> = None;
        let title = self.tools[index].name.clone();
        egui::Window::new(format!("Edit {title}"))
            .collapsible(false)
            .resizable(false)
            .constrain(true)
            .max_size(fit_to_screen(ctx))
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(480.0);
                let field = 320.0;
                egui::Grid::new("tool-edit-grid").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                    ui.label(RichText::new("Name").small().color(theme::p().weak));
                    ui.add(theme::text_line(&mut self.tool_edit_name).desired_width(field));
                    ui.end_row();

                    ui.label(RichText::new("Program").small().color(theme::p().weak));
                    ui.horizontal(|ui| {
                        ui.add(theme::text_line(&mut self.tool_edit_path).desired_width(field));
                        if ui.add(theme::button(theme::Kind::Regular, "Locate…")).clicked() {
                            if cfg!(windows) {
                                if let Some(path) = pick_file("Locate the tool") {
                                    self.tool_edit_path = tools::stored_path(&path, game_root.as_deref());
                                }
                            } else {
                                // The box takes full paths: a stored path relative to the game folder is shown resolved.
                                let shown = if self.tool_edit_path.trim().is_empty() { String::new() } else { tools::resolved_path(&self.tool_edit_path, game_root.as_deref()).display().to_string() };
                                self.ask_path(PathBox::new("Locate the tool", PathKind::File, PathFor::ToolEditPath(index)).with_text(&shown));
                            }
                        }
                    });
                    ui.end_row();

                    ui.label(RichText::new("Arguments").small().color(theme::p().weak));
                    ui.add(theme::text_line(&mut self.tool_edit_args).hint_text("for example -FNV -edit").desired_width(field));
                    ui.end_row();

                    ui.label(RichText::new("Start in").small().color(theme::p().weak));
                    ui.horizontal(|ui| {
                        ui.add(theme::text_line(&mut self.tool_edit_work).hint_text("the program's own folder when empty").desired_width(field));
                        if ui.add(theme::button(theme::Kind::Regular, "Browse…")).clicked() {
                            if cfg!(windows) {
                                if let Some(path) = pick_folder("Start the tool in") {
                                    self.tool_edit_work = tools::stored_path(&path, game_root.as_deref());
                                }
                            } else {
                                let shown = if self.tool_edit_work.trim().is_empty() { String::new() } else { tools::resolved_path(&self.tool_edit_work, game_root.as_deref()).display().to_string() };
                                self.ask_path(PathBox::new("Start the tool in", PathKind::Folder, PathFor::ToolEditWorkdir(index)).with_text(&shown));
                            }
                        }
                    });
                    ui.end_row();
                });
                ui.add_space(4.0);
                ui.checkbox(&mut self.tool_edit_close, "Close the launcher when it starts");
                if let Some(error) = &self.tool_edit_error {
                    ui.label(RichText::new(error).small().color(theme::p().bad));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.add(gold_button("Save", true)).clicked() {
                        act = Some(ToolEditAct::Save);
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                        act = Some(ToolEditAct::Cancel);
                    }
                });
            });
        if !open || (self.path_box.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
            act = Some(ToolEditAct::Cancel);
        }
        match act {
            Some(ToolEditAct::Save) => self.save_tool_edit(),
            Some(ToolEditAct::Cancel) => self.tool_edit = None,
            None => {}
        }
    }

    /// Adds a tool the player picked, under the typed name or the program's own.
    pub(in crate::app) fn add_tool(&mut self, path: &Path) {
        let name = if self.tool_name.trim().is_empty() {
            path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Tool".to_string())
        } else {
            self.tool_name.trim().to_string()
        };
        let game_root = self.game().map(|g| g.root);
        self.tools.push(Tool { name: name.clone(), path: tools::stored_path(path, game_root.as_deref()), args: String::new(), workdir: String::new(), ..Tool::default() });
        self.tool_name.clear();
        self.after_tools(format!("Added {name}. Set its arguments on its row."));
    }

    pub(in crate::app) fn begin_tool_edit(&mut self, index: usize) {
        let Some(tool) = self.tools.get(index).cloned() else { return };
        self.tool_edit_name = tool.name;
        self.tool_edit_path = tool.path;
        self.tool_edit_args = tool.args;
        self.tool_edit_work = tool.workdir;
        self.tool_edit_close = tool.close;
        self.tool_edit_error = None;
        self.tool_edit = Some(index);
    }

    pub(in crate::app) fn save_tool_edit(&mut self) {
        let Some(index) = self.tool_edit else { return };
        let name = self.tool_edit_name.trim().to_string();
        let path = self.tool_edit_path.trim().to_string();
        if name.is_empty() || path.is_empty() {
            self.tool_edit_error = Some("A tool needs a name and a program.".into());
            return;
        }
        let Some(tool) = self.tools.get_mut(index) else {
            self.tool_edit = None;
            return;
        };
        tool.name = name.clone();
        tool.path = path;
        tool.args = self.tool_edit_args.trim().to_string();
        tool.workdir = self.tool_edit_work.trim().to_string();
        tool.close = self.tool_edit_close;
        self.tool_edit = None;
        self.after_tools(format!("Saved {name}."));
    }

    pub(in crate::app) fn remove_tool(&mut self, index: usize) {
        if index >= self.tools.len() {
            return;
        }
        let tool = self.tools.remove(index);
        // The rows below the removed one move up by one: the editor and an open path box or file
        // dialog for a tool follow theirs, and close when it is the removed one.
        self.tool_edit = self.tool_edit.and_then(|i| row_after_remove(i, index));
        let path_row = match self.path_box.as_mut().map(|b| &mut b.purpose) {
            Some(PathFor::LocateTool(i, _) | PathFor::ToolEditPath(i) | PathFor::ToolEditWorkdir(i)) => Some(i),
            _ => None,
        };
        if let Some(i) = path_row {
            match row_after_remove(*i, index) {
                Some(moved) => *i = moved,
                None => self.path_box = None,
            }
        }
        let dialog_row = match self.path_dialog.as_mut().map(|(_, b)| &mut b.purpose) {
            Some(PathFor::LocateTool(i, _) | PathFor::ToolEditPath(i) | PathFor::ToolEditWorkdir(i)) => Some(i),
            _ => None,
        };
        if let Some(i) = dialog_row {
            match row_after_remove(*i, index) {
                Some(moved) => *i = moved,
                None => self.path_dialog = None,
            }
        }
        self.after_tools(format!("Removed {}. The program was not deleted.", tool.name));
    }

    pub(in crate::app) fn set_tool_path(&mut self, index: usize, path: &Path) {
        let game_root = self.game().map(|g| g.root);
        let Some(tool) = self.tools.get_mut(index) else { return };
        tool.path = tools::stored_path(path, game_root.as_deref());
        let (name, path) = (tool.name.clone(), tool.path.clone());
        self.after_tools(format!("Found {name} at {path}."));
    }

    /// Run on a tool's row. A program not started from here before (by its stored path, so a
    /// moved or replaced one counts as new) first gets the notice that it may change files in
    /// the game's `Data` folder (owner's decision on #5315, 2026-12-07); a program that is not
    /// found is not asked about, `run_tool` says so.
    pub(in crate::app) fn ask_or_run_tool(&mut self, ctx: &egui::Context, index: usize) {
        let Some(tool) = self.tools.get(index) else { return };
        let game_root = self.game().map(|g| g.root);
        let found = tools::resolved_path(&tool.path, game_root.as_deref()).is_file();
        if !found || self.tool_acks.contains(tool.path.trim()) {
            self.run_tool(ctx, index);
        } else {
            self.tool_ask = Some((index, tool.path.trim().to_string()));
        }
    }

    /// The notice before a tool's first Run. Run it starts the program and remembers it in
    /// `tools-ack.txt` once it started; Cancel or closing the window starts nothing.
    pub(in crate::app) fn tool_ask_window(&mut self, ctx: &egui::Context) {
        let Some((index, asked)) = self.tool_ask.clone() else { return };
        let Some(tool) = self.tools.get(index).filter(|t| t.path.trim() == asked).cloned() else {
            self.tool_ask = None;
            return;
        };
        let mut open = true;
        let mut answer = None;
        egui::Window::new(format!("Before {} runs", tool.name))
            .collapsible(false)
            .resizable(false)
            .constrain(true)
            .max_size(fit_to_screen(ctx))
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(380.0);
                ui.label(format!("{} may change files in the game's Data folder.", tool.name));
                ui.label(RichText::new("That is up to the program you picked: NVForever itself writes nothing there, and it cannot undo what the program changes. Keep a copy of Data if you want to go back.").small().color(theme::p().weak));
                ui.label(RichText::new("Asked once for each program. A tool moved to another path asks again.").small().color(theme::p().weak));
                ui.horizontal(|ui| {
                    if ui.add(theme::button(theme::Kind::Regular, "Run it")).clicked() {
                        answer = Some(true);
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                        answer = Some(false);
                    }
                });
            });
        if answer.is_some() || !open {
            self.tool_ask = None;
        }
        if answer == Some(true) && self.run_tool(ctx, index) {
            self.tool_acks.insert(tool.path.trim().to_string());
            if let Err(e) = self.write_tool_acks() {
                self.message = Some((format!("Started {}. Not remembered, so its next Run asks again: {e}", tool.name), true));
            }
        }
    }

    /// Writes `tools-ack.txt` whole, through a temporary file beside it, as `write_tools` does.
    pub(in crate::app) fn write_tool_acks(&self) -> Result<(), String> {
        let Some(home) = self.home.clone() else { return Ok(()) };
        let path = home.root.join(TOOL_ACKS);
        guard_write(&path, self.game().as_ref()).map_err(|e| e.to_string())?;
        let temp = home.root.join(format!("{TOOL_ACKS}.tmp"));
        std::fs::write(&temp, tools::acks_text(&self.tool_acks)).map_err(|e| format!("{}: {e}", temp.display()))?;
        std::fs::rename(&temp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("{}: {e}", path.display())
        })
    }

    /// Starts a tool with its arguments, in its folder or its own. Nothing waits on it: it keeps
    /// running beside the launcher, and a thread reaps it when it ends. A tool with its close box
    /// ticked closes the launcher once it started, as Play does with CloseOnPlay. Says whether it started.
    pub(in crate::app) fn run_tool(&mut self, ctx: &egui::Context, index: usize) -> bool {
        let Some(tool) = self.tools.get(index).cloned() else { return false };
        let game_root = self.game().map(|g| g.root);
        let path = tools::resolved_path(&tool.path, game_root.as_deref());
        if !path.is_file() {
            self.message = Some((format!("{} is not at {}. Use Locate… to set it.", tool.name, path.display()), true));
            return false;
        }
        let workdir = tools::resolved_path(&tool.workdir, game_root.as_deref());
        let workdir = (!tool.workdir.trim().is_empty() && workdir.is_dir()).then_some(workdir);
        let mut command = tools::tool_command(&tool, &path, workdir.as_deref());
        match command.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                self.message = Some((format!("Started {}.", tool.name), false));
                if tool.close {
                    self.close_self(ctx, "A tool started, and its \"Close the launcher when it starts\" is on.", false);
                }
                true
            }
            Err(e) => {
                self.message = Some((format!("{}: {e}", path.display()), true));
                false
            }
        }
    }

    /// Writes the whole tools file: a temporary file beside it is renamed over it, so a failed
    /// write leaves the old list in place.
    pub(in crate::app) fn write_tools(&self) -> Result<(), String> {
        let Some(home) = self.home.clone() else { return Ok(()) };
        let path = home.root.join(TOOLS);
        guard_write(&path, self.game().as_ref()).map_err(|e| e.to_string())?;
        let temp = home.root.join(format!("{TOOLS}.tmp"));
        std::fs::write(&temp, tools::tools_text(&self.tools)).map_err(|e| format!("{}: {e}", temp.display()))?;
        std::fs::rename(&temp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("{}: {e}", path.display())
        })
    }

    /// Saves the tools file and says so, or reports why it was not saved.
    pub(in crate::app) fn after_tools(&mut self, done: String) {
        match self.write_tools() {
            Ok(()) => self.message = Some((done, false)),
            Err(e) => self.message = Some((e, true)),
        }
    }

    /// The Downloads tab: the archives kept in the launcher's `downloads` folder (plan item 23).
    /// A copy of each archive is kept after it installs; nothing is downloaded here.
    pub(in crate::app) fn library_tab(&mut self, ui: &mut egui::Ui) {
        let Some(home) = self.home.clone() else {
            ui.label(RichText::new("No launcher home folder, so no downloads.").small().color(theme::p().weak));
            return;
        };
        let dir = home.root.join(DOWNLOADS);
        if self.downloads_list.is_none() {
            self.downloads_list = Some(download_files(&dir));
        }
        let files = self.downloads_list.clone().unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Downloads").small().color(theme::p().accent_text)).on_hover_text("Archives that were installed, kept so they can be installed again. Nothing is downloaded from the internet.");
            let count = if files.len() == 1 { "1 archive".to_string() } else { format!("{} archives", files.len()) };
            ui.label(RichText::new(count).small().color(theme::p().weak));
            if ui.add(theme::button(theme::Kind::Regular, "Reload").small()).clicked() {
                self.downloads_list = None;
                self.library_remove = None;
            }
            if ui.add(theme::button(theme::Kind::Regular, "Open the folder").small()).clicked() {
                let _ = std::fs::create_dir_all(&dir);
                launch::open_folder(&dir);
            }
        });
        let copying: Vec<String> = self.keep_jobs.iter().map(KeepJob::name).collect();
        for job in &self.keep_jobs {
            let done = job.done.load(Ordering::Relaxed).min(job.total);
            ui.label(RichText::new(format!("Copying {}… {} of {}", job.name(), byte_size(done), byte_size(job.total))).small().color(theme::p().weak));
            ui.add(egui::ProgressBar::new(job.fraction()).desired_height(4.0));
        }
        if files.is_empty() {
            ui.add_space(6.0);
            ui.label(RichText::new("Nothing kept yet. A copy of an archive is put here after it installs, so it can be installed again.").small().color(theme::p().weak));
            return;
        }
        // A mod's own record names the archive it came from (`note_install`).
        let installed: Vec<(String, String)> = self.mod_sources.iter().map(|(name, source)| (name.clone(), source.clone())).collect();
        let mut act: Option<(String, bool)> = None;
        egui::ScrollArea::vertical().id_salt("downloads-list").auto_shrink([false, false]).show(ui, |ui| {
            for (name, size) in &files {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(name).strong());
                    ui.label(RichText::new(byte_size(*size)).small().color(theme::p().weak));
                    let from = installed.iter().find(|(_, source)| source_file(source).is_some_and(|file| file.eq_ignore_ascii_case(name)));
                    match from {
                        Some((mod_name, _)) => {
                            ui.label(RichText::new(format!("installed as {mod_name}")).small().color(theme::p().good)).on_hover_text("Installing it again under the same name replaces that mod (the old one goes to recycle); under another name it adds a second one.");
                        }
                        None => {
                            ui.label(RichText::new("not installed").small().color(theme::p().weak));
                        }
                    }
                    if ui.add_enabled(!self.running(), theme::button(theme::Kind::Regular, "Install…")).on_hover_text("Opens the installer with this archive. Nothing is written to Data.").clicked() {
                        act = Some((name.clone(), false));
                    }
                    if self.library_remove.as_deref() == Some(name.as_str()) {
                        if ui.add_enabled(!copying.contains(name), theme::button(theme::Kind::Regular, "Remove it?")).on_hover_text("Deletes this archive from the downloads folder. Mods made from it stay.").on_disabled_hover_text("A copy of this archive is still being made.").clicked() {
                            act = Some((name.clone(), true));
                        }
                        if ui.add(theme::button(theme::Kind::Regular, "Cancel").small()).clicked() {
                            self.library_remove = None;
                        }
                    } else if ui.add_enabled(!copying.contains(name), theme::button(theme::Kind::Regular, "Remove")).on_disabled_hover_text("A copy of this archive is still being made.").clicked() {
                        self.library_remove = Some(name.clone());
                    }
                });
                ui.separator();
            }
        });
        match act {
            Some((name, true)) => self.remove_download(&dir, &name),
            Some((name, false)) => self.begin_install(dir.join(&name)),
            None => {}
        }
    }

    /// Deletes one kept archive, after the row asked twice. Mods made from it are not touched.
    pub(in crate::app) fn remove_download(&mut self, dir: &Path, name: &str) {
        let path = dir.join(name);
        if self.keep_jobs.iter().any(|job| job.dest == path) {
            self.message = Some((format!("{name} is still being copied into Downloads; remove it when the copy ends."), true));
            return;
        }
        if guard_write(&path, self.game().as_ref()).is_err() {
            self.message = Some((format!("{}: the launcher does not delete there.", path.display()), true));
            return;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                self.library_remove = None;
                self.downloads_list = None;
                self.message = Some((format!("Removed {name} from Downloads. Mods made from it stay."), false));
            }
            Err(e) => self.message = Some((format!("{}: {e}", path.display()), true)),
        }
    }

    /// Keeps a copy of an archive whose install succeeded, so the Downloads tab can install it
    /// again. The copy runs off the UI thread, so a large archive does not freeze the window;
    /// `poll_keeps` reports how it ended. A file already in the folder with the same size is
    /// left as it is. While a copy of the same name still runs, this one is skipped.
    pub(in crate::app) fn keep_download(&mut self, mod_name: &str, path: &Path) {
        let Some(home) = self.home.clone() else { return };
        let dir = home.root.join(DOWNLOADS);
        if path.starts_with(&dir) {
            return;
        }
        let Some(name) = path.file_name() else { return };
        let dest = dir.join(name);
        if self.library_remove.as_deref() == name.to_str() {
            self.library_remove = None; // a Remove asked for the archive this copy replaces
        }
        if self.keep_jobs.iter().any(|job| job.dest == dest) {
            self.log_mod(&format!("{} not kept: a copy of that name is still running", name.to_string_lossy()));
            self.keep_note = Some(format!("{} was not kept in Downloads: a copy of that name is still running.", name.to_string_lossy()));
            return;
        }
        let replaced = dest.exists();
        let total = path.metadata().map(|m| m.len()).unwrap_or(0);
        let done = Arc::new(AtomicU64::new(0));
        let (tx, rx) = channel();
        let ready = guard_write(&dest, self.game().as_ref()).map_err(|e| e.to_string()).and_then(|_| std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display())));
        match ready {
            // Sent through the channel too, so the message comes after the install's own.
            Err(e) => {
                let _ = tx.send(Err(e));
            }
            Ok(()) => {
                let (src, to, counter) = (path.to_path_buf(), dest.clone(), done.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(keep_copy(&src, &to, &counter));
                });
            }
        }
        self.keep_jobs.push(KeepJob { mod_name: mod_name.to_string(), dest, replaced, rx, done, total });
    }

    /// Picks up the Downloads copies that ended (`keep_download`). A copy whose thread stopped
    /// without an answer counts as failed, and its `.part` file is removed.
    pub(in crate::app) fn poll_keeps(&mut self, ctx: &egui::Context) {
        use std::sync::mpsc::TryRecvError;
        if let Some(note) = self.keep_note.take() {
            self.message = Some(match self.message.take() {
                Some((said, bad)) => (format!("{said} {note}"), bad),
                None => (note, false),
            });
        }
        if self.keep_jobs.is_empty() {
            return;
        }
        let mut ended = Vec::new();
        self.keep_jobs.retain(|job| match job.rx.try_recv() {
            Ok(result) => {
                ended.push((job.mod_name.clone(), job.dest.clone(), job.replaced, result));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                let _ = std::fs::remove_file(part_path(&job.dest));
                ended.push((job.mod_name.clone(), job.dest.clone(), job.replaced, Err("the copy stopped before it finished".into())));
                false
            }
        });
        for (mod_name, dest, replaced, result) in ended {
            let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match result {
                Ok(true) => {
                    self.downloads_list = None;
                    self.log_mod(&format!("{} {name} in downloads", if replaced { "replaced" } else { "kept" }));
                }
                Ok(false) => {}
                Err(e) => {
                    self.log_mod(&format!("{name} not kept in downloads: {e}"));
                    self.message = Some((format!("Installed {mod_name}. Its archive was not kept in Downloads: {e}"), true));
                }
            }
        }
        if !self.keep_jobs.is_empty() {
            // Nothing else wakes the window when a copy ends.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    /// Confirm an interrupted copy or install. Wait for install cleanup before closing.
    pub(in crate::app) fn keep_quit_window(&mut self, ctx: &egui::Context) {
        // Quit anyway during an install: the window closes once the install has stopped (an
        // unpack waits at most QUIT_UNPACK_WAIT; a copy until its undo is done).
        if let Some(at) = self.install_quitting {
            let unpacking = self.install_job.as_ref().is_some_and(|job| !matches!(job.step, InstallStep::Place { .. }));
            // Only the ordinary archive unpacker can time out. The Code Mod worker
            // owns staging and the home lock until its result arrives.
            if !self.code_mods.install_running() && (self.install_job.is_none() || (unpacking && at.elapsed() >= QUIT_UNPACK_WAIT)) {
                self.install_quitting = None;
                self.drop_pending_install();
                self.keep_quit_ok = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            egui::Window::new("Stopping the install")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label("The launcher closes when the install has stopped and removed what it copied.");
                });
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        if !self.jobs_busy() {
            self.keep_quit_ask = false;
            if self.own_close.take().is_some() {
                // A question the install left open (wizard, folder pick) is dropped with its files.
                self.drop_pending_install();
                self.keep_quit_ok = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        let installing = self.install_running();
        let code_summary = self.code_mods.install_summary();
        let progress = |ui: &mut egui::Ui, jobs: &[KeepJob], install: Option<&InstallJob>| {
            if let Some(summary) = &code_summary {
                ui.label(RichText::new(summary).small().color(theme::p().weak));
            }
            if let Some(job) = install {
                let (done, total) = (job.progress.done.load(Ordering::Relaxed), job.progress.total.load(Ordering::Relaxed));
                let how = if total > 0 { format!("{:.0}%", done.min(total) as f64 * 100.0 / total as f64) } else { "under way".into() };
                ui.label(RichText::new(format!("Installing {}: {how}", job.label)).small().color(theme::p().weak));
            }
            for job in jobs {
                ui.label(RichText::new(format!("{}: {:.0}%", job.name(), job.fraction() * 100.0)).small().color(theme::p().weak));
            }
        };
        let (title, running_text) = match (installing, self.keep_jobs.is_empty()) {
            (true, true) => ("An install is still running", "An install is still running."),
            (true, false) => ("An install is still running", "An install is still running. A copy of an archive into Downloads is too."),
            _ => ("A copy is still running", "A copy into Downloads is still running."),
        };
        let lost = if code_summary.is_some() {
            "The launcher asks the Code Mod installer to stop and waits for cleanup before closing."
        } else if installing {
            "The install is stopped first: what it copied into the mods folder is removed, and a mod it was replacing is put back. A partly unpacked copy may stay in the system's temporary folder."
        } else {
            "The mod stays installed. Its archive is not kept in Downloads, and a partly copied file is left in the downloads folder."
        };
        let ends = if installing { "Close when it ends" } else { "Close when the copy ends" };
        let mut quit = false;
        match self.own_close {
            Some(OwnClose::Ask { why, other_open }) => {
                let mut wait = false;
                egui::Window::new(title)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_min_width(340.0);
                        ui.label(why);
                        ui.label(format!("{running_text} If it ends before you choose, the launcher closes then."));
                        progress(ui, &self.keep_jobs, self.install_job.as_ref());
                        ui.horizontal(|ui| {
                            if ui.add(theme::button(theme::Kind::Regular, "Close now")).on_hover_text(lost).clicked() {
                                quit = true;
                            }
                            if ui.add(theme::button(theme::Kind::Regular, ends)).on_hover_text("This window stays open until then.").clicked() {
                                wait = true;
                            }
                        });
                    });
                if wait {
                    self.own_close = Some(OwnClose::Wait { other_open });
                }
            }
            Some(OwnClose::Wait { other_open }) => {
                egui::Window::new("Closing when the work ends")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-12.0, -12.0))
                    .show(ctx, |ui| {
                        ui.label(RichText::new(if installing { "The launcher closes when the install ends." } else { "The launcher closes when the copy into Downloads ends." }).small());
                        if other_open {
                            ui.label(RichText::new("The other launcher is open on this home: change nothing here, or one may write over the other.").small().color(theme::p().bad));
                        }
                        progress(ui, &self.keep_jobs, self.install_job.as_ref());
                        if ui.add(theme::button(theme::Kind::Regular, "Close now")).on_hover_text(lost).clicked() {
                            quit = true;
                        }
                    });
            }
            None if self.keep_quit_ask => {
                let mut open = true;
                egui::Window::new(title)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .open(&mut open)
                    .show(ctx, |ui| {
                        ui.set_min_width(340.0);
                        ui.label(format!("{running_text} Quit anyway?"));
                        ui.label(RichText::new(lost).small().color(theme::p().weak));
                        progress(ui, &self.keep_jobs, self.install_job.as_ref());
                        ui.horizontal(|ui| {
                            if ui.add(theme::button(theme::Kind::Regular, "Quit anyway")).clicked() {
                                quit = true;
                            }
                            if ui.add(theme::button(theme::Kind::Regular, "Keep the launcher open")).clicked() {
                                self.keep_quit_ask = false;
                            }
                        });
                    });
                if !open {
                    self.keep_quit_ask = false;
                }
            }
            None => {}
        }
        if quit {
            self.keep_quit_ask = false;
            self.own_close = None;
            if installing {
                if let Some(job) = &self.install_job {
                    job.progress.stop.store(true, Ordering::Relaxed);
                }
                self.code_mods.stop_install();
                self.install_quitting = Some(std::time::Instant::now());
            } else {
                self.keep_quit_ok = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    pub(in crate::app) fn saves_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Saves").small().color(theme::p().accent_text)).on_hover_text("The save Continue uses.");
        if self.saves.is_empty() {
            ui.label(RichText::new("No saves found.").small().color(theme::p().weak));
            return;
        }
        let current = self.newest.as_ref().map(|n| n.path.clone());
        let mut pick = None;
        egui::ScrollArea::both().id_salt("save-rows").auto_shrink([false, false]).show(ui, |ui| {
            for (i, save) in self.saves.iter().enumerate() {
                let on = current.as_ref().is_some_and(|p| p == &save.path);
                if ui.add(theme::selectable(theme::Kind::Regular,on, format!("{} · {}", save.name, save.detail))).clicked() {
                    pick = Some(i);
                }
            }
        });
        if let Some(i) = pick {
            self.newest = self.saves.get(i).cloned();
        }
    }

    pub(in crate::app) fn overwrite_dir(&self) -> Option<PathBuf> {
        let home = self.home.as_ref()?;
        let dir = home.root.join("overwrite");
        if Self::under_original_documents(&dir) {
            return None;
        }
        if self.game().as_ref().is_some_and(|g| dir.starts_with(&g.root)) {
            return None;
        }
        Some(dir)
    }
}
