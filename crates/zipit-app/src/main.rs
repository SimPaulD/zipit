//! The zipit window: connects the page in `ui` with everything that happens in Rust.
// No console window behind the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod jobs;
mod session;
mod settings;
mod start;
mod view;
mod words;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tauri::ipc::Channel;
use tauri::{DragDropEvent, Manager, State, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::{DialogExt, FilePath};

use session::{Choice, Dest, Packing, Session, ToPage};
use settings::{Settings, Theme};
use start::Start;
use view::Row;

type Page = Arc<Mutex<Option<Channel<ToPage>>>>;

struct App {
    session: Session,
    page: Page,
    /// What zipit was started for, until the page is ready.
    start: Mutex<Option<Start>>,
    settings_folder: PathBuf,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The page is ready and wants to know what to show.
#[tauri::command]
fn hello(app: State<App>, page: Channel<ToPage>) {
    *lock(&app.page) = Some(page);
    let start = lock(&app.start).take();
    app.session.begin(start.unwrap_or(Start::Empty));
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
            let dialog = dialog.set_file_name(name).add_filter("zipit archive", &["zipit"]);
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
fn go(app: State<App>, packing: Packing) {
    app.session.go(packing);
}

#[tauri::command]
fn answer(app: State<App>, choice: Choice) {
    app.session.answer(choice);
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

#[tauri::command]
fn set_theme(app: State<App>, window: WebviewWindow, theme: Theme) -> Result<(), String> {
    use_background(&window, theme);
    Settings { theme }
        .save(&app.settings_folder)
        .map_err(|e| format!("The theme couldn't be saved: {}", words::plain(&e.to_string())))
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
                app.session.open(paths.clone());
            }
        }
        _ => {}
    }
}

fn set_up(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let settings_folder = match test_settings() {
        Some(folder) => folder,
        None => app.path().data_dir()?.join("zipit"),
    };
    let theme = Settings::load(&settings_folder).theme;
    let page = Page::default();
    let to_page = page.clone();
    let session = Session::new(move |message| {
        if let Some(page) = &*lock(&to_page) {
            // Fails only if the window is gone.
            let _ = page.send(message);
        }
    });
    let start = Mutex::new(Some(start::parse(std::env::args_os().skip(1))));
    app.manage(App { session, page, start, settings_folder });

    let config = app.config().app.windows.first().ok_or("no window is configured")?.clone();
    let mut window = WebviewWindowBuilder::from_config(app.handle(), &config)?
        .initialization_script(format!("window.zipitTheme = {}", serde_json::to_string(&theme)?))
        .visible(false);
    if test_settings().is_some() {
        window = window.focused(false).position(-4000.0, 0.0);
    }
    let window = window.build()?;
    use_background(&window, theme);
    window.show()?;
    Ok(())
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
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            hello,
            browse_files,
            browse_folder,
            change_dest,
            rows,
            go,
            answer,
            back,
            home,
            show_result,
            set_theme,
            minimize,
            close,
            stop_and_close
        ])
        .on_window_event(heard)
        .setup(set_up)
        .run(tauri::generate_context!())
        .expect("the window could not be opened");
}
