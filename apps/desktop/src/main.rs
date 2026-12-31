#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

mod capture;
mod core;
mod owner;

use crate::core::{Core, Failure, viewer_url};
use owner::{Effect, Owner};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    webview::NewWindowResponse,
    window::Color,
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Host {
    Codex,
    Claude,
    Opencode,
    Dsh,
    Generic,
    Cursor,
    Windsurf,
    Vscode,
    Cline,
    Roo,
    ClaudeDesktop,
    Zed,
    Openclaw,
    GeminiCli,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Theme {
    Dark,
    Light,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DesktopRoute {
    base_url: String,
    model: String,
    #[serde(default)]
    key_env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol: Option<String>,
    #[serde(
        default,
        alias = "timeout_secs",
        skip_serializing_if = "Option::is_none"
    )]
    timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query_timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_schema: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retries: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_alive: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    num_ctx: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reflect: Option<bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DesktopTaskRoute {
    mode: String,
    base_url: String,
    model: String,
    #[serde(default)]
    key_env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol: Option<String>,
    #[serde(
        default,
        alias = "timeout_secs",
        skip_serializing_if = "Option::is_none"
    )]
    timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query_timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_schema: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retries: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_alive: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    num_ctx: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reflect: Option<bool>,
    #[serde(default)]
    consent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<DesktopRoute>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DesktopConfigure {
    mode: String,
    base_url: String,
    model: String,
    key_env: String,
    micro: bool,
    dream: bool,
    at: String,
    consent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol: Option<String>,
    #[serde(
        default,
        alias = "timeout_secs",
        skip_serializing_if = "Option::is_none"
    )]
    timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query_timeout: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_schema: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retries: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep_alive: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    num_ctx: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reflect: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<Box<DesktopRoute>>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    routes: std::collections::BTreeMap<String, DesktopTaskRoute>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Ready {},
    Release {
        ticket: u32,
        view: owner::View,
    },
    Start,
    Ping,
    Viewer {
        #[serde(default)]
        theme: Option<Theme>,
    },
    Quit,
    Open {
        host: Option<Host>,
    },
    Profiles,
    Hosts {},
    Flush,
    Connect {
        host: Host,
        capture: String,
    },
    // Empty structs reject even a forged "path" field from the renderer.
    #[serde(rename = "capture_start")]
    CaptureStart {},
    #[serde(rename = "capture_status")]
    CaptureStatus {},
    #[serde(rename = "capture_stop")]
    CaptureStop {},
    Note {
        id: String,
        text: String,
        privacy: String,
    },
    #[serde(rename = "model_status")]
    ModelStatus {},
    #[serde(rename = "model_routes")]
    ModelRoutes {},
    #[serde(rename = "model_probe")]
    ModelProbe {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        consent: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_env: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol: Option<String>,
        #[serde(
            default,
            alias = "timeout_secs",
            skip_serializing_if = "Option::is_none"
        )]
        timeout: Option<f64>,
    },
    Configure(Box<DesktopConfigure>),
    Organize {},
    Review {
        state: String,
        search: String,
        cursor: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        limit: Option<u8>,
    },
    Inspect {
        id: String,
    },
    Decide {
        id: String,
        accept: bool,
    },
    Revise {
        id: String,
        text: String,
        action: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        quote: Option<String>,
    },
    Withdraw {
        id: String,
        partner: Option<String>,
    },
}

#[derive(Default)]
struct Service(Mutex<Option<Core>>);

fn owner_page(url: &Url) -> bool {
    matches!(
        (url.scheme(), url.host_str()),
        ("http", Some("tauri.localhost")) | ("tauri", Some("localhost"))
    ) && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        // Tauri omits index.html. The custom scheme on macOS can have no trailing slash.
        && matches!(url.path(), "" | "/" | "/index.html")
        && url.query().is_none()
}

fn paths(app: &AppHandle) -> Result<(PathBuf, PathBuf), Failure> {
    let resources = app.path().resource_dir().map_err(|_| "missing_core")?;
    let binary = resources
        .join("core")
        .join(format!("EverNookCore{}", std::env::consts::EXE_SUFFIX));
    let local = app
        .path()
        .local_data_dir()
        .map_err(|_| "invalid_directory")?;
    let root = data_root(&resources, &local, std::env::args_os().skip(1))?;
    Ok((binary, root))
}

fn data_root(
    resources: &Path,
    local: &Path,
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<PathBuf, Failure> {
    let root = if args.next().as_deref() == Some(std::ffi::OsStr::new("--data-dir")) {
        let path = PathBuf::from(args.next().ok_or("invalid_directory")?);
        if args.next().is_some()
            || !path.is_absolute()
            || path.is_symlink()
            || path.file_name().is_none()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("invalid_directory");
        }
        let resolved = if path.exists() {
            path.canonicalize().map_err(|_| "invalid_directory")?
        } else {
            path.parent()
                .ok_or("invalid_directory")?
                .canonicalize()
                .map_err(|_| "invalid_directory")?
                .join(path.file_name().ok_or("invalid_directory")?)
        };
        if resolved.starts_with(resources.canonicalize().map_err(|_| "missing_core")?) {
            return Err("invalid_directory");
        }
        path
    } else {
        local.join("EverNookData-0.6")
    };
    Ok(root)
}

fn set_tray_state(window: &WebviewWindow, hidden: bool) {
    #[cfg(windows)]
    {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
        };
        use windows_core::Interface;
        // This hint leaves drafts and event handlers alive. Older runtimes
        // may lack the interface. Restoring the normal level is explicit.
        let _ = window.with_webview(move |view| {
            // SAFETY: Tauri runs this callback on the owning UI thread.
            // The controller and its COM interfaces stay inside the callback.
            unsafe {
                if let Ok(webview) = view
                    .controller()
                    .CoreWebView2()
                    .and_then(|core| core.cast::<ICoreWebView2_19>())
                {
                    let _ = webview.SetMemoryUsageTargetLevel(if hidden {
                        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                    } else {
                        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                    });
                }
            }
        });
    }
    let _ = window.emit_to("main", "tray-state", hidden);
}

fn create_main(app: &AppHandle) -> tauri::Result<()> {
    let placement = app
        .state::<Owner>()
        .lock()
        .ok()
        .and_then(|state| state.placement.clone());
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("忆栖 · EverNook")
        .inner_size(owner::DEFAULT_SIZE.width, owner::DEFAULT_SIZE.height)
        .min_inner_size(670., 530.)
        .background_color(Color(20, 20, 20, 255))
        .disable_drag_drop_handler()
        .incognito(true)
        .on_navigation(owner_page)
        .on_new_window(|_, _| NewWindowResponse::Deny);
    // A visible native window lets WebView2 paint during construction.
    // Use the final geometry on the first frame, not a centered flash.
    let initial = placement.as_ref().and_then(|p| p.prepare(app));
    let deferred = placement.is_some() && initial.is_none();
    let window = match initial {
        Some(owner::Initial::Window(pos, size)) => builder
            .position(pos.x, pos.y)
            .inner_size(size.width, size.height),
        Some(owner::Initial::Maximized(pos)) => builder.position(pos.x, pos.y).maximized(true),
        None => builder.center().visible(!deferred),
    }
    .build()?;
    if deferred && let Some(placement) = placement {
        placement.restore(&window);
        // The window already owns the main label even if Windows refuses
        // to show it now. A later tray activation can show it again.
        let _ = window.show();
        let _ = window.set_focus();
    }
    Ok(())
}

fn transition(app: &AppHandle, change: impl FnOnce(&mut owner::Cycle) -> Effect) {
    // Never hold the lifecycle lock across a native call or another IPC.
    let effect = match app.state::<Owner>().lock() {
        Ok(mut state) => change(&mut state),
        Err(_) => return,
    };
    match effect {
        Effect::None => {}
        Effect::Exit => app.exit(0),
        Effect::Create => {
            // WebView2 creation from a synchronous event callback can deadlock.
            let handle = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                if create_main(&handle).is_err() {
                    transition(&handle, owner::Cycle::destroyed);
                }
            });
        }
        Effect::Show | Effect::AskQuit => {
            if let Some(window) = app.get_webview_window("main") {
                set_tray_state(&window, false);
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
                if effect == Effect::AskQuit {
                    let _ = window.emit_to("main", "request-quit", ());
                }
            }
        }
    }
}

fn show_main(app: &AppHandle) {
    transition(app, |state| state.activate(false));
}

fn request_quit(app: &AppHandle) {
    transition(app, |state| state.activate(true));
}

fn hide_main(window: &WebviewWindow) {
    let placement = owner::Placement::capture(window);
    if window.hide().is_err() {
        return;
    }
    let ticket = window.state::<Owner>().lock().ok().and_then(|mut state| {
        let id = state.hide()?;
        state.placement = placement;
        Some(id)
    });
    set_tray_state(window, true);
    if cfg!(windows)
        && let Some(id) = ticket
    {
        let _ = window.emit_to("main", "tray-idle", id);
    }
}

fn release_main(window: &WebviewWindow, ticket: u32, view: owner::View) -> Result<Value, Failure> {
    if !cfg!(windows) || window.is_visible().unwrap_or(true) {
        return Ok(json!({"released":false}));
    }
    let admitted = window
        .state::<Owner>()
        .lock()
        .map_err(|_| "invalid_request")?
        .release(ticket, view);
    if !admitted {
        return Ok(json!({"released":false}));
    }
    if window.destroy().is_err() {
        transition(window.app_handle(), owner::Cycle::destroy_failed);
        return Ok(json!({"released":false}));
    }
    Ok(json!({"released":true}))
}

fn viewer(app: &AppHandle, url: Url, theme: Option<Theme>) -> Result<(), Failure> {
    let selected = theme.unwrap_or(Theme::Dark);
    let init_script = match selected {
        Theme::Light => "try{localStorage.setItem('evernook-theme','light')}catch{}",
        Theme::Dark => "try{localStorage.setItem('evernook-theme','dark')}catch{}",
    };
    let live_script = match selected {
        Theme::Light => {
            "try{localStorage.setItem('evernook-theme','light');document.documentElement.dataset.theme='light'}catch{}"
        }
        Theme::Dark => {
            "try{localStorage.setItem('evernook-theme','dark');document.documentElement.dataset.theme='dark'}catch{}"
        }
    };
    let bg = match selected {
        Theme::Light => Color(250, 250, 250, 255),
        Theme::Dark => Color(20, 20, 20, 255),
    };
    if let Some(window) = app.get_webview_window("viewer") {
        let _ = window.eval(live_script);
        let _ = window.unminimize();
        let _ = window.show();
        return window.set_focus().map_err(|_| "window_failed");
    }
    let origin = url.origin();
    WebviewWindowBuilder::new(app, "viewer", WebviewUrl::External(url))
        .title("记忆观察台 · 忆栖")
        .inner_size(1150., 800.)
        .min_inner_size(640., 500.)
        .background_color(bg)
        .initialization_script(init_script)
        .incognito(true)
        .disable_drag_drop_handler()
        .on_navigation(move |url| {
            url.origin() == origin && url.path() == "/" && url.query().is_none()
        })
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .build()
        .map_err(|_| "window_failed")?;
    Ok(())
}

fn reveal(root: &Path, host: Option<&Host>) -> Result<(), Failure> {
    let folder = match host {
        None => root.to_owned(),
        Some(host) => {
            let name = serde_json::to_value(host).map_err(|_| "invalid_request")?;
            root.join(format!("agent-{}", name.as_str().ok_or("invalid_request")?))
        }
    };
    if !folder.is_dir()
        || folder.is_symlink()
        || !folder
            .canonicalize()
            .map_err(|_| "folder_unavailable")?
            .starts_with(root.canonicalize().map_err(|_| "folder_unavailable")?)
    {
        return Err("folder_unavailable");
    }
    #[cfg(target_os = "windows")]
    let opener = PathBuf::from(std::env::var_os("SystemRoot").ok_or("folder_unavailable")?)
        .join("explorer.exe");
    #[cfg(target_os = "macos")]
    let opener = Path::new("/usr/bin/open");
    #[cfg(not(any(windows, target_os = "macos")))]
    let opener = Path::new("/usr/bin/xdg-open");
    let mut child = Command::new(opener)
        .arg(folder)
        .spawn()
        .map_err(|_| "folder_unavailable")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn execute(app: &AppHandle, action: Action) -> Result<Value, Failure> {
    // Native selection can block for minutes. Never hold the child lock while
    // waiting for input, so the owner can still stop the service or exit.
    let request = match action {
        Action::Start | Action::Ping | Action::Viewer { .. } | Action::Open { .. } => {
            json!({"op":"ping"})
        }
        Action::CaptureStart {} => {
            let window = app.get_webview_window("main").ok_or("forbidden")?;
            let Some(request) = capture::choose(&window)? else {
                return Ok(json!({"cancelled":true}));
            };
            request
        }
        _ => serde_json::to_value(&action).map_err(|_| "invalid_request")?,
    };
    let service = app.state::<Service>();
    let mut slot = service.0.lock().map_err(|_| "core_stopped")?;
    if matches!(action, Action::Start) && slot.is_none() {
        let (binary, root) = paths(app)?;
        *slot = Some(Core::start(&binary, &root, 18765)?);
    }
    let core = slot.as_mut().ok_or("core_stopped")?;
    let reply = match core.call(request) {
        Ok(reply) => reply,
        Err("request_too_large") => return Err("request_too_large"),
        Err(error) => {
            slot.take();
            drop(slot);
            if let Some(window) = app.get_webview_window("viewer") {
                let _ = window.destroy();
            }
            return Err(error);
        }
    };
    match action {
        Action::Start => Ok(json!({"root":core.ready.root, "port":core.ready.port,
                                   "version":env!("CARGO_PKG_VERSION")})),
        Action::Viewer { theme } => {
            let url = viewer_url(&core.ready.viewer)?;
            drop(slot);
            viewer(app, url, theme)?;
            Ok(json!({}))
        }
        Action::Open { host } => {
            reveal(Path::new(&core.ready.root), host.as_ref())?;
            Ok(json!({}))
        }
        _ => Ok(reply),
    }
}

#[tauri::command]
async fn manage(window: WebviewWindow, action: Action) -> Result<Value, Failure> {
    if window.label() != "main" || !owner_page(&window.url().map_err(|_| "forbidden")?) {
        return Err("forbidden");
    }
    let app = window.app_handle().clone();
    match action {
        Action::Ready {} => {
            let state = app.state::<Owner>();
            let state = state.lock().map_err(|_| "invalid_request")?;
            let (view, ticket) = state.ready()?;
            return Ok(
                json!({"view":view,"hidden":ticket.is_some(),"ticket":ticket.filter(|_| cfg!(windows))}),
            );
        }
        Action::Start => app
            .state::<Owner>()
            .lock()
            .map_err(|_| "invalid_request")?
            .attach()?,
        Action::Release { ticket, view } => return release_main(&window, ticket, view),
        Action::Quit => {
            app.exit(0);
            return Ok(json!({}));
        }
        _ => {}
    }
    tauri::async_runtime::spawn_blocking(move || execute(&app, action))
        .await
        .map_err(|_| "core_stopped")?
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_main(app)
        }))
        .manage(Service::default())
        .manage(Owner::default())
        .invoke_handler(tauri::generate_handler![manage])
        .setup(|app| {
            let show = MenuItem::with_id(app, "show", "打开忆栖", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出忆栖", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            TrayIconBuilder::new()
                .icon(app.default_window_icon().ok_or("missing icon")?.clone())
                .tooltip("忆栖 EverNook")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main(app),
                    "quit" => request_quit(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(
                        event,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        }
                    ) {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;
            create_main(app.handle())?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main"
                && let WindowEvent::CloseRequested { api, .. } = event
            {
                api.prevent_close();
                if let Some(main) = window.get_webview_window("main") {
                    hide_main(&main);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("EverNook desktop failed to start");
    app.run(|handle, event| match event {
        // Tauri has removed the old label from the window manager by now.
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Destroyed,
            ..
        } if label == "main" => {
            transition(handle, owner::Cycle::destroyed);
        }
        RunEvent::ExitRequested {
            api, code: None, ..
        } => {
            // Destroying the last WebView also requests an exit with no code.
            // The main process still owns the tray, service and capture pipe.
            api.prevent_exit();
            #[cfg(not(windows))]
            request_quit(handle);
        }
        RunEvent::Exit => {
            if let Ok(mut slot) = handle.state::<Service>().0.lock() {
                slot.take();
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_main(handle),
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_version_uses_an_isolated_default_outside_bundle_resources() {
        let dir = tempfile::tempdir().unwrap();
        let resources = dir.path().join("app");
        std::fs::create_dir(&resources).unwrap();
        let root =
            |args: Vec<std::ffi::OsString>| data_root(&resources, dir.path(), args.into_iter());
        assert_eq!(root(vec![]).unwrap(), dir.path().join("EverNookData-0.6"));
        let test = dir.path().join("synthetic");
        assert_eq!(
            root(vec!["--data-dir".into(), test.clone().into()]).unwrap(),
            test
        );
        for bad in [
            resources.clone(),
            resources.join("ledger"),
            PathBuf::from("relative"),
            resources.join("..").join("ledger"),
        ] {
            assert_eq!(
                root(vec!["--data-dir".into(), bad.into()]),
                Err("invalid_directory")
            );
        }
        assert_eq!(root(vec!["--data-dir".into()]), Err("invalid_directory"));
        assert!(!dir.path().join("EverNookData-0.6").exists());
    }

    #[test]
    fn only_the_local_main_window_can_issue_owner_commands() {
        for raw in [
            "http://127.0.0.1:20021/",
            "https://tauri.localhost.example.invalid/",
            "tauri://localhost?unknown",
            "tauri://other",
            "http://tauri.localhost:1234/",
            "tauri://localhost/other",
            "file:///test.html",
        ] {
            assert!(!owner_page(&tauri::Url::parse(raw).unwrap()));
        }
        assert!(owner_page(
            &tauri::Url::parse("http://tauri.localhost/").unwrap()
        ));
        assert!(owner_page(
            &tauri::Url::parse("tauri://localhost/index.html").unwrap()
        ));
        assert!(owner_page(&tauri::Url::parse("tauri://localhost").unwrap()));
        for body in [
            r#"{"op":"shell","command":"help"}"#,
            r#"{"op":"open","path":"C:/"}"#,
            r#"{"op":"connect","host":"../","capture":"normal"}"#,
            r#"{"op":"viewer","theme":"script"}"#,
            r#"{"op":"review","state":"pending","search":"","ceiling":1}"#,
            r#"{"op":"decide","id":"x","accept":1}"#,
            r#"{"op":"capture_start","path":"file.jsonl"}"#,
            r#"{"op":"capture_start","privacy":"normal"}"#,
            r#"{"op":"capture_status","host":"dsh"}"#,
            r#"{"op":"capture_stop","force":true}"#,
            r#"{"op":"model_status","token":"example"}"#,
            r#"{"op":"organize","force":true}"#,
            r#"{"op":"configure","mode":"remote","base_url":"","model":"","key_env":"","micro":true,"dream":false,"at":"21:00","consent":true,"key":"example"}"#,
        ] {
            assert!(serde_json::from_str::<Action>(body).is_err());
        }
        for good in [
            r#"{"op":"viewer"}"#,
            r#"{"op":"viewer","theme":"dark"}"#,
            r#"{"op":"viewer","theme":"light"}"#,
            r#"{"op":"review","state":"current","search":""}"#,
            r#"{"op":"inspect","id":"x"}"#,
            r#"{"op":"decide","id":"x","accept":false}"#,
            r#"{"op":"revise","id":"x","action":"correct","text":"示例"}"#,
            r#"{"op":"revise","id":"x","action":"assert","text":"示例","quote":"示例引文"}"#,
            r#"{"op":"withdraw","id":"x","partner":null}"#,
            r#"{"op":"capture_start"}"#,
            r#"{"op":"capture_status"}"#,
            r#"{"op":"capture_stop"}"#,
            r#"{"op":"model_status"}"#,
            r#"{"op":"organize"}"#,
            r#"{"op":"configure","mode":"off","base_url":"","model":"","key_env":"","micro":false,"dream":false,"at":"21:00","consent":false}"#,
        ] {
            assert!(serde_json::from_str::<Action>(good).is_ok());
        }
    }
}
