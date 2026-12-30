use std::time::SystemTime;

use eframe::egui::{
    self, Align, Button, Color32, ComboBox, Frame, Layout, ProgressBar, RichText, ScrollArea,
    TextEdit, Ui, vec2,
};

use crate::{
    drives::Drive,
    engine::{Phase, Progress, Status},
    error::{Error, size_text},
    rst,
    session::{Activity, ImportStep, Pick, ReleaseFiles, Row, Session},
    starter::Group,
    version,
};

const VERSION_WIDTH: f32 = 190.0;
const STATUS_WIDTH: f32 = 230.0;
const ACTION_WIDTH: f32 = 150.0;
const SEARCH_HEIGHT: f32 = 200.0;

pub enum App {
    Ready { session: Box<Session>, view: View },
    Blocked(String),
}

/// What the user is doing in the window and the session does not need to know.
#[derive(Default)]
pub struct View {
    query: String,
    repository: String,
    confirming: Option<Confirmation>,
}

#[derive(Clone, PartialEq, Eq)]
enum Confirmation {
    Replace(String),
    Restore(String),
}

impl App {
    pub fn new(session: Session) -> Self {
        Self::Ready { session: Box::new(session), view: View::default() }
    }
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Self::Ready { session, .. } = self {
            session.process_events();
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        match self {
            Self::Ready { session, view } => show(session, view, ui),
            Self::Blocked(message) => {
                egui::CentralPanel::default().show(ui, |ui| ui.label(message.as_str()));
            }
        }
    }
}

fn show(session: &mut Session, view: &mut View, ui: &mut Ui) {
    egui::Panel::top("source").show(ui, |ui| {
        ui.add_space(6.0);
        show_drive(session, ui);
        show_index(session, ui);
        ui.add_space(6.0);
    });
    egui::Panel::bottom("actions").show(ui, |ui| {
        ui.add_space(6.0);
        show_actions(session, ui);
        ui.add_space(6.0);
    });
    egui::CentralPanel::default().show(ui, |ui| {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            show_search(session, &mut view.query, ui);
            show_local_buttons(session, ui);
            show_repository(session, &mut view.repository, ui);
            for group in Group::ALL {
                show_group(session, view, group, ui);
            }
        });
    });
}

fn show_drive(session: &mut Session, ui: &mut Ui) {
    let mut chosen = None;
    ui.horizontal(|ui| {
        let label = ui.label("USB");
        let text = match session.drive() {
            Some(drive) => describe(drive),
            None if session.drives().is_empty() => "Connect a USB drive".into(),
            None => "Choose a USB drive".into(),
        };
        ui.add_enabled_ui(!session.is_busy() && !session.drives().is_empty(), |ui| {
            ComboBox::from_id_salt("drive")
                .selected_text(text)
                .width(ui.available_width() - ACTION_WIDTH)
                .truncate()
                .show_ui(ui, |ui| {
                    for drive in session.drives() {
                        let is_current =
                            session.drive().is_some_and(|current| current.is_same_volume(drive));
                        if ui.selectable_label(is_current, describe(drive)).clicked() {
                            chosen = Some(drive.clone());
                        }
                    }
                })
                .response
                .labelled_by(label.id);
        });
        let can_inspect = session.drive().is_some() && !session.is_busy();
        if ui.add_enabled(can_inspect, Button::new("Check again")).clicked() {
            session.inspect();
        }
    });
    if let Some(drive) = chosen {
        session.select_drive(drive);
    }
    let error = session
        .usb_error()
        .map(|error| (error.to_string(), matches!(error, Error::DamagedState(_))));
    if let Some((message, is_damaged)) = error {
        show_error(&message, ui);
        if is_damaged && ui.button("Rebuild registry").clicked() {
            session.rebuild_state();
        }
    }
}

fn describe(drive: &Drive) -> String {
    let (free, total) = (size_text(drive.free), size_text(drive.total));
    format!("{} · {} · {free} free of {total}", drive.name(), drive.file_system)
}

fn show_index(session: &mut Session, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        let checked_at = session.catalog().map(|catalog| catalog.checked_at);
        ui.label(match checked_at {
            Some(checked_at) => format!("Program index checked {}.", age(checked_at)),
            None if session.is_refreshing() => "Downloading the program index…".into(),
            None => "No program index.".into(),
        });
        if ui.add_enabled(!session.is_refreshing(), Button::new("Refresh index")).clicked() {
            session.refresh_index();
        }
        if session.is_refreshing() {
            ui.spinner();
        }
    });
    if let Some(error) = session.index_error() {
        let suffix = if session.catalog().is_some() { " The last saved one is used." } else { "" };
        show_error(&format!("The index was not fully refreshed. {error}{suffix}"), ui);
    }
}

fn age(checked_at: Option<SystemTime>) -> String {
    let Some(elapsed) = checked_at.and_then(|time| time.elapsed().ok()) else {
        return "at an unknown date".into();
    };
    let minutes = elapsed.as_secs() / 60;
    match (minutes, minutes / 60, minutes / 60 / 24) {
        (0, ..) => "just now".into(),
        (_, 0, _) => format!("{minutes} min ago"),
        (_, hours, 0) => format!("{hours} h ago"),
        (.., 1) => "1 day ago".into(),
        (.., days) => format!("{days} days ago"),
    }
}

fn show_actions(session: &mut Session, ui: &mut Ui) {
    for notice in session.notices() {
        ui.label(notice);
    }
    let unfinished = if session.is_busy() { 0 } else { session.programs_to_resume().len() };
    if unfinished > 0 {
        ui.label(
            "The USB drive was removed before the operation finished. Press “Resume” to continue.",
        );
    }
    ui.horizontal(|ui| {
        if unfinished > 0
            && ui
                .button(format!("Resume ({unfinished})"))
                .on_hover_text("Continues with the programs that were not finished")
                .clicked()
        {
            session.resume();
        }
        let (missing, outdated) =
            (session.programs_to_apply().len(), session.programs_to_update().len());
        let is_ready = !session.is_busy();
        let apply = Button::new(format!("Apply selection ({missing})"));
        if ui
            .add_enabled(is_ready && missing > 0, apply)
            .on_hover_text(
                "Copies the selected programs that are missing and repairs the modified ones",
            )
            .clicked()
        {
            session.apply();
        }
        let update = Button::new(format!("Update all ({outdated})"));
        if ui
            .add_enabled(is_ready && outdated > 0, update)
            .on_hover_text("Updates every outdated program on the USB drive")
            .clicked()
        {
            session.update_all();
        }
        if session.is_busy() {
            ui.spinner();
            if session.is_cancelling() {
                ui.label("Cancelling…");
            } else {
                if session.is_inspecting() {
                    ui.label("Checking the files on the USB drive…");
                }
                if ui.button("Cancel").clicked() {
                    session.cancel();
                }
            }
        }
    });
}

fn show_search(session: &mut Session, query: &mut String, ui: &mut Ui) {
    ui.horizontal(|ui| {
        let label = ui.label("Add program");
        let hint = "Search the whole index by name or ID";
        ui.add(TextEdit::singleline(query).hint_text(hint).desired_width(f32::INFINITY))
            .labelled_by(label.id);
    });
    if query.trim().is_empty() {
        return;
    }
    let mut added = None;
    Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let results = session.search(query);
        if results.is_empty() {
            ui.label(if session.catalog().is_some() {
                "No program matches. Try another word."
            } else {
                "There is no index to search yet. Connect to the internet and refresh it."
            });
        }
        ScrollArea::vertical().max_height(SEARCH_HEIGHT).id_salt("results").show(ui, |ui| {
            for package in results {
                ui.horizontal(|ui| {
                    if session.is_listed(&package.id) {
                        ui.add_enabled(false, Button::new("Added"));
                    } else {
                        let button = ui.button("Add");
                        let name = format!("Add {}", package.name);
                        if button.accessible_name(name).clicked() {
                            added = Some((package.id.clone(), package.name.clone()));
                        }
                    }
                    ui.label(&package.name);
                    ui.weak(format!("{} · {}", package.id, package.version));
                });
            }
        });
    });
    if let Some((id, name)) = added {
        session.add_program(&id, &name);
    }
}

fn show_local_buttons(session: &mut Session, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label("Add from this PC");
        let hint = "It is copied to Tools\\Custom, and “Update all” copies its changes";
        for (text, what) in [("File…", Pick::File), ("Folder…", Pick::Folder)] {
            let button = ui.add_enabled(!session.is_picking(), Button::new(text));
            if button.on_hover_text(hint).clicked() {
                session.pick(what);
            }
        }
    });
}

fn show_repository(session: &mut Session, repository: &mut String, ui: &mut Ui) {
    ui.horizontal(|ui| {
        let label = ui.label("Add from GitHub");
        let hint = "owner/repo or its address";
        let field = TextEdit::singleline(repository)
            .hint_text(hint)
            .desired_width(ui.available_width() - ACTION_WIDTH);
        let response = ui.add(field).labelled_by(label.id);
        let is_confirmed =
            response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        let button = ui.add_enabled(!repository.trim().is_empty(), Button::new("Add release"));
        let is_clicked =
            button.on_hover_text("Its latest stable release is copied to Tools\\Custom").clicked();
        if (is_clicked || is_confirmed)
            && !repository.trim().is_empty()
            && session.add_github(repository)
        {
            repository.clear();
        }
    });
}

fn show_group(session: &mut Session, view: &mut View, group: Group, ui: &mut Ui) {
    let rows = session.rows(group);
    if rows.is_empty() && group != Group::Drivers {
        return;
    }
    ui.add_space(10.0);
    ui.heading(match group {
        Group::Diagnostics => "Diagnostics",
        Group::Drivers => "Drivers",
        Group::Essentials => "Essentials",
        Group::Custom => "Custom",
    });
    for row in rows {
        ui.separator();
        show_row(session, view, &row, ui);
    }
    if group == Group::Drivers {
        ui.separator();
        show_import(session, ui);
    }
}

fn show_import(session: &mut Session, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Intel RST drivers for “Load driver” in Windows Setup");
        let page = ui.button("All Intel RST downloads");
        if page.on_hover_text(rst::DOWNLOAD_PAGE).clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(rst::DOWNLOAD_PAGE));
        }
        let can_import = session.import().step.is_none() && !session.is_picking();
        let import = ui.add_enabled(can_import, Button::new("Import SetupRST.exe…"));
        let hint = "One or several files that you downloaded from Intel";
        if import.on_hover_text(hint).clicked() {
            session.pick(Pick::IntelSetups);
        }
    });
    ui.label(
        "Intel does not let this app download them or know whether there is a newer version. Each button opens the page of Intel in your browser: download SetupRST.exe there and then import it.",
    );
    for known in &rst::BRANCHES {
        ui.horizontal_wrapped(|ui| {
            let button = ui.button(format!("Download {}.x", known.major));
            if button.on_hover_text(known.page).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(known.page));
            }
            ui.label(known.compatible);
            if let Some(version) = session.imported_version(known.major) {
                ui.weak(format!("{version} imported"));
            }
        });
    }
    for error in &session.import().errors {
        show_error(error, ui);
    }
    show_import_step(session, ui);
}

fn show_import_step(session: &mut Session, ui: &mut Ui) {
    let import = session.import();
    let is_cancelling = import.is_cancelling;
    if let Some(step) = import.step.clone() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(match step {
                _ if is_cancelling => {
                    "Cancelling… If the Intel setup already started, it keeps running until it ends.".into()
                }
                ImportStep::Checking => "Checking the signature…".into(),
                ImportStep::Extracting(version) => {
                    format!("Extracting the drivers of {version}. Accept the Windows prompt…")
                }
            });
            if !is_cancelling && ui.button("Cancel import").clicked() {
                session.cancel_import();
            }
        });
        return;
    }
    if import.setups.is_empty() {
        return;
    }
    ui.label("These are Intel RST setups signed by Intel:");
    for setup in &import.setups {
        let name = setup.path.file_name().unwrap_or_default().to_string_lossy();
        ui.label(format!("{name}, version {}", setup.version));
    }
    ui.label(
        "To extract the drivers, each one has to run and Windows will ask for administrator permission. The app asks the setup only to extract, not to install.",
    );
    ui.horizontal(|ui| {
        if ui.button("Extract drivers").clicked() {
            session.import_setups();
        }
        if ui.button("Do not extract").clicked() {
            session.discard_setups();
        }
    });
}

fn show_row(session: &mut Session, view: &mut View, row: &Row, ui: &mut Ui) {
    let height = ui.spacing().interact_size.y;
    let fixed = VERSION_WIDTH + STATUS_WIDTH + ACTION_WIDTH + 3.0 * ui.spacing().item_spacing.x;
    let name_width = (ui.available_width() - fixed).max(120.0);
    let cell = Layout::left_to_right(Align::Center);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(name_width, height), cell, |ui| {
            ui.set_min_width(name_width);
            show_name(session, row, ui);
        });
        ui.allocate_ui_with_layout(vec2(VERSION_WIDTH, height), cell, |ui| {
            ui.set_min_width(VERSION_WIDTH);
            ui.add(egui::Label::new(versions(row)).truncate());
        });
        ui.allocate_ui_with_layout(vec2(STATUS_WIDTH, height), cell, |ui| {
            ui.set_min_width(STATUS_WIDTH);
            show_status(row, ui);
        });
        show_row_action(session, view, row, ui);
    });
    for notice in &row.notices {
        ui.label(notice);
    }
    if let Some(files) = &row.release_files {
        show_release_files(session, row, files, ui);
    }
    if let Some(error) = &row.error {
        show_error(error, ui);
    }
    if row.needs_confirmation {
        show_changes(session, view, row, ui);
    }
}

fn show_release_files(session: &mut Session, row: &Row, files: &ReleaseFiles, ui: &mut Ui) {
    let mut chosen = None;
    ui.add_enabled_ui(!session.is_busy(), |ui| {
        ui.horizontal(|ui| {
            if files.names.len() > 1 || files.chosen.is_none() {
                let label = ui.label("File");
                ComboBox::from_id_salt(("file", &row.id))
                    .selected_text(files.chosen.as_deref().unwrap_or("Choose a file"))
                    .width(ui.available_width() - ACTION_WIDTH)
                    .truncate()
                    .show_ui(ui, |ui| {
                        for name in &files.names {
                            let is_chosen = files.chosen.as_ref() == Some(name);
                            if ui.selectable_label(is_chosen, name).clicked() {
                                chosen = Some(name.clone());
                            }
                        }
                    })
                    .response
                    .labelled_by(label.id);
            }
            if let Some(mut extract) = files.extract {
                let hint = "Copies what the ZIP file contains instead of the ZIP file";
                if ui.checkbox(&mut extract, "Extract").on_hover_text(hint).changed() {
                    session.set_extracted(&row.id, extract);
                }
            }
        });
    });
    if let Some(name) = chosen {
        session.choose_file(&row.id, &name);
    }
}

/// The user may have edited these files on the USB, so nothing replaces them without asking.
fn show_changes(session: &mut Session, view: &mut View, row: &Row, ui: &mut Ui) {
    let is_ready = !session.is_busy();
    let replace = Confirmation::Replace(row.id.clone());
    let restore = Confirmation::Restore(row.id.clone());
    let (question, action) = match &view.confirming {
        Some(current) if *current == replace => (
            "Replace it with the copy on this PC? The changes on the USB drive will be lost.",
            "Replace",
        ),
        Some(current) if *current == restore => {
            ("Restore the previous version? The changes on the USB drive will be lost.", "Restore")
        }
        _ => {
            ui.horizontal_wrapped(|ui| {
                ui.label("It was changed on the USB drive after it was copied.");
                let button = Button::new("Replace…");
                if row.is_listed && ui.add_enabled(is_ready, button).clicked() {
                    view.confirming = Some(replace);
                }
            });
            return;
        }
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(question);
        if ui.add_enabled(is_ready, Button::new(action)).clicked() {
            match view.confirming.take() {
                Some(Confirmation::Replace(id)) => session.replace_changes(&id),
                Some(Confirmation::Restore(id)) => session.roll_back(&id, true),
                None => {}
            }
        }
        if ui.button("Keep the changes").clicked() {
            view.confirming = None;
        }
    });
}

fn show_name(session: &mut Session, row: &Row, ui: &mut Ui) {
    if !row.is_listed {
        ui.add(egui::Label::new(&row.name).truncate())
            .on_hover_text("On the USB drive, but not in the selection on this PC");
        return;
    }
    let mut selected = row.selected;
    let checkbox = egui::Checkbox::new(&mut selected, row.name.as_str());
    if ui.add_enabled(!session.is_busy(), checkbox).on_hover_text(&row.id).changed() {
        session.set_selected(&row.id, selected);
    }
}

/// The drive was filled on another PC that imported a newer version of Intel RST.
fn has_newer_branch(row: &Row) -> bool {
    rst::branch_of(&row.id).is_some()
        && matches!((&row.installed, &row.latest), (Some(installed), Some(latest))
            if version::compare(installed, latest).is_gt())
}

fn versions(row: &Row) -> String {
    match (&row.installed, &row.latest) {
        (Some(installed), Some(latest)) if installed != latest && !has_newer_branch(row) => {
            format!("{installed} to {latest}")
        }
        (Some(version), _) | (None, Some(version)) => version.clone(),
        (None, None) => "—".into(),
    }
}

fn show_status(row: &Row, ui: &mut Ui) {
    let Colors { good, warning, error } = Colors::of(ui);
    match (row.activity, row.status) {
        (Some(Activity::Waiting), _) => _ = ui.label("Waiting"),
        (Some(Activity::Running(progress)), _) => show_progress(progress, ui),
        _ if row.error.is_some() => _ = ui.colored_label(error, "Error"),
        (_, None) => _ = ui.weak("—"),
        (_, Some(Status::NotInstalled)) => _ = ui.label("Not installed"),
        (_, Some(Status::UpToDate)) => _ = ui.colored_label(good, "Up to date"),
        (_, Some(Status::Imported)) => {
            ui.label("Last imported").on_hover_text(
                "It is the last version that you imported on this PC. Intel may have published a newer one.",
            );
        }
        (_, Some(Status::Outdated)) => _ = ui.colored_label(warning, "Outdated"),
        (_, Some(Status::Unknown)) if has_newer_branch(row) => {
            ui.label("Newer").on_hover_text(
                "The USB drive has a newer version than the one that you imported on this PC, so it is kept.",
            );
        }
        (_, Some(Status::Unknown)) => {
            ui.label("Unknown").on_hover_text(
                "The copy is intact, but the latest version is not known. Refresh the index or check that the original is available.",
            );
        }
        (_, Some(Status::Modified)) => {
            ui.colored_label(error, "Modified").on_hover_text(if has_newer_branch(row) {
                "Some file is missing or damaged, and this version is newer than the one that you imported on this PC. Import its SetupRST.exe or a newer one to repair it."
            } else if row.needs_confirmation {
                "Some file is missing, unreadable or not the one that was copied"
            } else {
                "The file is missing, unreadable or not the one that was copied. “Apply selection” replaces it."
            });
        }
    }
}

fn show_progress(progress: Progress, ui: &mut Ui) {
    let phase = match progress.phase {
        Phase::ReadingManifest => "Reading manifest",
        Phase::ReadingSource => "Reading files",
        Phase::Downloading => "Downloading",
        Phase::SavingPrevious => "Saving previous",
        Phase::Copying => "Copying",
        Phase::Verifying => "Verifying",
    };
    match progress.total {
        Some(total) if total > 0 => {
            let fraction = progress.done as f32 / total as f32;
            let text = format!("{phase} {:.0}%", fraction * 100.0);
            ui.add(ProgressBar::new(fraction).text(text).desired_width(STATUS_WIDTH));
        }
        _ => {
            ui.spinner();
            ui.label(if progress.done > 0 {
                format!("{phase} {}", size_text(progress.done))
            } else {
                format!("{phase}…")
            });
        }
    }
}

fn show_row_action(session: &mut Session, view: &mut View, row: &Row, ui: &mut Ui) {
    let is_ready = !session.is_busy();
    if let Some(previous) = &row.previous {
        let button = Button::new(format!("Restore {previous}")).truncate();
        if ui
            .add_enabled(is_ready, button)
            .on_hover_text("Copies the previous version saved on this PC to the USB drive")
            .clicked()
        {
            if row.needs_confirmation {
                view.confirming = Some(Confirmation::Restore(row.id.clone()));
            } else {
                session.roll_back(&row.id, false);
            }
        }
    } else if row.is_custom && row.installed.is_none() {
        let button = ui.add_enabled(is_ready, Button::new("Remove"));
        if button.accessible_name(format!("Remove {}", row.name)).clicked() {
            session.remove_program(&row.id);
        }
    }
}

fn show_error(message: &str, ui: &mut Ui) {
    ui.label(RichText::new(message).color(Colors::of(ui).error));
}

/// The default warning and error colors of egui are hard to read on a light background.
struct Colors {
    good: Color32,
    warning: Color32,
    error: Color32,
}

impl Colors {
    fn of(ui: &Ui) -> Self {
        if ui.visuals().dark_mode {
            Self {
                good: Color32::from_rgb(110, 205, 130),
                warning: Color32::from_rgb(255, 180, 80),
                error: Color32::from_rgb(255, 125, 125),
            }
        } else {
            Self {
                good: Color32::from_rgb(20, 110, 45),
                warning: Color32::from_rgb(145, 75, 0),
                error: Color32::from_rgb(180, 20, 20),
            }
        }
    }
}
