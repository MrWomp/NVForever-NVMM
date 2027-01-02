//! Mods page background install flow: Quick, Manual, Wizard staging, and held clashes.

use super::super::*;

/// An install held back until the player has seen which loose files would lose.
pub(in crate::app) enum HeldInstall {
    Tree { name: String, from: PathBuf, temp: Option<PathBuf>, source: PathBuf },
    Plan { plan: crate::fomod::Plan, source: PathBuf },
}

pub(in crate::app) struct RootAsk {
    pub(in crate::app) name: String,
    pub(in crate::app) roots: Vec<PathBuf>,
    pub(in crate::app) temp: Option<PathBuf>,
    pub(in crate::app) source: PathBuf,
}

/// Quick Install. Nothing is written until OK or Manual.
pub(in crate::app) struct QuickAsk {
    pub(in crate::app) source: PathBuf,
    pub(in crate::app) name: String,
    pub(in crate::app) suggestions: Vec<String>,
}

/// Manual install. `<data>` is the folder that becomes the mod.
pub(in crate::app) struct ManualAsk {
    pub(in crate::app) source: PathBuf,
    pub(in crate::app) temp: Option<PathBuf>,
    pub(in crate::app) top: PathBuf,
    pub(in crate::app) data_rel: PathBuf,
    pub(in crate::app) tree: crate::fomod::ManFile,
    pub(in crate::app) name: String,
}

/// The ticked rows of a manual install. A folder can be set as `<data>`.
pub(in crate::app) fn manual_nodes(ui: &mut egui::Ui, node: &mut crate::fomod::ManFile, prefix: &str, pick: &mut Option<String>, depth: u8, shown: &mut usize) {
    for child in &mut node.children {
        if *shown > 400 {
            ui.label(RichText::new("The rest of the archive stays ticked.").small().color(theme::p().weak));
            return;
        }
        *shown += 1;
        let rel = if prefix.is_empty() { child.name.clone() } else { format!("{prefix}/{}", child.name) };
        let dir = child.dir;
        let row = ui.horizontal(|ui| {
            if ui.checkbox(&mut child.checked, "").changed() {
                let on = child.checked;
                crate::fomod::set_branch(child, on);
            }
            if dir {
                ui.label(RichText::new(&child.name).strong());
            } else {
                ui.label(&child.name);
            }
        });
        if dir {
            let rel_pick = rel.clone();
            row.response.context_menu(|ui| {
                if ui.add(theme::button(theme::Kind::Regular, "Set as data folder")).clicked() {
                    *pick = Some(rel_pick);
                    ui.close();
                }
            });
            if depth > 0 {
                ui.indent(rel.clone(), |ui| {
                    manual_nodes(ui, child, &rel, pick, depth - 1, shown);
                });
            }
        }
    }
}

/// A drop that did not come with a real path (the name only). The bytes are written
/// aside and installed from there, so a name alone never becomes an empty mod folder.
/// The folder is a new private one (`fomod::make_temp`), so no other user can have put a
/// link or another file there first.
pub(in crate::app) fn write_dropped_bytes(name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let dir = crate::fomod::make_temp()?;
    let path = dir.join(name);
    std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// One install step running off the UI thread (#5396): an archive unpacked, or a mod copied into
/// the mods folder. The thread only works out the result; what the page needs to go on with it
/// stays here (`step`).
pub(in crate::app) struct InstallJob {
    /// The archive or mod, for the strip above the list.
    pub(in crate::app) label: String,
    /// How far it is, and its Stop.
    pub(in crate::app) progress: crate::fomod::Progress,
    pub(in crate::app) rx: Receiver<InstallDone>,
    pub(in crate::app) step: InstallStep,
}

/// What an install step was started from.
pub(in crate::app) enum InstallStep {
    /// Quick Install's OK: the window comes back when the unpack fails.
    Unpack { quick: QuickAsk },
    /// Quick Install's Manual: unpacking so Manual can list the files.
    Open { quick: QuickAsk },
    /// A copy into the mods folder.
    Place { from: PlaceFrom, source: PathBuf },
}

/// Which installer a copy into the mods folder came from: each takes a failure its own way.
pub(in crate::app) enum PlaceFrom {
    /// Quick Install, the loose-file question, the folder pick: a message.
    Quick,
    /// The FOMOD wizard: its error line; the wizard and its files stay for another try.
    Wizard,
    /// Manual: the window comes back with its ticks. Boxed: the other two carry nothing.
    Manual(Box<ManualAsk>),
}

/// An install step's result, sent by its thread. One a step, so its size does not matter
/// (`fomod::Staged` allows the same).
#[allow(clippy::large_enum_variant)]
pub(in crate::app) enum InstallDone {
    Staged(Result<crate::fomod::Staged, String>),
    Opened(Result<(Option<PathBuf>, PathBuf, crate::fomod::ManFile), String>),
    /// The mod's folder name, or why not; and what removing the temporary folder left, if anything.
    Placed(Result<String, String>, Option<String>),
}

/// How long Quit anyway waits for a stopped unpack to remove its temporary folder.
pub(in crate::app) const QUIT_UNPACK_WAIT: Duration = Duration::from_secs(3);

/// An archive's file name, for the strip above the list.
pub(in crate::app) fn file_label(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// The temporary folder an unpacked archive is in.
pub(in crate::app) fn staged_temp(staged: &crate::fomod::Staged) -> Option<PathBuf> {
    match staged {
        crate::fomod::Staged::Tree { temp, .. } | crate::fomod::Staged::ChooseRoot { temp, .. } => temp.clone(),
        crate::fomod::Staged::Plan(plan) => plan.temp.clone(),
        crate::fomod::Staged::Wizard(w) => w.temp_path(),
    }
}

/// The message for a stopped install: its own words when undoing it left something.
pub(in crate::app) fn stopped_text(error: &str) -> String {
    if error == crate::fomod::STOPPED {
        "Install stopped. Nothing was added.".into()
    } else {
        error.to_string()
    }
}

/// The launcher's own close held while a Downloads copy runs (`close_self`).
pub(in crate::app) enum OwnClose {
    /// Asking the player: close now, or when the copy ends. The text says why it closes.
    Ask { why: &'static str, other_open: bool },
    /// Closing when the last copy ends; `other_open` when another launcher already runs.
    Wait { other_open: bool },
}

impl App {
    /// The strip above the Mods page while an install runs off the UI thread: what it is, how far
    /// (a bar), and Stop.
    pub(in crate::app) fn install_strip(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.install_job else { return };
        let p = &job.progress;
        let stopping = p.stop.load(Ordering::Relaxed);
        let phase = p.phase.load(Ordering::Relaxed);
        let doing = if stopping {
            "Stopping…"
        } else {
            match phase {
                crate::fomod::PHASE_INNER => "Unpacking the archive inside",
                crate::fomod::PHASE_COPY => "Copying into the mods folder",
                _ => "Unpacking",
            }
        };
        let done = p.done.load(Ordering::Relaxed);
        let total = p.total.load(Ordering::Relaxed);
        let file = if phase == crate::fomod::PHASE_COPY { p.file.lock().map(|f| f.clone()).unwrap_or_default() } else { String::new() };
        let mut stop = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Installing {}", job.label)).strong());
            ui.label(RichText::new(doing).small().color(theme::p().weak));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!stopping, theme::button(theme::Kind::Regular, "Stop")).on_hover_text("Ends the install. What it copied so far is removed, and a mod it was replacing is put back.").clicked() {
                    stop = true;
                }
            });
        });
        let bar = if total > 0 {
            let fraction = (done.min(total) as f64 / total as f64) as f32;
            egui::ProgressBar::new(fraction).text(format!("{} of {}", byte_size(done.min(total)), byte_size(total)))
        } else if done > 0 {
            egui::ProgressBar::new(0.0).animate(true).text(format!("{} so far", byte_size(done)))
        } else {
            egui::ProgressBar::new(0.0).animate(true)
        };
        ui.add(bar.desired_width(ui.available_width()));
        if !file.is_empty() {
            ui.add(egui::Label::new(RichText::new(file).small().color(theme::p().weak)).truncate());
        }
        ui.separator();
        if stop {
            p.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Finish what an install that ended between its two renames left (a crash, a kill), and clear
    /// out dead installs' copies off the UI thread. True when something could not be put right:
    /// the message then says what and where.
    pub(in crate::app) fn recover_installs(&mut self) -> bool {
        let Some(home) = self.home.clone() else { return false };
        let mods = home.mods().to_path_buf();
        if !mods.join(crate::fomod::STAGING).is_dir() {
            return false;
        }
        let recycle = self.recycle_dir().ok();
        let found = crate::fomod::recover_installs(&mods, recycle.as_deref());
        for line in &found.done {
            self.log_mod(line);
        }
        for line in &found.failed {
            self.log_mod(line);
        }
        let failed = !found.failed.is_empty();
        if failed {
            self.message = Some((found.failed.join(" "), true));
        }
        std::thread::spawn(move || crate::fomod::sweep_staging(&mods));
        failed
    }

    /// Drop an install that waits for the player (Quick Install, the wizard, Manual, the
    /// loose-file question, the folder pick) with its temporary files: the window is closing.
    pub(in crate::app) fn drop_pending_install(&mut self) {
        self.quick = None;
        self.clear_held();
        if let Some(ask) = self.root_ask.take() {
            crate::fomod::discard(&ask.temp);
        }
        if let Some(w) = self.wizard.take() {
            w.discard();
        }
        if let Some(manual) = self.manual.take() {
            crate::fomod::discard(&manual.temp);
        }
    }

    /// Add a folder, a loose plugin, or an archive. An installer that needs a choice opens a window.
    pub(in crate::app) fn installer_window(&mut self, ctx: &egui::Context) {
        // While the wizard's copy runs, the strip above the list shows it; the window comes back
        // if the copy fails.
        if self.install_running() {
            return;
        }
        let decision = {
            let Some(w) = self.wizard.as_mut() else { return };
            crate::fomod::draw(ctx, w)
        };
        match decision {
            Some(crate::fomod::Decision::Cancel) => {
                if let Some(w) = self.wizard.take() {
                    w.forget_images(ctx);
                    w.discard();
                }
            }
            Some(crate::fomod::Decision::Install) => {
                let Some(home) = self.home.clone() else { return };
                let mods = home.mods().to_path_buf();
                let recycle = self.recycle_dir().ok();
                let Some(w) = self.wizard.as_mut() else { return };
                let plan = match w.take_plan() {
                    Ok(plan) => plan,
                    Err(e) => {
                        w.error = Some(e);
                        return;
                    }
                };
                w.error = None;
                // The wizard and its files stay until the copy has worked: a failed one can be tried again.
                let source = self.install_source.clone().unwrap_or_default();
                let label = plan.name.clone();
                let step = InstallStep::Place { from: PlaceFrom::Wizard, source };
                self.spawn_install(label, step, move || {
                    let placed = match recycle {
                        Some(recycle) => crate::fomod::replace_plan(&mods, &plan, &recycle),
                        None => crate::fomod::place_plan(&mods, &plan),
                    };
                    InstallDone::Placed(placed, None)
                });
            }
            None => {}
        }
    }

    pub(in crate::app) fn install_facts(&self) -> crate::fomod::FactsInput {
        let active = self.mods.as_ref().map(|l| l.entries.iter().filter(|e| e.active).map(|e| e.name.clone()).collect()).unwrap_or_default();
        let mut paths = HashSet::new();
        for files in self.folder_files.values() {
            for file in files {
                paths.insert(file.clone());
            }
        }
        crate::fomod::FactsInput { active, present: self.mods_present.clone(), paths }
    }

    pub(in crate::app) fn take_dropped(&mut self, ctx: &egui::Context) {
        let n = ctx.input(|i| i.raw.dropped_files.len());
        if n == 0 {
            return;
        }
        // While the theme editor is open, every drop goes to it (src/app/themes.rs).
        if self.drop_on_editor(ctx) {
            return;
        }
        // A folder dropped on the Profiles box is a profile folder, not a mod to install.
        let over_profile = ctx.input(|i| i.pointer.interact_pos()).is_some_and(|p| self.profile_rect.contains(p));
        if over_profile {
            let path = ctx.input(|i| {
                i.raw.dropped_files.iter().find_map(|f| {
                    let path = f.path();
                    path.exists().then(|| path.to_path_buf())
                })
            });
            match path {
                Some(_) => {
                    self.message = Some(("Profiles are saved next to the mods folder. That drop was not used as a save location.".into(), false));
                }
                None => self.message = Some(("That drop had no file path.".into(), true)),
            }
            return;
        }
        if let Some(why) = self.install_refused() {
            self.message = Some((why.into(), true));
            return;
        }
        // An install rewrites the lists from the page's rows, so they are read first.
        if self.page != Page::Mods {
            self.page = Page::Mods;
            self.enter_mods();
        }
        if self.warning.pending() {
            self.message = Some(("Dismiss the warning on Mods, then drop the files again.".into(), false));
            return;
        }
        let mut sources = Vec::new();
        for i in 0..n {
            let path = ctx.input(|input| input.raw.dropped_files.get(i).map(|f| f.path().to_path_buf()));
            let Some(path) = path else { continue };
            if path.exists() {
                sources.push(Ok(path));
                continue;
            }
            let loaded = ctx.input(|input| input.raw.dropped_files.get(i).and_then(|f| f.bytes().ok()));
            match loaded {
                Some(bytes) if !bytes.is_empty() => {
                    let name = path.file_name().and_then(|n| n.to_str()).filter(|s| !s.is_empty() && !s.contains("..") && !s.contains('/') && !s.contains('\\')).unwrap_or("dropped.mod");
                    sources.push(write_dropped_bytes(name, &bytes));
                }
                _ => sources.push(Err("That drop had no file path.".into())),
            }
        }
        let mut first = None;
        let mut extra = 0usize;
        let mut failed = None;
        for source in sources {
            match source {
                Ok(path) => {
                    if first.is_none() {
                        first = Some(path);
                    } else {
                        extra += 1;
                    }
                }
                Err(e) => failed = Some(e),
            }
        }
        if let Some(path) = first {
            self.page = Page::Mods;
            self.begin_install(path);
        }
        if extra > 0 {
            self.message = Some(("Install this one first. Drop the next after it.".into(), false));
        } else if let Some(e) = failed {
            self.message = Some((e, true));
        }
    }

    /// Opens Quick Install. OK and Manual are the only ways anything is copied; the archive is
    /// kept in Downloads only once its install succeeds (`note_install`).
    pub(in crate::app) fn begin_install(&mut self, path: PathBuf) {
        if let Some(why) = self.install_refused() {
            self.message = Some((why.into(), true));
            return;
        }
        if path.as_os_str().is_empty() || !path.exists() {
            self.message = Some(("That path was not found.".into(), true));
            return;
        }
        let typed = std::mem::take(&mut self.install_name);
        let stem = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("mod").to_string();
        let name = if typed.trim().is_empty() { stem.clone() } else { typed.trim().to_string() };
        let mut suggestions = Vec::new();
        if !name.eq_ignore_ascii_case(&stem) {
            suggestions.push(name.clone());
        }
        suggestions.push(stem);
        self.quick = Some(QuickAsk { source: path, name, suggestions });
    }

    pub(in crate::app) fn quick_window(&mut self, ctx: &egui::Context) {
        if self.quick.is_none() {
            return;
        }
        let mut open = true;
        let mut manual = false;
        let mut ok = false;
        let mut cancel = false;
        egui::Window::new("Quick Install")
            .collapsible(false)
            .resizable(false)
            .constrain(true)
            .max_size(fit_to_screen(ctx))
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(420.0);
                let quick = self.quick.as_mut().unwrap();
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add(theme::text_line(&mut quick.name).desired_width(300.0));
                });
                let suggestions = quick.suggestions.clone();
                let current = quick.name.clone();
                if suggestions.len() > 1 {
                    egui::ComboBox::from_id_salt("quick-name").width(300.0).selected_text(&current).show_ui(ui, |ui| {
                        for name in suggestions {
                            if ui.add(theme::selectable(theme::Kind::Regular,current == name, &name)).clicked() {
                                self.quick.as_mut().unwrap().name = name;
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if ui.add(theme::button(theme::Kind::Regular, "Manual")).on_hover_text("Shows the archive. You choose the data folder. Nothing is copied until OK.").clicked() {
                        manual = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                            cancel = true;
                        }
                        if ui.add(theme::button(theme::Kind::Regular, "OK")).clicked() {
                            ok = true;
                        }
                    });
                });
            });
        if manual {
            self.open_manual_from_quick();
        } else if ok {
            self.accept_quick();
        } else if cancel || !open {
            self.quick = None;
        }
    }

    /// Quick Install's OK: the checks here, then the archive is unpacked off the UI thread
    /// (`after_stage` goes on with it).
    pub(in crate::app) fn accept_quick(&mut self) {
        let Some(quick) = self.quick.take() else { return };
        let facts = match self.prepare_stage(&quick.source, &quick.name) {
            Ok(facts) => facts,
            Err(e) => {
                self.quick = Some(quick);
                self.message = Some((e, true));
                return;
            }
        };
        let src = quick.source.clone();
        let label = file_label(&src);
        self.spawn_install(label, InstallStep::Unpack { quick }, move || InstallDone::Staged(crate::fomod::stage(&src, facts)));
    }

    /// Quick Install's Manual: the archive is unpacked off the UI thread, then Manual opens.
    pub(in crate::app) fn open_manual_from_quick(&mut self) {
        let Some(quick) = self.quick.take() else { return };
        let src = quick.source.clone();
        let label = file_label(&src);
        self.spawn_install(label, InstallStep::Open { quick }, move || InstallDone::Opened(crate::fomod::open_manual(&src)));
    }

    /// An install's work runs on a thread of its own; `poll_install` takes its result.
    pub(in crate::app) fn spawn_install(&mut self, label: String, step: InstallStep, work: impl FnOnce() -> InstallDone + Send + 'static) {
        let progress = crate::fomod::Progress::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let theirs = progress.clone();
        std::thread::spawn(move || {
            let done = crate::fomod::with_progress(&theirs, work);
            let _ = tx.send(done);
        });
        self.install_job = Some(InstallJob { label, progress, rx, step });
    }

    /// An install step running off the UI thread.
    pub(in crate::app) fn install_running(&self) -> bool {
        self.install_job.is_some() || self.code_mods.install_running()
    }

    /// An install is under way: running, or waiting for the player (Quick Install, the wizard,
    /// Manual, the loose-file question, the folder pick). A second one is not started meanwhile.
    pub(in crate::app) fn install_pending(&self) -> bool {
        self.install_running() || self.quick.is_some() || self.manual.is_some() || self.wizard.is_some() || self.held.is_some() || self.root_ask.is_some()
    }

    /// Work off the UI thread that closing the window would cut short: an install, a Downloads copy.
    pub(in crate::app) fn jobs_busy(&self) -> bool {
        !self.keep_jobs.is_empty() || self.install_running()
    }

    /// Why no install can start now, if one cannot.
    pub(in crate::app) fn install_refused(&self) -> Option<&'static str> {
        if self.install_running() {
            Some("An install is running. Wait for it to end.")
        } else if self.install_pending() {
            Some("Finish the open installer first.")
        } else if self.upd.refuses_close() {
            Some("The launcher is installing its update. Install the mod when it is done.")
        } else {
            None
        }
    }

    /// Takes the result of the running install step, if it has ended, and goes on with it.
    pub(in crate::app) fn poll_install(&mut self, ctx: &egui::Context) {
        use std::sync::mpsc::TryRecvError;
        let Some(job) = &self.install_job else {
            return;
        };
        let done = match job.rx.try_recv() {
            Ok(done) => Some(done),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let job = self.install_job.take().expect("checked above");
                self.log_mod(&format!("install of {} stopped unexpectedly", job.label));
                // A copy that died may have been between its two renames: put things right now,
                // as a launcher start would (its lock went with the thread).
                let failed = self.recover_installs();
                let what = if failed { "The install stopped unexpectedly. See the message in the mods log.".to_string() } else { "The install stopped unexpectedly. Nothing was added.".to_string() };
                self.message = Some((what, true));
                return;
            }
        };
        let Some(done) = done else {
            // Nothing else wakes the window when the step ends; the bar moves meanwhile.
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        };
        let job = self.install_job.take().expect("checked above");
        // Quit anyway was chosen: an unpack that ended anyway starts nothing more (no copy, no
        // wizard); its temporary folder goes and the window closes. A copy that ended is kept.
        if self.install_quitting.is_some() {
            match done {
                InstallDone::Staged(Ok(staged)) => crate::fomod::discard(&staged_temp(&staged)),
                InstallDone::Opened(Ok((temp, ..))) => crate::fomod::discard(&temp),
                InstallDone::Placed(result, left) => {
                    if let Some(left) = left {
                        self.log_mod(&left);
                    }
                    if let (InstallStep::Place { from, source, .. }, Ok(name)) = (job.step, &result) {
                        if let PlaceFrom::Manual(manual) = &from {
                            crate::fomod::discard(&manual.temp);
                        }
                        self.placed(name, &source);
                    }
                }
                InstallDone::Staged(Err(_)) | InstallDone::Opened(Err(_)) => {}
            }
            return;
        }
        match (job.step, done) {
            (InstallStep::Unpack { quick }, InstallDone::Staged(result)) => self.after_stage(quick, result),
            (InstallStep::Open { quick }, InstallDone::Opened(result)) => match result {
                Ok((temp, top, tree)) => {
                    self.manual = Some(ManualAsk { source: quick.source, temp, top, data_rel: PathBuf::new(), tree, name: quick.name });
                }
                Err(e) if crate::fomod::is_stopped(&e) => self.message = Some((stopped_text(&e), false)),
                Err(e) => {
                    self.quick = Some(quick);
                    self.message = Some((e, true));
                }
            },
            (InstallStep::Place { from, source, .. }, InstallDone::Placed(result, left)) => {
                if let Some(left) = left {
                    self.log_mod(&left);
                }
                self.after_place(ctx, from, source, result);
            }
            _ => self.message = Some(("The install ended in a way the launcher did not expect. Nothing was added.".into(), true)),
        }
    }

    /// The unpack ended: go on as the archive asks (a copy, the wizard, a question), or say why not.
    pub(in crate::app) fn after_stage(&mut self, quick: QuickAsk, result: Result<crate::fomod::Staged, String>) {
        let staged = match result {
            Ok(staged) => staged,
            Err(e) if crate::fomod::is_stopped(&e) => {
                self.message = Some((stopped_text(&e), false));
                return;
            }
            Err(e) => {
                self.quick = Some(quick);
                self.message = Some((e, true));
                return;
            }
        };
        // An empty name keeps the archive's own, as before the install ran off the UI thread.
        let preferred = match quick.name.trim() {
            "" => Ok(String::new()),
            name => Self::one_name(name),
        };
        let preferred = match preferred {
            Ok(name) => name,
            Err(e) => {
                self.message = Some((e, true));
                crate::fomod::discard(&staged_temp(&staged));
                return;
            }
        };
        match self.use_staged(staged, preferred, quick.source) {
            Ok(()) => {
                if self.install_warn.is_empty() && self.root_ask.is_none() && self.wizard.is_some() {
                    self.message = Some(("Choose what to install.".into(), false));
                }
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    /// A copy into the mods folder ended.
    pub(in crate::app) fn after_place(&mut self, ctx: &egui::Context, from: PlaceFrom, source: PathBuf, result: Result<String, String>) {
        match (from, result) {
            (PlaceFrom::Wizard, Ok(name)) => {
                if let Some(w) = self.wizard.take() {
                    if let Err(e) = self.store_choices(&w) {
                        eprintln!("launcher: the installer's choices were not kept: {e}");
                    }
                    w.forget_images(ctx);
                    w.discard();
                }
                self.install_source = None;
                self.placed(&name, &source);
            }
            (PlaceFrom::Wizard, Err(e)) => match self.wizard.as_mut() {
                Some(w) if crate::fomod::is_stopped(&e) => w.error = Some(stopped_text(&e)),
                Some(w) => w.error = Some(e),
                None => self.message = Some((e, true)),
            },
            (PlaceFrom::Manual(manual), Ok(name)) => {
                crate::fomod::discard(&manual.temp);
                self.placed(&name, &source);
            }
            (PlaceFrom::Manual(manual), Err(e)) => {
                let stopped = crate::fomod::is_stopped(&e);
                self.message = Some((if stopped { stopped_text(&e) } else { e }, !stopped));
                self.manual = Some(*manual);
            }
            (PlaceFrom::Quick, Ok(name)) => self.placed(&name, &source),
            (PlaceFrom::Quick, Err(e)) if crate::fomod::is_stopped(&e) => self.message = Some((stopped_text(&e), false)),
            (PlaceFrom::Quick, Err(e)) => self.message = Some((e, true)),
        }
    }

    /// A mod is in the mods folder: what every installer does then.
    pub(in crate::app) fn placed(&mut self, name: &str, source: &Path) {
        if !source.as_os_str().is_empty() {
            self.note_install(name, source);
        }
        self.log_mod(&format!("installed {name}"));
        self.finish_import(Ok(name.to_string()));
    }

    pub(in crate::app) fn manual_window(&mut self, ctx: &egui::Context) {
        if self.manual.is_none() {
            return;
        }
        let mut open = true;
        let mut ok = false;
        let mut cancel = false;
        let mut pick: Option<String> = None;
        let mut up = false;
        let valid = self.manual.as_ref().is_some_and(|m| crate::fomod::data_valid(&m.tree));
        let can_up = self.manual.as_ref().is_some_and(|m| !m.data_rel.as_os_str().is_empty());
        let list_h = (ctx.viewport_rect().height() * 0.45).clamp(140.0, 420.0);
        egui::Window::new("Install Mods")
            .collapsible(false)
            .resizable(true)
            .constrain(true)
            .default_width(520.0)
            .max_size(fit_to_screen(ctx))
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(460.0);
                ui.set_min_height(280.0);
                let manual = self.manual.as_mut().unwrap();
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add(theme::text_line(&mut manual.name).desired_width(340.0));
                });
                ui.label(RichText::new("Content").small().color(theme::p().weak));
                egui::ScrollArea::vertical().id_salt("manual-files").max_height(list_h).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut manual.tree.checked, "").changed() {
                            let on = manual.tree.checked;
                            crate::fomod::set_branch(&mut manual.tree, on);
                        }
                        ui.label(RichText::new("<data>").strong());
                        if can_up && ui.add(theme::button(theme::Kind::Regular, "Folder above").small()).on_hover_text("Move <data> up one folder.").clicked() {
                            up = true;
                        }
                    });
                    let mut shown = 0usize;
                    manual_nodes(ui, &mut manual.tree, "", &mut pick, 4, &mut shown);
                });
                if valid {
                    ui.label(RichText::new("The content of <data> looks valid.").small().color(theme::p().good));
                } else {
                    ui.label(RichText::new("The content of <data> does not look valid.").small().color(theme::p().bad));
                }
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                            cancel = true;
                        }
                        if ui.add(theme::button(theme::Kind::Regular, "OK")).on_hover_text("Copies the ticked files into the mods folder. The game Data folder is not used.").clicked() {
                            ok = true;
                        }
                    });
                });
            });
        if let Some(rel) = pick {
            self.set_manual_data(PathBuf::from(rel));
        } else if up {
            if let Some(manual) = self.manual.as_ref() {
                let parent = manual.data_rel.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                self.set_manual_data(parent);
            }
        } else if ok {
            self.accept_manual();
        } else if cancel || !open {
            self.discard_manual();
        }
    }

    pub(in crate::app) fn set_manual_data(&mut self, rel: PathBuf) {
        let Some(manual) = self.manual.as_mut() else { return };
        let dir = manual.top.join(&rel);
        if !dir.is_dir() {
            return;
        }
        manual.tree = crate::fomod::scan_manual(&dir);
        manual.data_rel = rel;
    }

    pub(in crate::app) fn discard_manual(&mut self) {
        if let Some(manual) = self.manual.take() {
            crate::fomod::discard(&manual.temp);
        }
    }

    pub(in crate::app) fn accept_manual(&mut self) {
        let Some(manual) = self.manual.take() else { return };
        if !manual.tree.children.iter().any(|c| c.checked) {
            self.message = Some(("Nothing was ticked, so nothing was copied.".into(), true));
            self.manual = Some(manual);
            return;
        }
        let name = match Self::one_name(&manual.name).and_then(|n| crate::fomod::install_name(&n)) {
            Ok(name) => name,
            Err(e) => {
                self.message = Some((e, true));
                self.manual = Some(manual);
                return;
            }
        };
        let Some(home) = self.home.clone() else {
            self.message = Some(("No launcher home, so nothing was copied.".into(), true));
            self.manual = Some(manual);
            return;
        };
        let mods = home.mods().to_path_buf();
        let dest = mods.join(&name);
        if dest.exists() {
            self.message = Some(("That folder is already in the mods folder.".into(), true));
            self.manual = Some(manual);
            return;
        }
        if let Err(e) = guard_write(&dest, None) {
            self.message = Some((e.to_string(), true));
            self.manual = Some(manual);
            return;
        }
        let data = manual.top.join(&manual.data_rel);
        let tree = manual.tree.clone();
        let source = manual.source.clone();
        let step = InstallStep::Place { from: PlaceFrom::Manual(Box::new(manual)), source };
        self.spawn_install(name.clone(), step, move || {
            // place_manual checks again that the folder is free: something may have made it since.
            InstallDone::Placed(crate::fomod::place_manual(&mods, &name, &data, &tree), None)
        });
    }

    /// The checks before an archive is unpacked (on the UI thread): the name, the path, not the
    /// game folder or the mods folder; and what the installer's conditions read.
    pub(in crate::app) fn prepare_stage(&mut self, src: &Path, name: &str) -> Result<crate::fomod::FactsInput, String> {
        if self.wizard.is_some() || self.manual.is_some() {
            return Err("Finish the open installer first.".into());
        }
        if !name.trim().is_empty() {
            let n = Self::one_name(name)?;
            crate::fomod::install_name(&n)?;
        }
        self.clear_held();
        if let Some(ask) = self.root_ask.take() {
            crate::fomod::discard(&ask.temp);
        }
        if src.as_os_str().is_empty() || !src.exists() {
            return Err("That path was not found.".into());
        }
        let home = self.home.clone().ok_or("no home folder")?;
        let mods = home.mods().to_path_buf();
        std::fs::create_dir_all(&mods).map_err(|e| format!("{}: {e}", mods.display()))?;
        if let Some(game) = self.game() {
            if let (Ok(s), Ok(g)) = (src.canonicalize(), game.root.canonicalize()) {
                if s == g || s.starts_with(&g) {
                    return Err("That path is in the game folder. It is not copied.".into());
                }
            }
        }
        if let Ok(mods_c) = mods.canonicalize() {
            if let Ok(s) = src.canonicalize() {
                if s == mods_c || s.starts_with(&mods_c) {
                    return Err("That folder is already in the mods folder.".into());
                }
            }
        }
        Ok(self.install_facts())
    }

    /// Go on with an unpacked archive: copy it (after the loose-file question, if it asks one),
    /// open the wizard, or ask which folder is the mod. `preferred` is the name Quick Install had.
    pub(in crate::app) fn use_staged(&mut self, staged: crate::fomod::Staged, preferred: String, source: PathBuf) -> Result<(), String> {
        match staged {
            crate::fomod::Staged::Tree { name, from, temp } => {
                let name = if preferred.is_empty() { name } else { preferred };
                self.offer_tree(name, from, temp, source)
            }
            crate::fomod::Staged::Plan(mut plan) => {
                if !preferred.is_empty() {
                    plan.name = preferred;
                }
                self.offer_plan(plan, source)
            }
            crate::fomod::Staged::Wizard(mut w) => {
                if !preferred.is_empty() {
                    w.folder_name = preferred;
                }
                self.prime_wizard(&mut w);
                self.install_source = Some(source);
                self.wizard = Some(w);
                Ok(())
            }
            crate::fomod::Staged::ChooseRoot { name, roots, temp } => {
                let name = if preferred.is_empty() { name } else { preferred };
                self.root_ask = Some(RootAsk { name, roots, temp, source });
                self.message = Some(("That archive has more than one folder that could be the mod. Pick one.".into(), false));
                Ok(())
            }
        }
    }

    pub(in crate::app) fn install_warn_row(&mut self, ui: &mut egui::Ui) {
        if self.install_warn.is_empty() {
            return;
        }
        ui.label(RichText::new("These loose files are already in a ticked mod. The lower mod would win.").small().color(theme::p().bad));
        for line in self.install_warn.iter().take(8) {
            ui.label(RichText::new(line).small().color(theme::p().weak));
        }
        ui.horizontal(|ui| {
            if ui.add(theme::button(theme::Kind::Regular, "Install anyway")).clicked() {
                self.confirm_held();
            }
            if ui.add(theme::button(theme::Kind::Regular, "Cancel install")).clicked() {
                self.clear_held();
                self.message = Some(("Install cancelled. Nothing was copied.".into(), false));
            }
        });
    }

    pub(in crate::app) fn root_ask_row(&mut self, ui: &mut egui::Ui) {
        let Some(ask) = &self.root_ask else { return };
        let labels: Vec<String> = ask.roots.iter().map(|p| p.file_name().and_then(|n| n.to_str()).unwrap_or("folder").to_string()).collect();
        ui.label(RichText::new("Which folder holds the plugin or the meshes?").small().color(theme::p().weak));
        ui.horizontal_wrapped(|ui| {
            for (i, label) in labels.iter().enumerate() {
                if ui.add(theme::button(theme::Kind::Regular, label)).clicked() {
                    self.pick_root(i);
                }
            }
            if ui.add(theme::button(theme::Kind::Regular, "Cancel")).clicked() {
                self.cancel_root();
            }
        });
    }

    pub(in crate::app) fn clear_held(&mut self) {
        if let Some(held) = self.held.take() {
            match held {
                HeldInstall::Tree { temp, .. } => crate::fomod::discard(&temp),
                HeldInstall::Plan { plan, .. } => crate::fomod::discard(&plan.temp),
            }
        }
        self.install_warn.clear();
        self.install_ready = None;
    }

    pub(in crate::app) fn loose_clashes(&self, incoming: &[String]) -> Vec<String> {
        let enabled: Vec<(&str, &[String])> = self.mod_rows.iter().filter(|r| r.on && !r.separator).filter_map(|r| self.folder_files.get(&r.name).map(|files| (r.name.as_str(), files.as_slice()))).collect();
        crate::modlist::clashes_with(incoming, &enabled)
    }

    pub(in crate::app) fn offer_tree(&mut self, name: String, from: PathBuf, temp: Option<PathBuf>, source: PathBuf) -> Result<(), String> {
        let warn = self.loose_clashes(&mod_file_keys(&from));
        if warn.is_empty() {
            self.commit_tree(name, from, temp, source)
        } else {
            self.install_warn = warn;
            self.install_ready = Some(source.clone());
            self.held = Some(HeldInstall::Tree { name, from, temp, source });
            self.message = Some(("Those loose files are already in a ticked mod. Install anyway to copy them, or cancel.".into(), true));
            Ok(())
        }
    }

    pub(in crate::app) fn offer_plan(&mut self, plan: crate::fomod::Plan, source: PathBuf) -> Result<(), String> {
        let warn = self.loose_clashes(&crate::fomod::plan_loose_files(&plan));
        if warn.is_empty() {
            self.commit_plan(plan, source)
        } else {
            self.install_warn = warn;
            self.install_ready = Some(source.clone());
            self.held = Some(HeldInstall::Plan { plan, source });
            self.message = Some(("Those loose files are already in a ticked mod. Install anyway to copy them, or cancel.".into(), true));
            Ok(())
        }
    }

    pub(in crate::app) fn confirm_held(&mut self) {
        let Some(held) = self.held.take() else { return };
        self.install_warn.clear();
        let ready = self.install_ready.take();
        let result = match held {
            HeldInstall::Tree { name, from, temp, source } => self.commit_tree(name, from, temp, source),
            HeldInstall::Plan { plan, source } => self.commit_plan(plan, source),
        };
        let _ = ready;
        if let Err(e) = result {
            self.message = Some((e, true));
        }
    }

    /// The mods folder and recycle for a copy named `name`, checked before it starts.
    pub(in crate::app) fn place_dirs(&self, name: &str) -> Result<(PathBuf, PathBuf), String> {
        crate::fomod::install_name(name)?;
        let home = self.home.clone().ok_or_else(|| "no home folder".to_string())?;
        let mods = home.mods();
        let dest = mods.join(name);
        if dest.exists() {
            Self::mod_dir_is_inside(&dest, &mods)?;
        }
        Ok((mods, self.recycle_dir()?))
    }

    pub(in crate::app) fn recycle_dir(&self) -> Result<PathBuf, String> {
        let home = self.home.as_ref().ok_or_else(|| "no home folder".to_string())?;
        let recycle = home.root.join("recycle");
        if self.game().as_ref().is_some_and(|g| self.dir_is_under(&home.root, &g.root)) || Self::under_original_documents(&home.root) || self.dir_is_under(&home.root, &home.mods()) {
            return Err("Recycle was not used. The home is in the game folder, the original game's documents, or the mods folder.".into());
        }
        Ok(recycle)
    }

    pub(in crate::app) fn note_install(&mut self, name: &str, source: &Path) {
        if Self::one_name(name).is_err() {
            return;
        }
        let Some(home) = &self.home else { return };
        let dir = home.root.join("mod-meta").join(name);
        let _ = std::fs::create_dir_all(&dir);
        let when = backup_stamp();
        let _ = std::fs::write(dir.join("source.txt"), format!("{}\n{when}\n", source.display()));
        if source.is_file() {
            self.keep_download(name, source);
        }
    }

    pub(in crate::app) fn prime_wizard(&self, wizard: &mut crate::fomod::Wizard) {
        let Some(home) = &self.home else { return };
        if Self::one_name(&wizard.folder_name).is_err() {
            return;
        }
        let path = home.root.join("mod-meta").join(&wizard.folder_name).join("choices.txt");
        if let Ok(text) = std::fs::read_to_string(path) {
            wizard.apply_choices(&text);
        }
    }

    /// Keeps the installer's choices in `mod-meta/<mod>/choices.txt`, for the next install of
    /// the same mod. An error is only said in a line: the install itself is done (#4589).
    pub(in crate::app) fn store_choices(&self, wizard: &crate::fomod::Wizard) -> Result<(), String> {
        if Self::one_name(&wizard.folder_name).is_err() {
            return Ok(());
        }
        let Some(home) = &self.home else { return Ok(()) };
        let dir = home.root.join("mod-meta").join(&wizard.folder_name);
        let path = dir.join("choices.txt");
        std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, wizard.choices_text())).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub(in crate::app) fn pick_root(&mut self, index: usize) {
        let Some(ask) = self.root_ask.take() else { return };
        let Some(root) = ask.roots.get(index).cloned() else {
            crate::fomod::discard(&ask.temp);
            return;
        };
        if let Err(e) = self.offer_tree(ask.name, root, ask.temp, ask.source) {
            self.message = Some((e, true));
        }
    }

    pub(in crate::app) fn cancel_root(&mut self) {
        if let Some(ask) = self.root_ask.take() {
            crate::fomod::discard(&ask.temp);
        }
        self.message = Some(("Install cancelled. Nothing was copied.".into(), false));
    }
}
