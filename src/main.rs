#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod appearance;
mod assets;
mod branding;
mod browser_popup_chrome;
mod download;
mod extension_settings;
mod format;
mod hyprland;
mod ipc;
#[cfg(target_os = "linux")]
mod linux_restore;
#[cfg(any(target_os = "macos", test))]
mod mac_hidden_buffers;
#[cfg(any(target_os = "macos", test))]
mod mac_window;
mod native_host_register;
mod notifications;
mod persistence;
mod prompt_window;
mod resume_window;
mod settings;
mod single_instance;
mod startup;
mod theme_presets;
mod tray;
mod updater;
mod wake_diag;
mod window_icon;
mod window_placement;

use app::{DownloadApp, FilterKind};
use assets::Assets;
#[cfg(windows)]
use branding::APP_USER_MODEL_ID;
use branding::{APP_NAME, MAIN_WINDOW_APP_ID};
use download::{spawn_engine, EngineRuntimeConfig, FileJobStore};
use gpui::{
    actions, point, px, size, AnyWindowHandle, App, AppContext, Application, Bounds, Entity,
    KeyBinding, Menu, MenuItem, OsAction, SharedString, SystemMenuType, WindowBounds,
    WindowDecorations, WindowOptions,
};
use gpui_component::{input, Root, TitleBar};
use ipc::{start_ipc_server, IpcBridge};
use persistence::{app_paths, ensure_app_dirs, load_jobs, load_settings};
use settings::{WindowLayout, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH};
use single_instance::{claim_instance, InstanceRole};
use startup::{apply_launch_at_startup, launched_minimized};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use window_icon::apply_app_icon;
use window_placement::center_window;

actions!(
    rusticdl,
    [
        QuitApp,
        ShowMainWindow,
        HideApp,
        HideOthers,
        MinimizeWindow,
        CloseWindow,
        OpenAbout,
        OpenSettings,
        NewDownload,
    ]
);

type MainAppSlot = Rc<RefCell<Option<(Entity<DownloadApp>, AnyWindowHandle)>>>;

fn main() {
    wake_diag::init();
    set_app_user_model_id();

    // Second launch: activate the existing window and exit (no duplicate UI).
    if claim_instance() == InstanceRole::Secondary {
        return;
    }

    let paths = app_paths();
    let _ = ensure_app_dirs(&paths);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        if let Err(error) = native_host_register::sync_native_host_registration() {
            eprintln!("[native-host] {error}");
        }
    }
    let settings = load_settings(&paths);
    // Keep the OS autostart entry aligned with saved prefs (self-heal after moves/updates).
    let _ = apply_launch_at_startup(settings.launch_at_startup, settings.startup_minimized);
    let start_hidden = launched_minimized();
    let (jobs, state_load_error) = match load_jobs(&paths) {
        Ok(jobs) => (jobs, None),
        Err(error) => {
            eprintln!("rusticdl: {error}");
            (Vec::new(), Some(error))
        }
    };

    // Bound Tokio workers and blocking pool for minimal idle thread/stack overhead:
    // 2 async workers saturate multi-Gbps HTTP/2+HTTP/3 I/O and IPC, while the
    // blocking pool scales up to 16 for disk writes and shrinks back after 5s idle.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .thread_keep_alive(std::time::Duration::from_secs(5))
        .thread_name("rusticdl-rt")
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.enter();

    let (engine, mut event_rx) = spawn_engine(
        jobs.clone(),
        EngineRuntimeConfig::from_settings(&settings),
        Arc::new(FileJobStore {
            paths: paths.clone(),
        }),
    );

    let ipc_bridge = IpcBridge::new(engine.clone(), &settings, paths.clone());
    ipc_bridge.update_jobs(Arc::new(jobs.clone()));
    start_ipc_server(ipc_bridge.clone());

    let (ui_tx, ui_rx) = async_channel::unbounded();
    runtime.spawn(async move {
        while let Some(event) = event_rx.recv().await {
            if ui_tx.send(event).await.is_err() {
                break;
            }
        }
    });

    let initial_settings = settings;
    let initial_jobs = jobs;
    let initial_paths = paths;

    let reopen_ipc = ipc_bridge.clone();
    let application = Application::new().with_assets(Assets::new());
    application.on_reopen(move |cx| {
        reopen_ipc.request_show_window();
        // Before activation: GPUI draws synchronously once the window is key.
        #[cfg(target_os = "macos")]
        crate::mac_hidden_buffers::restore_now_cached();
        cx.activate(true);
    });
    application.run(move |cx: &mut App| {
        gpui_component::init(cx);
        let main_slot: MainAppSlot = Rc::new(RefCell::new(None));
        #[cfg(target_os = "macos")]
        configure_macos_menus(cx, Rc::clone(&main_slot));

        let (window_bounds, needs_center) =
            window_bounds_from_layout(&initial_settings.window_layout, cx);
        let settings = initial_settings;
        let jobs = initial_jobs;
        let paths = initial_paths;
        let engine = engine.clone();
        let ui_rx = ui_rx.clone();
        let ipc_bridge = ipc_bridge.clone();

        cx.spawn(async move |cx| {
            let slot_for_open = Rc::clone(&main_slot);
            let handle = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(window_bounds),
                        titlebar: Some({
                            let mut opts = TitleBar::title_bar_options();
                            opts.title = Some(SharedString::from(APP_NAME));
                            #[cfg(target_os = "macos")]
                            {
                                opts.traffic_light_position = Some(
                                    crate::browser_popup_chrome::macos_traffic_light_position(
                                        app::title_bar::MAIN_TITLE_BAR_H,
                                    ),
                                );
                            }
                            opts
                        }),
                        window_decorations: Some(WindowDecorations::Client),
                        window_min_size: Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT))),
                        // Without an app id, Wayland `activate_window` skips the
                        // xdg-activation token entirely.
                        app_id: Some(MAIN_WINDOW_APP_ID.to_string()),
                        show: !start_hidden,
                        ..Default::default()
                    },
                    move |window, cx| {
                        apply_app_icon(window);
                        let view = cx.new(|cx| {
                            DownloadApp::new(
                                jobs,
                                settings,
                                paths,
                                engine,
                                ui_rx,
                                ipc_bridge,
                                state_load_error,
                                window,
                                cx,
                            )
                        });
                        *slot_for_open.borrow_mut() = Some((view.clone(), window.window_handle()));
                        cx.new(|cx| Root::new(view, window, cx))
                    },
                )
                .expect("open window");

            // Fresh install / invalid restore: GPUI may still place the HWND at the
            // CW_USEDEFAULT cascade corner — re-center with the monitor work area.
            if needs_center {
                let _ = handle.update(cx, |_root, window, _cx| {
                    center_window(window);
                });
            }
        })
        .detach();
    });
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn build_macos_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: APP_NAME.into(),
            items: vec![
                MenuItem::action(format!("About {APP_NAME}"), OpenAbout),
                MenuItem::separator(),
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(format!("Hide {APP_NAME}"), HideApp),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::separator(),
                MenuItem::action(format!("Quit {APP_NAME}"), QuitApp),
            ],
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Download…", NewDownload),
                MenuItem::separator(),
                MenuItem::action("Close Window", CloseWindow),
            ],
        },
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
                MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
            ],
        },
        Menu {
            name: "Window".into(),
            items: vec![
                MenuItem::action("Minimize", MinimizeWindow),
                MenuItem::separator(),
                MenuItem::action(format!("Show {APP_NAME}"), ShowMainWindow),
            ],
        },
    ]
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn configure_macos_menus(cx: &mut App, main_slot: MainAppSlot) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-m", MinimizeWindow, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-n", NewDownload, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
    ]);

    cx.set_menus(build_macos_menus());
    cx.set_dock_menu(vec![MenuItem::action(
        format!("Show {APP_NAME}"),
        ShowMainWindow,
    )]);

    {
        let slot = Rc::clone(&main_slot);
        cx.on_action(move |_: &QuitApp, cx| {
            let main = slot.borrow().as_ref().map(|(view, _)| view.clone());
            if let Some(view) = main {
                view.update(cx, |app, cx| app.force_quit_app(cx));
            } else {
                cx.quit();
            }
        });
    }
    {
        let slot = Rc::clone(&main_slot);
        cx.on_action(move |_: &ShowMainWindow, cx| {
            let main = slot.borrow().as_ref().map(|(view, _)| view.clone());
            if let Some(view) = main {
                view.update(cx, |app, cx| app.restore_main_window_now(cx));
            } else {
                cx.activate(true);
            }
        });
    }
    #[cfg(target_os = "macos")]
    {
        let slot = Rc::clone(&main_slot);
        cx.on_action(move |_: &HideApp, cx| {
            cx.hide();
            let main = slot.borrow().as_ref().map(|(_, handle)| *handle);
            if let Some(handle) = main {
                crate::mac_hidden_buffers::request_hide_handle(handle, cx);
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &MinimizeWindow, cx| {
        if let Some(win) = cx.active_window() {
            let _ = win.update(cx, |_, window, _| window.minimize_window());
        }
    });
    {
        let slot = Rc::clone(&main_slot);
        cx.on_action(move |_: &CloseWindow, cx| {
            let Some(active) = cx.active_window() else {
                return;
            };
            let main = slot.borrow().clone();
            if let Some((view, main_handle)) = main {
                if active == main_handle {
                    let _ = main_handle.update(cx, |_, window, cx| {
                        let should_close =
                            view.update(cx, |app, cx| app.handle_window_should_close(window, cx));
                        if should_close {
                            window.remove_window();
                        }
                    });
                    return;
                }
            }
            let _ = active.update(cx, |_, window, _| window.remove_window());
        });
    }
    {
        let slot = Rc::clone(&main_slot);
        cx.on_action(move |_: &OpenAbout, cx| {
            let Some((view, main_handle)) = slot.borrow().clone() else {
                return;
            };
            view.update(cx, |app, cx| app.restore_main_window_now(cx));
            let _ = main_handle.update(cx, |_, window, cx| {
                view.update(cx, |app, cx| app.open_about_dialog(window, cx));
            });
        });
    }
    {
        let slot = Rc::clone(&main_slot);
        cx.on_action(move |_: &OpenSettings, cx| {
            let Some((view, main_handle)) = slot.borrow().clone() else {
                return;
            };
            view.update(cx, |app, cx| app.restore_main_window_now(cx));
            let _ = main_handle.update(cx, |_, window, cx| {
                view.update(cx, |app, cx| {
                    app.select_filter(FilterKind::Settings, window, cx)
                });
            });
        });
    }
    {
        let slot = Rc::clone(&main_slot);
        cx.on_action(move |_: &NewDownload, cx| {
            let Some((view, main_handle)) = slot.borrow().clone() else {
                return;
            };
            view.update(cx, |app, cx| app.restore_main_window_now(cx));
            let _ = main_handle.update(cx, |_, window, cx| {
                view.update(cx, |app, cx| app.open_add_dialog(window, cx));
            });
        });
    }
}

/// Build GPUI window bounds from the persisted layout.
///
/// Fresh install / missing position → centered default size.
/// Saved position is used only when it still intersects a display.
///
/// Returns `(bounds, needs_native_center)` — the second flag is true when we
/// intended a centered placement and should re-center via Win32 after open.
fn window_bounds_from_layout(layout: &WindowLayout, cx: &App) -> (WindowBounds, bool) {
    let mut layout = layout.clone();
    layout.sanitize();

    let size = size(px(layout.width), px(layout.height));
    let (bounds, needs_center) = match (layout.x, layout.y) {
        (Some(x), Some(y)) => {
            let candidate = Bounds {
                origin: point(px(x), px(y)),
                size,
            };
            if bounds_visible_on_any_display(&candidate, cx) {
                (candidate, false)
            } else {
                (Bounds::centered(None, size, cx), true)
            }
        }
        _ => (Bounds::centered(None, size, cx), true),
    };

    let window_bounds = if layout.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };

    (window_bounds, needs_center && !layout.maximized)
}

fn bounds_visible_on_any_display(bounds: &Bounds<gpui::Pixels>, cx: &App) -> bool {
    cx.displays()
        .iter()
        .any(|display| display.bounds().intersects(bounds))
}

/// Pin the process to a stable AppUserModelID so Start Menu / taskbar / jump
/// lists group under **RusticDL** (matches installer shortcut ApplicationID).
fn set_app_user_model_id() {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

        let wide: Vec<u16> = std::ffi::OsStr::new(APP_USER_MODEL_ID)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(wide.as_ptr())) };
    }
}

#[cfg(test)]
mod macos_menu_tests {
    use super::*;

    #[test]
    fn macos_menu_bar_includes_standard_menus() {
        let menus = build_macos_menus();
        let names: Vec<&str> = menus.iter().map(|m| m.name.as_ref()).collect();
        assert_eq!(names, vec![APP_NAME, "File", "Edit", "Window"]);
    }
}
