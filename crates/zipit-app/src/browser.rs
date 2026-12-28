//! Starts the browser component that draws the window, so that it never connects to anything.

use std::path::Path;
use std::ptr;
use std::sync::mpsc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2Environment,
    ICoreWebView2EnvironmentOptions,
};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2EnvironmentCompletedHandler, Error,
    wait_with_pump,
};
use windows_core::{HSTRING, PCWSTR};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

/// By itself it asks Microsoft for settings, tries encrypted DNS and looks for a proxy. The
/// last line is a second lock, because it leaves no name that could be found. The features
/// that start with "ms" are the ones Tauri turns off, which it doesn't do if there are other
/// options.
const OFFLINE: &str = "\
    --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,DnsOverHttpsUpgrade,AsyncDns \
    --disable-background-networking --disable-component-update --disable-domain-reliability \
    --disable-sync --no-pings --no-proxy-server \
    --host-resolver-rules=\"MAP * ~NOTFOUND\"";

/// More options and another folder, only for tests. Windows has variables of its own for that,
/// but the component ignores them if the program runs as administrator.
fn for_tests() -> (Option<String>, Option<std::path::PathBuf>) {
    if !cfg!(debug_assertions) {
        return (None, None);
    }
    let folder = std::env::var_os("ZIPIT_TEST_BROWSER_FOLDER").map(Into::into);
    (std::env::var("ZIPIT_TEST_BROWSER").ok(), folder)
}

/// `folder` is for its cache. Waits until the component is ready, as Tauri itself would.
pub fn offline(folder: &Path) -> Result<ICoreWebView2Environment, Error> {
    let (more, other) = for_tests();
    let folder = other.as_deref().unwrap_or(folder);
    let (ready, wait) = mpsc::channel();
    let options = CoreWebView2EnvironmentOptions::default();
    let done =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |code, found| {
            // Nobody waits any more if starting it has failed.
            let _ = ready.send(code.map(|()| found));
            Ok(())
        }));
    // SAFETY: The window needs this on its thread anyway. If it fails, so does the next call.
    unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    // SAFETY: Nothing else uses `options` yet, and all arguments outlive the call.
    unsafe {
        options.set_additional_browser_arguments(match more {
            Some(more) => format!("{OFFLINE} {more}"),
            None => OFFLINE.to_owned(),
        });
        // Else a crash would be reported to Microsoft. The reports stay in the cache.
        options.set_is_custom_crash_reporting_enabled(true);
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(folder),
            &ICoreWebView2EnvironmentOptions::from(options),
            &done,
        )?;
    }
    wait_with_pump(wait)??.ok_or(Error::SendError)
}
