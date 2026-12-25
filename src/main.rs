#![windows_subsystem = "windows"]

use std::{
    env,
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use eframe::egui::ViewportBuilder;
use usb_toolkit::{
    app::App,
    session::{Session, Sources},
};

const TITLE: &str = "usb-toolkit";

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([960.0, 720.0])
            .with_min_inner_size([820.0, 480.0]),
        ..Default::default()
    };
    let folder = data_folder();
    let lock = folder.as_deref().map(lock);
    eframe::run_native(
        TITLE,
        options,
        Box::new(|context| {
            let ctx = context.egui_ctx.clone();
            let repaint = Arc::new(move || ctx.request_repaint());
            Ok(Box::new(match (&folder, &lock) {
                (Some(folder), Some(Ok(_))) => {
                    App::new(Session::start(folder, Sources::default(), repaint))
                }
                (_, Some(Err(error))) => App::Blocked(format!(
                    "usb-toolkit ya está abierta o no puede usar su carpeta de datos ({error}). Cierra la otra ventana y vuelve a abrirla."
                )),
                _ => App::Blocked(
                    "Windows no informó la carpeta de datos del usuario (LOCALAPPDATA). Reinicia la sesión de Windows e inténtalo de nuevo."
                        .into(),
                ),
            }))
        }),
    )
}

fn data_folder() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA").map(|folder| Path::new(&folder).join("usb-toolkit"))
}

/// Two windows writing to the same cache or USB would interfere with each other.
fn lock(folder: &Path) -> io::Result<File> {
    fs::create_dir_all(folder)?;
    OpenOptions::new().append(true).create(true).share_mode(0).open(folder.join("lock"))
}
