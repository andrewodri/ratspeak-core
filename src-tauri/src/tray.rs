//! Ratspeak Core lives in the menu bar (macOS) or the tray (Windows,
//! Linux), not the Dock or taskbar, which are the messenger's. The tray
//! is always there. One menu opens the window, reaches Settings or a new
//! interface, and turns the network off, which also closes the app; with
//! nothing on it turns the network on or closes the app.

use std::sync::Mutex;
use std::time::Duration;

use ratspeak_shell::{preferences, HostState, Shell, ShellError};
use serde_json::{json, Value};
use tauri::menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Listener, Manager, State, Wry};

use crate::{host_control, PRODUCT_NAME};

/// Tells a loaded page that a route waits for it (`take_app_route`).
pub const ROUTE_EVENT: &str = "app_route";

const TRAY_ID: &str = "ratspeak-core";

const OPEN: &str = "tray_open";
const TURN_ON: &str = "tray_turn_on";
const SETTINGS: &str = "tray_settings";
const TURN_OFF: &str = "tray_turn_off";
const ADD: &str = "tray_add:";

/// New Interface's kinds; the page opens each with the Network view's own button.
const INTERFACES: [(&str, &str); 5] = [
    ("tcp", "Internet (TCP)…"),
    ("ble", "Bluetooth Peer…"),
    ("local", "Local Network…"),
    ("lora", "Radio…"),
    ("host", "Host Server…"),
];

/// Close the window to stop the network (the app's preference).
const CLOSE_STOPS_NETWORK: &str = "close_stops_network";

struct Items {
    status: MenuItem<Wry>,
    open: MenuItem<Wry>,
    turn_on: MenuItem<Wry>,
    settings: MenuItem<Wry>,
    add: Submenu<Wry>,
    off: MenuItem<Wry>,
    line: String,
    stopped: bool,
}

/// The live tray's items, once there is a tray, and the last `network_status`
/// the host sent, which the status line words.
#[derive(Default)]
pub struct TrayItems {
    items: Mutex<Option<Items>>,
    network: Mutex<Option<Value>>,
}

/// Where the next window should open; the page takes it once loaded.
#[derive(Default)]
pub struct PendingRoute(Mutex<Option<Value>>);

#[derive(Debug, PartialEq, Eq)]
struct Labels {
    line: String,
    /// Nothing is on: Turn on shows, and the last item closes the app. A
    /// host that may be answering (connecting) is not offered a second one.
    stopped: bool,
}

fn labels(state: &HostState, network: Option<&Value>, now_secs: f64) -> Labels {
    Labels {
        line: crate::tray_status::status_line(state, network, now_secs),
        stopped: host_control::is_off(state),
    }
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64())
}

/// Turn off confirms; with nothing on, Close needs no confirmation.
fn off_label(stopped: bool) -> String {
    if stopped {
        format!("Close {PRODUCT_NAME}")
    } else {
        format!("Turn off {PRODUCT_NAME}…")
    }
}

fn menu(app: &AppHandle, items: &Items) -> tauri::Result<Menu<Wry>> {
    let separators = [
        PredefinedMenuItem::separator(app)?,
        PredefinedMenuItem::separator(app)?,
        PredefinedMenuItem::separator(app)?,
    ];
    let mut entries: Vec<&dyn IsMenuItem<Wry>> = vec![&items.status, &separators[0], &items.open];
    if items.stopped {
        entries.push(&items.turn_on);
    }
    entries.extend([
        &separators[1] as &dyn IsMenuItem<Wry>,
        &items.settings,
        &items.add,
        &separators[2],
        &items.off,
    ]);
    Menu::with_items(app, &entries)
}

pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let state = labels(&app.state::<Shell>().link.state(), None, now_secs());
    let item = |id: &str, text: String| MenuItem::with_id(app, id, text, true, None::<&str>);
    let kinds = INTERFACES
        .iter()
        .map(|(kind, label)| item(&format!("{ADD}{kind}"), (*label).into()))
        .collect::<tauri::Result<Vec<_>>>()?;
    let kinds: Vec<&dyn IsMenuItem<Wry>> = kinds
        .iter()
        .map(|item| item as &dyn IsMenuItem<Wry>)
        .collect();
    let items = Items {
        status: MenuItem::with_id(app, "tray_status", &state.line, false, None::<&str>)?,
        open: item(OPEN, format!("Open {PRODUCT_NAME}"))?,
        turn_on: item(TURN_ON, format!("Turn on {PRODUCT_NAME}"))?,
        settings: item(SETTINGS, "Settings…".into())?,
        add: Submenu::with_items(app, "New Interface", true, &kinds)?,
        off: item(TURN_OFF, off_label(state.stopped))?,
        line: state.line,
        stopped: state.stopped,
    };

    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu(app, &items)?)
        .tooltip(PRODUCT_NAME)
        .on_menu_event(|app, event| on_menu(app, event.id().as_ref()));
    // macOS shows the menu on any click; Windows and Linux open the window on
    // a left click and keep the menu for the right.
    #[cfg(target_os = "macos")]
    let tray = tray
        .icon(tauri::include_image!("icons/tray-template.png"))
        .icon_as_template(true)
        .show_menu_on_left_click(true);
    #[cfg(not(target_os = "macos"))]
    let tray = {
        let tray = tray
            .show_menu_on_left_click(false)
            .on_tray_icon_event(|tray, event| {
                use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    crate::show_main_window(tray.app_handle());
                }
            });
        match app.default_window_icon().cloned() {
            Some(icon) => tray.icon(icon),
            None => tray,
        }
    };
    tray.build(app)?;
    if let Ok(mut slot) = app.state::<TrayItems>().items.lock() {
        *slot = Some(items);
    }
    // Off the main thread, like every refresh: see `refresh`.
    let app = app.clone();
    tauri::async_runtime::spawn(async move { refresh(&app) });
    Ok(())
}

/// Brings the status line and the menu up to the host and the network.
/// Under the lock, so refreshes apply in order. Never on the main thread: a
/// change waits for it, so it must not wait for this lock (only `install`
/// takes it there, before any item exists to change).
fn refresh(app: &AppHandle) {
    let tray = app.state::<TrayItems>();
    let network = tray.network.lock().ok().and_then(|network| network.clone());
    let labels = labels(
        &app.state::<Shell>().link.state(),
        network.as_ref(),
        now_secs(),
    );
    let Ok(mut slot) = tray.items.lock() else {
        return;
    };
    let Some(items) = slot.as_mut() else {
        return;
    };
    if items.line != labels.line {
        let _ = items.status.set_text(&labels.line);
        items.line = labels.line;
    }
    if items.stopped != labels.stopped {
        items.stopped = labels.stopped;
        let _ = items.off.set_text(off_label(labels.stopped));
        if let (Some(tray), Ok(menu)) = (app.tray_by_id(TRAY_ID), menu(app, items)) {
            let _ = tray.set_menu(Some(menu));
        }
    }
}

fn keep_network_status(app: &AppHandle, status: Option<Value>) {
    if let Ok(mut network) = app.state::<TrayItems>().network.lock() {
        *network = status;
    }
    refresh(app);
}

async fn read_network_status(app: &AppHandle) {
    let shell = app.state::<Shell>();
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        shell.link.call("api_network_status", json!({})),
    )
    .await;
    if let Ok(Ok(ratspeak_shell::CallReply::Json(status))) = reply {
        keep_network_status(app, Some(status));
    }
}

/// Set up once, with or without a tray: host routes open the window, and the
/// tray's labels follow the network.
pub fn install_routes(app: &AppHandle) {
    // The messenger's handoff arrives as the host's `app_route`; the tray's own carries no payload.
    let handle = app.clone();
    app.listen(ROUTE_EVENT, move |event| {
        if let Some(route) = serde_json::from_str::<Value>(event.payload())
            .ok()
            .as_ref()
            .and_then(host_route)
        {
            open_at(&handle, route);
        }
    });

    ratspeak_shell::observe(app, |app, event| {
        if event.name == "network_status" {
            keep_network_status(app, Some(event.payload.clone()));
        }
    });

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut state = handle.state::<Shell>().link.subscribe_state();
        loop {
            let ready = matches!(
                *state.borrow_and_update(),
                HostState::Ready { offline: false, .. }
            );
            if ready {
                let app = handle.clone();
                tauri::async_runtime::spawn(async move { read_network_status(&app).await });
            } else {
                keep_network_status(&handle, None);
            }
            if state.changed().await.is_err() {
                break;
            }
        }
    });

    // A Bluetooth Peer timer counts down in the line.
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        loop {
            tick.tick().await;
            refresh(&handle);
        }
    });
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        OPEN => crate::show_main_window(app),
        SETTINGS => open_at(app, json!({ "view": "settings" })),
        TURN_ON => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = host_control::start(&app.state::<Shell>()).await {
                    tracing::warn!(code = error.code, "tray turn on failed");
                }
            });
        }
        TURN_OFF => turn_off(app),
        _ => {
            if let Some(kind) = id.strip_prefix(ADD) {
                open_at(app, json!({ "view": "network", "add": kind }));
            }
        }
    }
}

/// The routes Ratspeak hands to this app (`request_app_route`); the page's
/// `HOST_ROUTES` (nav.js) decides where each one, with its arg, opens.
const HOST_ROUTES: [&str; 11] = [
    "setup",
    "identity",
    "hosting",
    "connection",
    "connections",
    "connections_new",
    "overview",
    "message_activity",
    "path",
    "tour_connect",
    "settings",
];

/// A host `app_route` for this app, passed to the page as it came.
fn host_route(event: &Value) -> Option<Value> {
    if event.get("app")?.as_str()? != "network_app" {
        return None;
    }
    let route = event.get("route")?.as_str()?;
    if !HOST_ROUTES.contains(&route) {
        return None;
    }
    let arg = event.get("arg").and_then(Value::as_str);
    Some(json!({ "host": { "route": route, "arg": arg } }))
}

pub(crate) fn open_at(app: &AppHandle, route: Value) {
    if let Ok(mut pending) = app.state::<PendingRoute>().0.lock() {
        *pending = Some(route);
    }
    crate::show_main_window(app);
    let _ = app.emit_to("main", ROUTE_EVENT, ());
}

/// Turn off names the apps that go offline, then stops the network and closes
/// this app. On Linux the window asks: rfd's Linux message dialogs need zenity
/// and read its absence as Cancel, which would leave no way out.
pub(crate) fn turn_off(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Read at the click: the menu may be a moment behind the network.
        // The offline host is Ratspeak's while Core is off: Close leaves it.
        if host_control::is_off(&app.state::<Shell>().link.state()) {
            app.exit(0);
            return;
        }
        #[cfg(target_os = "linux")]
        open_at(&app, json!({ "confirm": "turn_off" }));
        #[cfg(not(target_os = "linux"))]
        if confirm_turn_off(&offline_names(&app).await).await {
            stop_and_exit(&app).await;
        }
    });
}

#[cfg(not(target_os = "linux"))]
async fn offline_names(app: &AppHandle) -> Vec<String> {
    let shell = app.state::<Shell>();
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        shell.link.call("host_clients", json!({})),
    )
    .await;
    match reply {
        Ok(Ok(ratspeak_shell::CallReply::Json(clients))) => offline_app_names(&clients),
        _ => Vec::new(),
    }
}

/// The apps Turn off takes offline, each once: only those attached now (an
/// entry without `attached`, from an older host, is), never this app or the
/// command line. The page's `hostOfflineAppNames` (host.js) follows the same rule.
#[cfg(any(test, not(target_os = "linux")))]
fn offline_app_names(clients: &Value) -> Vec<String> {
    const KINDS: [(&str, &str); 3] = [
        ("messenger", "Ratspeak"),
        ("browser", "Ratspeak Browser"),
        ("third_party", "Third-party app"),
    ];
    let clients = clients.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut names: Vec<String> = Vec::new();
    for (kind, fallback) in KINDS {
        for client in clients
            .iter()
            .filter(|client| client["kind"] == kind && client["attached"] != false)
        {
            let name = client["name"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(fallback);
            if !names.iter().any(|known| known == name) {
                names.push(name.to_owned());
            }
        }
    }
    names
}

#[cfg(any(test, not(target_os = "linux")))]
fn turn_off_body(names: &[String]) -> String {
    const WAIT: &str = "Messages wait until you turn it on again.";
    let list = match names {
        [] => return WAIT.to_owned(),
        [one] => return format!("{one} goes offline. {WAIT}"),
        [first, last] => format!("{first} and {last}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    };
    format!("{list} go offline. {WAIT}")
}

#[cfg(not(target_os = "linux"))]
async fn confirm_turn_off(names: &[String]) -> bool {
    #[cfg(windows)]
    let buttons = rfd::MessageButtons::OkCancel;
    #[cfg(not(windows))]
    let buttons = rfd::MessageButtons::OkCancelCustom("Turn off".into(), "Cancel".into());
    let answer = rfd::AsyncMessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title(format!("Turn off {PRODUCT_NAME}?"))
        .set_description(turn_off_body(names))
        .set_buttons(buttons)
        .show()
        .await;
    matches!(answer, rfd::MessageDialogResult::Ok)
        || matches!(answer, rfd::MessageDialogResult::Custom(ref label) if label == "Turn off")
}

/// Turn off: the network stops and the app closes; a clean exit also keeps launchd from
/// restarting the agent's host until the next login.
pub async fn stop_and_exit(app: &AppHandle) {
    let shell = app.state::<Shell>();
    if shell.link.state().is_attached() && !host_control::offline(&shell.link.state()) {
        if let Err(error) = host_control::stop(&shell, "turn off").await {
            tracing::warn!(code = error.code, "could not stop the host before closing");
        }
        let mut state = shell.link.subscribe_state();
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            state.wait_for(|state| !state.is_attached()),
        )
        .await;
    }
    app.exit(0);
}

/// Off by default: closing the window leaves the network running.
fn stops_network(preferences: &Value) -> bool {
    preferences[CLOSE_STOPS_NETWORK] == true
}

pub fn close_stops_network(app: &AppHandle) -> bool {
    stops_network(&preferences::read(app))
}

fn close_reply(stops_network: bool) -> Value {
    json!({ "stops_network": stops_network })
}

#[tauri::command]
pub async fn close_behavior(app: AppHandle) -> Result<Value, ShellError> {
    Ok(close_reply(close_stops_network(&app)))
}

#[tauri::command]
pub async fn set_close_behavior(app: AppHandle, stops_network: bool) -> Result<Value, ShellError> {
    preferences::write(&app, CLOSE_STOPS_NETWORK, json!(stops_network))?;
    Ok(close_reply(stops_network))
}

/// The window's own Turn off confirmation said yes.
#[tauri::command]
pub async fn quit_app(app: AppHandle) -> Result<Value, ShellError> {
    stop_and_exit(&app).await;
    Ok(json!({ "ok": true }))
}

/// Ratspeak's welcome hands back to Ratspeak: the window goes to the tray.
/// Without a tray the window stays, since hiding it would strand the app.
#[tauri::command]
pub async fn hide_window(app: AppHandle) -> Result<Value, ShellError> {
    let hidden = ratspeak_shell::tray::close_hides_window(&app);
    if hidden {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.hide();
        }
        crate::window_seen(&app, false);
    }
    Ok(json!({ "hidden": hidden }))
}

/// The route the tray asked for, once; `null` when there is none.
#[tauri::command]
pub async fn take_app_route(pending: State<'_, PendingRoute>) -> Result<Value, ShellError> {
    Ok(pending
        .0
        .lock()
        .ok()
        .and_then(|mut route| route.take())
        .unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_apps_handoff_opens_a_view() {
        let route = |app: &str, route: &str, arg: Option<&str>| {
            host_route(&json!({ "app": app, "route": route, "arg": arg }))
        };
        assert_eq!(
            route("network_app", "settings", Some("privacy")),
            Some(json!({ "host": { "route": "settings", "arg": "privacy" } }))
        );
        assert_eq!(
            route("network_app", "tour_connect", None),
            Some(json!({ "host": { "route": "tour_connect", "arg": null } }))
        );
        assert_eq!(route("messenger", "identity", None), None);
        assert_eq!(route("network_app", "elsewhere", None), None);
        assert_eq!(host_route(&json!({ "app": "network_app" })), None);
        assert_eq!(host_route(&Value::Null), None);
    }

    #[test]
    fn every_handoff_route_has_a_place_in_the_page() {
        let nav = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dashboard/static/js/nav.js"),
        )
        .unwrap();
        let table = nav
            .split("var HOST_ROUTES = {")
            .nth(1)
            .and_then(|rest| rest.split("\n};").next())
            .unwrap();
        let page: Vec<&str> = table
            .lines()
            .filter_map(|line| line.trim().split(':').next())
            .filter(|key| {
                !key.is_empty() && key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
            })
            .collect();
        let mut rust = HOST_ROUTES.to_vec();
        let mut page = page;
        rust.sort_unstable();
        page.sort_unstable();
        assert_eq!(rust, page);
    }

    #[test]
    fn every_settings_handoff_opens_a_section_of_this_window() {
        let read = |file: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file))
                .unwrap()
        };
        let (nav, index) = (
            read("../dashboard/static/js/nav.js"),
            read("../dashboard/index.html"),
        );
        let table = nav
            .split("var HOST_ROUTE_SETTINGS = {")
            .nth(1)
            .and_then(|rest| rest.split("};").next())
            .unwrap();
        // The sections Ratspeak hands over with `settings`; its Offline Inbox is Hosting here.
        for section in ["network", "privacy", "storage", "developer", "about"] {
            let panel = format!("panel-settings-{section}");
            assert!(
                table.contains(&format!("{section}: '{panel}'")),
                "{section}"
            );
            assert!(
                index.contains(&format!(r#"<div class="settings-panel" id="{panel}""#)),
                "{panel}"
            );
        }
        assert!(nav.contains("if (arg === 'offline_inbox') return { view: 'hosting' };"));
    }

    #[test]
    fn turn_on_shows_only_while_nothing_is_on() {
        assert_eq!(
            labels(&HostState::Absent, None, 0.0),
            Labels {
                line: "Network is off".into(),
                stopped: true
            }
        );
        let starting = HostState::Starting {
            host_version: "1".into(),
        };
        assert!(!labels(&starting, None, 0.0).stopped);
        // A host may be answering, so the menu offers no second one.
        assert!(!labels(&HostState::Connecting, None, 0.0).stopped);
        // Ratspeak's offline host serves while Core is off.
        let offline = HostState::Ready {
            host_version: "1".into(),
            identity: ratspeak_ipc_client::IdentityState {
                locked: false,
                active: None,
            },
            offline: true,
        };
        assert_eq!(
            labels(&offline, None, 0.0),
            Labels {
                line: "Network is off".into(),
                stopped: true
            }
        );
        assert_eq!(off_label(false), "Turn off Ratspeak Core…");
        assert_eq!(off_label(true), "Close Ratspeak Core");
    }

    /// macOS's app menu carries the standard items, and its Quit (Cmd-Q) is
    /// this menu's Turn off, which stops the network cleanly.
    #[test]
    fn the_app_menus_quit_is_turn_off() {
        let lib = include_str!("lib.rs");
        let menu = &lib[lib.find("fn accessory_menu(").unwrap()..];
        let app = &menu[..menu.find("let edit").unwrap()];
        for item in [
            "about(",
            "hide(",
            "hide_others(",
            "show_all(",
            "APP_QUIT",
            "\"CmdOrCtrl+Q\"",
        ] {
            assert!(app.contains(item), "{item}");
        }
        assert!(lib.contains("if event.id() == APP_QUIT {\n            tray::turn_off(app);"));
        assert!(
            !app.contains("PredefinedMenuItem::quit("),
            "never the abrupt quit"
        );
    }

    #[test]
    fn turn_off_names_each_app_that_goes_offline_once() {
        let names = |clients: Value| offline_app_names(&clients);
        let body = |clients: Value| turn_off_body(&names(clients));
        assert_eq!(body(json!([])), "Messages wait until you turn it on again.");
        assert_eq!(
            body(json!([{ "kind": "network_app" }, { "kind": "cli" }, { "kind": "messenger" }])),
            "Ratspeak goes offline. Messages wait until you turn it on again."
        );
        assert_eq!(
            body(json!([{ "kind": "browser" }, { "kind": "messenger" }, { "kind": "messenger" }])),
            "Ratspeak and Ratspeak Browser go offline. Messages wait until you turn it on again."
        );
        assert_eq!(
            names(json!([
                { "kind": "third_party", "name": " Sideband " },
                { "id": "known-browser", "kind": "browser", "attached": false, "name": "Ratspeak Browser" },
                { "kind": "browser", "attached": true },
                { "kind": "messenger", "name": "" }
            ])),
            ["Ratspeak", "Ratspeak Browser", "Sideband"]
        );
        assert_eq!(
            turn_off_body(&["A".into(), "B".into(), "C".into()]),
            "A, B, and C go offline. Messages wait until you turn it on again."
        );
        assert!(names(Value::Null).is_empty());
        // An app that isn't running loses nothing.
        assert!(names(
            json!([{ "kind": "browser", "attached": false, "name": "Ratspeak Browser" }])
        )
        .is_empty());
    }

    #[test]
    fn the_tray_and_the_page_name_apps_alike() {
        let host = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dashboard/static/js/host.js"),
        )
        .unwrap();
        let table = host
            .split("var HOST_CLIENT_NAMES = {")
            .nth(1)
            .and_then(|rest| rest.split("};").next())
            .unwrap();
        for kind in ["messenger", "browser", "third_party"] {
            let fallback = &offline_app_names(&json!([{ "kind": kind }]))[0];
            assert!(table.contains(&format!("{kind}: '{fallback}'")), "{kind}");
        }
        for kind in ["network_app", "cli"] {
            assert!(table.contains(&format!("{kind}: '")), "{kind}");
            assert!(
                offline_app_names(&json!([{ "kind": kind }])).is_empty(),
                "{kind}"
            );
        }
    }

    #[test]
    fn new_interface_lists_every_kind_the_network_view_opens() {
        let read = |file: &str| {
            std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../dashboard/static/js")
                    .join(file),
            )
            .unwrap()
        };
        let (nav, view) = (read("nav.js"), read("network_view.js"));
        let kinds = nav
            .split("var APP_ROUTE_ADD_KINDS = [")
            .nth(1)
            .and_then(|rest| rest.split(']').next())
            .unwrap();
        for (kind, _) in INTERFACES {
            assert!(kinds.contains(&format!("'{kind}'")), "{kind}");
            assert!(view.contains(&format!("{kind}: function")), "{kind}");
        }
    }

    #[test]
    fn closing_keeps_the_network_unless_the_preference_says_otherwise() {
        let dir = std::env::temp_dir().join(format!("ratspeak-prefs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(preferences::FILE);
        let read = || preferences::read_file(Some(&path));
        assert!(!stops_network(&read()));
        std::fs::write(&path, "not json").unwrap();
        assert!(!stops_network(&read()));
        std::fs::write(&path, r#"{"close_stops_network":"yes"}"#).unwrap();
        assert!(!stops_network(&read()));
        preferences::write_file(&path, CLOSE_STOPS_NETWORK, json!(true)).unwrap();
        assert!(stops_network(&read()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
