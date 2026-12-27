#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod views;

use std::path::PathBuf;

use eframe::egui;

const NOTO_SANS_REGULAR: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");

fn configure_vietnamese_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "noto_sans_vi".to_owned(),
        egui::FontData::from_static(NOTO_SANS_REGULAR),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "noto_sans_vi".to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("noto_sans_vi".to_owned());
    ctx.set_fonts(fonts);
}

fn main() -> eframe::Result<()> {
    // `translate_x_gui.exe file.pdf` (also what Windows does when a PDF is dropped on the .exe).
    let initial_pdf = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 860.0])
            .with_min_inner_size([1000.0, 620.0])
            .with_drag_and_drop(true)
            .with_title("Translate_X — Dịch PDF Giữ Bố Cục"),
        ..Default::default()
    };
    eframe::run_native(
        "Translate_X",
        options,
        Box::new(|cc| {
            configure_vietnamese_fonts(&cc.egui_ctx);
            Ok(Box::new(app::TranslateXApp::new(&cc.egui_ctx, initial_pdf)))
        }),
    )
}
