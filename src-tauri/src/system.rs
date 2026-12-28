//! What StormBox asks of the system: opening links and files in other apps, notifications and the
//! "downloaded" mark. On macOS through the system frameworks, not through command line tools, which
//! the App Sandbox may refuse to start.

use crate::{err, CmdResult};
use std::path::Path;

/// Opens a web address in the default browser.
pub fn open_url(url: &str) -> CmdResult<()> {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSString, NSURL};
        let url = NSURL::URLWithString(&NSString::from_str(url)).ok_or("nieprawidłowy adres")?;
        mac::open(&url)
    }
    #[cfg(target_os = "windows")]
    let started = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let started = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(not(target_os = "macos"))]
    started.map(|_| ()).map_err(err)
}

/// Opens a file in the default app for its type.
pub fn open_file(path: &Path) -> CmdResult<()> {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSString, NSURL};
        let path = path.to_str().ok_or("nieobsługiwana ścieżka pliku")?;
        mac::open(&NSURL::fileURLWithPath(&NSString::from_str(path)))
    }
    #[cfg(not(target_os = "macos"))]
    std::process::Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(err)
}

/// Marks a file as downloaded from the internet, so Gatekeeper checks it before it can run. In the
/// sandbox macOS marks every file StormBox writes by itself and refuses this call.
#[cfg(target_os = "macos")]
pub fn quarantine(path: &Path) {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let value = format!("0081;{secs:x};StormBOX;");
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    // Safety: both strings end with NUL and the value is `value.len()` bytes long.
    unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        );
    }
}

#[cfg(target_os = "macos")]
pub fn notify(_app: &tauri::AppHandle, title: &str, body: &str, sound: bool) -> CmdResult<()> {
    if mac::in_bundle() {
        mac::notify(title, body, sound);
        return Ok(());
    }
    // `tauri dev` runs the bare program, for which the notification framework only raises an
    // exception. Release builds always run from StormBox.app.
    if cfg!(debug_assertions) {
        return std::process::Command::new("/usr/bin/osascript")
            .args(["-e", "on run argv"])
            .args([
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
            ])
            .args(["-e", "end run", "--", title, body])
            .spawn()
            .map(|_| ())
            .map_err(err);
    }
    Err("powiadomienia działają tylko w StormBOX.app".into())
}

/// Shows `n` on the app icon; zero removes the number.
pub fn badge(window: &tauri::WebviewWindow, n: i64) -> CmdResult<()> {
    let set = |w: &tauri::WebviewWindow, n: i64| w.set_badge_count((n > 0).then_some(n));
    #[cfg(target_os = "macos")]
    if mac::in_bundle() {
        use std::sync::atomic::{AtomicI64, Ordering};
        // The answer to the permission question can come after the number has changed.
        static LATEST: AtomicI64 = AtomicI64::new(0);
        LATEST.store(n, Ordering::SeqCst);
        if n > 0 {
            let window = window.clone();
            mac::allow_badge(move || {
                if let Err(e) = set(&window, LATEST.load(Ordering::SeqCst)) {
                    eprintln!("StormBOX: liczba na ikonie: {e}");
                }
            });
        }
    }
    set(window, n).map_err(err)
}

#[cfg(not(target_os = "macos"))]
pub fn notify(app: &tauri::AppHandle, title: &str, body: &str, sound: bool) -> CmdResult<()> {
    use tauri_plugin_notification::NotificationExt;
    let mut n = app.notification().builder().title(title).body(body);
    if sound {
        n = n.sound("default");
    }
    n.show().map_err(err)
}

#[cfg(target_os = "macos")]
mod mac {
    use crate::CmdResult;
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSError, NSString, NSURL};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest,
        UNNotificationSound, UNUserNotificationCenter,
    };

    pub fn open(url: &NSURL) -> CmdResult<()> {
        if NSWorkspace::sharedWorkspace().openURL(url) {
            Ok(())
        } else {
            Err("macOS nie znalazł programu, który może to otworzyć".into())
        }
    }

    pub fn in_bundle() -> bool {
        NSBundle::mainBundle()
            .bundlePath()
            .to_string()
            .ends_with(".app")
    }

    fn log(what: &str, error: *mut NSError) {
        // Safety: null, or an error object that lives for as long as the callback runs.
        if let Some(e) = unsafe { error.as_ref() } {
            eprintln!("StormBOX: {what}: {}", e.localizedDescription());
        }
    }

    /// Everything StormBOX uses. macOS hides the number on the Dock icon of an app that asked
    /// for notifications without `Badge`.
    fn permissions() -> UNAuthorizationOptions {
        UNAuthorizationOptions::Alert
            | UNAuthorizationOptions::Sound
            | UNAuthorizationOptions::Badge
    }

    /// Asks for permission the first time, then calls `done` if it was given.
    pub fn allow_badge(done: impl Fn() + Send + 'static) {
        let answered = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            log("zgoda na liczbę na ikonie", error);
            if granted.as_bool() {
                done();
            }
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(permissions(), &answered);
    }

    /// Asks for permission the first time (macOS remembers the answer), then shows the message.
    pub fn notify(title: &str, body: &str, sound: bool) {
        let (title, body) = (title.to_owned(), body.to_owned());
        let answered = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            log("zgoda na powiadomienia", error);
            if !granted.as_bool() {
                return;
            }
            let content = UNMutableNotificationContent::new();
            content.setTitle(&NSString::from_str(&title));
            content.setBody(&NSString::from_str(&body));
            if sound {
                content.setSound(Some(&UNNotificationSound::defaultSound()));
            }
            // A new identifier each time: the same one would replace the previous notification.
            let id = objc2_foundation::NSUUID::UUID().UUIDString();
            let request =
                UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
            let added = RcBlock::new(|error: *mut NSError| log("powiadomienie", error));
            UNUserNotificationCenter::currentNotificationCenter()
                .addNotificationRequest_withCompletionHandler(&request, Some(&added));
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(permissions(), &answered);
    }
}
