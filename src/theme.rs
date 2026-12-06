use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Margin, Stroke, Style, Visuals,
};
use std::sync::Arc;

// Core palette: #ffffff (bg), #cccccc (neutral/border), #53897c (primary), #cce2d6 (mint)
pub const BG_BASE: Color32 = Color32::from_rgb(255, 255, 255);    // #ffffff
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(247, 250, 248); // subtle off-white next to #ffffff
pub const BG_SURFACE: Color32 = Color32::from_rgb(255, 255, 255); // #ffffff
pub const BG_ELEVATED: Color32 = Color32::from_rgb(204, 226, 214); // #cce2d6
pub const BG_HOVER: Color32 = Color32::from_rgb(204, 226, 214);   // #cce2d6
pub const BG_TRACK: Color32 = Color32::from_rgb(204, 204, 204);   // #cccccc
pub const BG_CODE: Color32 = Color32::from_rgb(245, 248, 246);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(204, 204, 204); // #cccccc

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(26, 38, 35);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(69, 87, 82);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(89, 107, 102);

pub const ACCENT_PRIMARY: Color32 = Color32::from_rgb(83, 137, 124); // #53897c
pub const ACCENT_GLOW: Color32 = Color32::from_rgb(62, 107, 96);     // deeper #53897c for crisp contrast
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(204, 226, 214);   // #cce2d6

pub const SAFE_GREEN: Color32 = Color32::from_rgb(45, 106, 91);
pub const SAFE_GREEN_BG: Color32 = Color32::from_rgb(204, 226, 214); // #cce2d6

pub const MOVE_CYAN: Color32 = Color32::from_rgb(37, 99, 122);
pub const MOVE_CYAN_BG: Color32 = Color32::from_rgb(220, 238, 245);

pub const REVIEW_AMBER: Color32 = Color32::from_rgb(154, 91, 8);
pub const REVIEW_AMBER_BG: Color32 = Color32::from_rgb(254, 243, 199);

pub const DANGER_RED: Color32 = Color32::from_rgb(185, 28, 28);
pub const DANGER_RED_BG: Color32 = Color32::from_rgb(254, 226, 226);

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgba_unmultiplied(
        (a.r() as f32 * inv + b.r() as f32 * t).round() as u8,
        (a.g() as f32 * inv + b.g() as f32 * t).round() as u8,
        (a.b() as f32 * inv + b.b() as f32 * t).round() as u8,
        (a.a() as f32 * inv + b.a() as f32 * t).round() as u8,
    )
}

pub fn apply_modern_theme(ctx: &egui::Context) {
    load_windows_fonts(ctx);

    let mut style = Style::default();
    let mut visuals = Visuals::light();

    visuals.dark_mode = false;
    visuals.panel_fill = BG_BASE;
    visuals.window_fill = BG_SURFACE;
    visuals.extreme_bg_color = BG_CODE;
    visuals.faint_bg_color = BG_ELEVATED;
    visuals.code_bg_color = BG_CODE;

    visuals.selection.bg_fill = ACCENT_PRIMARY;
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);

    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.weak_bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = BG_BASE;
    visuals.widgets.inactive.weak_bg_fill = BG_BASE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT_PRIMARY);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

    visuals.widgets.active.bg_fill = ACCENT_PRIMARY;
    visuals.widgets.active.weak_bg_fill = ACCENT_PRIMARY;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_GLOW);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(6.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.window_margin = Margin::same(12);

    ctx.set_style(style);
}

fn load_windows_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut loaded_any = false;

    let fonts_dir = std::env::var("SystemRoot")
        .map(|r| format!("{}\\Fonts", r))
        .unwrap_or_else(|_| "C:\\Windows\\Fonts".to_string());

    if let Ok(segoe) = std::fs::read(format!("{}\\segoeui.ttf", fonts_dir)) {
        fonts
            .font_data
            .insert("segoe_ui".to_owned(), Arc::new(FontData::from_owned(segoe)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe_ui".to_owned());
        loaded_any = true;
    }

    if let Ok(consola) = std::fs::read(format!("{}\\consola.ttf", fonts_dir)) {
        fonts
            .font_data
            .insert("consolas".to_owned(), Arc::new(FontData::from_owned(consola)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consolas".to_owned());
        loaded_any = true;
    }

    if loaded_any {
        ctx.set_fonts(fonts);
    }
}
