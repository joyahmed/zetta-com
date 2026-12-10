//! Wiring only.
//!
//! The parts each own one job: `audio` captures and plays, `net` moves bytes,
//! `session` joins those two, `discovery` finds machines, `commands` is what
//! the window can ask for, `keys` is what a keypress does. This file builds the
//! app out of them and does nothing else — it used to hold all of it, and at
//! seven hundred lines it had stopped being readable.

mod audio;
mod commands;
mod config;
mod discovery;
#[cfg(test)]
mod ipc_shape;
mod keys;
#[cfg(target_os = "windows")]
mod log;
mod net;
mod notify;
mod room;
mod session;
mod state;
mod status;
#[cfg(target_os = "windows")]
mod winshell;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, WindowEvent,
};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_global_shortcut::ShortcutState;

use keys::{reveal, toggle, Bindings, BindingsState, ShortcutList, Shortcuts};
use state::{NetState, Ptt};

/// Bring the transport up from the saved settings, or report why it could not.
///
/// `None` is not fatal: the window still opens, stopped, so whatever is wrong
/// can be corrected by hand. Shared by the launch path and the delayed one so
/// there is one description of what auto-start means.
fn bring_up(
    port: u16,
    cfg: &config::Config,
    ptt: &Arc<AtomicBool>,
    aim: Arc<Mutex<net::Aim>>,
) -> Option<session::Session> {
    match session::start(
        port,
        &cfg.peer,
        &cfg.manual,
        cfg.labels.clone(),
        cfg.order.clone(),
        cfg.passphrase.clone(),
        commands::audio_prefs(cfg),
        ptt.clone(),
        aim,
    ) {
        Ok(s) => {
            eprintln!("[net] auto-started on {port} -> {}", cfg.peer);
            notify::session_restart();
            status::ok();
            Some(s)
        }
        Err(e) => {
            eprintln!("[net] auto-start failed: {e:#}");
            status::error(format!("auto-start failed: {e:#}"));
            None
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Created before the builder because both the shortcut handler and the
    // session need them, and the handler is installed while the app is being
    // configured rather than after.
    // Before anything else, and before anything that can fail: a release build
    // has no stderr, so until this runs every diagnostic in the app is written
    // to nowhere. See `log`.
    //
    // The "starting" line itself is written in `setup`, not here: a second
    // launch (`--dnd on` from a dashboard, or a double-click) opens the same log and
    // exits inside the single-instance plugin, and a start line from it would
    // tell anyone reading the log that the app had restarted when it had not.
    #[cfg(target_os = "windows")]
    let log_path = log::to_file();

    // Windows resolves a toast's name and icon from the process
    // AppUserModelID, and without one the notification library falls back to
    // PowerShell's — which is why every toast was captioned "Windows
    // PowerShell".
    #[cfg(target_os = "windows")]
    winshell::register("com.joy.zetta-com", "Zetta Com");

    let ptt = Arc::new(AtomicBool::new(false));
    let bindings: Bindings = Arc::new(Mutex::new(Vec::new()));
    let listing: ShortcutList = Arc::new(Mutex::new(Vec::new()));

    let ptt_for_handler = ptt.clone();
    let bindings_for_handler = bindings.clone();

    let mut builder = tauri::Builder::default();

    // One instance, unless a port was given on the command line.
    //
    // Closing the window hides to the tray, so a running app is invisible — and
    // every later launch would take a second copy that cannot bind the port or
    // claim the hotkeys, and would look simply broken. v1 hit this too: two
    // copies of the listener were the cause of its reported echo, and a mutex
    // was the fix there as this is here.
    //
    // The override is the exception on purpose. Running two deliberately, for
    // testing, is the one time a second instance is wanted.
    //
    // A later launch with `--dnd on|off|toggle` is a remote control, not a
    // person opening the app: it switches DND here and shows nothing. The
    // second process exits inside the plugin, before any window of its own.
    if config::port_override().is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if let Some(arg) = config::dnd_arg(&argv) {
                let now = audio::DND.load(std::sync::atomic::Ordering::Relaxed);
                eprintln!("[app] --dnd {arg:?} from another launch");
                commands::apply_dnd(app, arg.apply(now));
                return;
            }
            eprintln!("[app] already running — showing the existing window");
            reveal(app);
        }));
    }

    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // Start with the machine, off, in the tray. An intercom that has to be
        // launched is one that is not listening when somebody calls you — and
        // the person calling gets silence, which looks exactly like being
        // ignored. The flag is what tells the app it was Windows that started
        // it and not a person; see `config::autostarted`.
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![config::AUTOSTART_FLAG]),
        ))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, shortcut, event| {
                    let action = {
                        let list = match bindings_for_handler.lock() {
                            Ok(l) => l,
                            Err(e) => e.into_inner(),
                        };
                        list.iter()
                            .find(|(s, _)| s == shortcut)
                            .map(|(_, a)| a.clone())
                    };
                    let Some(action) = action else { return };
                    let pressed = matches!(event.state(), ShortcutState::Pressed);
                    keys::dispatch(app, &ptt_for_handler, action, pressed);
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            commands::net_start,
            commands::net_stop,
            commands::net_stats,
            commands::net_peers,
            commands::local_name,
            commands::config_get,
            commands::ptt_held,
            commands::set_headphones,
            commands::set_dnd,
            commands::dnd_get,
            commands::set_sounds,
            commands::set_volume,
            commands::set_watched,
            commands::send_text,
            commands::messages,
            commands::manual_peers,
            commands::get_target,
            commands::set_target,
            commands::set_target_group,
            commands::set_groups,
            commands::set_label,
            commands::audio_devices,
            commands::set_audio_devices,
            commands::set_shortcut,
            commands::set_order,
            commands::room_new,
            commands::room_code,
            commands::set_passphrase,
            commands::set_start_delay,
            keys::shortcuts,
        ])
        .setup(move |app| {
            // Only the instance that stays running gets this far: a second
            // launch has already exited inside the single-instance plugin.
            #[cfg(target_os = "windows")]
            {
                eprintln!(
                    "--- Zetta Com {} starting, pid {} ---",
                    env!("CARGO_PKG_VERSION"),
                    std::process::id()
                );
                if let Some(path) = &log_path {
                    eprintln!("[log] {}", path.display());
                }
            }

            // The window is configured hidden, and revealed here — before
            // anything that can fail, so a broken tray leaves a visible window
            // rather than a process with no way to reach it.
            //
            // It is configured that way because the alternative is worse on the
            // one launch that matters: a login start would paint the whole
            // window, then hide it a moment later, so every boot would flash the
            // app on screen and take focus off whatever the user was doing.
            //
            // `--dnd` with no copy running starts this one in the tray with DND
            // as asked, rather than refusing: the caller wanted a running
            // intercom in that state, and a window popping up for a remote
            // control would be a surprise. DND is still never saved.
            let autostarted = config::autostarted();
            let dnd_arg = config::dnd_arg(&std::env::args().collect::<Vec<_>>());
            if autostarted {
                eprintln!("[app] started by Windows — staying in the tray");
            } else if dnd_arg.is_some() {
                eprintln!("[app] started with --dnd — staying in the tray");
            } else {
                reveal(app.handle());
            }

            let show = MenuItem::with_id(app, "show", "Show", true, None::<&str>)?;
            // Unticked at every launch, because DND is never saved — see
            // `audio::DND`.
            let dnd = CheckMenuItem::with_id(app, "dnd", "Do not disturb", true, false, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &dnd, &quit])?;
            app.manage(state::DndItem(dnd));

            TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("Zetta Com")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => reveal(app),
                    // Flipped from the live flag rather than read off the
                    // item: Windows ticks a check item itself on click, and
                    // whether that has happened yet by now is not ours to
                    // know. apply_dnd sets the tick to match either way.
                    "dnd" => commands::apply_dnd(
                        app,
                        !audio::DND.load(std::sync::atomic::Ordering::Relaxed),
                    ),
                    "quit" => app.exit(0),
                    _ => {}
                })
                // Left click toggles, the way a tray icon is expected to: it is
                // the same one gesture that put the window away. Focus is not
                // consulted here — clicking the tray has already taken focus off
                // the window, so asking would answer "not focused" every time
                // and the icon could only ever open. The menu's Show stays a
                // plain show: an item that says Show and hides is a lie.
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle(tray.app_handle(), false);
                    }
                })
                .build(app)?;

            notify::init(app.handle().clone());
            // After the tray item exists, so its tick matches.
            if let Some(arg) = dnd_arg {
                commands::apply_dnd(app.handle(), arg.apply(false));
            }
            let cfg = config::load(app.handle()).unwrap_or_default();
            audio::HEADPHONES.store(cfg.headphones, std::sync::atomic::Ordering::Relaxed);
            audio::set_gains(&cfg.volumes);
            keys::register_all(&app.handle().clone(), &bindings, &listing, &cfg);
            app.manage(Ptt(ptt.clone()));
            app.manage(Shortcuts(listing.clone()));
            app.manage(BindingsState(bindings.clone()));
            // Before any transport exists, so the commands can aim while
            // stopped and every transport built from here shares the one aim.
            let targets = state::TargetState::new();
            let aim = targets.aim.clone();
            app.manage(targets);

            // Auto-start from the saved settings. A PC whose job is to listen
            // must come up receiving without anyone clicking anything: it may
            // be in another room, it may have no microphone, and it may have
            // nobody sitting at it. Requiring a button press made a listener
            // depend on a person, which is the one thing v1 got right.
            //
            // Settings come from disk rather than the webview's localStorage,
            // because binding has to happen before any window has loaded, and
            // from a file rather than the environment, because two ways to
            // configure one thing guarantees an afternoon spent on "why is it
            // using the other port".
            //
            // The port is resolved once and then reported: a log that
            // misreports which port is in use is worse than no log.
            let port = config::port_override().unwrap_or(cfg.port);

            // On a login start, wait before binding — see `config::start_delay`.
            // Windows runs the Run key while it is still bringing the network
            // up, so binding immediately fails against an adapter that has no
            // address yet, and mDNS advertises on a stack that is not there.
            //
            // The state is managed empty first and filled from the thread,
            // because `manage` can only be called once and the commands must
            // exist from the moment the window loads either way.
            let delay = if autostarted { cfg.start_delay } else { 0 };
            if delay == 0 {
                app.manage(NetState(Mutex::new(bring_up(port, &cfg, &ptt, aim))));
            } else {
                app.manage(NetState(Mutex::new(None)));
                eprintln!("[net] waiting {delay}s for the network before binding");
                let handle = app.handle().clone();
                let ptt = ptt.clone();
                let aim = aim.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(delay));
                    // Re-read rather than reusing the config from launch: the
                    // window has been up for the whole wait, and the port may
                    // have been changed in it.
                    let cfg = config::load(&handle).unwrap_or_default();
                    let port = config::port_override().unwrap_or(cfg.port);
                    let state = handle.state::<NetState>();
                    let mut guard = match state.0.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    // Somebody pressed Start during the wait. Binding now would
                    // drop a transport that is already working and rebind the
                    // same port, which is the one thing this delay exists to
                    // avoid doing at a moment nobody is watching.
                    if guard.is_some() {
                        return eprintln!("[net] already started by hand — not auto-starting");
                    }
                    *guard = bring_up(port, &cfg, &ptt, aim);
                });
            }

            // Last, so the first status.json already knows whether the
            // transport came up. See `status`.
            status::spawn(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Hide rather than quit: the intercom has to keep receiving
                // while its window is shut. Quit lives in the tray menu, and
                // is the only way out once this is in place.
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            // Tray Quit ends here. status.json says the app stopped on purpose,
            // so a reader can tell that from a crash (which leaves
            // `running: true` going stale).
            if let tauri::RunEvent::Exit = event {
                status::exit(app);
            }
        });
}
