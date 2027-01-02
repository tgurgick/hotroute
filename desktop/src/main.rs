//! The floating bar. It shows hotroute's own page in a borderless window that
//! floats above other apps, and stays out of the Dock.
//!
//! Open it with the global hotkey (Option+Space unless `HOTROUTE_HOTKEY` says
//! otherwise) or from the flame in the menu bar. It stays in view while you
//! work in other apps, and goes away on the hotkey, the menu bar icon, or
//! Escape with nothing left to close.

use std::time::Duration;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

const WINDOW: &str = "bar";
const DEFAULT_URL: &str = "http://127.0.0.1:4710";
const DEFAULT_HOTKEY: &str = "alt+space";

fn service_url() -> String {
    std::env::var("HOTROUTE_URL").unwrap_or_else(|_| DEFAULT_URL.into())
}

/// Whether the service answers, so a blank window is never shown.
fn service_is_up(url: &str) -> bool {
    let Some(address) = url.strip_prefix("http://").map(|rest| rest.split('/').next().unwrap_or(rest)) else {
        return true;
    };
    let Ok(mut addresses) = std::net::ToSocketAddrs::to_socket_addrs(address) else { return false };
    addresses.any(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_millis(300)).is_ok())
}

fn show(window: &WebviewWindow) {
    let url = service_url();
    let target = if service_is_up(&url) { url } else { "tauri://localhost".to_string() };
    // Load the page again only when the window is on the other one.
    let on_service = window.url().is_ok_and(|u| u.scheme() == "http");
    if on_service != target.starts_with("http") {
        if let Ok(parsed) = target.parse() {
            let _ = window.navigate(parsed);
        }
    }
    // It stays wherever it was last dragged to.
    let _ = window.show();
    let _ = window.set_focus();
}

fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window(WINDOW) else { return };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
    } else {
        show(&window);
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        toggle(app);
                    }
                })
                .build(),
        )
        .setup(|app| {
            // A menu bar app: no Dock icon, no app menu.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let start = if service_is_up(&service_url()) {
                WebviewUrl::External(service_url().parse()?)
            } else {
                WebviewUrl::App("index.html".into())
            };
            WebviewWindowBuilder::new(app, WINDOW, start)
                .title("hotroute")
                .inner_size(1060.0, 780.0)
                .decorations(false)
                .transparent(true)
                .shadow(false)
                .always_on_top(true)
                .visible_on_all_workspaces(true)
                .skip_taskbar(true)
                .resizable(false)
                .visible(false)
                .center()
                .build()?;

            let hotkey = std::env::var("HOTROUTE_HOTKEY").unwrap_or_else(|_| DEFAULT_HOTKEY.into());
            if let Err(e) = app.global_shortcut().register(hotkey.as_str()) {
                eprintln!("hotroute-bar: could not take the hotkey `{hotkey}`: {e}. Use the menu bar icon, or set HOTROUTE_HOTKEY.");
            }

            let open = MenuItem::with_id(app, "open", format!("Open hotroute  ({hotkey})"), true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit the bar", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;
            TrayIconBuilder::with_id("hotroute")
                .icon_templated(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
                .tooltip("hotroute")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => toggle(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        toggle(tray.app_handle());
                    }
                })
                .build(app)?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("hotroute-bar could not start");
}
