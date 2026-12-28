//! The zipit window: connects the page in `ui` with everything that happens in Rust.
// No console window behind the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser;
mod changes;
mod defaults;
mod gather;
mod jobs;
mod looks;
mod options;
mod picks;
mod session;
mod settings;
mod several;
mod start;
mod view;
mod words;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tauri::ipc::Channel;
use tauri::{
    DragDropEvent, Manager, RunEvent, State, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_dialog::{DialogExt, FilePath};

use gather::Gathering;
use looks::Looks;
use options::{About, Choices, Problems, Type};
use session::{Choice, Dest, Packing, Pick, Session, ToPage};
use settings::{Settings, Theme};
use start::Start;
use view::Row;
use zipit_core::PackKind;

type Page = Arc<Mutex<Option<Channel<ToPage>>>>;

struct App {
    session: Session,
    page: Page,
    /// What zipit was started for, until the page is ready, and who else was started.
    start: Mutex<Option<(Start, Option<Gathering>)>>,
    settings_folder: PathBuf,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The page is ready and wants to know what to show.
#[tauri::command]
fn hello(app: State<App>, page: Channel<ToPage>) {
    *lock(&app.page) = Some(page);
    match lock(&app.start).take() {
        None => app.session.begin(Start::Empty),
        Some((start, None)) => app.session.begin(start),
        Some((mut start, Some(gathering))) => app.session.begin_with(move || {
            if let Some((_, paths)) = start.selected() {
                *paths = gathering.all(Duration::from_millis(500));
            }
            start
        }),
    }
}

#[tauri::command(async)]
fn browse_files(app: State<App>, window: WebviewWindow) {
    let files = window.dialog().file().set_parent(&window).blocking_pick_files();
    open(&app, files.unwrap_or_default());
}

#[tauri::command(async)]
fn browse_folder(app: State<App>, window: WebviewWindow) {
    let folder = window.dialog().file().set_parent(&window).blocking_pick_folder();
    open(&app, folder.into_iter().collect());
}

fn open(app: &App, chosen: Vec<FilePath>) {
    let paths: Vec<_> = chosen.into_iter().filter_map(|path| path.into_path().ok()).collect();
    if !paths.is_empty() {
        app.session.open(paths);
    }
}

#[tauri::command(async)]
fn change_dest(app: State<App>, window: WebviewWindow) {
    let dialog = window.dialog().file().set_parent(&window);
    let chosen = match app.session.dest() {
        None => return,
        Some(Dest::Archive(path)) => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let mut dialog = dialog.set_file_name(name);
            // Windows would add only the last part of `.tar.gz`.
            let is_program = path.extension().is_some_and(|ending| ending == "exe");
            let kind = PackKind::from_name(&path).map(PackKind::ending);
            if let Some(ending) = if is_program { Some("exe") } else { kind }
                && !ending.contains('.')
            {
                dialog = dialog.add_filter(format!(".{ending} archive"), &[ending]);
            }
            dialog.set_directory(path.parent().unwrap_or(&path)).blocking_save_file()
        }
        Some(Dest::Folder(path)) => {
            let existing = path.ancestors().find(|folder| folder.is_dir()).unwrap_or(&path);
            dialog.set_directory(existing).blocking_pick_folder()
        }
    };
    if let Some(path) = chosen.and_then(|path| path.into_path().ok()) {
        app.session.set_dest(path);
    }
}

#[tauri::command(async)]
fn rows(app: State<App>, folder: &str, from: usize) -> Vec<Row> {
    app.session.rows(folder, from)
}

#[tauri::command]
fn go(app: State<App>, packing: Packing, password: Option<String>) {
    app.session.go(packing, password);
}

#[tauri::command]
fn about_type(kind: Type) -> About {
    kind.about()
}

/// Uses these options for the new archive, or tells what is wrong with them.
#[tauri::command]
fn use_options(app: State<App>, choices: Choices) -> Problems {
    app.session.use_options(choices)
}

/// Returns what can be done then.
#[tauri::command(async)]
fn pick(app: State<App>, path: &str, on: bool) -> Pick {
    app.session.pick(path, on)
}

// These return why it isn't possible, or nothing.

#[tauri::command(async)]
fn delete(app: State<App>, path: Option<&str>) -> String {
    app.session.delete(path)
}

#[tauri::command(async)]
fn rename(app: State<App>, path: &str, name: &str) -> String {
    app.session.rename(path, name)
}

/// Without a path, the last change is undone.
#[tauri::command(async)]
fn undo(app: State<App>, path: Option<&str>) -> String {
    app.session.undo(path)
}

#[tauri::command(async)]
fn discard(app: State<App>) {
    app.session.discard();
}

#[tauri::command(async)]
fn add(app: State<App>, window: WebviewWindow) {
    let files = window.dialog().file().set_parent(&window).blocking_pick_files();
    let files = files.unwrap_or_default().into_iter();
    let paths: Vec<_> = files.filter_map(|path| path.into_path().ok()).collect();
    if !paths.is_empty() {
        app.session.add(paths);
    }
}

/// Says whether this is a checksum of the file that is shown.
#[tauri::command]
fn compare(app: State<App>, text: &str) -> String {
    app.session.compare(text)
}

/// The answer to whether the changes should be saved before something else is done.
#[tauri::command]
fn leave(app: State<App>, window: WebviewWindow, save: bool, password: Option<String>) {
    app.session.leave(save, password, move || {
        // If this fails, the window is closing already.
        let _ = window.destroy();
    });
}

#[tauri::command]
fn view(app: State<App>, name: String, password: Option<String>) {
    app.session.view(name, password);
}

#[tauri::command]
fn test(app: State<App>, password: Option<String>) {
    app.session.test(password);
}

#[tauri::command]
fn answer(app: State<App>, choice: Choice) {
    app.session.answer(choice);
}

#[tauri::command]
fn tight(app: State<App>) {
    app.session.tight();
}

#[tauri::command]
fn back(app: State<App>) {
    app.session.back();
}

#[tauri::command]
fn home(app: State<App>) {
    app.session.home();
}

/// Shows the last result in Explorer. The page can't name any other file.
#[tauri::command(async)]
fn show_result(app: State<App>) -> Result<(), String> {
    let Some(path) = app.session.result() else { return Ok(()) };
    tauri_plugin_opener::reveal_item_in_dir(path).map_err(|e| e.to_string())
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum Installed {
    Licence,
    Notices,
}

/// Opens one of the texts installed beside the program. The page can't name any other file.
#[tauri::command(async)]
fn show_file(app: tauri::AppHandle, file: Installed) -> Result<(), String> {
    let name = match file {
        Installed::Licence => "LICENSE.txt",
        Installed::Notices => "THIRD-PARTY-NOTICES.html",
    };
    let path = app.path().resource_dir().map_err(|e| e.to_string())?.join(name);
    if !path.exists() {
        return Err(format!("{name} is missing"));
    }
    tauri_plugin_opener::open_path(path, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_theme(app: State<App>, window: WebviewWindow, theme: Theme) -> Result<(), String> {
    use_background(&window, theme);
    Settings::change(&app.settings_folder, |settings| settings.theme = theme)
        .map_err(|e| format!("The theme couldn't be saved: {}", words::plain(&e.to_string())))
}

/// The user wants to choose zipit as the default app, or doesn't want to be asked again.
#[tauri::command]
fn default_app(app: State<App>, choose: bool) -> Result<(), String> {
    if choose {
        // If this fails, nothing was chosen, and the question has to come again.
        open_in_windows(&defaults::page(defaults::app_id().as_deref()))?;
    }
    app.session.asked();
    // If this can't be saved, the question comes once more. That is no reason to complain.
    let _ = Settings::change(&app.settings_folder, |settings| settings.asked = true);
    Ok(())
}

#[tauri::command]
fn minimize(window: WebviewWindow) -> tauri::Result<()> {
    window.minimize()
}

#[tauri::command]
fn close(window: WebviewWindow) -> tauri::Result<()> {
    window.close()
}

#[tauri::command]
fn stop_and_close(app: State<App>, window: WebviewWindow) {
    app.session.stop_and(move || {
        // If this fails, the window is closing already.
        let _ = window.destroy();
    });
}

/// Seen for a moment before the page is drawn, and at the edges while resizing.
fn use_background(window: &WebviewWindow, theme: Theme) {
    let dark = window.theme().is_ok_and(|theme| theme == tauri::Theme::Dark);
    let [r, g, b] = theme.background(dark);
    // Only cosmetic.
    let _ = window.set_background_color(Some((r, g, b).into()));
}

fn heard(window: &tauri::Window, event: &WindowEvent) {
    let Some(app) = window.try_state::<App>() else { return };
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            if !app.session.may_close() {
                api.prevent_close();
                // The question can't be seen otherwise. Nothing is lost if this fails.
                let _ = window.unminimize().and_then(|()| window.set_focus());
            }
        }
        WindowEvent::DragDrop(DragDropEvent::Enter { .. }) => app.session.hover(true),
        WindowEvent::DragDrop(DragDropEvent::Leave) => app.session.hover(false),
        WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
            app.session.hover(false);
            if !paths.is_empty() {
                app.session.dropped(paths.clone());
            }
        }
        _ => {}
    }
}

fn set_up(
    app: &mut tauri::App,
    start: Start,
    gathering: Option<Gathering>,
) -> Result<(), Box<dyn std::error::Error>> {
    let settings_folder = match test_settings() {
        Some(folder) => folder,
        None => app.path().data_dir()?.join("zipit"),
    };
    let Settings { theme, asked } = Settings::load(&settings_folder);
    let installed = match test_settings() {
        Some(folder) => folder.join("installed").exists(),
        None => defaults::registered(),
    };
    let page = Page::default();
    let to_page = page.clone();
    let send = move |message| {
        if let Some(page) = &*lock(&to_page) {
            // Fails only if the window is gone.
            let _ = page.send(message);
        }
    };
    let looks = test_settings().unwrap_or_else(std::env::temp_dir).join("zipit-looks");
    let session = Session::new(
        send,
        show_in_its_app,
        Looks::new(looks.clone()),
        installed && !asked,
        jobs::Pretend::from_environment(),
    );
    std::thread::spawn(move || looks::clean_old(&looks));
    let start = Mutex::new(Some((start, gathering)));
    app.manage(App { session, page, start, settings_folder });

    let config = app.config().app.windows.first().ok_or("no window is configured")?.clone();
    let mut window = WebviewWindowBuilder::from_config(app.handle(), &config)?
        .with_environment(browser::offline(&app.path().app_local_data_dir()?)?)
        .initialization_script(format!(
            "window.zipitTheme = {}; window.zipitVersion = {:?};",
            serde_json::to_string(&theme)?,
            env!("CARGO_PKG_VERSION")
        ))
        .visible(false);
    if test_settings().is_some() {
        window = window.focused(false).position(-4000.0, 0.0);
    }
    let window = window.build()?;
    use_background(&window, theme);
    window.show()?;
    Ok(())
}

/// Opens a file from an archive in the app it belongs to.
fn show_in_its_app(path: &Path) -> Result<(), String> {
    open_in_windows(&path.display().to_string())
}

/// Opens a file or an address like the Run window does. Tests only note it.
fn open_in_windows(what: &str) -> Result<(), String> {
    if let Some(folder) = test_settings() {
        return std::fs::write(folder.join("shown"), what).map_err(|e| e.to_string());
    }
    // `open_path` would first look for a file with the name of the address.
    tauri_plugin_opener::open_url(what, None::<&str>).map_err(|e| e.to_string())
}

/// Tests must not change the user's settings or cover their screen.
fn test_settings() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        std::env::var_os("ZIPIT_SETTINGS").map(PathBuf::from)
    } else {
        None
    }
}

fn main() {
    let mut start = start::parse(std::env::args_os().skip(1));
    let mut gathering = None;
    if let Some((entry, paths)) = start.selected() {
        let folder = test_settings().unwrap_or_else(std::env::temp_dir).join("zipit-selected");
        match Gathering::join(&folder.join(entry), paths) {
            Ok(None) => return, // the window of another process shows them
            Ok(first) => gathering = first,
            Err(_) => {} // better one window for each than none
        }
    }
    if browser::is_missing() {
        browser::say_missing();
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            hello,
            browse_files,
            browse_folder,
            change_dest,
            rows,
            go,
            about_type,
            use_options,
            pick,
            delete,
            rename,
            undo,
            discard,
            add,
            leave,
            compare,
            view,
            test,
            answer,
            tight,
            back,
            home,
            show_result,
            set_theme,
            default_app,
            show_file,
            minimize,
            close,
            stop_and_close
        ])
        .on_window_event(heard)
        .setup(move |app| set_up(app, start, gathering))
        .build(tauri::generate_context!())
        .expect("the window could not be opened")
        .run(|app, event| {
            if let (RunEvent::Exit, Some(app)) = (event, app.try_state::<App>()) {
                app.session.clean_up();
            }
        });
}
