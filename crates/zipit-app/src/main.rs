//! The zipit window.
// No console window behind the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod jobs;
mod session;
mod settings;
mod start;
mod view;
mod words;

fn main() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("the window could not be opened");
}
