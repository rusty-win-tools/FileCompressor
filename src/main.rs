#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod archive;
mod manifest;
mod work;

use anyhow::{Context as _, Result};
use archive::{Format, Report};
use manifest::{Layout as Paths, MAX_ROOTS, Plan};
use pulse_ui::{self as ui, Latest, Shell, eframe, egui::*};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use work::{Phase, Progress, Work};

fn main() {
    ui::run("FileCompressor", |_, shell| Composer::new(shell));
}

enum Outcome {
    Preview(Plan),
    Saved(Report),
}

struct Job {
    stop: Arc<AtomicBool>,
    updates: Arc<Latest<Progress>>,
    progress: Progress,
    handle: JoinHandle<Result<Outcome>>,
    started: Instant,
}

impl Job {
    fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn canceled(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

struct Composer {
    shell: Shell,
    page: usize,
    sources: Vec<PathBuf>,
    plan: Option<Arc<Plan>>,
    paths: Paths,
    format: Format,
    level: u8,
    directory: Option<PathBuf>,
    name: String,
    job: Option<Job>,
    closing: bool,
    error: Option<String>,
    report: Option<Report>,
    query: String,
    matches: Vec<usize>,
    focus_search: bool,
}

impl Composer {
    fn new(shell: Shell) -> Self {
        Self {
            shell,
            page: 0,
            sources: Vec::new(),
            plan: None,
            paths: Paths::Folders,
            format: Format::Zip,
            level: 6,
            directory: None,
            name: "Archive".into(),
            job: None,
            closing: false,
            error: None,
            report: None,
            query: String::new(),
            matches: Vec::new(),
            focus_search: false,
        }
    }

    fn start(
        &mut self,
        ctx: &Context,
        run: impl FnOnce(&mut Work<'_>) -> Result<Outcome> + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        self.error = None;
        self.report = None;
        let stop = Arc::new(AtomicBool::new(false));
        let updates = Latest::new(ctx);
        let cancel = stop.clone();
        let receiver = updates.clone();
        match thread::Builder::new()
            .name("Archive".into())
            .spawn(move || run(&mut Work::new(&cancel, &mut |p| receiver.post(p))))
        {
            Ok(handle) => {
                self.job = Some(Job {
                    stop,
                    updates,
                    progress: Progress::default(),
                    handle,
                    started: Instant::now(),
                });
                ctx.request_repaint();
            }
            Err(e) => self.error = Some(format!("Can't start a worker: {e}")),
        }
    }

    fn poll(&mut self, ctx: &Context) {
        let Some(job) = self.job.as_mut() else { return };
        if ctx.input(|i| i.viewport().close_requested()) {
            self.closing = true;
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            job.cancel();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            job.cancel();
        }
        if let Some(update) = job.updates.take() {
            job.progress = update;
        }
        if !job.handle.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let job = self.job.take().unwrap();
        let canceled = job.canceled();
        match job.handle.join() {
            Ok(Ok(Outcome::Preview(plan))) => self.plan = Some(Arc::new(plan)),
            Ok(Ok(Outcome::Saved(report))) => {
                self.page = 0;
                self.report = Some(report);
            }
            Ok(Err(_)) if canceled => self.shell.notice("Canceled. No archive was saved."),
            Ok(Err(e)) => self.error = Some(format!("{e:#}")),
            Err(_) => {
                self.error = Some("The worker stopped unexpectedly. Refresh and try again.".into())
            }
        }
        if self.closing {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn refresh(&mut self, ctx: &Context) {
        self.plan = None;
        self.query.clear();
        self.matches.clear();
        self.error = None;
        self.report = None;
        if self.sources.is_empty() {
            self.name = "Archive".into();
            self.directory = None;
            return;
        }
        let paths = self.paths;
        let sources = self.sources.clone();
        self.start(ctx, move |work| {
            Plan::scan(&sources, paths, work).map(Outcome::Preview)
        });
    }

    fn add(&mut self, ctx: &Context, paths: Vec<PathBuf>) {
        if self.job.is_some() {
            self.shell
                .notice("Wait for this task or cancel it before adding items.");
            return;
        }
        let mut known: HashSet<_> = self.sources.iter().cloned().collect();
        let extra: Vec<_> = paths
            .into_iter()
            .filter(|p| known.insert(p.clone()))
            .collect();
        if extra.is_empty() {
            self.shell.notice("These items are already selected.");
            return;
        }
        if known.len() > MAX_ROOTS {
            self.shell.notice(format!(
                "Add at most {MAX_ROOTS} selections. Try selecting their parent folder instead."
            ));
            return;
        }
        if self.directory.is_none() {
            self.directory = extra[0].parent().map(PathBuf::from);
        }
        self.page = 0;
        self.sources.extend(extra);
        self.refresh(ctx);
    }

    fn pick(&mut self, ctx: &Context, folders: bool) {
        let dialog = rfd::FileDialog::new();
        let paths = if folders {
            dialog.set_title("Add folders to archive").pick_folders()
        } else {
            dialog.set_title("Add files to archive").pick_files()
        };
        if let Some(paths) = paths {
            self.add(ctx, paths);
        }
    }

    fn output(&self) -> Result<PathBuf> {
        Ok(self
            .directory
            .as_ref()
            .context("Choose a destination folder.")?
            .join(self.format.filename(&self.name)?))
    }

    fn create(&mut self, ctx: &Context) {
        let Some(plan) = self.plan.clone() else {
            self.shell
                .notice("Add sources and refresh the preview first.");
            return;
        };
        let output = match self.output() {
            Ok(path) => path,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let (format, level) = (self.format, self.level);
        self.start(ctx, move |work| {
            archive::create(&plan, format, level, &output, work).map(Outcome::Saved)
        });
    }

    fn shortcuts(&mut self, ctx: &Context) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::F)) {
            self.page = 1;
            self.focus_search = true;
        }
        if self.job.is_some() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::O)) {
            self.pick(ctx, true);
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::O)) {
            self.pick(ctx, false);
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::R)) {
            self.refresh(ctx);
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Enter)) {
            if self.page == 0 {
                self.create(ctx);
            } else {
                self.page = 0;
            }
        }
    }

    fn progress(&self, ui: &mut Ui, job: &Job) {
        let t = self.shell.t;
        let p = &job.progress;
        let label = match p.phase {
            Phase::Scan if self.plan.is_some() => "Checking sources",
            Phase::Scan => "Reading selection",
            Phase::Compress => "Compressing",
            Phase::Verify => "Verifying",
            Phase::Publish => "Saving",
        };
        ui::panel(ui, t, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(ui::section(if job.canceled() {
                    "Canceling…"
                } else {
                    label
                }));
                let details = match (&self.plan, p.phase) {
                    (Some(plan), Phase::Compress | Phase::Verify) => {
                        format!(
                            "{} of {}   ·   {} / {}",
                            p.count,
                            plan.entries.len(),
                            ui::bytes(p.bytes),
                            ui::bytes(plan.bytes)
                        )
                    }
                    (_, Phase::Publish) => "All entries verified".into(),
                    _ => format!("{} items   ·   {}", p.count, ui::bytes(p.bytes)),
                };
                ui.label(ui::small(t, details));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !job.canceled() && p.phase != Phase::Publish,
                            Button::new("Cancel"),
                        )
                        .on_hover_text("Esc")
                        .clicked()
                    {
                        job.cancel();
                    }
                    ui.label(ui::small(
                        t,
                        format!("{} s", job.started.elapsed().as_secs()),
                    ));
                });
            });
            if let Some(plan) = &self.plan
                && matches!(p.phase, Phase::Compress | Phase::Verify)
            {
                let fraction = (p.bytes as f64 + p.count as f64)
                    / (plan.bytes as f64 + plan.entries.len() as f64);
                let done = if p.phase == Phase::Verify { 0.5 } else { 0. };
                ui::meter(ui, t, done + fraction as f32 * 0.5, t.accent);
            }
            ui.add(Label::new(ui::small(t, &p.item)).truncate())
                .on_hover_text(&p.item);
        });
    }

    fn status(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        if let Some(job) = &self.job {
            self.progress(ui, job);
        } else if let Some(error) = &self.error {
            let dismiss = ui::panel(ui, t, |ui| {
                let close = ui
                    .horizontal(|ui| {
                        ui.label(ui::section("Needs attention").color(t.danger));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.button("Dismiss").clicked()
                        })
                        .inner
                    })
                    .inner;
                ScrollArea::vertical()
                    .id_salt("issue")
                    .max_height(95.)
                    .show(ui, |ui| {
                        ui.add(Label::new(error).wrap());
                    });
                close
            });
            if dismiss {
                self.error = None;
            }
        } else if let Some(report) = &self.report {
            let path = report.path.display().to_string();
            let close = ui::panel(ui, t, |ui| {
                let close = ui
                    .horizontal(|ui| {
                        ui.label(ui::section("Archive verified").color(t.series[0]));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let close = ui.button("Done").clicked();
                            if ui.button("Copy path").clicked() {
                                ui.ctx().copy_text(path.clone());
                                self.shell.notice("Archive path copied.");
                            }
                            if ui::primary(ui, t, "Show in Explorer").clicked()
                                && let Err(e) = ui::native::reveal(&report.path)
                            {
                                self.shell.notice(format!("Can't show the file: {e}"));
                            }
                            close
                        })
                        .inner
                    })
                    .inner;
                let change = if report.input == 0 {
                    "archive overhead".to_owned()
                } else if report.input == report.output {
                    "same size".to_owned()
                } else {
                    let ratio =
                        report.input.abs_diff(report.output) as f64 / report.input as f64 * 100.;
                    let direction = if report.output < report.input {
                        "smaller"
                    } else {
                        "larger"
                    };
                    format!("{ratio:.1}% {direction}")
                };
                ui.label(format!(
                    "{}  →  {}    ·    {}    ·    {:.1} s with verification",
                    ui::bytes(report.input),
                    ui::bytes(report.output),
                    change,
                    report.elapsed.as_secs_f32()
                ));
                ui.add(Label::new(ui::small(t, &path)).truncate())
                    .on_hover_text(path);
                close
            });
            if close {
                self.report = None;
            }
        }
    }

    fn selection(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        if self.sources.is_empty() {
            ui::empty(
                ui,
                t,
                "\u{e8b7}",
                "Drop files and folders here",
                "Or use Add files and Add folders above. Your originals stay untouched.",
            );
            return;
        }
        let mut remove = None;
        let mut clear = false;
        let mut refresh = false;
        ui::panel(ui, t, |ui| {
            ui.horizontal(|ui| {
                let summary = if let Some(plan) = &self.plan {
                    format!("{} files   ·   {}", plan.files, ui::bytes(plan.bytes))
                } else {
                    format!("{} selected", self.sources.len())
                };
                ui.label(ui::section(summary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    clear = ui
                        .button("Clear")
                        .on_hover_text("Remove selections, not the original files")
                        .clicked();
                    refresh = ui
                        .button("Refresh")
                        .on_hover_text("Rescan sources  (Ctrl+R)")
                        .clicked();
                    if ui
                        .button("Preview")
                        .on_hover_text("Inspect archive paths  (Ctrl+F)")
                        .clicked()
                    {
                        self.page = 1;
                    }
                });
            });
            let height = (ui.ctx().content_rect().height() - 465.).clamp(64., 245.);
            ScrollArea::vertical()
                .id_salt("sources")
                .max_height(height)
                .show_rows(ui, ui::CONTROL, self.sources.len(), |ui, rows| {
                    for i in rows {
                        let path = self.sources[i].display().to_string();
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .button("Remove")
                                    .on_hover_text(format!("Remove {path} from this archive"))
                                    .clicked()
                                {
                                    remove = Some(i);
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(Label::new(&path).truncate()).on_hover_text(&path);
                                });
                            });
                        });
                    }
                });
        });
        if clear {
            self.sources.clear();
        } else if let Some(index) = remove {
            self.sources.remove(index);
        }
        if clear || remove.is_some() || refresh {
            self.refresh(ui.ctx());
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        let old_paths = self.paths;
        ui::panel(ui, t, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(ui::small(t, "Format"));
                ui.selectable_value(&mut self.format, Format::Zip, "ZIP")
                    .on_hover_text("Broad compatibility, including Windows Explorer");
                ui.selectable_value(&mut self.format, Format::TarGz, "TAR.GZ")
                    .on_hover_text("Compress files together in one gzip stream");
                ui.separator();
                ui.label(ui::small(t, "Level"));
                ui.add(Slider::new(&mut self.level, 1..=9).integer())
                    .on_hover_text("1 is fastest; 9 favors smaller files");
                ui.label(ui::small(
                    t,
                    match self.level {
                        1..=3 => "Faster",
                        4..=6 => "Balanced",
                        _ => "Smaller",
                    },
                ));
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(ui::small(t, "Paths"));
                ui.selectable_value(&mut self.paths, Paths::Folders, "Keep folders");
                ui.selectable_value(&mut self.paths, Paths::Flat, "Files only");
                ui.label(ui::small(
                    t,
                    match self.paths {
                        Paths::Folders => "Preserve names, subfolders and empty folders.",
                        Paths::Flat => "Remove folder paths. Names must be unique.",
                    },
                ));
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(ui::small(t, "Save in"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Browse…").clicked() {
                        let dialog =
                            rfd::FileDialog::new().set_title("Save outside the selected folders");
                        let dialog = if let Some(folder) = &self.directory {
                            dialog.set_directory(folder)
                        } else {
                            dialog
                        };
                        if let Some(folder) = dialog.pick_folder() {
                            self.directory = Some(folder);
                            if self.plan.is_some() {
                                self.error = None;
                            }
                        }
                    }
                    let folder = self
                        .directory
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "Defaults to the first item's folder".into());
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(&folder).truncate()).on_hover_text(folder);
                    });
                });
            });
            ui.horizontal(|ui| {
                ui.label(ui::small(t, "Name"));
                let width = (ui.available_width() - 257.).max(128.);
                ui.add(
                    TextEdit::singleline(&mut self.name)
                        .desired_width(width)
                        .min_size(vec2(0., ui::CONTROL))
                        .margin(Margin::symmetric(10, 8))
                        .hint_text("Archive name")
                        .char_limit(255),
                );
                if !self
                    .name
                    .to_ascii_lowercase()
                    .ends_with(self.format.suffix())
                {
                    ui.label(self.format.suffix());
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(self.plan.is_some() && old_paths == self.paths, |ui| {
                        if ui::primary(ui, t, "Create archive")
                            .on_hover_text("Compress and verify  (Ctrl+Enter)")
                            .clicked()
                        {
                            self.create(ui.ctx());
                        }
                    });
                });
            });
            if let Err(e) = self.format.filename(&self.name) {
                ui.label(ui::small(t, e.to_string()).color(t.warning));
            } else {
                ui.label(ui::small(
                    t,
                    "Verified before saving. Existing files are never replaced.",
                ));
            }
        });
        if self.paths != old_paths {
            self.refresh(ui.ctx());
        }
    }

    fn compose(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        ScrollArea::vertical().id_salt("compose").show(ui, |ui| {
            ui::header(ui, "Create archive", |ui| {
                ui.add_enabled_ui(self.job.is_none(), |ui| {
                    if ui::primary(ui, t, "Add files")
                        .on_hover_text("Ctrl+O")
                        .clicked()
                    {
                        self.pick(ui.ctx(), false);
                    }
                    if ui
                        .button("Add folders")
                        .on_hover_text("Ctrl+Shift+O")
                        .clicked()
                    {
                        self.pick(ui.ctx(), true);
                    }
                });
            });
            ui.add_enabled_ui(self.job.is_none(), |ui| self.selection(ui));
            ui.add_enabled_ui(self.job.is_none(), |ui| self.settings(ui));
        });
    }

    fn preview(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        ui::header(ui, "Archive contents", |ui| {
            if ui.button("Back to create").clicked() {
                self.page = 0;
            }
        });
        let Some(plan) = &self.plan else {
            ui::empty(
                ui,
                t,
                "\u{e8a5}",
                "No preview yet",
                "Add files or folders on Create. If a scan was canceled or failed, adjust the selection and choose Refresh.",
            );
            return;
        };
        let count = format!(
            "{} files   ·   {} folders   ·   {}",
            plan.files,
            plan.entries.len() - plan.files,
            ui::bytes(plan.bytes)
        );
        let before = self.query.clone();
        let response = ui::filter_bar(
            ui,
            t,
            &mut self.query,
            "Filter archive paths  (Ctrl+F)",
            &count,
        );
        if self.focus_search {
            response.request_focus();
            self.focus_search = false;
        }
        if self.query != before {
            self.matches.clear();
            if !self.query.is_empty() {
                let mut filter = ui::TextFilter::new(&self.query);
                self.matches.extend(
                    plan.entries
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| filter.matches(&e.name))
                        .map(|(i, _)| i),
                );
            }
        }
        let total = if self.query.is_empty() {
            plan.entries.len()
        } else {
            self.matches.len()
        };
        ui.label(ui::small(
            t,
            format!(
                "{total} shown   ·   Hover for the source. Select a row to copy its archive path."
            ),
        ));
        ui::row(
            ui,
            t,
            &[
                ("Archive path", 0.64, Align::Min),
                ("Type", 0.14, Align::Min),
                ("Size", 0.22, Align::Max),
            ],
            true,
            false,
        );
        if total == 0 {
            ui.label("No matching paths. Clear the filter to see all entries.");
        }
        ScrollArea::vertical()
            .id_salt("entries")
            .show_rows(ui, ui::ROW, total, |ui, rows| {
                for i in rows {
                    let index = if self.query.is_empty() {
                        i
                    } else {
                        self.matches[i]
                    };
                    let entry = &plan.entries[index];
                    let (kind, size) = if entry.folder {
                        ("Folder", "—".into())
                    } else {
                        ("File", ui::bytes(entry.size))
                    };
                    let row = ui::row(
                        ui,
                        t,
                        &[
                            (&entry.name, 0.64, Align::Min),
                            (kind, 0.14, Align::Min),
                            (&size, 0.22, Align::Max),
                        ],
                        false,
                        false,
                    );
                    if row
                        .on_hover_text(format!("{}\n{}", entry.name, entry.source.display()))
                        .clicked()
                    {
                        ui.ctx().copy_text(entry.name.clone());
                        self.shell.notice("Archive path copied.");
                    }
                }
            });
    }

    fn guide(&self, ui: &mut Ui) {
        let t = self.shell.t;
        ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Archive guide");
            for (heading, text) in [
                ("Choose a format", "ZIP works with File Explorer. TAR.GZ compresses everything as one stream and can be useful for many similar files. A higher level trades time for size; media and existing archives may grow."),
                ("Know what goes in", "Keep folders starts each selected item at its own name. Files only removes all folders. Preview shows exact archive paths. Hidden files are included. Remove overlapping selections; rename duplicate names or keep folders. Links and junctions are rejected."),
                ("Keep the originals", "Save outside all selected folders. Sources are checked again, then every entry is read back and compared with its original data before publishing. Canceling discards the working file. No originals are deleted, and no existing destination is overwritten."),
                ("Local and unencrypted", "There are no uploads. Choose local, trusted files and destinations. Compression does not protect contents with a password. These archives store ordinary file data, not Windows permissions or alternate streams."),
            ] {
                ui::panel(ui, t, |ui| {
                    ui.label(ui::section(heading));
                    ui.add(Label::new(text).wrap());
                });
            }
            ui::panel(ui, t, |ui| {
                ui.label(ui::section("Keyboard"));
                for (key, action) in [
                    ("Ctrl+O", "Add files"), ("Ctrl+Shift+O", "Add folders"),
                    ("Ctrl+F", "Filter archive contents"), ("Ctrl+R", "Refresh selection"),
                    ("Ctrl+Enter", "Create on the Create page"), ("Esc", "Cancel the active task"),
                    ("Ctrl+B", "Toggle sidebar"),
                ] {
                    ui::property(ui, t, key, action);
                }
            });
        });
    }
}

impl eframe::App for Composer {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        if self.closing && self.job.is_none() {
            return;
        }
        self.shell.nav(
            ctx,
            &mut self.page,
            &[
                ("\u{e8b7}", "Create"),
                ("\u{e8a5}", "Contents"),
                ("\u{e897}", "Guide"),
            ],
            "Ctrl+O   Add files\nCtrl+F   Preview\nEsc   Cancel",
        );
        self.shortcuts(ctx);
        let dropped = ui::dropped(ctx);
        if !dropped.is_empty() {
            self.add(ctx, dropped);
        }
        let t = self.shell.t;
        ui::body(t).show(ctx, |ui| {
            self.status(ui);
            match self.page {
                0 => self.compose(ui),
                1 => self.preview(ui),
                _ => self.guide(ui),
            }
        });
        if self.job.is_none() && ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            Area::new("drop".into())
                .order(Order::Foreground)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui::card(t)
                        .stroke(Stroke::new(2_f32, t.accent))
                        .show(ui, |ui| {
                            ui.label(ui::section("Drop to add files and folders"));
                        });
                });
        }
        self.shell.finish(ctx);
    }
}

impl Drop for Composer {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel();
            let _ = job.handle.join();
        }
    }
}
