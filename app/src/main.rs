#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod clip_editor;
#[cfg(windows)]
mod clip_transfer;
#[cfg(windows)]
mod data_directory;
#[cfg(windows)]
mod description_window;
#[cfg(windows)]
mod history_key;
#[cfg(windows)]
mod language;
#[cfg(windows)]
mod legacy_import;
#[cfg(windows)]
mod log;
#[cfg(windows)]
mod options;
#[cfg(windows)]
mod paste;
#[cfg(windows)]
mod paste_input;
#[cfg(windows)]
mod popup;
#[cfg(windows)]
mod preview;
#[cfg(windows)]
mod qr;
#[cfg(windows)]
mod rich_view;
#[cfg(windows)]
mod selection;
#[cfg(windows)]
mod stats;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod update_check;
#[cfg(windows)]
mod win32;

#[cfg(windows)]
fn main() {
    if let Some(success) = paste_input::run_helper() {
        std::process::exit(if success { 0 } else { 1 });
    }
    popup::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Ditto Quick Paste runs on Windows.");
}
