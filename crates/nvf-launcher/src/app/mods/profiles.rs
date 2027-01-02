//! Mods page profile management, folder validation, and list serialization.

use super::super::*;

/// The side file of a profile's locked mods, beside its `modlist.txt` (MO2 has no lock mark).
pub(in crate::app) const PROFILE_LOCKS: &str = "locks.txt";

/// What a right-click on a profile asked for.
pub(in crate::app) enum ProfileAct {
    Open,
    Duplicate,
    Rename,
    DeleteAsk,
}

/// Whether `path` is `root` or inside it, for refusing a write there. A path that does not
/// exist yet is judged by its nearest existing folder; one that cannot be judged (the rest
/// climbs out with `..`, or `root` cannot be resolved while the paths match as written)
/// counts as inside, so the write is refused (#4589, STRCMP-003).
pub(in crate::app) fn dir_is_under(path: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    match (resolve_existing(path), root.canonicalize()) {
        (Some(path), Ok(root)) => path == root || path.starts_with(&root),
        (None, Ok(_)) => true,
        (_, Err(_)) => path.starts_with(root),
    }
}

impl App {
    pub(in crate::app) fn ask_new_profile(&mut self) {
        self.save_as_profile();
    }

    pub(in crate::app) fn profile_menu(ui: &mut egui::Ui, owned: bool, act: &mut Option<ProfileAct>) {
        if ui.add(theme::button(theme::Kind::Regular, "Open folder")).clicked() {
            *act = Some(ProfileAct::Open);
            ui.close();
        }
        if ui.add_enabled(owned, theme::button(theme::Kind::Regular, "Duplicate")).on_hover_text("Copies the four list files. A dropped folder is left as it was.").clicked() {
            *act = Some(ProfileAct::Duplicate);
            ui.close();
        }
        if ui.add_enabled(owned, theme::button(theme::Kind::Regular, "Rename to the typed name")).on_hover_text("Uses the name in the box. A dropped folder is left as it was.").clicked() {
            *act = Some(ProfileAct::Rename);
            ui.close();
        }
        if ui.add_enabled(owned, theme::button(theme::Kind::Regular, "Delete…")).on_hover_text(format!("Moves this profile folder to {BIN}, or to recycle/profiles if its saves folder is not empty. Mod folders stay.")).clicked() {
            *act = Some(ProfileAct::DeleteAsk);
            ui.close();
        }
    }

    pub(in crate::app) fn run_profile_act(&mut self, act: ProfileAct) {
        match act {
            ProfileAct::Open => self.open_picked_profile(),
            ProfileAct::Duplicate => self.duplicate_picked_profile(),
            ProfileAct::Rename => self.rename_picked_profile(),
            ProfileAct::DeleteAsk => {
                if let Some(dir) = self.picked_profile_dir() {
                    self.profile_delete_ask = Some(Self::count_profile_saves(&dir));
                }
            }
        }
    }

    pub(in crate::app) fn profile_row(&mut self, ui: &mut egui::Ui) {
        let rows: Vec<(String, bool)> = self.profile_choices.iter().map(|(n, p)| (n.clone(), self.profile_owned(p))).collect();
        let pick_owned = self.profile_pick.as_ref().and_then(|n| rows.iter().find(|(name, _)| name == n).map(|(_, owned)| *owned)).unwrap_or(false);
        let mut act: Option<ProfileAct> = None;
        let mut target: Option<String> = None;
        let block = ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            let heading = ui.add(egui::Label::new(RichText::new("Profiles").small().color(theme::p().accent_text)).sense(Sense::click()));
            heading.on_hover_text("Pick a profile in the list below; right-click one for the rest.").context_menu(|ui| Self::profile_menu(ui, pick_owned, &mut act));
            ui.horizontal_wrapped(|ui| {
                let name_w = (ui.available_width() - 120.0).clamp(80.0, 420.0);
                let name_edit = ui.add(theme::text_line(&mut self.profile_name).hint_text("Name this profile").desired_width(name_w));
                if name_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.ask_new_profile();
                }
                if ui.add(theme::button(theme::Kind::Regular, "Add profile")).on_hover_text("Saves this mod list and load order under that name, in the profiles folder next to mods. Nothing is copied into Data.").clicked() {
                    self.ask_new_profile();
                }
            });
            if let Some(name) = self.profile_replace.clone() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{name} already has a mod list.")).small().color(theme::p().bad));
                    if ui.add(theme::button(theme::Kind::Regular, "Replace")).clicked() {
                        self.write_profile_named(&name);
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                        self.profile_replace = None;
                    }
                });
            }
            // The Profile tab has the room for a list: a left click picks a profile, a double
            // click loads it, and the buttons under it act on the picked one (right-click too).
            if self.profile_choices.is_empty() {
                ui.label(RichText::new("No profiles yet. Name one above and press Add profile.").small().color(theme::p().weak));
            }
            let mut load = false;
            for (name, owned) in &rows {
                let resp = ui.add(theme::selectable(theme::Kind::Regular,self.profile_pick.as_deref() == Some(name.as_str()), name));
                if resp.clicked() {
                    self.profile_pick = Some(name.clone());
                    self.profile_name = name.clone();
                    self.profile_delete_ask = None;
                }
                if resp.double_clicked() {
                    load = true;
                }
                let item_name = name.clone();
                let item_owned = *owned;
                resp.on_hover_text("Click to pick, double-click to load. Right-click for the rest.").context_menu(|ui| {
                    target = Some(item_name);
                    Self::profile_menu(ui, item_owned, &mut act);
                });
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let picked = self.profile_pick.is_some();
                if ui.add_enabled(picked, theme::button(theme::Kind::Regular, "Load")).on_hover_text("Puts that profile's mod list and load order on the page. Files stay in the mods folder.").clicked() {
                    load = true;
                }
                if ui.add_enabled(picked, theme::button(theme::Kind::Regular, "Open folder")).clicked() {
                    act = Some(ProfileAct::Open);
                }
                if ui.add_enabled(pick_owned, theme::button(theme::Kind::Regular, "Duplicate")).on_hover_text("Copies the four list files. A dropped folder is left as it was.").clicked() {
                    act = Some(ProfileAct::Duplicate);
                }
                if ui.add_enabled(pick_owned, theme::button(theme::Kind::Regular, "Rename to the typed name")).on_hover_text("Uses the name in the box. A dropped folder is left as it was.").clicked() {
                    act = Some(ProfileAct::Rename);
                }
                if ui.add_enabled(pick_owned, theme::button(theme::Kind::Regular, "Delete…")).on_hover_text(format!("Moves this profile folder (and any saves in it) to {BIN}. Mod folders stay.")).clicked() {
                    act = Some(ProfileAct::DeleteAsk);
                }
            });
            if load && target.is_none() && act.is_none() {
                self.load_chosen_profile();
            }
            if let Some(name) = target.take() {
                self.profile_pick = Some(name);
            }
            if let Some(act) = act.take() {
                self.run_profile_act(act);
            }
            if let Some(saves) = self.profile_delete_ask {
                let name = self.profile_pick.clone().unwrap_or_default();
                let to_recycle = self.picked_profile_dir().is_some_and(|d| Self::profile_has_saves_dir(&d));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(Self::profile_delete_prompt(&name, saves, to_recycle)).small().color(theme::p().bad));
                    if ui.add(theme::button(theme::Kind::Regular, "Move")).clicked() {
                        self.delete_picked_profile();
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                        self.profile_delete_ask = None;
                    }
                });
            }
        });
        self.profile_rect = block.response.rect;
    }

    /// Writes the open profile when one is open. Otherwise only the launcher home lists. Data is not linked.
    pub(in crate::app) fn save_open_profile(&mut self) {
        if let Some(dir) = self.picked_profile_dir() {
            if !self.profile_owned(&dir) {
                match self.save_mods() {
                    Ok(()) => {
                        self.mods_dirty = false;
                        self.saved_lists = self.lists_text();
                        self.message = Some(("That profile is only read. The home lists were saved. Nothing was linked into Data.".into(), false));
                    }
                    Err(e) => self.message = Some((e, true)),
                }
                return;
            }
        }
        let Some(name) = self.profile_pick.clone() else {
            match self.save_mods() {
                Ok(()) => {
                    self.mods_dirty = false;
                    self.saved_lists = self.lists_text();
                    self.message = Some(("Lists saved in the launcher home. No profile is open. Nothing was linked into Data.".into(), false));
                }
                Err(e) => self.message = Some((e, true)),
            }
            return;
        };
        self.write_profile_named(&name);
    }

    pub(in crate::app) fn save_as_profile(&mut self) {
        let name = match Self::profile_folder_name(&self.profile_name) {
            Ok(name) => name,
            Err(e) => {
                self.message = Some((e, true));
                return;
            }
        };
        let Some(home) = self.home.clone() else {
            self.message = Some(("No home folder yet.".into(), true));
            return;
        };
        let dir = home.root.join("profiles").join(&name);
        if dir.join("modlist.txt").is_file() && self.profile_replace.as_deref() != Some(name.as_str()) {
            self.profile_replace = Some(name);
            return;
        }
        self.write_profile_named(&name);
    }

    pub(in crate::app) fn write_profile_named(&mut self, name: &str) {
        let Some(home) = self.home.clone() else {
            self.message = Some(("No home folder yet.".into(), true));
            return;
        };
        if self.mod_rows.is_empty() && self.mods.as_ref().is_none_or(|list| list.entries.is_empty()) {
            self.message = Some(("Nothing to save.".into(), true));
            return;
        }
        let parent = home.root.join("profiles");
        let dir = parent.join(name);
        if self.profile_dir_refused(&dir, &home) {
            return;
        }
        if dir.exists() && !self.profile_owned(&dir) {
            self.message = Some(("That profile is only read. It was not written.".into(), true));
            return;
        }
        if self.mods.is_some() {
            if let Err(e) = self.save_mods() {
                self.message = Some((e, true));
                return;
            }
        }
        if dir.join("modlist.txt").is_file() {
            if let Err(e) = crate::modlist::keep_history(&dir, 5) {
                self.message = Some((e, true));
                return;
            }
        }
        if let Err(e) = Self::write_profile_lists(&dir, &self.mod_rows, self.mods.as_ref()) {
            self.message = Some((e, true));
            return;
        }
        if let Err(e) = self.write_profile_side(&dir) {
            self.message = Some((e, true));
            return;
        }
        self.profile_name = name.to_string();
        self.profile_choices = Self::profile_folders(&parent);
        self.profile_pick = Some(name.to_string());
        self.profile_replace = None;
        self.saved_lists = self.lists_text();
        self.mods_dirty = false;
        self.remember_profile(name);
        self.log_mod(&format!("saved profile {name}"));
        self.message = Some((format!("Saved profile {name} next to the mods folder. Nothing was copied into Data."), false));
    }

    pub(in crate::app) fn dir_is_under(&self, path: &Path, root: &Path) -> bool {
        dir_is_under(path, root)
    }

    /// True when `path` is the original game's documents folder, or inside it.
    pub(in crate::app) fn under_original_documents(path: &Path) -> bool {
        let parts: Vec<String> = path.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).collect();
        parts.windows(2).any(|pair| pair[0] == "my games" && pair[1] == "falloutnv")
    }

    /// The mod folder named `name`: beside the profile, in the mods folder, or inside a folder there.
    pub(in crate::app) fn find_mod_dir(profile_dir: &Path, name: &str, home_mods: Option<&Path>) -> Option<PathBuf> {
        let mut found = Vec::new();
        if let Some(mods) = home_mods {
            // The first place looked at, before the folder is listed for the others: a long
            // profile asks this for every row, and almost every mod is right here.
            let direct = mods.join(name);
            if direct.is_dir() {
                return Some(direct);
            }
            if let Ok(rd) = std::fs::read_dir(mods) {
                // A dot folder is never a mod or a group of mods (the install staging folder).
                for entry in rd.flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.')) {
                    found.push(entry.path().join(name));
                }
            }
        }
        if let Some(instance) = profile_dir.parent().and_then(|p| p.parent()) {
            if let Some(dir) = Self::instance_subdir(instance, "mod_directory", "mods") {
                found.push(dir.join(name));
            }
            found.push(instance.join("mods").join(name));
        }
        found.into_iter().find(|p| p.is_dir())
    }

    pub(in crate::app) fn profile_folders(root: &Path) -> Vec<(String, PathBuf)> {
        let mut dirs = vec![root.to_path_buf(), root.join("profiles")];
        if let Some(extra) = Self::profiles_dir_from_settings(root) {
            dirs.push(extra);
        }
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        for dir in dirs {
            if dir.join("modlist.txt").is_file() && seen.insert(dir.clone()) {
                let label = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "profile".into());
                found.push((label, dir));
                continue;
            }
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for entry in rd.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join("modlist.txt").is_file() && seen.insert(path.clone()) {
                    found.push((entry.file_name().to_string_lossy().into_owned(), path));
                }
            }
        }
        found.sort_by_key(|row| row.0.to_ascii_lowercase());
        found
    }

    pub(in crate::app) fn profiles_dir_from_settings(root: &Path) -> Option<PathBuf> {
        let rd = std::fs::read_dir(root).ok()?;
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ini")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let Some(raw) = Self::ini_setting(&text, "Settings", "profiles_directory") else { continue };
            let raw = raw.replace("%BASE_DIR%", &root.to_string_lossy());
            let dir = PathBuf::from(&raw);
            let dir = if dir.is_absolute() { dir } else { root.join(dir) };
            if dir.is_dir() {
                return Some(dir);
            }
        }
        None
    }

    pub(in crate::app) fn ini_setting(text: &str, section: &str, key: &str) -> Option<String> {
        let mut here = false;
        for line in text.lines() {
            let t = line.trim();
            if let Some(name) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                here = name.eq_ignore_ascii_case(section);
                continue;
            }
            if !here {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else { continue };
            if !k.trim().eq_ignore_ascii_case(key) {
                continue;
            }
            let v = v.trim();
            let v = v.strip_prefix("@ByteArray(").and_then(|s| s.strip_suffix(')')).unwrap_or(v);
            return Some(v.replace("\\\\", "\\"));
        }
        None
    }

    /// A profile's rows, separators included, the winning folder last on the page. `locks`
    /// is its lock side file's text.
    pub(in crate::app) fn profile_page_rows(text: &str, locks: &str) -> Vec<ModRow> {
        let mut rows = fnv_install::mod_order::read_modlist(text);
        fnv_install::mod_order::apply_side_file(&mut rows, locks);
        rows
    }

    pub(in crate::app) fn lists_text(&self) -> String {
        let mods = format!("{}{}", Self::modlist_text(&self.mod_rows), Self::locks_text(&self.mod_rows));
        let (plugins_text, order) = Self::plugin_list_text(self.mods.as_ref());
        let archives = self.profile_archives.join("\n");
        format!("{mods}\n{plugins_text}\n{order}\n{}\n{archives}", self.profile_note)
    }

    pub(in crate::app) fn remember_profile(&mut self, name: &str) {
        self.set_launcher_key("Profile", name);
    }

    /// Reads the profile folders again. Returns the open profile's name when its folder went
    /// away, after closing it so that nothing recreates it.
    pub(in crate::app) fn refresh_profile_list(&mut self) -> Option<String> {
        let root = self.home.as_ref()?.root.join("profiles");
        // By the path as written: a folder that is gone cannot be resolved on disk.
        let mine = |path: &Path| path.starts_with(&root);
        // Lists read from a dropped folder are not the launcher's own: left as they are.
        if !self.profile_choices.is_empty() && !self.profile_choices.iter().any(|(_, path)| mine(path)) {
            return None;
        }
        let dir = self.picked_profile_dir().filter(|dir| mine(dir));
        self.refresh_owned_profiles();
        if dir?.join("modlist.txt").is_file() {
            return None;
        }
        self.profile_delete_ask = None;
        self.profile_replace = None;
        self.profile_pick.take()
    }

    /// A mod list as on and off folders. Separators are skipped. The test reads a saved profile this way.
    #[allow(dead_code)]
    pub(in crate::app) fn profile_mod_rows(text: &str) -> Vec<(String, bool)> {
        fnv_install::mod_order::read_modlist(text).into_iter().filter(|r| !r.separator).map(|r| (r.name, r.on)).collect()
    }

    pub(in crate::app) fn profile_plugin_names(text: &str) -> Vec<String> {
        let mut names = Vec::new();
        for line in text.lines() {
            let t = line.trim().trim_start_matches('\u{feff}');
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let name = t.strip_prefix('*').unwrap_or(t).trim();
            if name.is_empty() || names.iter().any(|n: &String| n.eq_ignore_ascii_case(name)) {
                continue;
            }
            names.push(name.to_string());
        }
        names
    }

    /// A profile folder name: one plain name, not a path.
    pub(in crate::app) fn profile_folder_name(raw: &str) -> Result<String, String> {
        let name = raw.trim();
        let bad = name.is_empty()
            || name.len() > 80
            || name.starts_with('.')
            || name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'));
        if bad {
            return Err(if name.is_empty() { "Name the profile first.".into() } else { "That profile name cannot be used.".into() });
        }
        Ok(name.to_string())
    }

    /// True when `dir` is a real folder under `profiles_root`, not the root itself.
    pub(in crate::app) fn profile_is_under(dir: &Path, profiles_root: &Path) -> bool {
        match (dir.canonicalize(), profiles_root.canonicalize()) {
            (Ok(dir), Ok(root)) => dir != root && dir.starts_with(&root),
            _ => false,
        }
    }

    /// Copies the four list files (the three lists and the locks). Any other file stays where it was.
    pub(in crate::app) fn copy_profile_lists(from: &Path, to: &Path) -> Result<(), String> {
        if to.exists() {
            return Err("That profile is already there.".into());
        }
        std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        let mut any = false;
        for file_name in ["modlist.txt", "plugins.txt", "loadorder.txt", PROFILE_LOCKS] {
            let src = from.join(file_name);
            if !src.is_file() {
                continue;
            }
            std::fs::copy(&src, to.join(file_name)).map_err(|e| format!("{}: {e}", src.display()))?;
            any |= file_name != PROFILE_LOCKS;
        }
        if !any {
            let _ = std::fs::remove_dir_all(to);
            return Err("That profile has no lists.".into());
        }
        Ok(())
    }

    /// Counts `.nvfsave` files in `<profile>/saves` and its `Nightly`/`Profiler` subfolders,
    /// without following symlinks.
    pub(in crate::app) fn count_profile_saves(dir: &Path) -> usize {
        let Ok(meta) = std::fs::symlink_metadata(dir) else { return 0 };
        if !meta.file_type().is_dir() {
            return 0;
        }
        let saves = dir.join("saves");
        let Ok(saves_meta) = std::fs::symlink_metadata(&saves) else { return 0 };
        if !saves_meta.file_type().is_dir() {
            return 0;
        }
        let count_dir = |folder: &Path| -> usize {
            std::fs::read_dir(folder)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| {
                    entry.file_type().is_ok_and(|t| t.is_file())
                        && entry
                            .path()
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case(fnv_save::EXTENSION))
                })
                .count()
        };
        let mut total = count_dir(&saves);
        for entry in std::fs::read_dir(&saves).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            if name.eq_ignore_ascii_case(fnv_install::NIGHTLY_SAVES)
                || name.eq_ignore_ascii_case(fnv_install::PROFILER_SAVES)
            {
                total += count_dir(&entry.path());
            }
        }
        total
    }

    /// Whether `<profile>/saves` exists and is not known to be empty, so deletion
    /// cannot silently delete saves permanently on paths without a Recycle Bin.
    pub(in crate::app) fn profile_has_saves_dir(dir: &Path) -> bool {
        let saves = dir.join("saves");
        let meta = match std::fs::symlink_metadata(&saves) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        if !meta.file_type().is_dir() {
            return true;
        }
        match std::fs::read_dir(&saves) {
            Ok(mut entries) => entries.next().is_some(),
            Err(_) => true,
        }
    }

    pub(in crate::app) fn profile_delete_prompt(name: &str, saves: usize, to_recycle: bool) -> String {
        let dest = if saves > 0 || to_recycle { "recycle/profiles" } else { BIN };
        match saves {
            0 => format!("Move profile {name} to {dest}?"),
            1 => format!("Move profile {name} to {dest}? It holds 1 save."),
            n => format!("Move profile {name} to {dest}? It holds {n} saves."),
        }
    }

    /// Removes a profile folder. Profiles whose `saves` folder exists and is not known to
    /// be empty are moved directly to `recycle` without asking the system bin, because on
    /// Windows `trash` can permanently delete a folder and report `Ok` when no Recycle Bin
    /// applies (for example on a UNC path).
    pub(in crate::app) fn remove_profile_dir(
        dir: &Path,
        profiles_root: &Path,
        recycle: &Path,
        name: &str,
    ) -> Result<String, String> {
        let saves = Self::count_profile_saves(dir);
        if saves > 0 || Self::profile_has_saves_dir(dir) {
            let detail = match saves {
                0 => String::new(),
                1 => " (1 save)".to_string(),
                n => format!(" ({n} saves)"),
            };
            return Self::move_profile_aside(dir, profiles_root, recycle).map(|dest| {
                format!(
                    "Moved profile {name}{detail} to {}. Mod folders were left.",
                    dest.display()
                )
            });
        }
        match Self::trash_profile_dir(dir, profiles_root) {
            Ok(()) => Ok(format!("Moved profile {name} to {BIN}. Mod folders were left.")),
            Err(bin) => Self::move_profile_aside(dir, profiles_root, recycle).map(|dest| {
                format!(
                    "Could not move profile {name} to {BIN} ({bin}). Moved it to {} instead.",
                    dest.display()
                )
            }),
        }
    }

    fn profile_dir_safe_to_remove(dir: &Path, profiles_root: &Path) -> Result<(), String> {
        let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if meta.file_type().is_symlink() {
            return Err("That profile is a link. It was not deleted.".into());
        }
        if !meta.file_type().is_dir() {
            return Err("That profile is not a folder. It was not deleted.".into());
        }
        if !Self::profile_is_under(dir, profiles_root) {
            return Err("That profile is not in the profiles folder. It was not deleted.".into());
        }
        Ok(())
    }

    /// Moves a profile folder to the system's bin ([`BIN`]). Links and paths outside
    /// `profiles_root` are refused before asking the bin.
    pub(in crate::app) fn trash_profile_dir(dir: &Path, profiles_root: &Path) -> Result<(), String> {
        Self::profile_dir_safe_to_remove(dir, profiles_root)?;
        trash::delete(dir).map_err(|e| e.to_string())
    }

    /// Fallback when the system bin refuses: moves a profile folder into `recycle`.
    pub(in crate::app) fn move_profile_aside(dir: &Path, profiles_root: &Path, recycle: &Path) -> Result<PathBuf, String> {
        Self::profile_dir_safe_to_remove(dir, profiles_root)?;
        let name = dir
            .file_name()
            .ok_or_else(|| "That profile has no folder name.".to_string())?
            .to_string_lossy()
            .into_owned();
        std::fs::create_dir_all(recycle).map_err(|e| format!("{}: {e}", recycle.display()))?;
        let mut dest = recycle.join(&name);
        if dest.exists() {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            dest = recycle.join(format!("{name} {stamp}"));
        }
        if dest.exists() {
            return Err("That folder is already in recycle.".into());
        }
        std::fs::rename(dir, &dest).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(dest)
    }

    /// Writes the three list files and the lock side file. An existing profile keeps every other file. Returns whether the lists replaced older ones.
    pub(in crate::app) fn write_profile_lists(dir: &Path, rows: &[ModRow], list: Option<&plugins::PluginList>) -> Result<bool, String> {
        let replaced = dir.join("modlist.txt").is_file();
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let modlist = Self::modlist_text(rows);
        let (plugins_text, order_text) = Self::plugin_list_text(list);
        for (file_name, body) in [("modlist.txt", modlist), ("plugins.txt", plugins_text), ("loadorder.txt", order_text), (PROFILE_LOCKS, Self::locks_text(rows))] {
            let path = dir.join(file_name);
            std::fs::write(&path, body).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(replaced)
    }

    /// The rows in MO2's `modlist.txt` form (`fnv_install::mod_order`).
    pub(in crate::app) fn modlist_text(rows: &[ModRow]) -> String {
        fnv_install::mod_order::modlist_text(rows)
    }

    /// The locked mods, for the side file beside a list.
    pub(in crate::app) fn locks_text(rows: &[ModRow]) -> String {
        fnv_install::mod_order::locks_text(rows)
    }

    pub(in crate::app) fn plugin_list_text(list: Option<&plugins::PluginList>) -> (String, String) {
        let mut active = String::new();
        let mut order = String::new();
        let Some(list) = list else { return (active, order) };
        for entry in &list.entries {
            if entry.name.is_empty() || entry.name.contains('/') || entry.name.contains('\\') {
                continue;
            }
            order.push_str(&entry.name);
            order.push('\n');
            if entry.active {
                active.push('*');
                active.push_str(&entry.name);
                active.push('\n');
            }
        }
        (active, order)
    }
}
