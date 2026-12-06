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
    Align, Color32, ColorImage, CornerRadius, FontId, Frame, Layout, Margin, Pos2, RichText,
    ScrollArea, Sense, Stroke, TextureHandle, TextureOptions, Ui, Vec2,
};
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Duration;

const ICON_64_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavPage {
    Scanner,
    Results,
    AutoClean,
    Logs,
}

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

#[derive(Clone)]
struct LogFileEntry {
    name: String,
    path: PathBuf,
    size_bytes: u64,
    is_bat: bool,
}

pub struct PruneApp {
    logo_tex: Option<TextureHandle>,
    active_page: NavPage,
    drives: Vec<DriveInfo>,
    selected_drive_idx: usize,
    is_admin: bool,

    // Scan state (cached per drive letter so clicking C/D/E switches view immediately)
    scanning: bool,
    scanning_drive_letter: Option<char>,
    scan_progress: Option<Arc<ScanProgress>>,
    scan_rx: Option<Receiver<ScanReport>>,
    reports_by_drive: HashMap<char, ScanReport>,

    // Filtering & selection UI state
    category_filter: CategoryFilter,
    search_query: String,
    id_range_input: String,
    show_top_folders: bool,
    move_dest_dir: String,
    status_banner: Option<(String, bool)>, // (message, is_error)

    // AutoClean tab toggle
    autoclean_admin: bool,
    autoclean_show_script: bool,

    // Logs tab state
    log_files: Vec<LogFileEntry>,
    selected_log_idx: usize,
    selected_log_text: String,

    // Phase 2 modal & runner
    modal: ModalState,
    run_rx: Option<Receiver<ScriptRunOutcome>>,

    #[cfg(debug_assertions)]
    capture_dir: Option<PathBuf>,
    #[cfg(debug_assertions)]
    capture_frame: u32,
}

impl PruneApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply_modern_theme(&cc.egui_ctx);

        let logo_img = ColorImage::from_rgba_unmultiplied([64, 64], ICON_64_RGBA);
        let logo_tex = Some(cc.egui_ctx.load_texture(
            "prune_sidebar_logo",
            logo_img,
            TextureOptions::LINEAR,
        ));

        let drives = enumerate_fixed_drives();
        let default_move = suggest_move_destination(&drives, 0);

        let mut app = Self {
            logo_tex,
            active_page: NavPage::Scanner,
            drives,
            selected_drive_idx: 0,
            is_admin: is_elevated(),
            scanning: false,
            scanning_drive_letter: None,
            scan_progress: None,
            scan_rx: None,
            reports_by_drive: HashMap::new(),
            category_filter: CategoryFilter::All,
            search_query: String::new(),
            id_range_input: String::new(),
            show_top_folders: false,
            move_dest_dir: default_move,
            status_banner: None,
            autoclean_admin: true,
            autoclean_show_script: false,
            log_files: Vec::new(),
            selected_log_idx: 0,
            selected_log_text: String::new(),
            modal: ModalState::None,
            run_rx: None,
            #[cfg(debug_assertions)]
            capture_dir: std::env::var("PRUNE_CAPTURE_DIR").ok().map(PathBuf::from),
            #[cfg(debug_assertions)]
            capture_frame: 0,
        };
        app.refresh_log_files();
        app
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

    fn refresh_log_files(&mut self) {
        let dir = default_scripts_dir();
        let mut entries = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if matches!(ext.as_str(), "log" | "bat" | "md") {
                    if let Ok(meta) = entry.metadata() {
                        let modified = meta.modified().ok();
                        entries.push((
                            modified,
                            LogFileEntry {
                                name: entry.file_name().to_string_lossy().into_owned(),
                                path,
                                size_bytes: meta.len(),
                                is_bat: ext == "bat",
                            },
                        ));
                    }
                }
            }
        }
        entries.sort_by(|a, b| b.0.cmp(&a.0));
        self.log_files = entries.into_iter().map(|(_, e)| e).collect();
        if self.selected_log_idx >= self.log_files.len() {
            self.selected_log_idx = 0;
        }
        self.load_selected_log();
    }

    fn load_selected_log(&mut self) {
        if let Some(entry) = self.log_files.get(self.selected_log_idx) {
            self.selected_log_text = std::fs::read_to_string(&entry.path)
                .unwrap_or_else(|e| format!("(Unable to read {}: {})", entry.name, e));
        } else {
            self.selected_log_text.clear();
        }
    }

    fn selected_drive_letter(&self) -> Option<char> {
        self.drives.get(self.selected_drive_idx).map(|d| d.letter)
    }

    fn current_report(&self) -> Option<&ScanReport> {
        self.selected_drive_letter()
            .and_then(|ch| self.reports_by_drive.get(&ch))
    }

    fn current_report_mut(&mut self) -> Option<&mut ScanReport> {
        self.selected_drive_letter()
            .and_then(|ch| self.reports_by_drive.get_mut(&ch))
    }

    fn start_scan(&mut self) {
        let Some(drive) = self.drives.get(self.selected_drive_idx).cloned() else {
            self.status_banner = Some(("No fixed drives detected.".to_string(), true));
            return;
        };

        let drive_letter = drive.letter;
        self.move_dest_dir = suggest_move_destination(&self.drives, self.selected_drive_idx);
        let progress = ScanProgress::new();
        let (tx, rx) = mpsc::channel();
        let prog_clone = Arc::clone(&progress);

        std::thread::spawn(move || {
            let rep = scan_drive(drive, prog_clone);
            let _ = tx.send(rep);
        });

        self.scanning = true;
        self.scanning_drive_letter = Some(drive_letter);
        self.active_page = NavPage::Scanner;
        self.scan_progress = Some(progress);
        self.scan_rx = Some(rx);
        self.reports_by_drive.remove(&drive_letter);
        self.status_banner = None;
        self.modal = ModalState::None;
    }

    fn poll_background_tasks(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.scan_rx {
            if let Ok(rep) = rx.try_recv() {
                self.scanning = false;
                self.scanning_drive_letter = None;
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
                let letter = rep.drive.letter;
                self.reports_by_drive.insert(letter, rep);
                if let Some(pos) = self.drives.iter().position(|d| d.letter == letter) {
                    self.selected_drive_idx = pos;
                }
                self.active_page = NavPage::Results;
                self.refresh_drives();
            } else {
                // Smooth 60fps radar sweep animation while scanning
                ctx.request_repaint();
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
                self.refresh_log_files();
            } else {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
        }
    }

    fn apply_id_range(&mut self) {
        let input = self.id_range_input.clone();
        let Some(report) = self.current_report_mut() else {
            return;
        };
        match parse_id_selection(&input, &report.items) {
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
        let move_dest_str = self.move_dest_dir.trim().to_string();
        let is_admin = self.is_admin;
        let Some(report) = self.current_report().cloned() else {
            return;
        };

        let stamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let base_dir = default_scripts_dir();
        let script_path = base_dir.join(format!("cleanup_{}_{}.bat", report.drive.letter, stamp));
        let log_path = base_dir.join(format!("cleanup_{}_{}.log", report.drive.letter, stamp));

        let move_dest = if move_dest_str.is_empty() {
            None
        } else {
            Some(PathBuf::from(move_dest_str))
        };

        match generate_batch_script(&report, move_dest.as_deref(), &script_path, &log_path) {
            Ok(script_preview) => {
                let approved_ids: String = report
                    .items
                    .iter()
                    .filter(|i| i.selected)
                    .map(|i| i.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let delete_bytes = report.selected_delete_bytes();
                let move_bytes = report.selected_move_bytes();
                let run_as_admin = !is_admin && report.any_selected_requires_admin();

                self.refresh_log_files();
                self.modal = ModalState::RunPrompt {
                    script_path,
                    log_path,
                    script_preview,
                    approved_ids,
                    delete_bytes,
                    move_bytes,
                    run_as_admin: run_as_admin || is_admin,
                };
            }
            Err(err) => {
                self.status_banner = Some((err, true));
            }
        }
    }

    fn launch_script_execution(
        &mut self,
        script_path: PathBuf,
        log_path: PathBuf,
        run_as_admin: bool,
    ) {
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
        let Some(report) = self.current_report().cloned() else {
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
            match export_markdown_report(&report, &path) {
                Ok(()) => {
                    self.refresh_log_files();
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

        // Left Malwarebytes-style Navigation Sidebar
        egui::SidePanel::left("prune_sidebar")
            .resizable(false)
            .exact_width(164.0)
            .frame(
                Frame::new()
                    .fill(theme::BG_SIDEBAR)
                    .inner_margin(Margin::symmetric(10, 14))
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                self.render_sidebar(ui);
            });

        // Bottom Sticky Footer on Results view
        if self.active_page == NavPage::Results && !self.scanning && self.current_report().is_some() {
            egui::TopBottomPanel::bottom("footer_panel")
                .frame(
                    Frame::new()
                        .fill(theme::BG_SIDEBAR)
                        .inner_margin(Margin::symmetric(14, 9))
                        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE)),
                )
                .show(ctx, |ui| {
                    self.render_footer(ui);
                });
        }

        // Main Workspace Stage
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(theme::BG_BASE)
                    .inner_margin(Margin::symmetric(16, 14)),
            )
            .show(ctx, |ui| {
                if let Some((msg, is_err)) = &self.status_banner.clone() {
                    render_status_banner(ui, msg, *is_err, || {
                        self.status_banner = None;
                    });
                    ui.add_space(8.0);
                }

                match self.active_page {
                    NavPage::Scanner => self.render_scanner_dashboard(ui),
                    NavPage::Results => self.render_results_view(ui),
                    NavPage::AutoClean => self.render_autoclean_view(ui),
                    NavPage::Logs => self.render_logs_view(ui),
                }
            });

        // Modals (AutoClean Yes/No, Phase 2 script prompt, running progress, execution log)
        self.render_modals(ctx);

        #[cfg(debug_assertions)]
        self.drive_debug_capture(ctx);
    }
}

impl PruneApp {
    #[cfg(debug_assertions)]
    fn drive_debug_capture(&mut self, ctx: &egui::Context) {
        let Some(dir) = self.capture_dir.clone() else {
            return;
        };
        let _ = std::fs::create_dir_all(&dir);

        // Save any screenshot event delivered on this frame
        let captured: Vec<Arc<ColorImage>> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(Arc::clone(image)),
                    _ => None,
                })
                .collect()
        });
        for img in captured {
            let name = match self.capture_frame {
                0..=14 => "dashboard",
                15..=29 => "results",
                30..=44 => "autoclean",
                _ => "phase2_modal",
            };
            let w = img.size[0] as u32;
            let h = img.size[1] as u32;
            let raw_path = dir.join(format!("{}.raw", name));
            let mut buf = Vec::with_capacity(8 + img.as_raw().len());
            buf.extend_from_slice(&w.to_le_bytes());
            buf.extend_from_slice(&h.to_le_bytes());
            buf.extend_from_slice(img.as_raw());
            let _ = std::fs::write(raw_path, buf);
        }

        self.capture_frame += 1;
        ctx.request_repaint();

        match self.capture_frame {
            8 => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            16 => {
                let sample = build_demo_report();
                self.reports_by_drive.insert('C', sample);
                self.selected_drive_idx = 0;
                self.active_page = NavPage::Results;
                self.modal = ModalState::None;
            }
            23 => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            31 => {
                self.active_page = NavPage::AutoClean;
                self.autoclean_show_script = true;
                self.modal = ModalState::None;
            }
            38 => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            46 => {
                self.active_page = NavPage::Results;
                self.modal = ModalState::RunPrompt {
                    script_path: PathBuf::from(r"C:\Users\User\Documents\PRUNE\cleanup_C_20261206_143525.bat"),
                    log_path: PathBuf::from(r"C:\Users\User\Documents\PRUNE\cleanup_C_20261206_143525.log"),
                    script_preview: "@echo off\r\nsetlocal EnableExtensions EnableDelayedExpansion\r\nREM PRUNE - Approved Phase 2 Cleanup Script\r\nREM Target Drive: C:\\ | Approved IDs: A1, A2, A3\r\nREM Estimated Delete: 3.16 GB | Estimated Move: 0 B\r\n\r\nREM [A1] npm Cache (1.96 GB)\r\nif exist \"C:\\Users\\User\\AppData\\Local\\npm-cache\" (\r\n    del /f /s /q \"C:\\Users\\User\\AppData\\Local\\npm-cache\\*\" >> \"%LOGFILE%\" 2>&1\r\n)\r\n\r\nREM [A2] Google Chrome JS Code Cache (752.7 MB)\r\nREM [A3] User Temp (443.3 MB)".to_string(),
                    approved_ids: "A1, A2, A3".to_string(),
                    delete_bytes: 3_393_000_000,
                    move_bytes: 0,
                    run_as_admin: false,
                };
            }
            54 => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            60 => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            _ => {}
        }
    }

    fn render_sidebar(&mut self, ui: &mut Ui) {
        // Brand Header with embedded logo
        ui.horizontal(|ui| {
            if let Some(tex) = &self.logo_tex {
                ui.add(egui::Image::new((tex.id(), Vec2::splat(28.0))));
            }
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("PRUNE")
                        .size(17.0)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new("Storage Guard")
                        .size(10.5)
                        .color(theme::TEXT_MUTED),
                );
            });
        });

        ui.add_space(6.0);
        let (badge_txt, badge_fg, badge_bg) = if self.is_admin {
            ("Admin Mode", theme::SAFE_GREEN, theme::SAFE_GREEN_BG)
        } else {
            ("Standard User", theme::TEXT_SECONDARY, theme::BG_ELEVATED)
        };
        pill_badge(ui, badge_txt, badge_fg, badge_bg);

        ui.add_space(12.0);
        ui.separator();
        ui.add_space(8.0);

        let report_badge = self
            .current_report()
            .map(|r| r.items.len().to_string());
        let logs_badge = if self.log_files.is_empty() {
            None
        } else {
            Some(self.log_files.len().to_string())
        };

        if sidebar_nav_item(
            ui,
            "Scanner",
            None,
            self.active_page == NavPage::Scanner,
            theme::ACCENT_GLOW,
        ) {
            self.active_page = NavPage::Scanner;
        }
        ui.add_space(3.0);

        if sidebar_nav_item(
            ui,
            "Results",
            report_badge.as_deref(),
            self.active_page == NavPage::Results,
            theme::SAFE_GREEN,
        ) {
            self.active_page = NavPage::Results;
        }
        ui.add_space(3.0);

        if sidebar_nav_item(
            ui,
            "AutoClean",
            None,
            self.active_page == NavPage::AutoClean,
            theme::SAFE_GREEN,
        ) {
            self.active_page = NavPage::AutoClean;
        }
        ui.add_space(3.0);

        if sidebar_nav_item(
            ui,
            "Logs",
            logs_badge.as_deref(),
            self.active_page == NavPage::Logs,
            theme::MOVE_CYAN,
        ) {
            self.refresh_log_files();
            self.active_page = NavPage::Logs;
        }

        // Bottom sidebar status & refresh (use top-down vertical inside Frame so lines read in normal order)
        let side_w = ui.available_width();
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            if !self.scanning
                && centered_button(
                    ui,
                    egui::Button::new(RichText::new("Refresh Drives").size(12.0)),
                    Vec2::new(side_w, 28.0),
                )
                .clicked()
            {
                self.refresh_drives();
            }

            ui.add_space(4.0);
            if let Some(d) = self.drives.get(self.selected_drive_idx) {
                let d_name = d.display_name();
                let d_free = format_bytes(d.free_bytes);
                ui.allocate_ui_with_layout(
                    Vec2::new(side_w, 62.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        Frame::new()
                            .fill(theme::BG_SURFACE)
                            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(9, 7))
                            .show(ui, |ui| {
                                ui.set_width((side_w - 20.0).max(100.0));
                                ui.label(
                                    RichText::new("Active Drive")
                                        .size(10.0)
                                        .color(theme::TEXT_MUTED),
                                );
                                ui.label(
                                    RichText::new(d_name)
                                        .size(12.0)
                                        .strong()
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(format!("{} free", d_free))
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::SAFE_GREEN),
                                );
                            });
                    },
                );
            }
        });
    }

    fn render_drive_pills(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Target Drive:")
                    .size(12.5)
                    .color(theme::TEXT_SECONDARY),
            );
            for idx in 0..self.drives.len() {
                let d = &self.drives[idx];
                let selected = idx == self.selected_drive_idx;
                let has_scan = self.reports_by_drive.contains_key(&d.letter);
                let anim = ui
                    .ctx()
                    .animate_bool_responsive(egui::Id::new(("drive_pill", idx)), selected);
                let fill = theme::lerp_color(theme::BG_SURFACE, theme::ACCENT_SOFT, anim);
                let border = theme::lerp_color(theme::BORDER_SUBTLE, theme::ACCENT_PRIMARY, anim);

                let tag = if has_scan { " (Scanned)" } else { "" };
                let btn = egui::Button::new(
                    RichText::new(format!(
                        "{}{}  •  {} free",
                        d.display_name(),
                        tag,
                        format_bytes(d.free_bytes)
                    ))
                    .size(12.0)
                    .strong()
                    .color(if selected {
                        theme::ACCENT_GLOW
                    } else {
                        theme::TEXT_PRIMARY
                    }),
                )
                .fill(fill)
                .stroke(Stroke::new(1.0_f32 + 0.5_f32 * anim, border));

                if ui.add_enabled(!self.scanning, btn).clicked() {
                    self.selected_drive_idx = idx;
                    self.move_dest_dir = suggest_move_destination(&self.drives, idx);
                    self.status_banner = None;
                }
            }
        });
    }

    fn render_scanner_dashboard(&mut self, ui: &mut Ui) {
        let Some(drive) = self.drives.get(self.selected_drive_idx).cloned() else {
            card_frame(ui, |ui| {
                ui.label("No local fixed drives detected.");
            });
            return;
        };

        // Top Drive Selector Strip
        self.render_drive_pills(ui);

        ui.add_space(10.0);

        // Hero Malwarebytes-Style Scanner Card with Animated Gauge
        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                // Left: Animated Radial Gauge (132x132)
                self.draw_scanner_gauge(ui, &drive);

                ui.add_space(12.0);

                // Right: Status, Metrics & Primary CTA
                ui.vertical(|ui| {
                    if self.scanning {
                        if let Some(prog) = &self.scan_progress {
                            let files = prog.files_scanned.load(Ordering::Relaxed);
                            let dirs = prog.dirs_scanned.load(Ordering::Relaxed);
                            let bytes = prog.bytes_scanned.load(Ordering::Relaxed);
                            let current = prog
                                .current_path
                                .lock()
                                .map(|s| s.clone())
                                .unwrap_or_default();

                            let scan_ch = self.scanning_drive_letter.unwrap_or(drive.letter);
                            ui.label(
                                RichText::new(format!("Scanning {}:\\ Drive...", scan_ch))
                                    .size(17.0)
                                    .strong()
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.label(
                                RichText::new("Read-only Phase 1 analysis in progress. Nothing is modified.")
                                    .size(12.0)
                                    .color(theme::TEXT_SECONDARY),
                            );
                            ui.add_space(8.0);

                            ui.horizontal_wrapped(|ui| {
                                stat_chip(ui, "Files", &files.to_string(), theme::TEXT_PRIMARY);
                                stat_chip(ui, "Folders", &dirs.to_string(), theme::TEXT_PRIMARY);
                                stat_chip(ui, "Indexed", &format_bytes(bytes), theme::ACCENT_GLOW);
                            });

                            ui.add_space(6.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("Inspecting: {}", current))
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::TEXT_MUTED),
                                )
                                .truncate(),
                            );
                            ui.add_space(8.0);

                            if centered_button(
                                ui,
                                egui::Button::new(
                                    RichText::new("Cancel Scan").color(Color32::WHITE).strong(),
                                )
                                .fill(theme::DANGER_RED),
                                Vec2::new(135.0, 34.0),
                            )
                            .clicked()
                            {
                                prog.cancel_requested.store(true, Ordering::Relaxed);
                            }
                        }
                    } else if let Some(rep) = self.current_report() {
                        let safe_b = rep.total_reclaimable_safe();
                        let move_b = rep.total_movable();
                        let free_b = rep.drive.free_bytes;
                        let item_len = rep.items.len();
                        let dname = rep.drive.display_name();
                        let files_scanned = rep.total_files_scanned;
                        let dur = rep.duration_secs;
                        let mut go_results = false;
                        let mut do_rescan = false;

                        ui.label(
                            RichText::new(format!("{} Analysis Complete", dname))
                                .size(17.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Scanned {} files in {:.2}s — {} items ready for your review.",
                                files_scanned, dur, item_len
                            ))
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            stat_chip(ui, "Safe Clean (A)", &format_bytes(safe_b), theme::SAFE_GREEN);
                            stat_chip(ui, "Moveable (M)", &format_bytes(move_b), theme::MOVE_CYAN);
                            stat_chip(ui, "Free Space", &format_bytes(free_b), theme::TEXT_PRIMARY);
                        });
                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            if centered_button(
                                ui,
                                egui::Button::new(
                                    RichText::new(format!("Review {} Findings  ->", item_len))
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(theme::ACCENT_PRIMARY),
                                Vec2::new(175.0, 34.0),
                            )
                            .clicked()
                            {
                                go_results = true;
                            }
                            if centered_button(
                                ui,
                                egui::Button::new("Scan Again"),
                                Vec2::new(110.0, 34.0),
                            )
                            .clicked()
                            {
                                do_rescan = true;
                            }
                        });
                        if go_results {
                            self.active_page = NavPage::Results;
                        }
                        if do_rescan {
                            self.start_scan();
                        }
                    } else {
                        ui.label(
                            RichText::new(format!("Ready to Scan {}", drive.display_name()))
                                .size(17.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(
                                "Fast read-only scan categorizes junk caches, movable files, and review items before generating a safe .bat script.",
                            )
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            stat_chip(
                                ui,
                                "Used",
                                &format_bytes(drive.used_bytes),
                                theme::ACCENT_GLOW,
                            );
                            stat_chip(
                                ui,
                                "Free",
                                &format_bytes(drive.free_bytes),
                                theme::SAFE_GREEN,
                            );
                            stat_chip(
                                ui,
                                &format!("Capacity ({})", drive.file_system),
                                &format_bytes(drive.total_bytes),
                                theme::TEXT_PRIMARY,
                            );
                        });
                        ui.add_space(10.0);
                        if centered_button(
                            ui,
                            egui::Button::new(
                                RichText::new("Scan Drive")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(theme::ACCENT_PRIMARY),
                            Vec2::new(150.0, 36.0),
                        )
                        .clicked()
                        {
                            self.start_scan();
                        }
                    }
                });
            });
        });

        ui.add_space(10.0);

        // 3 Clean Interactive Feature Cards (Malwarebytes-style dashboard tiles)
        let current_rep = self.current_report();
        let report_sub = match current_rep {
            Some(r) => format!(
                "{} items on {}:\\ ({} safe, {} move). Click to select & generate .bat.",
                r.items.len(),
                r.drive.letter,
                format_bytes(r.total_reclaimable_safe()),
                format_bytes(r.total_movable())
            ),
            None => format!(
                "No scan run yet for {}:\\. Click Scan Drive above to inspect folders & caches.",
                drive.letter
            ),
        };
        let logs_sub = if self.log_files.is_empty() {
            "No cleanup logs saved yet in Documents\\PRUNE.".to_string()
        } else {
            format!(
                "{} saved script/log file(s). Latest: {}",
                self.log_files.len(),
                self.log_files[0].name
            )
        };

        let mut card_nav: Option<NavPage> = None;
        let mut trigger_autoclean = false;

        ui.columns(3, |cols| {
            if interactive_tile_card(
                &mut cols[0],
                "dash_tile_report",
                "Detection Report",
                theme::ACCENT_GLOW,
                &report_sub,
                if current_rep.is_some() {
                    "Open Report ->"
                } else {
                    "View Tab ->"
                },
            ) {
                card_nav = Some(NavPage::Results);
            }

            if interactive_tile_card(
                &mut cols[1],
                "dash_tile_autoclean",
                "AutoClean (Safe)",
                theme::SAFE_GREEN,
                "Clears only Windows/user temps, Prefetch, update & shader caches. Prompts Yes/No.",
                "Run AutoClean ->",
            ) {
                trigger_autoclean = true;
            }

            if interactive_tile_card(
                &mut cols[2],
                "dash_tile_logs",
                "History & Logs",
                theme::MOVE_CYAN,
                &logs_sub,
                "Inspect Logs ->",
            ) {
                card_nav = Some(NavPage::Logs);
            }
        });

        if let Some(page) = card_nav {
            if page == NavPage::Logs {
                self.refresh_log_files();
            }
            self.active_page = page;
        }
        if trigger_autoclean {
            self.modal = ModalState::AutoCleanPrompt {
                run_as_admin: self.autoclean_admin,
            };
        }

        // Bottom-right Quick AutoClean button (centered text inside button)
        ui.with_layout(Layout::bottom_up(Align::Max), |ui| {
            if centered_button(
                ui,
                egui::Button::new(
                    RichText::new("Quick AutoClean")
                        .color(theme::SAFE_GREEN)
                        .strong(),
                )
                .fill(theme::SAFE_GREEN_BG)
                .stroke(Stroke::new(1.0_f32, theme::SAFE_GREEN)),
                Vec2::new(145.0, 34.0),
            )
            .on_hover_text("Clean Windows caches & temp files only (Yes/No prompt)")
            .clicked()
            {
                self.modal = ModalState::AutoCleanPrompt {
                    run_as_admin: self.autoclean_admin,
                };
            }
        });
    }

    fn draw_scanner_gauge(&self, ui: &mut Ui, drive: &DriveInfo) {
        let size = 132.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        let painter = ui.painter_at(rect);
        let center = rect.center();
        let radius = size * 0.41;
        let stroke_w = 10.0;

        // Track ring
        painter.circle_stroke(center, radius, Stroke::new(stroke_w, theme::BG_TRACK));

        if self.scanning {
            let t = ui.input(|i| i.time) as f32;
            let start = t * 3.4;
            let sweep = 1.65 + 0.35 * (t * 2.5).sin();
            draw_arc(&painter, center, radius, start, sweep, stroke_w, theme::ACCENT_GLOW);

            // Subtle secondary counter-arc
            draw_arc(
                &painter,
                center,
                radius - 13.0,
                -t * 2.1,
                1.1,
                3.0,
                theme::MOVE_CYAN.linear_multiply(0.7),
            );

            painter.text(
                center + Vec2::new(0.0, -6.0),
                egui::Align2::CENTER_CENTER,
                "SCAN",
                FontId::proportional(13.0),
                theme::ACCENT_GLOW,
            );
            painter.text(
                center + Vec2::new(0.0, 11.0),
                egui::Align2::CENTER_CENTER,
                format!("{}:\\", drive.letter),
                FontId::monospace(14.0),
                theme::TEXT_PRIMARY,
            );
        } else if let Some(rep) = self.current_report() {
            let total = rep.drive.total_bytes.max(1) as f32;
            let safe_target = (rep.total_reclaimable_safe() as f32 / total).clamp(0.0, 1.0);
            let move_target = (rep.total_movable() as f32 / total).clamp(0.0, 1.0);
            let used_core_target = (rep
                .drive
                .used_bytes
                .saturating_sub(rep.total_reclaimable_safe())
                .saturating_sub(rep.total_movable()) as f32
                / total)
                .clamp(0.0, 1.0);

            let used_anim = ui.ctx().animate_value_with_time(
                egui::Id::new(("gauge_used_core", rep.drive.letter)),
                used_core_target,
                0.45,
            );
            let safe_anim = ui.ctx().animate_value_with_time(
                egui::Id::new(("gauge_safe", rep.drive.letter)),
                safe_target,
                0.55,
            );
            let move_anim = ui.ctx().animate_value_with_time(
                egui::Id::new(("gauge_move", rep.drive.letter)),
                move_target,
                0.65,
            );

            let top = -TAU * 0.25;
            let mut cursor = top;
            if used_anim > 0.004 {
                let s = used_anim * TAU;
                draw_arc(&painter, center, radius, cursor, s, stroke_w, theme::ACCENT_PRIMARY);
                cursor += s;
            }
            if safe_anim > 0.004 {
                let s = safe_anim * TAU;
                draw_arc(&painter, center, radius, cursor, s, stroke_w, theme::SAFE_GREEN);
                cursor += s;
            }
            if move_anim > 0.004 {
                let s = move_anim * TAU;
                draw_arc(&painter, center, radius, cursor, s, stroke_w, theme::MOVE_CYAN);
            }

            painter.text(
                center + Vec2::new(0.0, -7.0),
                egui::Align2::CENTER_CENTER,
                format_bytes(rep.total_reclaimable_safe()),
                FontId::monospace(14.0),
                theme::SAFE_GREEN,
            );
            painter.text(
                center + Vec2::new(0.0, 11.0),
                egui::Align2::CENTER_CENTER,
                "Safe to Clean",
                FontId::proportional(10.5),
                theme::TEXT_SECONDARY,
            );
        } else {
            let ratio = if drive.total_bytes == 0 {
                0.0
            } else {
                (drive.used_bytes as f32 / drive.total_bytes as f32).clamp(0.0, 1.0)
            };
            let anim_ratio = ui.ctx().animate_value_with_time(
                egui::Id::new(("gauge_idle", drive.letter)),
                ratio,
                0.4,
            );
            if anim_ratio > 0.005 {
                draw_arc(
                    &painter,
                    center,
                    radius,
                    -TAU * 0.25,
                    anim_ratio * TAU,
                    stroke_w,
                    theme::ACCENT_PRIMARY,
                );
            }
            painter.text(
                center + Vec2::new(0.0, -7.0),
                egui::Align2::CENTER_CENTER,
                format!("{:.0}%", ratio * 100.0),
                FontId::monospace(18.0),
                theme::TEXT_PRIMARY,
            );
            painter.text(
                center + Vec2::new(0.0, 12.0),
                egui::Align2::CENTER_CENTER,
                "Drive Used",
                FontId::proportional(11.0),
                theme::TEXT_SECONDARY,
            );
        }
    }

    fn render_results_view(&mut self, ui: &mut Ui) {
        if self.scanning {
            self.active_page = NavPage::Scanner;
            return;
        }

        // Allow switching drives directly inside Results as well
        self.render_drive_pills(ui);
        ui.add_space(6.0);

        let Some(report_ref) = self.current_report() else {
            let sel_name = self
                .drives
                .get(self.selected_drive_idx)
                .map(|d| d.display_name())
                .unwrap_or_else(|| "Selected Drive".to_string());
            card_frame(ui, |ui| {
                ui.label(
                    RichText::new(format!("No Scan Results Yet for {}", sel_name))
                        .size(16.0)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Run a Phase 1 storage scan on this drive to inspect safe caches, movable folders, and review items.")
                        .size(12.5)
                        .color(theme::TEXT_SECONDARY),
                );
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("Scan {} Now", sel_name))
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(theme::ACCENT_PRIMARY)
                            .min_size(Vec2::new(170.0, 34.0)),
                        )
                        .clicked()
                    {
                        self.start_scan();
                    }
                    if ui
                        .add(egui::Button::new("Back to Scanner").min_size(Vec2::new(130.0, 34.0)))
                        .clicked()
                    {
                        self.active_page = NavPage::Scanner;
                    }
                });
            });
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
            "{} files ({}) • {} folders • {:.2}s ({} skipped, {} junctions)",
            report_ref.total_files_scanned,
            format_bytes(report_ref.total_bytes_scanned),
            report_ref.total_dirs_scanned,
            report_ref.duration_secs,
            report_ref.skipped_access_denied,
            report_ref.skipped_reparse_points,
        );

        // Compact Filter & Option Selecting Toolbar (pinned cleanly)
        compact_card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                filter_pill(
                    ui,
                    &format!("All ({})", total_count),
                    self.category_filter == CategoryFilter::All,
                    theme::ACCENT_GLOW,
                    || self.category_filter = CategoryFilter::All,
                );
                filter_pill(
                    ui,
                    &format!("Safe ({})", safe_count),
                    self.category_filter == CategoryFilter::Safe,
                    theme::SAFE_GREEN,
                    || self.category_filter = CategoryFilter::Safe,
                );
                filter_pill(
                    ui,
                    &format!("Move ({})", move_count),
                    self.category_filter == CategoryFilter::Move,
                    theme::MOVE_CYAN,
                    || self.category_filter = CategoryFilter::Move,
                );
                filter_pill(
                    ui,
                    &format!("Review ({})", review_count),
                    self.category_filter == CategoryFilter::Review,
                    theme::REVIEW_AMBER,
                    || self.category_filter = CategoryFilter::Review,
                );

                ui.separator();

                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Select All Safe")
                                .size(12.0)
                                .color(theme::SAFE_GREEN)
                                .strong(),
                        )
                        .fill(theme::SAFE_GREEN_BG)
                        .stroke(Stroke::new(1.0_f32, theme::SAFE_GREEN)),
                    )
                    .clicked()
                {
                    if let Some(rep) = self.current_report_mut() {
                        for item in &mut rep.items {
                            if item.selectable && item.category == Category::SafeToRemove {
                                item.selected = true;
                            }
                        }
                    }
                }

                if ui.button("Recommended").clicked() {
                    if let Some(rep) = self.current_report_mut() {
                        for item in &mut rep.items {
                            item.selected = item.selectable && item.recommended;
                        }
                    }
                }

                if ui.button("Clear").clicked() {
                    if let Some(rep) = self.current_report_mut() {
                        for item in &mut rep.items {
                            item.selected = false;
                        }
                    }
                }
            });

            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("IDs:")
                        .size(12.0)
                        .color(theme::TEXT_SECONDARY),
                );
                let id_edit = egui::TextEdit::singleline(&mut self.id_range_input)
                    .hint_text("A1-A12, M1")
                    .desired_width(110.0);
                let resp = ui.add(id_edit);
                if (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || ui.button("Apply").clicked()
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
                        .hint_text("Path or title...")
                        .desired_width(145.0),
                );
                if !self.search_query.is_empty() && ui.small_button("x").clicked() {
                    self.search_query.clear();
                }

                if move_count > 0 {
                    ui.separator();
                    ui.label(
                        RichText::new("Move:")
                            .size(12.0)
                            .color(theme::MOVE_CYAN),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.move_dest_dir)
                            .hint_text("D:\\PRUNE_Moved")
                            .desired_width(135.0),
                    );
                    if ui.small_button("...").on_hover_text("Browse destination folder").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            self.move_dest_dir = folder.to_string_lossy().into_owned();
                        }
                    }
                }
            });
        });

        ui.add_space(6.0);

        let filter = self.category_filter;
        let query = self.search_query.trim().to_ascii_lowercase();
        let mut trigger_rescan = false;

        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width((ui.available_width() - 6.0).max(200.0));
                // Scrollable Overview Card inside list so items have full height on scroll
                compact_card_frame(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("{} Analysis", drive.display_name()))
                                .size(14.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.label(RichText::new(scan_meta).size(11.5).color(theme::TEXT_MUTED));
                        if ui.small_button("Re-scan").clicked() {
                            trigger_rescan = true;
                        }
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
                            "Free",
                            &format_bytes(drive.free_bytes),
                            theme::TEXT_PRIMARY,
                        );
                        stat_chip(
                            ui,
                            "Safe (A)",
                            &format!("{} ({})", format_bytes(total_safe), safe_count),
                            theme::SAFE_GREEN,
                        );
                        stat_chip(
                            ui,
                            "Move (M)",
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
                            RichText::new("Blue = Used  •  Emerald = Safe  •  Sky = Move")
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
                                col.label(
                                    RichText::new(format!(
                                        "{}  —  {}",
                                        f.name,
                                        format_bytes(f.size_bytes)
                                    ))
                                    .size(11.5)
                                    .color(theme::TEXT_PRIMARY),
                                );
                                let frac = (f.size_bytes as f32 / max_folder as f32).clamp(0.02, 1.0);
                                let (rect, _) = col.allocate_exact_size(
                                    Vec2::new(col.available_width(), 4.0),
                                    Sense::hover(),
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
                                    theme::ACCENT_GLOW,
                                );
                                col.add_space(3.0);
                            }
                        });
                    }
                });

                ui.add_space(6.0);

                let Some(report_mut) = self.current_report_mut() else {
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

        if trigger_rescan {
            self.start_scan();
        }
    }

    fn render_autoclean_view(&mut self, ui: &mut Ui) {
        card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                pill_badge(ui, "EMBEDDED SCRIPT", theme::SAFE_GREEN, theme::SAFE_GREEN_BG);
                ui.label(
                    RichText::new("AutoClean — Caches & Temp Files Only")
                        .size(16.5)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Runs PRUNE's internally embedded AutoCleaner.bat with path safety validation and junction protection.",
                )
                .size(12.5)
                .color(theme::TEXT_SECONDARY),
            );
            ui.add_space(10.0);

            Frame::new()
                .fill(theme::BG_ELEVATED)
                .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(7))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Targeted Caches & Temp Locations:")
                            .size(12.5)
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    for line in [
                        "• %SystemRoot%\\Temp & %TEMP% (Windows & user temp files)",
                        "• %SystemRoot%\\Prefetch (Windows launch trace cache)",
                        "• %SystemRoot%\\SoftwareDistribution\\Download (Update download cache)",
                        "• INetCache, DirectX / NVIDIA / AMD Shader Caches, thumbcache_*.db",
                        "• CrashDumps & Windows Error Reporting (WER) temp logs",
                    ] {
                        ui.label(
                            RichText::new(line)
                                .monospace()
                                .size(11.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                    }
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Guaranteed Untouched: personal documents, Recent/Quick Access history, Recycle Bin, browser logins/bookmarks, installed apps, and dev environments.",
                        )
                        .size(11.5)
                        .color(theme::SAFE_GREEN),
                    );
                });

            ui.add_space(10.0);
            ui.checkbox(
                &mut self.autoclean_admin,
                "Run as Administrator (recommended for %SystemRoot%\\Temp and Prefetch)",
            );

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Run AutoClean (Yes / No)")
                                .color(Color32::WHITE)
                                .strong(),
                        )
                        .fill(theme::SAFE_GREEN)
                        .min_size(Vec2::new(190.0, 36.0)),
                    )
                    .clicked()
            {
                    self.modal = ModalState::AutoCleanPrompt {
                        run_as_admin: self.autoclean_admin,
                    };
                }

                let toggle_txt = if self.autoclean_show_script {
                    "Hide Embedded .bat"
                } else {
                    "Inspect Embedded .bat"
                };
                if ui
                    .add(egui::Button::new(toggle_txt).min_size(Vec2::new(150.0, 36.0)))
                    .clicked()
                {
                    self.autoclean_show_script = !self.autoclean_show_script;
                }
            });

            if self.autoclean_show_script {
                ui.add_space(8.0);
                Frame::new()
                    .fill(theme::BG_CODE)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ScrollArea::both().max_height(210.0).show(ui, |ui| {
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
            }
        });
    }

    fn render_logs_view(&mut self, ui: &mut Ui) {
        compact_card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Cleanup History & Generated Scripts")
                        .size(15.5)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                if ui.small_button("Refresh").clicked() {
                    self.refresh_log_files();
                }
                if ui.small_button("Open Folder").clicked() {
                    let dir = default_scripts_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    open_folder_in_explorer(&dir);
                }
            });
            ui.label(
                RichText::new(format!("Location: {}", default_scripts_dir().display()))
                    .monospace()
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
            );
        });

        ui.add_space(8.0);

        if self.log_files.is_empty() {
            card_frame(ui, |ui| {
                ui.label(
                    RichText::new("No scripts or cleanup logs found yet.")
                        .size(13.0)
                        .color(theme::TEXT_SECONDARY),
                );
                ui.label(
                    RichText::new("Run a Phase 2 script or AutoClean to inspect timestamped logs here.")
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
            });
            return;
        }

        // File selector strip + viewer
        compact_card_frame(ui, |ui| {
            ScrollArea::horizontal().max_height(46.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let mut clicked_idx = None;
                    for (idx, entry) in self.log_files.iter().take(20).enumerate() {
                        let active = idx == self.selected_log_idx;
                        let accent = if entry.is_bat {
                            theme::MOVE_CYAN
                        } else {
                            theme::SAFE_GREEN
                        };
                        let btn = egui::Button::new(
                            RichText::new(format!(
                                "{} ({})",
                                entry.name,
                                format_bytes(entry.size_bytes)
                            ))
                            .monospace()
                            .size(11.5)
                            .color(if active {
                                Color32::WHITE
                            } else {
                                theme::TEXT_PRIMARY
                            }),
                        )
                        .fill(if active {
                            accent
                        } else {
                            theme::BG_SURFACE
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if active { accent } else { theme::BORDER_SUBTLE },
                        ));
                        if ui.add(btn).clicked() {
                            clicked_idx = Some(idx);
                        }
                    }
                    if let Some(i) = clicked_idx {
                        self.selected_log_idx = i;
                        self.load_selected_log();
                    }
                });
            });
        });

        ui.add_space(6.0);

        Frame::new()
            .fill(theme::BG_CODE)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(self.selected_log_text.as_str())
                                    .monospace()
                                    .size(11.5)
                                    .color(theme::TEXT_PRIMARY),
                            )
                            .wrap_mode(egui::TextWrapMode::Extend),
                        );
                    });
            });
    }

    fn render_footer(&mut self, ui: &mut Ui) {
        let Some(rep) = self.current_report() else {
            return;
        };
        let sel_count = rep.selected_count();
        let del_bytes = rep.selected_delete_bytes();
        let move_bytes = rep.selected_move_bytes();

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Selected: {}  |  Clean: {}  |  Move: {}",
                    sel_count,
                    format_bytes(del_bytes),
                    format_bytes(move_bytes)
                ))
                .size(13.0)
                .strong()
                .color(if sel_count > 0 {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                }),
            );

            ui.separator();

            let gen_btn = egui::Button::new(
                RichText::new("Generate & Run .bat")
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
                theme::BG_ELEVATED
            })
            .min_size(Vec2::new(170.0, 32.0));

            if ui.add(gen_btn).clicked() {
                if sel_count > 0 {
                    self.generate_script_and_prompt();
                } else {
                    self.status_banner = Some((
                        "Select at least one item above (or click 'Select All Safe') before generating the .bat script."
                            .to_string(),
                        true,
                    ));
                }
            }

            if ui
                .add(egui::Button::new("Export .md").min_size(Vec2::new(95.0, 32.0)))
                .clicked()
            {
                self.export_report();
            }
        });
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        let mut next_action: Option<ModalAction> = None;
        let screen = ctx.screen_rect().size();
        let modal_w = (screen.x - 36.0).min(680.0).max(320.0);
        let modal_h = (screen.y - 36.0).min(640.0).max(280.0);

        match &mut self.modal {
            ModalState::None => {}
            ModalState::AutoCleanPrompt { run_as_admin } => {
                let preview_h = (modal_h - 320.0).clamp(90.0, 195.0);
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
                                .add(
                                    egui::Button::new("Open Script Folder")
                                        .min_size(Vec2::new(135.0, 32.0)),
                                )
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
                                .add(
                                    egui::Button::new("Open Log Folder")
                                        .min_size(Vec2::new(130.0, 32.0)),
                                )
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

fn draw_arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    sweep_angle: f32,
    width: f32,
    color: Color32,
) {
    let steps = ((sweep_angle.abs() / TAU) * 64.0).ceil().max(6.0) as usize;
    let mut points = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let a = start_angle + sweep_angle * (i as f32 / steps as f32);
        points.push(Pos2::new(
            center.x + radius * a.cos(),
            center.y + radius * a.sin(),
        ));
    }
    painter.add(egui::Shape::line(points, Stroke::new(width, color)));
}

fn sidebar_nav_item(
    ui: &mut Ui,
    label: &str,
    badge: Option<&str>,
    active: bool,
    accent: Color32,
) -> bool {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
    let hover_t = ui
        .ctx()
        .animate_bool_responsive(egui::Id::new(("nav_hover", label)), resp.hovered());
    let active_t = ui
        .ctx()
        .animate_bool_responsive(egui::Id::new(("nav_active", label)), active);

    let bg = theme::lerp_color(
        theme::lerp_color(Color32::TRANSPARENT, theme::BG_ELEVATED.linear_multiply(0.65), hover_t),
        theme::ACCENT_SOFT,
        active_t,
    );
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(7), bg);

    if active_t > 0.02 {
        let bar = egui::Rect::from_min_max(
            Pos2::new(rect.min.x + 2.0, rect.min.y + 6.0 + (1.0 - active_t) * 6.0),
            Pos2::new(rect.min.x + 5.0, rect.max.y - 6.0 - (1.0 - active_t) * 6.0),
        );
        painter.rect_filled(bar, CornerRadius::same(2), accent);
    }

    let text_col = theme::lerp_color(
        theme::TEXT_SECONDARY,
        theme::TEXT_PRIMARY,
        active_t.max(hover_t * 0.8),
    );
    painter.text(
        Pos2::new(rect.min.x + 14.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.5),
        text_col,
    );

    if let Some(b) = badge {
        let b_rect = egui::Rect::from_center_size(
            Pos2::new(rect.max.x - 20.0, rect.center().y),
            Vec2::new(28.0, 18.0),
        );
        painter.rect_filled(
            b_rect,
            CornerRadius::same(9),
            accent.linear_multiply(0.28),
        );
        painter.text(
            b_rect.center(),
            egui::Align2::CENTER_CENTER,
            b,
            FontId::monospace(10.5),
            accent,
        );
    }

    resp.clicked()
}

fn interactive_tile_card(
    ui: &mut Ui,
    id_key: &str,
    title: &str,
    accent: Color32,
    body: &str,
    cta: &str,
) -> bool {
    let col_w = ui.available_width();
    let resp = Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(11))
        .show(ui, |ui| {
            ui.set_width((col_w - 24.0).max(120.0));
            ui.set_min_height(106.0);
            ui.label(RichText::new(title).size(13.5).strong().color(accent));
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(body)
                        .size(11.5)
                        .color(theme::TEXT_SECONDARY),
                )
                .wrap_mode(egui::TextWrapMode::Wrap),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(cta)
                    .size(11.5)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
        })
        .response
        .interact(Sense::click());

    let hover_t = ui
        .ctx()
        .animate_bool_responsive(egui::Id::new(id_key), resp.hovered());
    if hover_t > 0.01 {
        ui.painter().rect_stroke(
            resp.rect,
            CornerRadius::same(9),
            Stroke::new(1.3_f32, accent.linear_multiply(hover_t)),
            egui::StrokeKind::Inside,
        );
    }

    resp.clicked()
}

fn render_finding_row(ui: &mut Ui, item: &mut FindingItem) {
    let (cat_text, cat_fg, cat_bg) = match item.category {
        Category::SafeToRemove => ("SAFE", theme::SAFE_GREEN, theme::SAFE_GREEN_BG),
        Category::MoveToDrive => ("MOVE", theme::MOVE_CYAN, theme::MOVE_CYAN_BG),
        Category::ReviewCarefully => ("REVIEW", theme::REVIEW_AMBER, theme::REVIEW_AMBER_BG),
    };

    let sel_t = ui
        .ctx()
        .animate_bool_responsive(egui::Id::new(("item_sel", &item.id)), item.selected);

    let border_color = theme::lerp_color(theme::BORDER_SUBTLE, cat_fg, sel_t);
    let bg_color = theme::lerp_color(theme::BG_SURFACE, theme::BG_ELEVATED, sel_t);

    let avail_w = ui.available_width();
    Frame::new()
        .fill(bg_color)
        .stroke(Stroke::new(1.0_f32 + 0.5_f32 * sel_t, border_color))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(11, 9))
        .show(ui, |ui| {
            ui.set_width((avail_w - 24.0).max(200.0));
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
                            .size(12.0)
                            .strong()
                            .color(if item.selected { Color32::WHITE } else { cat_fg }),
                    )
                    .fill(if item.selected { cat_fg } else { cat_bg })
                    .stroke(Stroke::new(1.0_f32, cat_fg))
                    .min_size(Vec2::new(72.0, 25.0));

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
                    pill_badge(ui, "ADMIN", theme::REVIEW_AMBER, theme::REVIEW_AMBER_BG);
                }
                if item.recommended {
                    pill_badge(ui, "RECOMMENDED", theme::SAFE_GREEN, theme::SAFE_GREEN_BG);
                }

                ui.label(
                    RichText::new(&item.title)
                        .size(13.0)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );

                ui.label(
                    RichText::new(format!(
                        "— {} ({} files)",
                        format_bytes(item.size_bytes),
                        item.file_count
                    ))
                    .monospace()
                    .size(12.5)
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

            ui.add_space(3.0);
            ui.label(
                RichText::new(item.path.to_string_lossy().as_ref())
                    .monospace()
                    .size(11.0)
                    .color(theme::TEXT_SECONDARY),
            );
            ui.label(
                RichText::new(&item.reason)
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
            );
            if let CleanupAction::ProtectedSystemNote { guidance } = &item.action {
                ui.label(
                    RichText::new(format!("Guidance: {}", guidance))
                        .size(11.0)
                        .color(theme::REVIEW_AMBER),
                );
            }
        });
}

fn card_frame(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    let avail_w = ui.available_width();
    Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(13))
        .show(ui, |ui| {
            ui.set_width((avail_w - 28.0).max(200.0));
            add_contents(ui);
        });
}

fn compact_card_frame(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    let avail_w = ui.available_width();
    Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width((avail_w - 22.0).max(200.0));
            add_contents(ui);
        });
}

fn pill_badge(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg.linear_multiply(0.6)))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).size(10.5).strong().color(fg))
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
    let anim = ui
        .ctx()
        .animate_bool_responsive(egui::Id::new(("filter_pill", label)), active);
    let btn = egui::Button::new(
        RichText::new(label)
            .size(12.0)
            .strong()
            .color(theme::lerp_color(theme::TEXT_PRIMARY, Color32::WHITE, anim)),
    )
    .fill(theme::lerp_color(
        theme::BG_SURFACE,
        accent,
        anim,
    ))
    .stroke(Stroke::new(
        1.0_f32,
        theme::lerp_color(theme::BORDER_SUBTLE, accent, anim),
    ));

    if ui.add(btn).clicked() {
        on_click();
    }
}

fn centered_button(ui: &mut Ui, btn: egui::Button<'_>, size: Vec2) -> egui::Response {
    ui.allocate_ui_with_layout(size, Layout::top_down(Align::Center), |ui| {
        ui.add(btn.min_size(size))
    })
    .inner
}

fn stat_chip(ui: &mut Ui, label: &str, value: &str, val_color: Color32) {
    Frame::new()
        .fill(theme::BG_CODE)
        .stroke(Stroke::new(1.0_f32, theme::BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(9, 5))
        .show(ui, |ui| {
            ui.set_min_width(105.0);
            ui.vertical(|ui| {
                ui.add(
                    egui::Label::new(RichText::new(label).size(10.0).color(theme::TEXT_MUTED))
                        .wrap_mode(egui::TextWrapMode::Extend),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(value)
                            .monospace()
                            .size(12.0)
                            .strong()
                            .color(val_color),
                    )
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
            });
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
        (theme::SAFE_GREEN, theme::SAFE_GREEN_BG)
    };
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(msg).size(12.0).color(theme::TEXT_PRIMARY));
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
    let safe_target = (safe_bytes as f32 / total).min(1.0 - used_core);
    let move_target = (move_bytes as f32 / total).min(1.0 - used_core - safe_target);

    let safe_frac = ui
        .ctx()
        .animate_value_with_time(egui::Id::new("cap_safe"), safe_target, 0.45);
    let move_frac = ui
        .ctx()
        .animate_value_with_time(egui::Id::new("cap_move"), move_target, 0.55);

    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 10.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(5), theme::BG_TRACK);

    let mut x = rect.min.x;
    let w = rect.width();

    let draw_seg = |start_x: &mut f32, frac: f32, color: Color32| {
        if frac <= 0.001 {
            return;
        }
        let seg_w = (w * frac).max(3.0).min(rect.max.x - *start_x);
        let r = egui::Rect::from_min_max(
            Pos2::new(*start_x, rect.min.y),
            Pos2::new(*start_x + seg_w, rect.max.y),
        );
        painter.rect_filled(r, CornerRadius::same(3), color);
        *start_x += seg_w;
    };

    draw_seg(&mut x, used_core, theme::ACCENT_PRIMARY);
    draw_seg(&mut x, safe_frac, theme::SAFE_GREEN);
    draw_seg(&mut x, move_frac, theme::MOVE_CYAN);
}

#[cfg(debug_assertions)]
fn build_demo_report() -> ScanReport {
    use crate::model::FolderSummary;
    ScanReport {
        drive: DriveInfo {
            letter: 'C',
            root: PathBuf::from("C:\\"),
            label: "System".to_string(),
            file_system: "NTFS".to_string(),
            total_bytes: 166_429_982_720,
            free_bytes: 31_815_991_296,
            used_bytes: 134_613_991_424,
            is_system_drive: true,
        },
        duration_secs: 18.42,
        total_files_scanned: 642_180,
        total_dirs_scanned: 134_910,
        total_bytes_scanned: 108_447_924_224,
        skipped_access_denied: 94,
        skipped_reparse_points: 112,
        cancelled: false,
        top_level_folders: vec![
            FolderSummary {
                name: "Users".to_string(),
                path: PathBuf::from("C:\\Users"),
                size_bytes: 48_318_382_080,
                file_count: 240_120,
            },
            FolderSummary {
                name: "Windows".to_string(),
                path: PathBuf::from("C:\\Windows"),
                size_bytes: 32_212_254_720,
                file_count: 198_440,
            },
        ],
        items: vec![
            FindingItem {
                id: "A1".to_string(),
                category: Category::SafeToRemove,
                title: "npm Cache (User)".to_string(),
                path: PathBuf::from(r"C:\Users\User\AppData\Local\npm-cache"),
                size_bytes: 2_104_533_975,
                file_count: 41_200,
                reason: "npm package download cache. Does not touch project node_modules.".to_string(),
                action: CleanupAction::ClearFolderContents,
                requires_admin: false,
                recommended: true,
                selectable: true,
                selected: true,
            },
            FindingItem {
                id: "A2".to_string(),
                category: Category::SafeToRemove,
                title: "Google Chrome JS Code Cache (User / Default)".to_string(),
                path: PathBuf::from(r"C:\Users\User\AppData\Local\Google\Chrome\User Data\Default\Code Cache"),
                size_bytes: 789_263_155,
                file_count: 8_420,
                reason: "Compiled JS/WASM cache; automatically rebuilt as you browse.".to_string(),
                action: CleanupAction::ClearFolderContents,
                requires_admin: false,
                recommended: true,
                selectable: true,
                selected: true,
            },
            FindingItem {
                id: "A3".to_string(),
                category: Category::SafeToRemove,
                title: "User Temp (User)".to_string(),
                path: PathBuf::from(r"C:\Users\User\AppData\Local\Temp"),
                size_bytes: 464_833_740,
                file_count: 3_110,
                reason: "User %TEMP% folder containing temporary installer and app scratch files.".to_string(),
                action: CleanupAction::ClearFolderContents,
                requires_admin: false,
                recommended: true,
                selectable: true,
                selected: true,
            },
            FindingItem {
                id: "M1".to_string(),
                category: Category::MoveToDrive,
                title: "Large Archive / ISO: ubuntu-24.04-desktop.iso".to_string(),
                path: PathBuf::from(r"C:\Users\User\Downloads\ubuntu-24.04-desktop.iso"),
                size_bytes: 5_046_586_572,
                file_count: 1,
                reason: "Large standalone disk image on OS drive; move to another drive instead of deleting.".to_string(),
                action: CleanupAction::MoveToOtherDrive { is_dir: false },
                requires_admin: false,
                recommended: false,
                selectable: true,
                selected: false,
            },
            FindingItem {
                id: "R1".to_string(),
                category: Category::ReviewCarefully,
                title: "Windows Component Store (WinSxS)".to_string(),
                path: PathBuf::from(r"C:\Windows\WinSxS"),
                size_bytes: 11_489_037_516,
                file_count: 89_300,
                reason: "Core OS component store. Do NOT delete manually.".to_string(),
                action: CleanupAction::ProtectedSystemNote {
                    guidance: "Run elevated: DISM /Online /Cleanup-Image /StartComponentCleanup".to_string(),
                },
                requires_admin: true,
                recommended: false,
                selectable: false,
                selected: false,
            },
        ],
    }
}
