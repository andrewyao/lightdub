use std::path::PathBuf;
use std::process::ExitCode;

use lightdub::app::App;

fn main() -> ExitCode {
    // `lightdub <project-folder>` opens a saved project straight into review.
    let open = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("lightdub")
            .with_inner_size([1280.0, 820.0]),
        ..Default::default()
    };
    match eframe::run_native("lightdub", options, Box::new(|cc| Ok(Box::new(App::new(cc, open))))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lightdub: {e}");
            ExitCode::FAILURE
        }
    }
}
