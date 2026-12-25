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
                    "usb-toolkit is already open or cannot use its data folder ({error}). Close the other window and open it again."
                )),
                _ => App::Blocked(
                    "Windows did not report the user data folder (LOCALAPPDATA). Sign out of Windows, sign in and try again."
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
