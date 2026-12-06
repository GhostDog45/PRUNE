#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod drives;
mod model;
mod runner;
mod scanner;
mod script_gen;
mod theme;

use app::PruneApp;
use std::sync::Arc;

const ICON_64_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");

fn main() -> eframe::Result<()> {
    let icon = Arc::new(egui::IconData {
        rgba: ICON_64_RGBA.to_vec(),
        width: 64,
        height: 64,
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("PRUNE — Safe Windows Storage Analyzer")
            .with_icon(icon)
            .with_inner_size([800.0, 800.0])
            .with_min_inner_size([600.0, 500.0]),
        ..Default::default()
    };

    eframe::run_native(
        "PRUNE",
        options,
        Box::new(|cc| Ok(Box::new(PruneApp::new(cc)))),
    )
}
