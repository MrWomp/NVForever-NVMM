//! Mods page modules (`#7235` X1a + X1b): page shell here, submodules for tabs, install,
//! profiles, virtualized list, and plugin/scan coordination.

mod compat;
mod compat_tab;
mod filters;
mod install;
mod jobs;
mod list;
mod plugins;
mod profiles;
mod tabs;

pub(super) use filters::*;
pub(super) use install::*;
pub(super) use jobs::*;
pub(super) use list::*;
pub(super) use profiles::*;
pub(super) use tabs::*;

use super::*;

impl App {
    pub(super) fn mods_page(&mut self, ui: &mut egui::Ui) {
        // While an install runs, the strip shows it and the rest of the page waits.
        self.install_strip(ui);
        let busy = self.install_running();
        ui.add_enabled_ui(!busy, |ui| self.mods_page_body(ui));
    }


    pub(super) fn mods_page_body(&mut self, ui: &mut egui::Ui) {
        if ui.is_enabled() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            self.find_focus = true;
        }
        self.mods_toolbar(ui);
        self.jobs.render_progress_strip(ui);
        self.install_warn_row(ui);
        self.mod_overlap_row(ui);
        self.root_ask_row(ui);
        self.mod_note_row(ui);
        self.mod_tags_row(ui);
        ui.separator();
        let buttons_h = 32.0;
        let list_h = (ui.available_height() - buttons_h - ui.spacing().item_spacing.y).max(48.0);
        let full_w = ui.available_width();
        let handle_w = 8.0;
        ui.allocate_ui_with_layout(Vec2::new(full_w, list_h), Layout::left_to_right(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let total = (full_w - handle_w).max(1.0);
            let left_w = split_width(total, self.mods_split);
            ui.allocate_ui_with_layout(Vec2::new(left_w, list_h), Layout::top_down(Align::Min), |ui| {
                ui.set_width(left_w);
                ui.spacing_mut().item_spacing.x = 8.0;
                self.mod_column(ui);
            });
            self.split_handle(ui, Vec2::new(handle_w, list_h), total);
            let right_w = ui.available_width().max(1.0);
            ui.allocate_ui_with_layout(Vec2::new(right_w, list_h), Layout::top_down(Align::Min), |ui| {
                ui.set_width(right_w);
                ui.spacing_mut().item_spacing.x = 8.0;
                self.right_tabs(ui);
            });
        });
        self.mods_buttons(ui, buttons_h);
    }

    /// The line above the lists: the page's name and hint, then the profile switch, Save,
    /// Apply, Refresh and a menu.
    pub(super) fn mods_toolbar(&mut self, ui: &mut egui::Ui) {
        let help = "Drag a row to change priority: a lower mod wins a file both have. Right-click a mod or a plugin. Drop a folder or an archive on the list to install it. Apply saves the lists. Nothing is copied into Data.";
        let unsaved = self.page_unsaved();
        let heading = match &self.profile_pick {
            Some(name) if unsaved => format!("Mods — {name} *"),
            Some(name) => format!("Mods — {name}"),
            None if unsaved => "Mods *".into(),
            None => "Mods".into(),
        };
        let running = self.running();
        let mut switch_to: Option<String> = None;
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(theme::heading_text(&heading)).heading()).truncate()).on_hover_text(help);
            // Left out where it would run under the buttons; the page's name shows the whole hint.
            if ui.available_width() > 720.0 {
                ui.add(egui::Label::new(RichText::new("drag to reorder; lower mods win a shared file").small().color(theme::p().weak)).truncate()).on_hover_text(help);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                theme::menu_button(ui, "…", |ui| {
                    if let Some(h) = &self.home {
                        if ui.add(theme::button(theme::Kind::Regular, "Open mods folder")).clicked() {
                            let _ = std::fs::create_dir_all(h.mods());
                            launch::open_folder(&h.mods());
                            ui.close();
                        }
                    }
                    if ui.add(theme::button(theme::Kind::Regular, "Profiles…")).on_hover_text("Add, load, duplicate, rename or delete a profile: opens the Profile tab.").clicked() {
                        self.right_tab = TAB_PROFILE;
                        ui.close();
                    }
                })
                .on_hover_text("More");
                if ui.add(theme::button(theme::Kind::Regular, "Refresh")).on_hover_text("Picks up new mod folders (they start off), their plugins and the profiles. The order is left as it is.").clicked() {
                    self.rescan_mods();
                }
                if let Some(job) = self.keep_jobs.first() {
                    let more = if self.keep_jobs.len() > 1 { format!(" (+{} more)", self.keep_jobs.len() - 1) } else { String::new() };
                    let words = format!("Keeping {} in Downloads… {:.0}%{more}", job.name(), job.fraction() * 100.0);
                    if ui.add(egui::Label::new(RichText::new(words).small().color(theme::p().weak)).truncate().sense(Sense::click())).on_hover_text("A copy of the installed archive, so it can be installed again. Click to open the Downloads tab.").clicked() {
                        self.right_tab = TAB_LIBRARY;
                    }
                }
                if self.apply_ask {
                    if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                        self.apply_ask = false;
                    }
                    if ui.add_enabled(!running, theme::button(theme::Kind::Regular, "Apply")).on_hover_text("Nothing is linked into Data.").clicked() {
                        self.apply_ask = false;
                        match self.apply_mods() {
                            Ok(()) => self.message = Some(("Mod list and load order saved. Nothing was copied into Data.".into(), false)),
                            Err(e) => self.message = Some((e, true)),
                        }
                    }
                } else if ui.add_enabled(!running, theme::button(theme::Kind::Regular, "Apply")).on_hover_text("Saves the mod list and the load order. Does not copy or link files into Data.").clicked() {
                    self.apply_ask = true;
                }
                if ui.add_enabled(unsaved, gold_button("Save", unsaved)).on_hover_text("Writes the open profile's mod list and load order. With no profile open, writes the launcher's own lists. Nothing is copied into Data.").clicked() {
                    self.save_open_profile();
                }
                let shown = self.profile_pick.clone().unwrap_or_else(|| if self.profile_choices.is_empty() { "no profiles".into() } else { "choose a profile".into() });
                egui::ComboBox::from_id_salt("profile-switch")
                    .width(180.0)
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        for (name, _) in &self.profile_choices {
                            if ui.add(theme::selectable(theme::Kind::Regular,self.profile_pick.as_deref() == Some(name.as_str()), name)).clicked() {
                                switch_to = Some(name.clone());
                            }
                        }
                    })
                    .response
                    .on_hover_text("Switch profile: puts its mod list and load order on the page. The Profile tab has the rest.");
            });
        });
        if let Some(name) = switch_to {
            self.profile_pick = Some(name.clone());
            self.profile_name = name;
            self.profile_delete_ask = None;
            self.load_chosen_profile();
        }
    }

    /// The bar between the mod list and the tabs. Dragging it moves the split; a double-click
    /// puts it back. The share is kept in `[Launcher] ModsSplit` when the drag ends.
    pub(super) fn split_handle(&mut self, ui: &mut egui::Ui, size: Vec2, total: f32) {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let c = if resp.hovered() || resp.dragged() { theme::p().gold } else { theme::p().line };
        ui.painter().line_segment([egui::pos2(rect.center().x, rect.top()), egui::pos2(rect.center().x, rect.bottom())], Stroke::new(1.0, c));
        if resp.dragged() {
            self.mods_split = (self.mods_split + resp.drag_delta().x / total.max(1.0)).clamp(MODS_SPLIT_MIN, MODS_SPLIT_MAX);
        }
        if resp.double_clicked() {
            self.mods_split = MODS_SPLIT_DEFAULT;
            self.set_launcher_key("ModsSplit", &format!("{:.0}", MODS_SPLIT_DEFAULT * 100.0));
        } else if resp.drag_stopped() {
            self.set_launcher_key("ModsSplit", &format!("{:.0}", self.mods_split * 100.0));
        }
    }

    /// The tabs on the right of the Mods page.
    pub(super) fn right_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.spacing_mut().button_padding.x = 7.0;
            for &(id, label, tip) in MOD_TABS {
                if ui.add(theme::selectable(theme::Kind::Tab,self.right_tab == id, label)).on_hover_text(tip).clicked() {
                    self.right_tab = id;
                    if id == TAB_LOG {
                        self.mod_log = None;
                    }
                    if id == TAB_OVERWRITE {
                        self.overwrite_list = None;
                    }
                    if id == TAB_LIBRARY {
                        self.downloads_list = None;
                        self.library_remove = None;
                    }
                }
            }
        });
        ui.separator();
        match self.right_tab {
            TAB_CONFLICTS => self.conflicts_tab(ui),
            TAB_COMPAT => self.compat_tab(ui),
            TAB_SAVES => self.saves_tab(ui),
            TAB_LOG => self.log_tab(ui),
            TAB_OVERWRITE => self.overwrite_tab(ui),
            TAB_TOOLS => self.tools_tab(ui),
            TAB_LIBRARY => self.library_tab(ui),
            TAB_PROFILE => {
                egui::ScrollArea::vertical().id_salt("profile-tab").auto_shrink([false, false]).show(ui, |ui| self.profile_row(ui));
            }
            TAB_FAQ => coming_tab(ui, "Short answers about the mod list, load order and installs."),
            TAB_RESOURCES => coming_tab(ui, "Links to guides and tools for New Vegas mods."),
            _ => self.plugin_column(ui),
        }
    }





















    /// Closes the window for the launcher's own reasons (Close the launcher when the game
    /// starts, an update or roll back that started the other launcher). With a Downloads copy
    /// running, `keep_quit_window` asks first: close now and lose the copy, or close when it
    /// ends. Without this the copy's question would cancel the launcher's own close (#3117).
    /// `other_open`: another launcher on this home is already running (update, roll back).
    pub(super) fn close_self(&mut self, ctx: &egui::Context, why: &'static str, other_open: bool) {
        if !self.jobs_busy() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if !matches!(self.own_close, Some(OwnClose::Wait { .. })) {
            // Already waiting: the player chose, so a second own close keeps that choice.
            self.keep_quit_ask = false;
            self.own_close = Some(OwnClose::Ask { why, other_open });
        }
    }




    pub(super) fn mods_buttons(&mut self, ui: &mut egui::Ui, h: f32) {
        let running = self.running();
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), h), Layout::left_to_right(Align::Center), |ui| {
            let hover = if cfg!(windows) { "Pick an archive to install. Dropping a file or a folder on the list works too." } else { "Pick an archive to install in a file dialog, or type its path when the system has none. Dropping a file or a folder on the list works too." };
            if ui.add_enabled(!running, theme::button(theme::Kind::Regular, "Install mod…")).on_hover_text(hover).clicked() {
                if cfg!(windows) {
                    if let Some(path) = pick_file("Install a mod") {
                        self.begin_install(path);
                    }
                } else {
                    self.ask_path(PathBox::new("Install a mod", PathKind::FileOrFolder, PathFor::InstallMod));
                }
            }
            ui.add_enabled(false, theme::button(theme::Kind::Regular, "Add staged mod…")).on_disabled_hover_text("Adds a folder where it is, without copying it. Not built yet.");
            ui.add_enabled(false, theme::button(theme::Kind::Regular, "Catch new files")).on_disabled_hover_text("Turns files a tool left in Data into a mod. Not built yet.");
        });
    }


    /// Above the lists: each enabled plugin or Data file that does what an NVForever feature that
    /// is on does (#8682). A warning only: nothing is turned off.
    pub(super) fn mod_overlap_row(&mut self, ui: &mut egui::Ui) {
        if self.cached_overlaps.is_empty() {
            return;
        }
        let tip = "A mod for the original that does what one of NVForever's own features does. Both stay on; keeping only one avoids the two showing or acting at once. Report another on NVForever's GitHub (Issues, \"Mod overlaps a built-in feature\").";
        for f in &self.cached_overlaps {
            ui.add(egui::Label::new(RichText::new(f.line()).small().color(theme::p().bad)).wrap()).on_hover_text(tip);
        }
    }


    pub(super) fn mod_note_row(&mut self, ui: &mut egui::Ui) {
        let Some(name) = self.mod_note_for.clone() else { return };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Note for {name}")).small().color(theme::p().weak));
            ui.add(theme::text_line(&mut self.mod_note).desired_width((ui.available_width() - 140.0).max(80.0)));
            if ui.add(theme::button(theme::Kind::Regular, "Save note")).clicked() {
                self.save_mod_note();
            }
            if ui.add(theme::button(theme::Kind::Regular, "Close")).clicked() {
                self.mod_note_for = None;
            }
        });
    }








    pub(super) fn mod_note_path(&self, name: &str) -> Option<PathBuf> {
        if Self::one_name(name).is_err() {
            return None;
        }
        Some(self.home.as_ref()?.root.join("mod-meta").join(name).join("note.txt"))
    }

    /// The Tags window of a mod: its tags as typed, and what its files suggest in grey.
    pub(super) fn mod_tags_row(&mut self, ui: &mut egui::Ui) {
        let Some(name) = self.tags_for.clone() else { return };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Tags for {name}")).small().color(theme::p().weak));
            ui.add(theme::text_line(&mut self.tags_edit).hint_text("tag, tag").desired_width((ui.available_width() - 220.0).max(80.0)));
            if ui.add(theme::button(theme::Kind::Regular, "Save tags")).clicked() {
                self.save_mod_tags();
            }
            if ui.add(theme::button(theme::Kind::Regular, "Close")).clicked() {
                self.tags_for = None;
            }
        });
        if self.tags_suggested.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Suggested:").small().color(theme::p().weak));
            for tag in self.tags_suggested.clone() {
                if fnv_install::mod_tags::split_tags(&self.tags_edit).iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                    continue;
                }
                if ui.add(theme::button(theme::Kind::Regular, RichText::new(tag).small().color(theme::p().weak)).frame(false)).on_hover_text("This mod's files suggest the tag. Click to add it.").clicked() {
                    let mut tags = fnv_install::mod_tags::split_tags(&self.tags_edit);
                    tags.push(tag.to_string());
                    self.tags_edit = tags.join(", ");
                }
            }
        });
    }

    /// Writes the whole tags file, since one file holds every mod's tags: a temporary file
    /// beside it is renamed over it, so a failed write leaves the old tags in place.
    pub(super) fn write_mod_tags(&self) -> Result<(), String> {
        let rows: Vec<(String, Vec<String>)> = self
            .mod_tags
            .iter()
            .map(|(key, tags)| {
                let name = self.mod_rows.iter().find(|r| !r.separator && r.name.eq_ignore_ascii_case(key)).map(|r| r.name.clone()).unwrap_or_else(|| key.clone());
                (name, tags.clone())
            })
            .collect();
        let text = fnv_install::mod_tags::tags_text(&rows);
        let Some(home) = self.home.clone() else { return Ok(()) };
        let path = home.root.join(MOD_TAGS);
        guard_write(&path, self.game().as_ref()).map_err(|e| e.to_string())?;
        let temp = home.root.join(format!("{MOD_TAGS}.tmp"));
        std::fs::write(&temp, text).map_err(|e| format!("{}: {e}", temp.display()))?;
        std::fs::rename(&temp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("{}: {e}", path.display())
        })
    }

    pub(super) fn save_mod_tags(&mut self) {
        let Some(name) = self.tags_for.clone() else { return };
        let tags = fnv_install::mod_tags::split_tags(&self.tags_edit);
        let key = name.to_ascii_lowercase();
        let whole = tags.is_empty() || fnv_install::mod_tags::writes_whole(&name, &tags);
        if tags.is_empty() {
            self.mod_tags.remove(&key);
        } else {
            self.mod_tags.insert(key, tags);
        }
        self.row_cache_dirty = true;
        if self.home.is_none() {
            return;
        }
        match self.write_mod_tags() {
            Ok(()) if !whole => self.message = Some((format!("Tags for {name} were not saved: the tags file cannot hold a tab in a mod name or a tag."), true)),
            Ok(()) => self.message = Some((format!("Tags saved for {name}. One file holds every mod's tags, in every profile."), false)),
            Err(e) => self.message = Some((e, true)),
        }
    }

    pub(super) fn save_mod_note(&mut self) {
        let Some(name) = self.mod_note_for.clone() else { return };
        let Some(path) = self.mod_note_path(&name) else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::write(&path, &self.mod_note) {
            Ok(()) => {
                // The search reads the cached note, so it sees this one without another scan.
                self.mod_notes.insert(name.clone(), self.mod_note.clone());
                self.row_cache_dirty = true;
                self.message = Some((format!("Note saved for {name}. It is kept by the launcher, not inside the mod."), false));
            }
            Err(e) => self.message = Some((format!("{}: {e}", path.display()), true)),
        }
    }

}
