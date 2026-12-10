//! Every command the window can call.
//!
//! Commands return `Result<_, String>` rather than `anyhow::Result` because
//! anyhow's error type is not serialisable across the IPC boundary. The
//! conversion belongs here, at the edge, not inside the modules doing the work.

use std::sync::atomic::Ordering;

use tauri::{Manager, State};

use crate::state::{DndItem, NetState, Ptt, Target, TargetState};
use crate::{audio, config, discovery, keys, net, room, session};

/// Bind the socket and start audio, replacing whatever was running.
///
/// The settings come from disk rather than from the arguments, apart from the
/// port and the fallback address, so that pressing Start uses the same
/// configuration the app would have auto-started with.
#[tauri::command]
pub fn net_start(
    app: tauri::AppHandle,
    state: State<NetState>,
    ptt: State<Ptt>,
    targets: State<TargetState>,
    port: u16,
    peer: String,
) -> Result<(), String> {
    // A port on the command line wins, so a second instance started for testing
    // cannot be dragged back onto the first one's port by the shared config.
    let port = config::port_override().unwrap_or(port);
    let saved = config::load(&app).unwrap_or_default();
    let prefs = audio_prefs(&saved);
    let saved_order = saved.order.clone();
    let saved_pass = saved.passphrase.clone();
    let (manual, labels) = (saved.manual, saved.labels);
    let mut guard = state.0.lock().map_err(|e| e.to_string())?;
    // Drop any existing transport before binding, or starting on the same port
    // fails with "address already in use" against ourselves.
    *guard = None;
    *guard = Some(
        session::start(port, &peer, &manual, labels, saved_order, saved_pass, prefs, ptt.0.clone(), targets.aim.clone()).map_err(|e| {
            let msg = format!("{e:#}");
            crate::status::error(format!("start failed: {msg}"));
            msg
        })?,
    );
    crate::status::ok();
    drop(guard);
    crate::notify::session_restart();

    // Saved only after a successful bind, so a setting that cannot work is
    // never the one restored at next launch.
    // Merged into whatever is already there rather than replacing it, or
    // pressing Start would silently wipe the presets and the key bindings.
    // Not saved when the port came from the command line: an override is for
    // this run, and writing it back would move the other instance next launch.
    if config::port_override().is_none() {
        let mut cfg = config::load(&app).unwrap_or_default();
        cfg.port = port;
        cfg.peer = peer;
        cfg.manual = manual;
        if let Err(e) = config::save(&app, &cfg) {
            eprintln!("[config] not saved: {e:#}");
        }
    }
    Ok(())
}

/// The saved device names, in the shape `audio` wants them.
///
/// An empty string means "no preference" rather than a device called "" — that
/// is what clearing a field leaves behind, and it would otherwise be a name
/// nothing can ever match.
pub fn audio_prefs(cfg: &config::Config) -> audio::Prefs {
    let some = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    audio::Prefs {
        input: some(&cfg.input_device),
        output: some(&cfg.output_device),
    }
}

/// Change one key, or clear it back to its default with an empty string.
///
/// The spec is Tauri's own format — "CommandOrControl+Shift+KeyK", "F8" — built
/// by the window from the key that was actually pressed, so nobody has to know
/// that syntax exists.
///
/// Saved only after the registration is attempted, and the result is reported:
/// a combination another application already owns registers as nothing at all,
/// and writing it to disk as though it had worked is how a key that does
/// nothing becomes permanent.
#[tauri::command]
pub fn set_shortcut(
    app: tauri::AppHandle,
    bindings: State<keys::BindingsState>,
    shortcuts: State<keys::Shortcuts>,
    id: String,
    spec: String,
) -> Result<Vec<keys::ShortcutInfo>, String> {
    if !keys::EDITABLE.iter().any(|(k, _, _)| *k == id) {
        return Err(format!("{id} is not a key that can be changed"));
    }

    let mut cfg = config::load(&app).unwrap_or_default();
    let spec = spec.trim().to_string();
    if spec.is_empty() {
        cfg.shortcuts.remove(&id);
    } else {
        cfg.shortcuts.insert(id.clone(), spec);
    }
    // Kept in step, or an older build reading this config would go back to
    // whatever it said before.
    if id == "talk" {
        cfg.talk_shortcut = keys::spec_for(&cfg, "talk");
    }

    keys::rebind(&app, &bindings.inner().0, &shortcuts.inner().0, &cfg);
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;

    let l = shortcuts.inner().0.lock().map_err(|e| e.to_string())?;
    Ok(l.clone())
}

/// A fresh passphrase for a new room. Generated here, not typed: a passphrase
/// somebody invents is a passphrase somebody else guesses.
#[tauri::command]
pub fn room_new() -> String {
    room::generate()
}

/// The short code for a passphrase, so two machines can be compared without
/// either of them showing the passphrase itself.
#[tauri::command]
pub fn room_code(passphrase: String) -> Option<String> {
    room::code(&passphrase)
}

/// Join a room, or leave it with an empty passphrase.
///
/// Rebinds: the key is built when the socket is, and every packet in flight is
/// sealed with it. Returns the new room code so the window can show what it
/// actually joined rather than what was typed.
#[tauri::command]
pub fn set_passphrase(
    app: tauri::AppHandle,
    state: State<NetState>,
    ptt: State<Ptt>,
    targets: State<TargetState>,
    passphrase: String,
) -> Result<Option<String>, String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    cfg.passphrase = passphrase.trim().to_string();
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;

    let mut guard = state.0.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        *guard = None;
        *guard = Some(
            session::start(
                config::port_override().unwrap_or(cfg.port),
                &cfg.peer,
                &cfg.manual,
                cfg.labels.clone(),
                cfg.order.clone(),
                cfg.passphrase.clone(),
                audio_prefs(&cfg),
                ptt.0.clone(),
                targets.aim.clone(),
            )
            .map_err(|e| format!("{e:#}"))?,
        );
        crate::notify::session_restart();
    }
    Ok(room::code(&cfg.passphrase))
}

/// Put the roster in the order you want, by address.
///
/// Applied in place, like a rename: this decides which PC is `Ctrl+1`, but it
/// never reaches the socket, so it must not cost a rebind.
///
/// Only the addresses given are ordered — anything else follows by name. That
/// means a machine you have never seen does not have to be in this list, and
/// one you order today keeps its place when it goes offline and comes back.
#[tauri::command]
pub fn set_order(
    app: tauri::AppHandle,
    state: State<NetState>,
    order: Vec<String>,
) -> Result<(), String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    cfg.order = order;
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;

    let guard = state.0.lock().map_err(|e| e.to_string())?;
    if let Some(s) = guard.as_ref() {
        s.set_order(cfg.order.clone());
    }
    Ok(())
}

/// Every microphone and every pair of speakers the machine can offer.
#[tauri::command]
pub fn audio_devices() -> (Vec<String>, Vec<String>) {
    audio::devices()
}

/// Choose a microphone or speakers, or clear either back to the system default.
///
/// Rebinds, because the pipeline chooses its devices when it is built. Renaming
/// a PC no longer restarts anything, but this genuinely has to.
#[tauri::command]
pub fn set_audio_devices(
    app: tauri::AppHandle,
    state: State<NetState>,
    ptt: State<Ptt>,
    targets: State<TargetState>,
    input: Option<String>,
    output: Option<String>,
) -> Result<(), String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    cfg.input_device = input;
    cfg.output_device = output;
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;

    let mut guard = state.0.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        *guard = None;
        *guard = Some(
            session::start(
                config::port_override().unwrap_or(cfg.port),
                &cfg.peer,
                &cfg.manual,
                cfg.labels.clone(),
                cfg.order.clone(),
                cfg.passphrase.clone(),
                audio_prefs(&cfg),
                ptt.0.clone(),
                targets.aim.clone(),
            )
            .map_err(|e| format!("{e:#}"))?,
        );
        crate::notify::session_restart();
    }
    Ok(())
}

/// Add or remove a hand-entered peer, then rebind so it takes effect.
///
/// Restarting rather than mutating the live list: the roster changes rarely,
/// and a rebind is one code path instead of two that have to agree.
#[tauri::command]
pub fn manual_peers(
    app: tauri::AppHandle,
    state: State<NetState>,
    ptt: State<Ptt>,
    targets: State<TargetState>,
    add: Option<String>,
    remove: Option<String>,
) -> Result<Vec<String>, String> {
    let mut cfg = config::load(&app).unwrap_or_default();

    if let Some(entry) = add {
        let entry = entry.trim().to_string();
        if entry.is_empty() {
            return Err("Enter an address like 192.168.0.42:9001.".into());
        }
        // Checked before it is stored, so a typo is refused while you are
        // looking at it rather than logged quietly on the next restart.
        net::resolve_v4(&entry).map_err(|e| format!("{e:#}"))?;
        if !cfg.manual.contains(&entry) {
            cfg.manual.push(entry);
        }
    }
    if let Some(entry) = remove {
        cfg.manual.retain(|e| *e != entry);
    }

    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;

    // Only rebind if it was already running; otherwise the list is simply
    // saved for whenever Start is pressed.
    let mut guard = state.0.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        *guard = None;
        *guard = Some(
            session::start(cfg.port, &cfg.peer, &cfg.manual, cfg.labels.clone(), cfg.order.clone(), cfg.passphrase.clone(), audio_prefs(&cfg), ptt.0.clone(), targets.aim.clone())
                .map_err(|e| format!("{e:#}"))?,
        );
        crate::notify::session_restart();
    }
    Ok(cfg.manual)
}

/// Everyone discovered on the LAN, live or recently gone. Empty when the
/// transport is stopped, and also on a network that filters mDNS — which is a
/// normal condition, not an error, and the reason peers can be added manually.
#[tauri::command]
pub fn net_peers(state: State<NetState>) -> Result<Vec<discovery::Peer>, String> {
    Ok(state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .as_ref()
        .map(|s| s.peers())
        .unwrap_or_default())
}

/// Send a line of text to everyone live.
///
/// A separate command from anything to do with voice, on purpose: in v1 one
/// keypress both pinged somebody and opened the mic to them, and when the ping
/// arrived and the voice did not there was no way to tell which half had
/// failed. Same socket underneath, separate action on top.
#[tauri::command]
pub fn send_text(state: State<NetState>, text: String) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    match state.0.lock().map_err(|e| e.to_string())?.as_ref() {
        Some(s) => {
            s.send_text(text);
            Ok(())
        }
        None => Err("Not running — press Start first.".into()),
    }
}

/// Give a machine your own name for it, or clear it with an empty string.
///
/// Applied to the running session in place. It used to rebuild the session the
/// way adding a peer does, on the reasoning that one code path beats two — but
/// a label never reaches the socket, and rebuilding meant unbinding the port
/// and immediately rebinding it. The old socket was still being released by its
/// reader thread, so renaming failed with
///
/// ```text
/// binding 0.0.0.0:9001: Only one usage of each socket address … (os error 10048)
/// ```
///
/// and left the transport stopped until Start was pressed again. Teardown waits
/// for its threads now, so the rebuild would work — but the right fix is not to
/// rebuild for a display name in the first place.
#[tauri::command]
pub fn set_label(
    app: tauri::AppHandle,
    state: State<NetState>,
    addr: String,
    label: String,
) -> Result<(), String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    let label = label.trim().to_string();
    if label.is_empty() {
        cfg.labels.remove(&addr);
    } else {
        cfg.labels.insert(addr, label);
    }
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;

    let guard = state.0.lock().map_err(|e| e.to_string())?;
    if let Some(s) = guard.as_ref() {
        s.set_labels(cfg.labels.clone());
    }
    Ok(())
}

/// The one way the aim changes. Every path goes through here — a chip in the
/// window, a global key, a group being saved — so none of them can set what
/// the socket sends to and forget to tell the window, which is how the talk
/// bar came to say one name while the keys were talking to another.
///
/// Resolves against the groups on disk, stores both the choice and the
/// addresses, and emits `target` with the choice as it now stands. Works with
/// the transport stopped: the choice is kept, and Start sends to it.
pub fn apply_target(app: &tauri::AppHandle, target: Target) {
    let groups = config::load(app).unwrap_or_default().groups;
    let (target, aim) = crate::state::resolve(&target, &groups);
    let state = app.state::<TargetState>();
    {
        let mut t = match state.target.lock() {
            Ok(t) => t,
            Err(e) => e.into_inner(),
        };
        let mut a = match state.aim.lock() {
            Ok(a) => a,
            Err(e) => e.into_inner(),
        };
        *t = target.clone();
        *a = aim;
    }
    crate::notify::target(&target);
}

/// Who you are talking to right now. Read by the window when it loads and
/// whenever the transport starts or stops; the `target` event covers the rest.
#[tauri::command]
pub fn get_target(targets: State<TargetState>) -> Target {
    match targets.target.lock() {
        Ok(t) => t.clone(),
        Err(e) => e.into_inner().clone(),
    }
}

/// Aim voice and text at one machine, or at everyone when `addr` is null.
///
/// This is the whole of per-person targeting: every send is already a unicast
/// to each recipient in turn, so addressing one person is a shorter list rather
/// than a different protocol.
#[tauri::command]
pub fn set_target(app: tauri::AppHandle, addr: Option<String>) -> Result<(), String> {
    let target = match addr.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) => Target::Pc {
            addr: net::resolve_v4(a).map_err(|e| format!("{e:#}"))?.to_string(),
        },
        None => Target::Everyone,
    };
    apply_target(&app, target);
    Ok(())
}

/// Aim at a saved group, by its id. Members are read from the config now and
/// again whenever the groups are saved, so an edit applies without aiming
/// again, and a rename keeps the aim.
#[tauri::command]
pub fn set_target_group(app: tauri::AppHandle, id: String) -> Result<(), String> {
    let cfg = config::load(&app).unwrap_or_default();
    let group = cfg
        .groups
        .iter()
        .find(|g| g.id == id)
        .ok_or_else(|| "That group no longer exists.".to_string())?;
    apply_target(
        &app,
        Target::Group {
            id: group.id.clone(),
            name: group.name.clone(),
        },
    );
    Ok(())
}

/// Replace the saved groups, or refuse with a reason the window can show.
///
/// A blank or repeated name is an error, not something to drop quietly — see
/// `config::clean_groups`. Returns what was saved, ids and all, so the window
/// shows what Rust kept rather than what it sent. Then the aim is resolved
/// again, so a group you are talking to follows its edit: new members are
/// heard at once, a rename keeps it selected, and deleting it aims at nobody.
#[tauri::command]
pub fn set_groups(
    app: tauri::AppHandle,
    targets: State<TargetState>,
    groups: Vec<config::Group>,
) -> Result<Vec<config::Group>, String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    cfg.groups = config::clean_groups(groups)?;
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;
    let current = get_target(targets);
    apply_target(&app, current);
    Ok(cfg.groups)
}

/// The message log, newest last. Polled with everything else.
#[tauri::command]
pub fn messages(state: State<NetState>) -> Result<Vec<net::Message>, String> {
    Ok(state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .as_ref()
        .map(|s| s.messages())
        .unwrap_or_default())
}

/// Whether the push-to-talk key is down right now. Polled with everything else
/// rather than pushed as an event: the UI already asks four times a second, and
/// a second channel would be one more thing to keep in agreement with reality.
#[tauri::command]
pub fn ptt_held(ptt: State<Ptt>) -> bool {
    ptt.0.load(Ordering::Relaxed)
}

/// Turn the headphones switch on or off. Live: the next 10 ms of playback
/// already follows it, nothing restarts.
#[tauri::command]
pub fn set_headphones(app: tauri::AppHandle, on: bool) -> Result<(), String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    cfg.headphones = on;
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;
    crate::audio::HEADPHONES.store(on, Ordering::Relaxed);
    Ok(())
}

/// Switch do-not-disturb, from wherever: the window's switch, the tray item.
///
/// One place does all three things a switch means — the live flag the playback
/// callback and heartbeat read, the tray tick, and the event that tells the
/// window — so no path can do two of them and forget the third. Nothing is
/// saved: see `audio::DND` for why it starts off at every launch.
pub fn apply_dnd(app: &tauri::AppHandle, on: bool) {
    audio::DND.store(on, Ordering::Relaxed);
    if let Some(item) = app.try_state::<DndItem>() {
        let _ = item.0.set_checked(on);
    }
    eprintln!("[app] do not disturb {}", if on { "on" } else { "off" });
    crate::notify::dnd(on);
    // Now, not at the next tick: whoever switched it (a dashboard's --dnd) reads
    // status.json straight after.
    crate::status::poke(app);
}

/// Turn do-not-disturb on or off from the window.
#[tauri::command]
pub fn set_dnd(app: tauri::AppHandle, on: bool) {
    apply_dnd(&app, on);
}

/// Whether do-not-disturb is on. Asked once when the window loads; after that
/// the `dnd` event keeps it in step with the tray.
#[tauri::command]
pub fn dnd_get() -> bool {
    audio::DND.load(Ordering::Relaxed)
}

/// Set how loud one person is to you, 0.0 to 2.0. Live: the mixer reads it on
/// the next frame. 1.0 is stored as no entry, so the file stays small.
#[tauri::command]
pub fn set_volume(app: tauri::AppHandle, addr: String, gain: f32) -> Result<(), String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    let gain = if gain.is_nan() { 1.0 } else { gain.clamp(0.0, crate::audio::MAX_GAIN) };
    if gain == 1.0 {
        cfg.volumes.remove(&addr);
    } else {
        cfg.volumes.insert(addr, gain);
    }
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;
    crate::audio::set_gains(&cfg.volumes);
    Ok(())
}

/// Save which sounds play and how loud. The window plays them, so there is
/// nothing to apply here beyond writing it down.
#[tauri::command]
pub fn set_sounds(app: tauri::AppHandle, sounds: config::Sounds) -> Result<(), String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    cfg.sounds = sounds;
    cfg.sounds.volume = cfg.sounds.volume.clamp(0.0, 1.0);
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))
}

/// Start or stop watching a PC for going offline. Returns the whole list, so
/// the window never holds a copy that disagrees with the file.
#[tauri::command]
pub fn set_watched(app: tauri::AppHandle, addr: String, on: bool) -> Result<Vec<String>, String> {
    let mut cfg = config::load(&app).unwrap_or_default();
    cfg.watched.retain(|a| *a != addr);
    if on {
        cfg.watched.push(addr);
    }
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;
    Ok(cfg.watched)
}

/// The name this machine advertises itself under, so the UI can show you which
/// entry in everyone else's roster is you.
#[tauri::command]
pub fn local_name() -> String {
    discovery::local_name()
}

/// What the app will auto-start with, or `None` if it has never been
/// configured. The UI reads this to fill its fields rather than keeping its own
/// copy, so there is one source of truth for what this machine does.
#[tauri::command]
pub fn config_get(app: tauri::AppHandle) -> Option<config::Config> {
    config::load(&app)
}

/// How long a login start waits before binding, in seconds.
///
/// Clamped rather than validated: this is a number typed into a box, and the
/// only two ways to get it wrong are a wait so long the intercom is deaf for
/// half the morning, and a negative one. Five minutes is past any plausible
/// boot; zero is a legitimate answer and means "do not wait".
#[tauri::command]
pub fn set_start_delay(app: tauri::AppHandle, seconds: u64) -> Result<u64, String> {
    let seconds = seconds.min(300);
    let mut cfg = config::load(&app).unwrap_or_default();
    cfg.start_delay = seconds;
    config::save(&app, &cfg).map_err(|e| format!("{e:#}"))?;
    Ok(seconds)
}

#[tauri::command]
pub fn net_stop(state: State<NetState>) -> Result<(), String> {
    *state.0.lock().map_err(|e| e.to_string())? = None;
    Ok(())
}

/// `None` when the transport is stopped. The UI polls this on a timer rather
/// than receiving an event per packet: at 50 packets a second per peer, one IPC
/// message each would melt the webview, and polling decouples the redraw rate
/// from the packet rate for free.
#[tauri::command]
pub fn net_stats(state: State<NetState>) -> Result<Option<net::Stats>, String> {
    Ok(state
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .as_ref()
        .map(|h| h.stats()))
}

