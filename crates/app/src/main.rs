//! Placeholder window; the real app arrives in milestone 3.

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([480.0, 240.0]),
        ..Default::default()
    };
    eframe::run_ui_native("Headshot Studio", options, |ui, _frame| {
        eframe::egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Headshot Studio");
            ui.label("The engine works from the CLI for now. The app arrives in milestone 3.");
            ui.label(format!(
                "Model path: {}",
                headshot_core::default_model_path().display()
            ));
        });
    })
}
