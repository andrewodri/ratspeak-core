//! Ratspeak Core, the network app. It shows the network, identity, hosting
//! and network settings as a client of the host, and owns the host process's
//! lifecycle. It never opens the database or runs the network itself.

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod alerts;
#[cfg(test)]
mod bundle;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod diagnostic_log;
mod file_export;
mod handoff;
#[cfg(target_os = "ios")]
mod haptics;
mod host_control;
mod login_item;
mod secret_clipboard;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tray;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tray_status;

use std::time::Duration;

use ratspeak_diagnostics::diagnostics_enabled;
use ratspeak_shell::{ClientKind, Shell, ShellError};
use serde_json::{json, Value};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri::webview::DownloadEvent;
use tauri::{Manager, State};

/// The shell's calls into the network service's binder need this process's
/// JavaVM, which Tauri does not set up here.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(
    vm: jni::JavaVM,
    _reserved: *mut std::ffi::c_void,
) -> jni::sys::jint {
    ratspeak_shell::android_host::set_java_vm(vm);
    jni::sys::JNI_VERSION_1_6
}

pub(crate) const PRODUCT_NAME: &str = "Ratspeak Core";

/// Secrets pass through this process; freed memory keeps none of them.
#[global_allocator]
static ALLOCATOR: ratspeak_shell::ZeroizingAllocator =
    ratspeak_shell::ZeroizingAllocator(std::alloc::System);

/// The window shows only the app's own document; links leave through `open_external_url`.
fn is_app_navigation(url: &tauri::Url) -> bool {
    // iOS opens Bluetooth settings only by navigating to `App-Prefs:` (`modals.js`).
    (cfg!(target_os = "ios") && url.scheme() == "app-prefs")
        || is_app_url(url, cfg!(any(target_os = "windows", target_os = "android")))
}

/// Tauri serves the app at `http://tauri.localhost` on Windows and Android, else at `tauri://localhost`.
fn is_app_url(url: &tauri::Url, http_origin: bool) -> bool {
    if url.scheme() == "blob" {
        // Downloads are object URLs the page made, so their origin is the app's.
        return tauri::Url::parse(url.path())
            .is_ok_and(|inner| inner.scheme() != "blob" && is_app_url(&inner, http_origin));
    }
    let (scheme, host) = if http_origin {
        ("http", "tauri.localhost")
    } else {
        ("tauri", "localhost")
    };
    url.scheme() == scheme
        && url.host_str() == Some(host)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

#[cfg(test)]
mod navigation_tests {
    use super::{is_app_navigation, is_app_url};

    fn url(text: &str) -> tauri::Url {
        text.parse().expect(text)
    }

    #[test]
    fn only_the_apps_own_origin_loads() {
        for http_origin in [false, true] {
            let own = if http_origin {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            };
            let other = if http_origin {
                "tauri://localhost"
            } else {
                "http://tauri.localhost"
            };
            for allowed in [
                format!("{own}/"),
                format!("{own}/#network"),
                format!("blob:{own}/7d1c6b1e-0b1a-4c38-9a53-8d3f3c0d5e21"),
            ] {
                assert!(is_app_url(&url(&allowed), http_origin), "{allowed}");
            }
            for denied in [
                format!("{other}/"),
                format!("blob:{other}/x"),
                format!("blob:blob:{own}/x"),
                "https://tauri.localhost/".into(),
                "http://tauri.localhost:8080/".into(),
                "tauri://localhost:1/".into(),
                "tauri://user@localhost/".into(),
                "http://tauri.localhost.evil.example/".into(),
                "https://example.com/".into(),
                "blob:https://example.com/x".into(),
                "file:///etc/passwd".into(),
                "data:text/html,<p>x".into(),
                "about:blank".into(),
                "App-Prefs:".into(),
                "javascript:alert(1)".into(),
            ] {
                assert!(!is_app_url(&url(&denied), http_origin), "{denied}");
            }
        }
    }

    #[test]
    fn this_platform_allows_the_document_tauri_serves() {
        let own = if cfg!(any(target_os = "windows", target_os = "android")) {
            "http://tauri.localhost/index.html"
        } else {
            "tauri://localhost/index.html"
        };
        assert!(is_app_navigation(&url(own)));
        assert!(!is_app_navigation(&url("https://example.com/")));
        assert_eq!(
            is_app_navigation(&url("App-Prefs:")),
            cfg!(target_os = "ios")
        );
    }

    #[test]
    fn the_window_installs_the_guard() {
        let source = include_str!("lib.rs");
        let builder = &source[source.find("\nfn main_window_builder(").unwrap()..];
        let builder = &builder[..builder.find("\n}\n").unwrap()];
        assert!(builder.contains(".on_navigation(is_app_navigation)"));
    }

    #[test]
    fn a_url_the_guard_cannot_parse_is_refused() {
        let runtime = include_str!("../../vendor/tauri-runtime-wry-2.12.3/src/lib.rs");
        let handler = &runtime[runtime.find("with_navigation_handler(move |url|").unwrap()..];
        let handler = &handler[..handler.find("});").unwrap()];
        assert!(handler.contains(".unwrap_or(false)"), "{handler}");
    }
}

/// Build the same application document at every start.
fn main_window_builder(
    handle: &tauri::AppHandle,
) -> tauri::WebviewWindowBuilder<'_, tauri::Wry, tauri::AppHandle> {
    let platform_script = if cfg!(any(target_os = "android", target_os = "ios")) {
        "window.__RATSPEAK_MOBILE__ = true;"
    } else if cfg!(any(target_os = "windows", target_os = "macos")) {
        "window.__RATSPEAK_DESKTOP__ = true; window.__RATSPEAK_NATIVE_THEME_AUTO__ = true;"
    } else {
        // GTK/Tao's None means light rather than removing an override.
        "window.__RATSPEAK_DESKTOP__ = true; window.__RATSPEAK_NATIVE_THEME_AUTO__ = false;"
    };
    let diagnostics_script = if diagnostics_enabled() {
        "window.__RATSPEAK_DIAGNOSTICS__ = true;"
    } else {
        ""
    };
    let window = tauri::WebviewWindowBuilder::new(
        handle,
        "main",
        tauri::WebviewUrl::App("index.html".into()),
    )
    .initialization_script(format!("{platform_script}{diagnostics_script}"))
    .on_navigation(is_app_navigation);
    // The devtools feature leaves a mobile WebView inspectable unless told otherwise.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let window = window.devtools(cfg!(debug_assertions) || diagnostics_enabled());
    window
}

#[cfg(target_os = "linux")]
fn webkit_runtime_version() -> (u32, u32) {
    extern "C" {
        fn webkit_get_major_version() -> std::os::raw::c_uint;
        fn webkit_get_minor_version() -> std::os::raw::c_uint;
    }
    // Plain version getters on the already-linked libwebkit2gtk; safe pre-gtk_init.
    unsafe { (webkit_get_major_version(), webkit_get_minor_version()) }
}

/// WEBKIT_DISABLE_DMABUF_RENDERER selects the legacy (working) renderer only on
/// WebKitGTK < 2.46. From 2.46 (Skia) it disables hardware acceleration
/// outright, so it is gated on the runtime version.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn should_disable_webkit_dmabuf(
    webkit_version: (u32, u32),
    wayland_session: bool,
    opted_out: bool,
    env_already_set: bool,
) -> bool {
    wayland_session && !opted_out && !env_already_set && webkit_version < (2, 46)
}

fn apply_linux_webkit_rendering_workarounds() -> bool {
    #[cfg(target_os = "linux")]
    {
        let session = ratspeak_shell::window_prefs::detect_session_env();
        if should_disable_webkit_dmabuf(
            webkit_runtime_version(),
            session.wayland_session,
            ratspeak_diagnostics::env_flag("RATSPEAK_DISABLE_WEBKIT_DMABUF_WORKAROUND"),
            std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_some(),
        ) {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
            return true;
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    false
}

/// `--webview-diag`: print the rendering environment and exit.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn print_webview_diagnostics() {
    eprintln!(
        "Ratspeak Core webview diagnostics (v{}, {})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    );
    #[cfg(target_os = "linux")]
    {
        let (major, minor) = webkit_runtime_version();
        eprintln!("webkitgtk_runtime: {major}.{minor}");
        let session = ratspeak_shell::window_prefs::detect_session_env();
        eprintln!(
            "wayland_session: {}  tiling_compositor: {}",
            session.wayland_session, session.tiling_compositor
        );
        for var in [
            "XDG_SESSION_TYPE",
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_DESKTOP",
            "GDK_BACKEND",
        ] {
            eprintln!("{var}: {}", std::env::var(var).unwrap_or_default());
        }
        let applied = apply_linux_webkit_rendering_workarounds();
        eprintln!("dmabuf_workaround_applied: {applied}");
        eprintln!(
            "decorations_auto_resolution: {}",
            ratspeak_shell::window_prefs::resolve_window_decorations(
                ratspeak_shell::window_prefs::DecorationsPref::Auto,
                session
            )
        );
    }
}

#[derive(Default)]
struct StartupSettings {
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    developer_mode: bool,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    window_decorations: Option<String>,
}

/// Window preferences live in the host. A host that is already running
/// answers at once; a cold start falls back to defaults.
async fn startup_settings(shell: &Shell) -> StartupSettings {
    let mut state = shell.link.subscribe_state();
    let _ = tokio::time::timeout(
        Duration::from_millis(600),
        state.wait_for(ratspeak_shell::HostState::is_attached),
    )
    .await;
    let reply = tokio::time::timeout(
        Duration::from_millis(400),
        shell.link.call("api_app_settings", Value::Null),
    )
    .await;
    match reply {
        Ok(Ok(ratspeak_shell::CallReply::Json(settings))) => StartupSettings {
            developer_mode: settings["developer_mode"].as_bool().unwrap_or(false),
            window_decorations: settings["window_decorations"].as_str().map(str::to_owned),
        },
        _ => StartupSettings::default(),
    }
}

/// Persisted in the host; applied live to this window on Linux.
#[tauri::command]
async fn set_window_decorations(
    app: tauri::AppHandle,
    shell: State<'_, Shell>,
    mode: String,
) -> Result<Value, ShellError> {
    let mut saved = match shell
        .link
        .call("set_window_decorations_setting", json!({ "mode": mode }))
        .await?
    {
        ratspeak_shell::CallReply::Json(saved) => saved,
        ratspeak_shell::CallReply::Binary(_) => {
            return Err(ShellError::internal("unexpected reply from the host"));
        }
    };
    #[cfg(target_os = "linux")]
    let restart_required = app.get_webview_window("main").is_some_and(|window| {
        ratspeak_shell::window_prefs::apply_live(&window, saved["window_decorations"].as_str())
    });
    #[cfg(not(target_os = "linux"))]
    let restart_required = {
        let _ = &app;
        false
    };
    saved["restart_required"] = json!(restart_required);
    Ok(saved)
}

fn validate_http_url(raw: &str) -> Result<String, ShellError> {
    let parsed = url::Url::parse(raw.trim()).map_err(|_| ShellError::bad_request("Invalid URL"))?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed.into()),
        _ => Err(ShellError::bad_request(
            "Only http and https links can be opened",
        )),
    }
}

fn encode_mailto_query_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

#[cfg(test)]
mod mailto_tests {
    use super::encode_mailto_query_component;

    #[test]
    fn mailto_query_uses_rfc3986_spaces_and_utf8() {
        assert_eq!(
            encode_mailto_query_component("Ratspeak privacy request"),
            "Ratspeak%20privacy%20request"
        );
        assert_eq!(
            encode_mailto_query_component("a+b&c\nü"),
            "a%2Bb%26c%0A%C3%BC"
        );
    }
}

#[tauri::command]
async fn open_external_url(url: String) -> Result<(), ShellError> {
    open_platform_url(validate_http_url(&url)?)
}

#[tauri::command]
async fn open_support_email(subject: String, body: String) -> Result<(), ShellError> {
    let subject = subject.trim();
    if subject.is_empty()
        || subject.len() > 180
        || body.len() > 8_000
        || subject
            .chars()
            .any(|character| matches!(character, '\r' | '\n' | '\0'))
        || body.contains('\0')
    {
        return Err(ShellError::bad_request("Invalid support email"));
    }
    // RFC 3986 percent-encoding: several mail clients read `+` literally.
    let query = format!(
        "subject={}&body={}",
        encode_mailto_query_component(subject),
        encode_mailto_query_component(&body)
    );
    open_platform_url(format!("mailto:mail@ratspeak.org?{query}"))
}

fn open_platform_url(clean: String) -> Result<(), ShellError> {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    {
        shell_open(clean);
        Ok(())
    }
    #[cfg(all(
        not(any(target_os = "android", target_os = "ios")),
        not(any(target_os = "macos", target_os = "windows"))
    ))]
    let mut command = std::process::Command::new("xdg-open");
    #[cfg(target_os = "linux")]
    ratspeak_shell::appimage::clean_env(&mut command);
    // Android's window opens links through its own bridge.
    #[cfg(target_os = "android")]
    {
        let _ = clean;
        Err(ShellError::new(
            "unsupported",
            "Links open from the messenger",
        ))
    }
    // Safari, as Open page in Your devices needs.
    #[cfg(target_os = "ios")]
    {
        if ratspeak_shell::ios_host::open_link(&clean) {
            Ok(())
        } else {
            Err(ShellError::internal("Failed to open link"))
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "windows")))]
    command
        .arg(&clean)
        .spawn()
        .map(|_| ())
        .map_err(|error| ShellError::internal(format!("Failed to open link: {error}")))
}

/// The Start menu shortcut's AppUserModelID (the bundle identifier), so the
/// taskbar and alerts know this process as the installed app however it started.
#[cfg(target_os = "windows")]
fn set_app_user_model_id(id: &str) {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SetCurrentProcessExplicitAppUserModelID(id: *const u16) -> i32;
    }
    let id: Vec<u16> = id.encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated string, copied by the call.
    if unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) } < 0 {
        tracing::warn!(reason = "app_user_model_id", "could not name the process");
    }
}

/// The shell opens it as Explorer would: `rundll32 url.dll` cuts a long
/// `mailto:` short. On a thread of its own, as a handler may be slow or need COM.
#[cfg(target_os = "windows")]
fn shell_open(url: String) {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            window: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> *mut c_void;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *const c_void, model: u32) -> i32;
        fn CoUninitialize();
    }
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
    const SW_SHOWNORMAL: i32 = 1;

    std::thread::spawn(move || {
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (operation, file) = (wide("open"), wide(&url));
        // SAFETY: NUL-terminated strings that outlive the call; COM is
        // initialized and uninitialized on this thread alone.
        let opened = unsafe {
            let com =
                CoInitializeEx(null(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) >= 0;
            let result = ShellExecuteW(
                null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            ) as isize;
            if com {
                CoUninitialize();
            }
            result > 32
        };
        if !opened {
            tracing::warn!(reason = "shell_execute_failed", "could not open a link");
        }
    });
}

/// The window, built when first shown: a login launch stays in the tray.
fn build_main_window(handle: &tauri::AppHandle, settings: &StartupSettings) -> tauri::Result<()> {
    let window = main_window_builder(handle);
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let window = window
        .title(PRODUCT_NAME)
        .inner_size(1200.0, 800.0)
        .min_inner_size(
            ratspeak_shell::window_fit::MIN_INNER_SIZE.0,
            ratspeak_shell::window_fit::MIN_INNER_SIZE.1,
        )
        .disable_drag_drop_handler()
        .devtools(diagnostics_enabled() || settings.developer_mode);
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let _ = settings;

    #[cfg(target_os = "linux")]
    let window = {
        use ratspeak_shell::window_prefs::{self, DecorationsPref};
        let pref = DecorationsPref::from_setting(settings.window_decorations.as_deref());
        window.decorations(window_prefs::resolve_window_decorations(
            pref,
            window_prefs::detect_session_env(),
        ))
    };

    // Identity backups and diagnostics leave through a save dialog.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let window = window.on_download(|webview, event| {
        // The page learns how its download ended, not that it began.
        let report = |url: &tauri::Url, status: &str| {
            let _ = tauri::Emitter::emit(
                &webview,
                "download_result",
                serde_json::json!({ "url": url.as_str(), "status": status }),
            );
        };
        match event {
            DownloadEvent::Requested { url, destination } => {
                let name = ratspeak_shell::download::dialog_name(&url, destination);
                match rfd::FileDialog::new().set_file_name(name).save_file() {
                    Some(path) => {
                        *destination = path;
                        true
                    }
                    None => {
                        report(&url, "cancelled");
                        false
                    }
                }
            }
            DownloadEvent::Finished { url, success, .. } => {
                report(&url, if success { "saved" } else { "failed" });
                true
            }
            _ => true,
        }
    });

    let _window = window.build()?;
    #[cfg(target_os = "ios")]
    let _ = _window.with_webview(|webview| {
        // SAFETY: Tauri runs this on the main thread with the window's WKWebView.
        unsafe { ratspeak_shell::ios_host::draw_edge_to_edge(webview.inner()) }
    });
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        ratspeak_shell::window_fit::maximize_if_larger_than_screen(&_window);
        ratspeak_shell::window_fit::fit_desktop_layout(handle);
    }
    window_seen(handle, true);
    Ok(())
}

/// Whether people see the window. On macOS, Ratspeak Core sits in the Dock only while its
/// window is open; the menu bar keeps it the rest of the time.
pub(crate) fn window_seen(app: &tauri::AppHandle, seen: bool) {
    #[cfg(target_os = "macos")]
    let _ = app.set_activation_policy(if seen {
        tauri::ActivationPolicy::Regular
    } else {
        tauri::ActivationPolicy::Accessory
    });
    ratspeak_shell::set_visible(app, seen);
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
static BUILDING_WINDOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn show_main_window(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;

    if let Some(window) = app.get_webview_window("main") {
        window_seen(app, true);
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }
    if BUILDING_WINDOW.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let settings = startup_settings(&app.state::<Shell>()).await;
        let handle = app.clone();
        let built = app.run_on_main_thread(move || {
            match build_main_window(&handle, &settings) {
                Ok(()) => {
                    if let Some(window) = handle.get_webview_window("main") {
                        let _ = window.set_focus();
                    }
                }
                Err(_) => tracing::warn!(reason = "window_not_built", "could not open the window"),
            }
            BUILDING_WINDOW.store(false, Ordering::SeqCst);
        });
        if built.is_err() {
            BUILDING_WINDOW.store(false, Ordering::SeqCst);
        }
    });
}

/// The app menu's Quit, which is the menu-bar item's Turn off.
#[cfg(target_os = "macos")]
const APP_QUIT: &str = "app_quit";

/// An accessory app shows no menu bar, but these keys still reach the window.
/// Quit stops the network too, so it asks as the menu-bar item does.
#[cfg(target_os = "macos")]
fn accessory_menu(handle: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
    let app = Submenu::with_items(
        handle,
        PRODUCT_NAME,
        true,
        &[
            &PredefinedMenuItem::about(handle, None, None)?,
            &PredefinedMenuItem::separator(handle)?,
            &PredefinedMenuItem::hide(handle, None)?,
            &PredefinedMenuItem::hide_others(handle, None)?,
            &PredefinedMenuItem::show_all(handle, None)?,
            &PredefinedMenuItem::separator(handle)?,
            &MenuItem::with_id(
                handle,
                APP_QUIT,
                format!("Quit {PRODUCT_NAME}"),
                true,
                Some("CmdOrCtrl+Q"),
            )?,
        ],
    )?;
    let edit = Submenu::with_items(
        handle,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(handle, None)?,
            &PredefinedMenuItem::redo(handle, None)?,
            &PredefinedMenuItem::separator(handle)?,
            &PredefinedMenuItem::cut(handle, None)?,
            &PredefinedMenuItem::copy(handle, None)?,
            &PredefinedMenuItem::paste(handle, None)?,
            &PredefinedMenuItem::select_all(handle, None)?,
        ],
    )?;
    let window = Submenu::with_items(
        handle,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(handle, None)?,
            &PredefinedMenuItem::close_window(handle, None)?,
        ],
    )?;
    Menu::with_items(handle, &[&app, &edit, &window])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if std::env::args().any(|arg| arg == "--webview-diag") {
        print_webview_diagnostics();
        std::process::exit(0);
    }
    // launchd's login job only hands the launch to LaunchServices, so that
    // turning Start at login off never ends a running app.
    #[cfg(target_os = "macos")]
    if ratspeak_shell::autostart::relaunch_from_login() {
        return;
    }
    let background = ratspeak_shell::autostart::to_tray(std::env::args());
    let linux_webkit_dmabuf_workaround = apply_linux_webkit_rendering_workarounds();

    let builder = tauri::Builder::default();
    // Must be the first plugin.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
        // A login or quiet launch that finds the app running opens no window,
        // but starts the host if none serves (Ratspeak asks this way). Before
        // this app's agreement it opens the window on it instead.
        if ratspeak_shell::autostart::to_tray(&argv) && host_control::agreed(app) {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Some(shell) = handle.try_state::<Shell>() {
                    host_control::ensure_running(&shell).await;
                }
            });
        } else {
            show_main_window(app);
        }
    }));
    #[cfg(target_os = "macos")]
    let builder = builder.menu(accessory_menu).on_menu_event(|app, event| {
        if event.id() == APP_QUIT {
            tray::turn_off(app);
        }
    });
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let builder = builder
        .manage(tray::PendingRoute::default())
        .manage(tray::TrayItems::default())
        .plugin(tauri_plugin_notification::init());

    let app = builder
        .invoke_handler(tauri::generate_handler![
            ratspeak_shell::agreement::agreement_state,
            ratspeak_shell::agreement::accept_agreement,
            ratspeak_shell::agreement::forget_agreement,
            ratspeak_shell::commands::app_info,
            ratspeak_shell::commands::host_call,
            ratspeak_shell::commands::host_state,
            ratspeak_shell::old_app::quit_old_app,
            ratspeak_shell::native_theme::set_native_theme,
            host_control::host_start,
            host_control::host_stop,
            host_control::host_restart,
            handoff::ratspeak_handover,
            handoff::profile_has_identity,
            handoff::open_ratspeak,
            handoff::bring_ratspeak_data,
            handoff::ratspeak_start_fresh,
            handoff::request_alert_permission,
            handoff::alert_permission_state,
            login_item::login_item_state,
            login_item::set_login_item,
            login_item::open_login_items,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            tray::take_app_route,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            tray::close_behavior,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            tray::set_close_behavior,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            tray::quit_app,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            tray::hide_window,
            set_window_decorations,
            open_external_url,
            open_support_email,
            secret_clipboard::copy_secret,
            #[cfg(target_os = "ios")]
            file_export::ios::save_file,
            #[cfg(target_os = "ios")]
            haptics::haptic,
        ])
        .setup(move |app| {
            #[cfg(target_os = "windows")]
            set_app_user_model_id(&app.config().identifier);
            #[cfg(target_os = "macos")]
            {
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                ratspeak_shell::autostart::disable_relaunch_on_login();
            }
            // Before launching finishes, so an alert tap that launched the app reaches Ratspeak.
            #[cfg(target_os = "ios")]
            ratspeak_shell::ios_host::install_alert_handoff();
            let handle = app.handle().clone();
            app.manage(ratspeak_shell::AppName(PRODUCT_NAME));
            ratspeak_shell::install(
                &handle,
                ClientKind::NetworkApp,
                &ratspeak_shell::data_root(&handle),
                ratspeak_shell::version::display_version(),
            );
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            alerts::install(&handle);
            #[cfg(target_os = "ios")]
            handoff::watch(&handle);
            #[cfg(target_os = "ios")]
            host_control::resume_on_open(&handle);
            // A login launch finds Start at login decided already. Android's
            // start at boot keeps its default in the network service; iOS has
            // none (opening the app brings the tunnel back).
            // Before this app's own agreement no host runs and no login item
            // starts one: a quiet or login launch opens the window on it, and
            // Agree starts the host (`host_control::host_start`).
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let agreed = host_control::agreed(&handle);
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let agreed = true;
            let background = background && agreed;
            let default_marker = handle
                .path()
                .app_data_dir()
                .ok()
                .filter(|_| !background && !cfg!(any(target_os = "android", target_os = "ios")))
                .map(|dir| dir.join(ratspeak_shell::autostart::DEFAULT_MARKER));
            let autostart = handle.clone();
            tauri::async_runtime::spawn(async move {
                let shell = autostart.state::<Shell>();
                login_item::refresh().await;
                if !agreed {
                    return;
                }
                if let Some(marker) = default_marker {
                    login_item::apply_default(&shell, &marker).await;
                }
                host_control::ensure_running(&shell).await;
            });
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            host_control::resume_after_old_app(handle.clone());

            if background {
                window_seen(&handle, false);
            } else {
                let settings = {
                    let shell = handle.state::<Shell>();
                    tauri::async_runtime::block_on(startup_settings(&shell))
                };
                build_main_window(&handle, &settings)?;
            }
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                tray::install_routes(app.handle());
                ratspeak_shell::tray::install(app.handle(), PRODUCT_NAME, tray::install);
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Ratspeak Core");

    // After build: the single-instance plugin may exit a second process there,
    // and that process must never touch the primary's log files.
    let mut tracing_guard = ratspeak_diagnostics::init("network");
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    diagnostic_log::follow(app.handle());
    if linux_webkit_dmabuf_workaround {
        tracing::info!("WebKitGTK < 2.46: disabled DMA-BUF renderer for Wayland startup");
    }

    app.run(|app_handle, event| {
        // iOS: the shell follows the app's own lifecycle; tao's `Suspended` is
        // any resign-active, a prompt or Control Center included.
        #[cfg(target_os = "ios")]
        let _ = (app_handle, event);
        // Whether the window is seen comes from its activity (`RatspeakUiBridge`),
        // which also ends this process with it; an exit from here would abort.
        #[cfg(target_os = "android")]
        {
            let _ = app_handle;
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
            }
        }
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        match event {
            tauri::RunEvent::WindowEvent {
                label,
                event: tauri::WindowEvent::CloseRequested { api, .. },
                ..
            } if label == "main"
                && (ratspeak_shell::tray::close_hides_window(app_handle)
                    || tray::close_stops_network(app_handle)) =>
            {
                // The network stays in the tray unless closing should stop it;
                // without a tray (none on this desktop), closing quits the app and
                // leaves the network running.
                api.prevent_close();
                if let Some(window) = app_handle.get_webview_window("main") {
                    let _ = window.hide();
                }
                window_seen(app_handle, false);
                if tray::close_stops_network(app_handle) {
                    let app = app_handle.clone();
                    tauri::async_runtime::spawn(async move { tray::stop_and_exit(&app).await });
                }
            }
            tauri::RunEvent::WindowEvent {
                label,
                event:
                    tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. },
                ..
            } if label == "main" => ratspeak_shell::window_fit::fit_desktop_layout(app_handle),
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } if !has_visible_windows => show_main_window(app_handle),
            tauri::RunEvent::Exit => secret_clipboard::forget_now(),
            _ => {}
        }
    });
    tracing_guard.shutdown();
}
