use crate::drives::{enumerate_fixed_drives, is_elevated};
use crate::model::{
    format_bytes, Category, CleanupAction, DriveInfo, FindingItem, ScanProgress, ScanReport,
};
use crate::runner::{
    execute_batch_script, execute_embedded_autocleaner, open_folder_in_explorer,
    open_in_explorer_select, ScriptRunOutcome, EMBEDDED_AUTOCLEANER_BAT,
};
use crate::scanner::scan_drive;
use crate::script_gen::{
    default_scripts_dir, export_markdown_report, generate_batch_script, parse_id_selection,
};
use crate::theme;
use chrono::Local;
use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke, Ui, Vec2,
};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CategoryFilter {
    All,
    Safe,
    Move,
    Review,
}

enum ModalState {
    None,
    AutoCleanPrompt {
        run_as_admin: bool,
    },
    RunPrompt {
        script_path: PathBuf,
        log_path: PathBuf,
        script_preview: String,
        approved_ids: String,
        delete_bytes: u64,
        move_bytes: u64,
        run_as_admin: bool,
    },
    RunningScript {
        script_path: PathBuf,
        log_path: PathBuf,
    },
    RunResult {
        script_path: PathBuf,
        log_path: PathBuf,
        outcome: ScriptRunOutcome,
    },
}

pub struct PruneApp {
    drives: Vec<DriveInfo>,
    selected_drive_idx: usize,
    is_admin: bool,

    // Scan state
    scanning: bool,
    scan_progress: Option<Arc<ScanProgress>>,
    scan_rx: Option<Receiver<ScanReport>>,
    report: Option<ScanReport>,

    // Filtering & selection UI state
    category_filter: CategoryFilter,
    search_query: String,
    id_range_input: String,
    show_top_folders: bool,
    move_dest_dir: String,
    status_banner: Option<(String, bool)>, // (message, is_error)

    // Phase 2 modal & runner
    modal: ModalState,
    run_rx: Option<Receiver<ScriptRunOutcome>>,
}

impl PruneApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply_modern_theme(&cc.egui_ctx);
        let drives = enumerate_fixed_drives();
        let default_move = suggest_move_destination(&drives, 0);

        Self {
            drives,
            selected_drive_idx: 0,
            is_admin: is_elevated(),
            scanning: false,
            scan_progress: None,
            scan_rx: None,
            report: None,
            category_filter: CategoryFilter::All,
            search_query: String::new(),
            id_range_input: String::new(),
            show_top_folders: false,
            move_dest_dir: default_move,
            status_banner: None,
            modal: ModalState::None,
            run_rx: None,
        }
    }

    fn refresh_drives(&mut self) {
        let prev_letter = self.drives.get(self.selected_drive_idx).map(|d| d.letter);
        self.drives = enumerate_fixed_drives();
        if let Some(ch) = prev_letter {
            if let Some(pos) = self.drives.iter().position(|d| d.letter == ch) {
                self.selected_drive_idx = pos;
            }
        }
        if self.selected_drive_idx >= self.drives.len() {
            self.selected_drive_idx = 0;
        }
        if self.move_dest_dir.is_empty() {
            self.move_dest_dir = suggest_move_destination(&self.drives, self.selected_drive_idx);
        }
    }

    fn start_scan(&mut self) {
        let Some(drive) = self.drives.get(self.selected_drive_idx).cloned() else {
            self.status_banner = Some(("No fixed drives detected.".to_string(), true));
            return;
        };

        self.move_dest_dir = suggest_move_destination(&self.drives, self.selected_drive_idx);
        let progress = ScanProgress::new();
        let (tx, rx) = mpsc::channel();
        let prog_clone = Arc::clone(&progress);

        std::thread::spawn(move || {
            let rep = scan_drive(drive, prog_clone);
            let _ = tx.send(rep);
        });

        self.scanning = true;
        self.scan_progress = Some(progress);
        self.scan_rx = Some(rx);
        self.report = None;
        self.status_banner = None;
        self.modal = ModalState::None;
    }

    fn poll_background_tasks(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.scan_rx {
            if let Ok(rep) = rx.try_recv() {
                self.scanning = false;
                self.scan_progress = None;
                self.scan_rx = None;
                if rep.cancelled {
                    self.status_banner = Some((
                        "Scan cancelled (partial results shown).".to_string(),
                        false,
                    ));
                } else {
                    self.status_banner = None;
                }
                self.report = Some(rep);
                self.refresh_drives();
            } else {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
        }

        if let Some(rx) = &self.run_rx {
            if let Ok(outcome) = rx.try_recv() {
                self.run_rx = None;
                if let ModalState::RunningScript {
                    script_path,
                    log_path,
                } = std::mem::replace(&mut self.modal, ModalState::None)
                {
                    self.modal = ModalState::RunResult {
                        script_path,
                        log_path,
                        outcome,
                    };
                }
                self.refresh_drives();
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }
    }

    fn apply_id_range(&mut self) {
        let Some(report) = &mut self.report else {
            return;
        };
        match parse_id_selection(&self.id_range_input, &report.items) {
            Ok(indices) => {
                for item in &mut report.items {
                    item.selected = false;
                }
                for idx in &indices {
                    if let Some(item) = report.items.get_mut(*idx) {
                        item.selected = true;
                    }
                }
                self.status_banner = Some((
                    format!("Approved {} item(s) from ID selection.", indices.len()),
                    false,
                ));
            }
            Err(err) => {
                self.status_banner = Some((err, true));
            }
        }
    }

    fn generate_script_and_prompt(&mut self) {
        let Some(report) = &self.report else {
            return;
        };

        let stamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let base_dir = default_scripts_dir();
        let script_path = base_dir.join(format!("cleanup_{}_{}.bat", report.drive.letter, stamp));
        let log_path = base_dir.join(format!("cleanup_{}_{}.log", report.drive.letter, stamp));

        let move_dest = if self.move_dest_dir.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(self.move_dest_dir.trim()))
        };

        match generate_batch_script(report, move_dest.as_deref(), &script_path, &log_path) {
            Ok(script_preview) => {
                let approved_ids: Vec<&str> = report
                    .items
                    .iter()
                    .filter(|i| i.selected)
                    .map(|i| i.id.as_str())
                    .collect();
                let run_as_admin = !self.is_admin && report.any_selected_requires_admin();

                self.status_banner = Some((
                    format!("Generated cleanup script: {}", script_path.display()),
                    false,
                ));
                self.modal = ModalState::RunPrompt {
                    script_path,
                    log_path,
                    script_preview,
                    approved_ids: approved_ids.join(", "),
                    delete_bytes: report.selected_delete_bytes(),
                    move_bytes: report.selected_move_bytes(),
                    run_as_admin: run_as_admin || self.is_admin,
                };
            }
            Err(err) => {
                self.status_banner = Some((err, true));
            }
        }
    }

    fn launch_script_execution(&mut self, script_path: PathBuf, log_path: PathBuf, run_as_admin: bool) {
        let (tx, rx) = mpsc::channel();
        let sp = script_path.clone();
        let lp = log_path.clone();
        let use_uac = run_as_admin && !self.is_admin;

        std::thread::spawn(move || {
            let res = execute_batch_script(&sp, &lp, use_uac);
            let _ = tx.send(res);
        });

        self.run_rx = Some(rx);
        self.modal = ModalState::RunningScript {
            script_path,
            log_path,
        };
    }

    fn launch_autoclean_execution(&mut self, run_as_admin: bool) {
        let stamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let base_dir = default_scripts_dir();
        let log_path = base_dir.join(format!("autoclean_{}.log", stamp));
        let script_label = PathBuf::from("Embedded AutoCleaner.bat");

        let (tx, rx) = mpsc::channel();
        let lp = log_path.clone();
        let use_uac = run_as_admin && !self.is_admin;

        std::thread::spawn(move || {
            let res = execute_embedded_autocleaner(&lp, use_uac);
            let _ = tx.send(res);
        });

        self.run_rx = Some(rx);
        self.modal = ModalState::RunningScript {
            script_path: script_label,
            log_path,
        };
    }

    fn export_report(&mut self) {
        let Some(report) = &self.report else {
            return;
        };
        let stamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let default_name = format!("storage_report_{}_{}.md", report.drive.letter, stamp);
        let picked = rfd::FileDialog::new()
            .set_directory(default_scripts_dir())
            .set_file_name(&default_name)
            .add_filter("Markdown Report", &["md"])
            .save_file();

        if let Some(path) = picked {
            match export_markdown_report(report, &path) {
                Ok(()) => {
                    self.status_banner =
                        Some((format!("Report saved to {}", path.display()), false));
                }
                Err(e) => {
                    self.status_banner = Some((e, true));
                }
            }
        }
    }
}

impl eframe::App for PruneApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background_tasks(ctx);

        // Top Header Panel
        egui::TopBottomPanel::top("header_panel")
            .frame(
                Frame::new()
                    .fill(theme::BG_SURFACE)
                    .inner_margin(Margin::symmetric(14, 8))
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                self.render_header(ui);
            });

        // Bottom Sticky Action Bar when report is loaded
        if !self.scanning && self.report.is_some() {
            egui::TopBottomPanel::bottom("footer_panel")
                .frame(
                    Frame::new()
                        .fill(theme::BG_SURFACE)
                        .inner_margin(Margin::symmetric(14, 8))
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE)),
                )
                .show(ctx, |ui| {
                    self.render_footer(ui);
                });
        }

        // Main Body
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(theme::BG_BASE)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                if let Some((msg, is_err)) = &self.status_banner.clone() {
                    render_status_banner(ui, msg, *is_err, || {
                        self.status_banner = None;
                    });
                    ui.add_space(10.0);
                }

                if self.scanning {
                    self.render_scanning_state(ui);
                } else if self.report.is_some() {
                    self.render_report_workspace(ui);
                } else {
                    self.render_welcome_screen(ui);
                }
            });

        // Modals (Phase 2 prompt, running indicator, log viewer)
        self.render_modals(ctx);
    }
}

impl PruneApp {
    fn render_header(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("PRUNE")
                    .size(19.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            let (badge_txt, badge_fg, badge_bg) = if self.is_admin {
                ("Administrator", theme::SAFE_GREEN, theme::SAFE_GREEN_BG)
            } else {
                ("Standard User", theme::TEXT_SECONDARY, theme::BG_ELEVATED)
            };
            pill_badge(ui, badge_txt, badge_fg, badge_bg);

            ui.separator();

            if self.scanning {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Cancel Scan").color(Color32::WHITE).strong(),
                        )
                        .fill(theme::DANGER_RED)
                        .min_size(Vec2::new(118.0, 30.0)),
                    )
                    .clicked()
                {
                    if let Some(p) = &self.scan_progress {
                        p.cancel_requested.store(true, Ordering::Relaxed);
                    }
                }
            } else {
                let scan_label = if self.report.is_some() {
                    "Re-scan Drive"
                } else {
                    "Analyze Drive"
                };
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(scan_label).color(Color32::WHITE).strong(),
                        )
                        .fill(theme::ACCENT_PRIMARY)
                        .min_size(Vec2::new(124.0, 30.0)),
                    )
                    .clicked()
                {
                    self.start_scan();
                }

                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("AutoClean (.bat)")
                                .color(theme::ACCENT_PRIMARY_DARK)
                                .strong(),
                        )
                        .fill(theme::ACCENT_SOFT)
                        .stroke(Stroke::new(1.0_f32, theme::ACCENT_PRIMARY))
                        .min_size(Vec2::new(130.0, 30.0)),
                    )
                    .on_hover_text("Quick-clean Windows caches & temp files only (prompts Yes/No)")
                    .clicked()
                {
                    self.modal = ModalState::AutoCleanPrompt {
                        run_as_admin: true,
                    };
                }

                if ui
                    .add(egui::Button::new("Refresh Drives").min_size(Vec2::new(105.0, 30.0)))
                    .clicked()
                {
                    self.refresh_drives();
                }
            }
        });

        if self.report.is_none() && !self.scanning {
            ui.label(
                RichText::new(
                    "Phase 1: Read-only storage analysis  ->  Phase 2: Approved .bat cleanup & log",
                )
                .size(11.5)
                .color(theme::TEXT_SECONDARY),
            );
        }

        ui.add_space(4.0);

        // Drive Selector Buttons
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Target Drive:")
                    .size(12.5)
                    .color(theme::TEXT_SECONDARY),
            );
            for idx in 0..self.drives.len() {
                let d = &self.drives[idx];
                let selected = idx == self.selected_drive_idx;
                let fill = if selected {
                    theme::ACCENT_SOFT
                } else {
                    theme::BG_BASE
                };
                let stroke = if selected {
                    Stroke::new(1.5_f32, theme::ACCENT_PRIMARY)
                } else {
                    Stroke::new(1.0_f32, theme::BORDER_SUBTLE)
                };
                let label = format!(
                    "{}  |  {} free / {}",
                    d.display_name(),
                    format_bytes(d.free_bytes),
                    format_bytes(d.total_bytes)
                );
                let btn = egui::Button::new(
                    RichText::new(label)
                        .size(12.5)
                        .strong()
                        .color(if selected {
                            theme::ACCENT_PRIMARY_DARK
                        } else {
                            theme::TEXT_PRIMARY
                        }),
                )
                .fill(fill)
                .stroke(stroke);

                let resp = ui.add_enabled(!self.scanning, btn);
                if resp.clicked() {
                    self.selected_drive_idx = idx;
                    self.move_dest_dir = suggest_move_destination(&self.drives, idx);
                }
            }
        });
    }

    fn render_welcome_screen(&mut self, ui: &mut Ui) {
        ui.add_space(16.0);
        if let Some(drive) = self.drives.get(self.selected_drive_idx).cloned() {
            card_frame(ui, |ui| {
                ui.label(
                    RichText::new(format!("Ready to Analyze {}", drive.display_name()))
                        .size(17.0)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "File System: {}   |   Used: {}   |   Free: {}   |   Total: {}",
                        drive.file_system,
                        format_bytes(drive.used_bytes),
                        format_bytes(drive.free_bytes),
                        format_bytes(drive.total_bytes)
                    ))
                    .size(13.0)
                    .color(theme::TEXT_SECONDARY),
                );
                ui.add_space(10.0);
                render_capacity_bar(ui, drive.used_bytes, 0, 0, drive.total_bytes);
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Start Phase 1 Analysis")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(theme::ACCENT_PRIMARY)
                            .min_size(Vec2::new(180.0, 34.0)),
                        )
                        .clicked()
                    {
                        self.start_scan();
                    }
                });
            });
        }

        ui.add_space(14.0);
        ui.columns(3, |cols| {
            info_step_card(
                &mut cols[0],
                "1. Non-Destructive Scan",
                theme::SAFE_GREEN,
                "Walks the drive without modifying or deleting anything. Skips Windows directory junctions safely to avoid double counting.",
            );
            info_step_card(
                &mut cols[1],
                "2. Expert Categorization",
                theme::MOVE_CYAN,
                "Groups findings into Safe to Remove (A), Move to Another Drive (M), and Review Carefully (R) with clear reasons.",
            );
            info_step_card(
                &mut cols[2],
                "3. Approved .bat & Prompt",
                theme::REVIEW_AMBER,
                "Select items via option buttons or ID ranges (e.g. A1-A12). Generates a logged .bat script and asks before running.",
            );
        });
    }

    fn render_scanning_state(&mut self, ui: &mut Ui) {
        let Some(prog) = &self.scan_progress else {
            return;
        };
        let files = prog.files_scanned.load(Ordering::Relaxed);
        let dirs = prog.dirs_scanned.load(Ordering::Relaxed);
        let bytes = prog.bytes_scanned.load(Ordering::Relaxed);
        let denied = prog.access_denied.load(Ordering::Relaxed);
        let current = prog
            .current_path
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        ui.add_space(24.0);
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Phase 1: Scanning Drive Storage...")
                        .size(16.0)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
            });
            ui.add_space(10.0);
            ui.add(
                egui::ProgressBar::new(0.55)
                    .animate(true)
                    .desired_height(8.0)
                    .fill(theme::ACCENT_PRIMARY),
            );
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                stat_chip(ui, "Files Scanned", &files.to_string(), theme::TEXT_PRIMARY);
                stat_chip(ui, "Folders Scanned", &dirs.to_string(), theme::TEXT_PRIMARY);
                stat_chip(ui, "Data Indexed", &format_bytes(bytes), theme::ACCENT_PRIMARY_DARK);
                stat_chip(ui, "Protected / Skipped", &denied.to_string(), theme::TEXT_SECONDARY);
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new(format!("Current: {}", current))
                    .monospace()
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
            );
        });
    }

    fn render_report_workspace(&mut self, ui: &mut Ui) {
        // Clone lightweight summary info so we can mutate self.report cleanly below
        let Some(report_ref) = &self.report else {
            return;
        };

        let drive = report_ref.drive.clone();
        let total_safe = report_ref.total_reclaimable_safe();
        let total_move = report_ref.total_movable();
        let safe_count = report_ref
            .items
            .iter()
            .filter(|i| i.category == Category::SafeToRemove)
            .count();
        let move_count = report_ref
            .items
            .iter()
            .filter(|i| i.category == Category::MoveToDrive)
            .count();
        let review_count = report_ref
            .items
            .iter()
            .filter(|i| i.category == Category::ReviewCarefully)
            .count();
        let total_count = report_ref.items.len();
        let top_folders = report_ref.top_level_folders.clone();
        let scan_meta = format!(
            "Scanned {} files ({}) across {} folders in {:.2}s ({} protected, {} junctions skipped)",
            report_ref.total_files_scanned,
            format_bytes(report_ref.total_bytes_scanned),
            report_ref.total_dirs_scanned,
            report_ref.duration_secs,
            report_ref.skipped_access_denied,
            report_ref.skipped_reparse_points
        );

        // Option Selecting Buttons & Filters Toolbar (pinned compactly above scroll area)
        compact_card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                // Category filter tabs
                filter_pill(
                    ui,
                    &format!("All ({})", total_count),
                    self.category_filter == CategoryFilter::All,
                    theme::ACCENT_PRIMARY,
                    || self.category_filter = CategoryFilter::All,
                );
                filter_pill(
                    ui,
                    &format!("Safe to Remove ({})", safe_count),
                    self.category_filter == CategoryFilter::Safe,
                    theme::SAFE_GREEN,
                    || self.category_filter = CategoryFilter::Safe,
                );
                filter_pill(
                    ui,
                    &format!("Move to Drive ({})", move_count),
                    self.category_filter == CategoryFilter::Move,
                    theme::MOVE_CYAN,
                    || self.category_filter = CategoryFilter::Move,
                );
                filter_pill(
                    ui,
                    &format!("Review Carefully ({})", review_count),
                    self.category_filter == CategoryFilter::Review,
                    theme::REVIEW_AMBER,
                    || self.category_filter = CategoryFilter::Review,
                );

                ui.separator();

                // Quick option selecting buttons
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Select All Safe (A)")
                                .size(12.0)
                                .color(theme::ACCENT_PRIMARY_DARK)
                                .strong(),
                        )
                        .fill(theme::ACCENT_SOFT)
                        .stroke(Stroke::new(1.0_f32, theme::ACCENT_PRIMARY)),
                    )
                    .clicked()
                {
                    if let Some(rep) = &mut self.report {
                        for item in &mut rep.items {
                            if item.selectable && item.category == Category::SafeToRemove {
                                item.selected = true;
                            }
                        }
                    }
                }

                if ui.button("Select Recommended").clicked() {
                    if let Some(rep) = &mut self.report {
                        for item in &mut rep.items {
                            item.selected = item.selectable && item.recommended;
                        }
                    }
                }

                if ui.button("Clear All").clicked() {
                    if let Some(rep) = &mut self.report {
                        for item in &mut rep.items {
                            item.selected = false;
                        }
                    }
                }
            });

            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Approve by IDs:")
                        .size(12.0)
                        .color(theme::TEXT_SECONDARY),
                );
                let id_edit = egui::TextEdit::singleline(&mut self.id_range_input)
                    .hint_text("e.g. A1-A12, M1")
                    .desired_width(135.0);
                let resp = ui.add(id_edit);
                if (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || ui.button("Apply IDs").clicked()
                {
                    self.apply_id_range();
                }

                ui.separator();

                ui.label(
                    RichText::new("Filter:")
                        .size(12.0)
                        .color(theme::TEXT_SECONDARY),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.search_query)
                        .hint_text("Search path or title...")
                        .desired_width(185.0),
                );
                if !self.search_query.is_empty() && ui.small_button("x").clicked() {
                    self.search_query.clear();
                }

                if move_count > 0 {
                    ui.separator();
                    ui.label(
                        RichText::new("Move Dest:")
                            .size(12.0)
                            .color(theme::MOVE_CYAN),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.move_dest_dir)
                            .hint_text("D:\\PRUNE_Moved")
                            .desired_width(185.0),
                    );
                    if ui.button("Browse...").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            self.move_dest_dir = folder.to_string_lossy().into_owned();
                        }
                    }
                }
            });
        });

        ui.add_space(6.0);

        // Scrollable Workspace: Overview Card + Numbered Findings List
        let filter = self.category_filter;
        let query = self.search_query.trim().to_ascii_lowercase();

        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Storage Overview Card (scrolls cleanly out of the way as user browses items)
                compact_card_frame(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("{} Storage Analysis", drive.display_name()))
                                .size(14.5)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.label(RichText::new(scan_meta).size(11.5).color(theme::TEXT_MUTED));
                    });
                    ui.add_space(4.0);

                    ui.horizontal_wrapped(|ui| {
                        stat_chip(
                            ui,
                            "Used / Total",
                            &format!(
                                "{} / {}",
                                format_bytes(drive.used_bytes),
                                format_bytes(drive.total_bytes)
                            ),
                            theme::TEXT_SECONDARY,
                        );
                        stat_chip(
                            ui,
                            "Free Space",
                            &format_bytes(drive.free_bytes),
                            theme::TEXT_PRIMARY,
                        );
                        stat_chip(
                            ui,
                            "Safe Reclaimable (A)",
                            &format!("{} ({})", format_bytes(total_safe), safe_count),
                            theme::SAFE_GREEN,
                        );
                        stat_chip(
                            ui,
                            "Movable (M)",
                            &format!("{} ({})", format_bytes(total_move), move_count),
                            theme::MOVE_CYAN,
                        );
                    });

                    ui.add_space(6.0);
                    render_capacity_bar(
                        ui,
                        drive.used_bytes,
                        total_safe,
                        total_move,
                        drive.total_bytes,
                    );

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let toggle_lbl = if self.show_top_folders {
                            "Hide Top Folders"
                        } else {
                            "Show Top Folders"
                        };
                        if ui.small_button(toggle_lbl).clicked() {
                            self.show_top_folders = !self.show_top_folders;
                        }
                        ui.label(
                            RichText::new(
                                "Sage = Used  |  Green = Safe to Clean  |  Blue = Move to Other Drive",
                            )
                            .size(11.0)
                            .color(theme::TEXT_MUTED),
                        );
                    });

                    if self.show_top_folders && !top_folders.is_empty() {
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(4.0);
                        let max_folder = top_folders.first().map(|f| f.size_bytes).unwrap_or(1).max(1);
                        ui.columns(2, |cols| {
                            for (idx, f) in top_folders.iter().take(8).enumerate() {
                                let col = &mut cols[idx % 2];
                                col.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}  —  {}",
                                            f.name,
                                            format_bytes(f.size_bytes)
                                        ))
                                        .size(12.0)
                                        .color(theme::TEXT_PRIMARY),
                                    );
                                });
                                let frac = (f.size_bytes as f32 / max_folder as f32).clamp(0.02, 1.0);
                                let (rect, _) = col.allocate_exact_size(
                                    Vec2::new(col.available_width(), 5.0),
                                    egui::Sense::hover(),
                                );
                                col.painter().rect_filled(
                                    rect,
                                    CornerRadius::same(2),
                                    theme::BG_TRACK,
                                );
                                let mut fill_rect = rect;
                                fill_rect.set_width(rect.width() * frac);
                                col.painter().rect_filled(
                                    fill_rect,
                                    CornerRadius::same(2),
                                    theme::ACCENT_PRIMARY,
                                );
                                col.add_space(3.0);
                            }
                        });
                    }
                });

                ui.add_space(6.0);

                let Some(report_mut) = &mut self.report else {
                    return;
                };

                let mut shown = 0usize;
                for item in &mut report_mut.items {
                    let cat_ok = match filter {
                        CategoryFilter::All => true,
                        CategoryFilter::Safe => item.category == Category::SafeToRemove,
                        CategoryFilter::Move => item.category == Category::MoveToDrive,
                        CategoryFilter::Review => item.category == Category::ReviewCarefully,
                    };
                    if !cat_ok {
                        continue;
                    }
                    if !query.is_empty() {
                        let hay_title = item.title.to_ascii_lowercase();
                        let hay_path = item.path.to_string_lossy().to_ascii_lowercase();
                        let hay_id = item.id.to_ascii_lowercase();
                        if !hay_title.contains(&query)
                            && !hay_path.contains(&query)
                            && !hay_id.contains(&query)
                        {
                            continue;
                        }
                    }

                    shown += 1;
                    render_finding_row(ui, item);
                    ui.add_space(4.0);
                }

                if shown == 0 {
                    compact_card_frame(ui, |ui| {
                        ui.label(
                            RichText::new("No items match the current category or search filter.")
                                .color(theme::TEXT_SECONDARY),
                        );
                    });
                }
            });
    }

    fn render_footer(&mut self, ui: &mut Ui) {
        let Some(rep) = &self.report else {
            return;
        };
        let sel_count = rep.selected_count();
        let del_bytes = rep.selected_delete_bytes();
        let move_bytes = rep.selected_move_bytes();

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Selected: {} item(s)  |  Clean: {}  |  Move: {}",
                    sel_count,
                    format_bytes(del_bytes),
                    format_bytes(move_bytes)
                ))
                .size(13.5)
                .strong()
                .color(if sel_count > 0 {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                }),
            );

            ui.separator();

            let gen_btn = egui::Button::new(
                RichText::new("Generate & Run .bat Script")
                    .color(if sel_count > 0 {
                        Color32::WHITE
                    } else {
                        theme::TEXT_SECONDARY
                    })
                    .strong(),
            )
            .fill(if sel_count > 0 {
                theme::ACCENT_PRIMARY
            } else {
                theme::BG_TRACK
            })
            .min_size(Vec2::new(210.0, 34.0));

            if ui.add(gen_btn).clicked() {
                if sel_count > 0 {
                    self.generate_script_and_prompt();
                } else {
                    self.status_banner = Some((
                        "Select at least one item above (or click 'Select All Safe (A)') before generating the .bat script."
                            .to_string(),
                        true,
                    ));
                }
            }

            if ui
                .add(egui::Button::new("Export Report (.md)").min_size(Vec2::new(140.0, 34.0)))
                .clicked()
            {
                self.export_report();
            }
        });
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        let mut next_action: Option<ModalAction> = None;

        let screen = ctx.screen_rect().size();
        let modal_w = (screen.x - 36.0).min(700.0).max(320.0);
        let modal_h = (screen.y - 36.0).min(680.0).max(280.0);

        match &mut self.modal {
            ModalState::None => {}
            ModalState::AutoCleanPrompt { run_as_admin } => {
                let preview_h = (modal_h - 320.0).clamp(90.0, 200.0);
                egui::Window::new("AutoClean Confirmation (Yes / No)")
                    .collapsible(false)
                    .resizable(false)
                    .fixed_size(Vec2::new(modal_w, modal_h.min(540.0)))
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_max_width(modal_w - 16.0);
                        ui.label(
                            RichText::new("Do you want to run AutoClean now?")
                                .size(15.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Runs embedded AutoCleaner.bat internally to clean ONLY safe caches and temporary files:",
                            )
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(6.0);
                        Frame::new()
                            .fill(theme::BG_ELEVATED)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                for line in [
                                    "1. %SystemRoot%\\Temp & %TEMP%  (Windows & user temp files)",
                                    "2. %SystemRoot%\\Prefetch  (Windows launch trace cache)",
                                    "3. %SystemRoot%\\SoftwareDistribution\\Download  (Update cache)",
                                    "4. INetCache, DirectX/NVIDIA/AMD Shader Caches, thumbcache_*.db",
                                    "5. CrashDumps & Windows Error Reporting (WER) temp files",
                                ] {
                                    ui.label(
                                        RichText::new(line)
                                            .monospace()
                                            .size(11.0)
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                }
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(
                                        "Never touches: personal files, Recent/Quick Access history, Recycle Bin, browser profiles/passwords, or dev environments.",
                                    )
                                    .size(11.0)
                                    .color(theme::SAFE_GREEN),
                                );
                            });

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Embedded AutoCleaner.bat:")
                                .size(11.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                        Frame::new()
                            .fill(theme::BG_CODE)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ScrollArea::both()
                                    .max_width(modal_w - 40.0)
                                    .max_height(preview_h)
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(EMBEDDED_AUTOCLEANER_BAT)
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(theme::TEXT_PRIMARY),
                                            )
                                            .wrap_mode(egui::TextWrapMode::Extend),
                                        );
                                    });
                            });

                        ui.add_space(6.0);
                        ui.checkbox(
                            run_as_admin,
                            "Run as Administrator (recommended for %SystemRoot%\\Temp and Prefetch)",
                        );

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Yes — Run AutoClean")
                                            .color(Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(theme::SAFE_GREEN)
                                    .min_size(Vec2::new(160.0, 32.0)),
                                )
                                .clicked()
                            {
                                next_action = Some(ModalAction::ExecuteAutoClean {
                                    admin: *run_as_admin,
                                });
                            }

                            if ui
                                .add(
                                    egui::Button::new("No — Cancel")
                                        .min_size(Vec2::new(120.0, 32.0)),
                                )
                                .clicked()
                            {
                                next_action = Some(ModalAction::Close);
                            }
                        });
                    });
            }
            ModalState::RunPrompt {
                script_path,
                log_path,
                script_preview,
                approved_ids,
                delete_bytes,
                move_bytes,
                run_as_admin,
            } => {
                let preview_h = (modal_h - 255.0).clamp(110.0, 300.0);
                egui::Window::new("Phase 2: Cleanup Script Ready — Run Now?")
                    .collapsible(false)
                    .resizable(false)
                    .fixed_size(Vec2::new(modal_w, modal_h.min(560.0)))
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_max_width(modal_w - 16.0);
                        ui.label(
                            RichText::new("Your approved cleanup batch (.bat) script has been generated.")
                                .size(14.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Script: {}", script_path.display()))
                                .monospace()
                                .size(11.5)
                                .color(theme::MOVE_CYAN),
                        );
                        ui.label(
                            RichText::new(format!("Log:    {}", log_path.display()))
                                .monospace()
                                .size(11.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Approved IDs: {}  |  Clean: {}  |  Move: {}",
                                approved_ids,
                                format_bytes(*delete_bytes),
                                format_bytes(*move_bytes)
                            ))
                            .size(12.0)
                            .color(theme::SAFE_GREEN),
                        );

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Batch Script Preview:")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        Frame::new()
                            .fill(theme::BG_CODE)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ScrollArea::both()
                                    .max_width(modal_w - 40.0)
                                    .max_height(preview_h)
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(script_preview.as_str())
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(theme::TEXT_PRIMARY),
                                            )
                                            .wrap_mode(egui::TextWrapMode::Extend),
                                        );
                                    });
                            });

                        ui.add_space(6.0);
                        ui.checkbox(
                            run_as_admin,
                            "Run as Administrator (recommended for Windows Temp/Prefetch/Update cache)",
                        );

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Run Cleanup Script Now")
                                            .color(Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(theme::SAFE_GREEN)
                                    .min_size(Vec2::new(175.0, 32.0)),
                                )
                                .clicked()
                            {
                                next_action = Some(ModalAction::Execute {
                                    script: script_path.clone(),
                                    log: log_path.clone(),
                                    admin: *run_as_admin,
                                });
                            }

                            if ui
                                .add(
                                    egui::Button::new("Do Not Run (Save .bat Only)")
                                        .min_size(Vec2::new(175.0, 32.0)),
                                )
                                .clicked()
                            {
                                next_action = Some(ModalAction::Close);
                            }

                            if ui
                                .add(egui::Button::new("Open Script Folder").min_size(Vec2::new(135.0, 32.0)))
                                .clicked()
                            {
                                if let Some(parent) = script_path.parent() {
                                    open_folder_in_explorer(parent);
                                }
                            }
                        });
                    });
            }
            ModalState::RunningScript {
                script_path,
                log_path,
            } => {
                let run_w = modal_w.min(460.0);
                egui::Window::new("Executing Cleanup Script...")
                    .collapsible(false)
                    .resizable(false)
                    .fixed_size(Vec2::new(run_w, 170.0))
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_max_width(run_w - 16.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Running approved cleanup tasks...")
                                    .size(14.5)
                                    .strong(),
                            );
                        });
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("Script: {}", script_path.display()))
                                .monospace()
                                .size(11.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.label(
                            RichText::new(format!("Log: {}", log_path.display()))
                                .monospace()
                                .size(11.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("If Windows displays a UAC elevation prompt, approve it to continue.")
                                .size(12.0)
                                .color(theme::REVIEW_AMBER),
                        );
                    });
            }
            ModalState::RunResult {
                script_path,
                log_path,
                outcome,
            } => {
                let log_h = (modal_h - 190.0).clamp(130.0, 320.0);
                egui::Window::new("Cleanup Execution Log")
                    .collapsible(false)
                    .resizable(false)
                    .fixed_size(Vec2::new(modal_w, modal_h.min(540.0)))
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.set_max_width(modal_w - 16.0);
                        if let Some(err) = &outcome.error_message {
                            ui.label(
                                RichText::new(err)
                                    .size(13.0)
                                    .strong()
                                    .color(theme::DANGER_RED),
                            );
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "Cleanup script finished (exit code: {}).",
                                    outcome
                                        .exit_code
                                        .map(|c| c.to_string())
                                        .unwrap_or_else(|| "0".to_string())
                                ))
                                .size(14.0)
                                .strong()
                                .color(theme::SAFE_GREEN),
                            );
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Script:   {}", script_path.display()))
                                .monospace()
                                .size(11.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.label(
                            RichText::new(format!("Log file: {}", log_path.display()))
                                .monospace()
                                .size(11.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(6.0);
                        Frame::new()
                            .fill(theme::BG_CODE)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ScrollArea::both()
                                    .max_width(modal_w - 40.0)
                                    .max_height(log_h)
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(outcome.log_contents.as_str())
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(theme::TEXT_PRIMARY),
                                            )
                                            .wrap_mode(egui::TextWrapMode::Extend),
                                        );
                                    });
                            });
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Re-scan Drive")
                                            .color(Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(theme::ACCENT_PRIMARY)
                                    .min_size(Vec2::new(135.0, 32.0)),
                                )
                                .clicked()
                            {
                                next_action = Some(ModalAction::Rescan);
                            }
                            if ui
                                .add(egui::Button::new("Open Log Folder").min_size(Vec2::new(130.0, 32.0)))
                                .clicked()
                            {
                                if let Some(parent) = log_path.parent() {
                                    open_folder_in_explorer(parent);
                                }
                            }
                            if ui
                                .add(egui::Button::new("Close").min_size(Vec2::new(90.0, 32.0)))
                                .clicked()
                            {
                                next_action = Some(ModalAction::Close);
                            }
                        });
                    });
            }
        }

        if let Some(act) = next_action {
            match act {
                ModalAction::Close => self.modal = ModalState::None,
                ModalAction::ExecuteAutoClean { admin } => {
                    self.launch_autoclean_execution(admin);
                }
                ModalAction::Execute { script, log, admin } => {
                    self.launch_script_execution(script, log, admin);
                }
                ModalAction::Rescan => {
                    self.modal = ModalState::None;
                    self.start_scan();
                }
            }
        }
    }
}

enum ModalAction {
    Close,
    ExecuteAutoClean {
        admin: bool,
    },
    Execute {
        script: PathBuf,
        log: PathBuf,
        admin: bool,
    },
    Rescan,
}

fn suggest_move_destination(drives: &[DriveInfo], selected_idx: usize) -> String {
    let selected_letter = drives.get(selected_idx).map(|d| d.letter);
    let best_other = drives
        .iter()
        .filter(|d| Some(d.letter) != selected_letter)
        .max_by_key(|d| d.free_bytes);

    match best_other {
        Some(d) => format!("{}:\\PRUNE_Moved", d.letter),
        None => String::new(),
    }
}

fn render_finding_row(ui: &mut Ui, item: &mut FindingItem) {
    let (cat_text, cat_fg, cat_bg) = match item.category {
        Category::SafeToRemove => ("SAFE", theme::SAFE_GREEN, theme::SAFE_GREEN_BG),
        Category::MoveToDrive => ("MOVE", theme::MOVE_CYAN, theme::MOVE_CYAN_BG),
        Category::ReviewCarefully => ("REVIEW", theme::REVIEW_AMBER, theme::REVIEW_AMBER_BG),
    };

    let border_color = if item.selected {
        cat_fg
    } else {
        theme::BORDER_SUBTLE
    };
    let bg_color = if item.selected {
        theme::BG_ELEVATED
    } else {
        theme::BG_SURFACE
    };

    Frame::new()
        .fill(bg_color)
        .stroke(Stroke::new(if item.selected { 1.4_f32 } else { 1.0_f32 }, border_color))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            // Top row: selection button, badges, title, size, locate button (all wrap cleanly, zero squishing)
            ui.horizontal_wrapped(|ui| {
                if item.selectable {
                    let btn_txt = if item.selected {
                        format!("[x] {}", item.id)
                    } else {
                        format!("[ ] {}", item.id)
                    };
                    let btn = egui::Button::new(
                        RichText::new(btn_txt)
                            .monospace()
                            .size(12.5)
                            .strong()
                            .color(if item.selected { Color32::WHITE } else { cat_fg }),
                    )
                    .fill(if item.selected { cat_fg } else { cat_bg })
                    .stroke(Stroke::new(1.0_f32, cat_fg))
                    .min_size(Vec2::new(76.0, 26.0));

                    if ui.add(btn).clicked() {
                        item.selected = !item.selected;
                    }
                } else {
                    pill_badge(
                        ui,
                        &format!("SYS {}", item.id),
                        theme::TEXT_MUTED,
                        theme::BG_ELEVATED,
                    );
                }

                pill_badge(ui, cat_text, cat_fg, cat_bg);
                if item.requires_admin {
                    pill_badge(
                        ui,
                        "ADMIN",
                        theme::REVIEW_AMBER,
                        theme::REVIEW_AMBER_BG,
                    );
                }
                if item.recommended {
                    pill_badge(
                        ui,
                        "RECOMMENDED",
                        theme::SAFE_GREEN,
                        theme::SAFE_GREEN_BG,
                    );
                }

                ui.label(
                    RichText::new(&item.title)
                        .size(13.5)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );

                ui.label(
                    RichText::new(format!(
                        "—  {} ({} files)",
                        format_bytes(item.size_bytes),
                        item.file_count
                    ))
                    .monospace()
                    .size(13.0)
                    .strong()
                    .color(cat_fg),
                );

                if ui
                    .small_button("Locate")
                    .on_hover_text("Open in File Explorer")
                    .clicked()
                {
                    open_in_explorer_select(&item.path);
                }
            });

            ui.add_space(4.0);
            ui.label(
                RichText::new(item.path.to_string_lossy().as_ref())
                    .monospace()
                    .size(11.5)
                    .color(theme::TEXT_SECONDARY),
            );
            ui.label(
                RichText::new(&item.reason)
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
            );
            if let CleanupAction::ProtectedSystemNote { guidance } = &item.action {
                ui.label(
                    RichText::new(format!("Guidance: {}", guidance))
                        .size(11.5)
                        .color(theme::REVIEW_AMBER),
                );
            }
        });
}

fn card_frame(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, add_contents);
}

fn compact_card_frame(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, add_contents);
}

fn info_step_card(ui: &mut Ui, title: &str, accent: Color32, body: &str) {
    card_frame(ui, |ui| {
        ui.label(RichText::new(title).size(14.0).strong().color(accent));
        ui.add_space(6.0);
        ui.label(
            RichText::new(body)
                .size(12.5)
                .color(theme::TEXT_SECONDARY),
        );
    });
}

fn pill_badge(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg.linear_multiply(0.6)))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).size(11.0).strong().color(fg))
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        });
}

fn filter_pill(
    ui: &mut Ui,
    label: &str,
    active: bool,
    accent: Color32,
    on_click: impl FnOnce(),
) {
    let btn = egui::Button::new(
        RichText::new(label)
            .size(12.5)
            .strong()
            .color(if active { Color32::WHITE } else { theme::TEXT_PRIMARY }),
    )
    .fill(if active {
        accent
    } else {
        theme::BG_BASE
    })
    .stroke(Stroke::new(
        1.0_f32,
        if active { accent } else { theme::BORDER_SUBTLE },
    ));

    if ui.add(btn).clicked() {
        on_click();
    }
}

fn stat_chip(ui: &mut Ui, label: &str, value: &str, val_color: Color32) {
    Frame::new()
        .fill(theme::BG_ELEVATED)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_min_width(120.0);
            ui.add(
                egui::Label::new(RichText::new(label).size(10.5).color(theme::TEXT_MUTED))
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
            ui.add(
                egui::Label::new(
                    RichText::new(value)
                        .monospace()
                        .size(12.5)
                        .strong()
                        .color(val_color),
                )
                .wrap_mode(egui::TextWrapMode::Extend),
            );
        });
}

fn render_status_banner(
    ui: &mut Ui,
    msg: &str,
    is_err: bool,
    on_dismiss: impl FnOnce(),
) {
    let (fg, bg) = if is_err {
        (theme::DANGER_RED, theme::DANGER_RED_BG)
    } else {
        (theme::ACCENT_PRIMARY, theme::ACCENT_SOFT)
    };
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(msg).size(12.5).color(theme::TEXT_PRIMARY));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Dismiss").clicked() {
                        on_dismiss();
                    }
                });
            });
        });
}

fn render_capacity_bar(
    ui: &mut Ui,
    used_bytes: u64,
    safe_bytes: u64,
    move_bytes: u64,
    total_bytes: u64,
) {
    let total = total_bytes.max(1) as f32;
    let used_core = used_bytes
        .saturating_sub(safe_bytes)
        .saturating_sub(move_bytes) as f32
        / total;
    let safe_frac = (safe_bytes as f32 / total).min(1.0 - used_core);
    let move_frac = (move_bytes as f32 / total).min(1.0 - used_core - safe_frac);

    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 12.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), theme::BG_TRACK);

    let mut x = rect.min.x;
    let w = rect.width();

    let draw_seg = |start_x: &mut f32, frac: f32, color: Color32| {
        if frac <= 0.001 {
            return;
        }
        let seg_w = (w * frac).max(3.0).min(rect.max.x - *start_x);
        let r = egui::Rect::from_min_max(
            egui::pos2(*start_x, rect.min.y),
            egui::pos2(*start_x + seg_w, rect.max.y),
        );
        painter.rect_filled(r, CornerRadius::same(3), color);
        *start_x += seg_w;
    };

    draw_seg(&mut x, used_core, theme::ACCENT_PRIMARY);
    draw_seg(&mut x, safe_frac, theme::SAFE_GREEN);
    draw_seg(&mut x, move_frac, theme::MOVE_CYAN);
}
