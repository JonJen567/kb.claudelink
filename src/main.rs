#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod look;
mod session;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(concat!("Claude Link ", env!("CARGO_PKG_VERSION")))
            .with_inner_size([1000.0, 700.0])
            .with_min_inner_size([760.0, 520.0])
            .with_icon(look::icon()),
        ..Default::default()
    };
    eframe::run_native("Claude Link", options, Box::new(|context| Ok(Box::new(app::App::new(&context.egui_ctx)?))))
}
