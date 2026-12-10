//! `status.json`: what this running copy is doing, for other programs to read.
//!
//! Skyhold (a machine dashboard) used to work this out by parsing the log —
//! the last "starting" line, every peer that came and went since, any panic.
//! That breaks as soon as the log rotates or a line changes wording. This file
//! says it outright, next to `transport.json`:
//!
//! ```json
//! {"schema":1,"app":"zetta-com","version":"1.5.2","pid":1234,"running":true,
//!  "started_at":"2026-12-10T08:00:00Z","updated_at":"2026-12-10T08:00:14Z",
//!  "dnd":false,"listening":true,"port":9001,"peers":3,"connected":2,
//!  "last_error":null}
//! ```
//!
//! Written whole to a temporary file and renamed over the old one, so a reader
//! never sees half of it. Written at start, within two seconds of any change,
//! and at least every `HEARTBEAT` while running — a `updated_at` older than that
//! with `running: true` means the process died without saying so. On a clean
//! exit it is written once more with `running: false`.
//!
//! Best-effort throughout, like the log: a file nobody may be reading must
//! never be the reason the intercom stops.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::state::NetState;

/// Bump only when a field changes meaning or goes away; adding one is not a
/// reason to.
const SCHEMA: u32 = 1;

/// How often the file is rewritten when nothing has changed. A reader treats
/// anything much older than this as a dead process.
const HEARTBEAT: Duration = Duration::from_secs(15);

/// How often the state is looked at for a change.
const TICK: Duration = Duration::from_secs(2);

/// The last thing that went wrong starting the transport, until a start works.
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Set once the exit write has happened, so a tick that was already under way
/// cannot put `running: true` back afterwards.
static STOPPED: AtomicBool = AtomicBool::new(false);

/// One writer at a time: the ticker, a DND switch and the exit all write, and
/// they share one temporary file name.
static WRITING: Mutex<()> = Mutex::new(());

static STARTED: Mutex<Option<u64>> = Mutex::new(None);

/// What changes while the app runs. Compared tick to tick to decide whether to
/// write early.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub dnd: bool,
    pub listening: bool,
    pub port: Option<u16>,
    pub peers: usize,
    pub connected: usize,
    pub last_error: Option<String>,
}

#[derive(Serialize)]
struct Doc<'a> {
    schema: u32,
    app: &'static str,
    version: &'static str,
    pid: u32,
    running: bool,
    started_at: String,
    updated_at: String,
    dnd: bool,
    listening: bool,
    port: Option<u16>,
    peers: usize,
    connected: usize,
    last_error: Option<&'a str>,
}

/// The file's text. Pure, so the shape can be tested without an app.
pub fn render(s: &Snapshot, running: bool, pid: u32, started: u64, now: u64) -> String {
    let doc = Doc {
        schema: SCHEMA,
        app: "zetta-com",
        version: env!("CARGO_PKG_VERSION"),
        pid,
        running,
        started_at: rfc3339(started),
        updated_at: rfc3339(now),
        dnd: s.dnd,
        listening: s.listening,
        port: s.port,
        peers: s.peers,
        connected: s.connected,
        last_error: s.last_error.as_deref(),
    };
    serde_json::to_string_pretty(&doc).unwrap_or_default()
}

/// Write `text` to `dir/status.json` through a temporary file and a rename.
/// `std::fs::rename` replaces an existing file on Windows too.
pub fn write_atomic(dir: &Path, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("status.json");
    let tmp = dir.join("status.json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`, UTC. Hand-rolled rather than a date
/// crate for one format: the civil-from-days step is Howard Hinnant's.
pub fn rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Remember why the transport did not start. Cleared by [`ok`].
pub fn error(msg: String) {
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
}

/// A start worked: the last error no longer describes the app.
pub fn ok() {
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn gather(app: &AppHandle) -> Snapshot {
    let mut s = Snapshot {
        dnd: crate::audio::DND.load(Ordering::Relaxed),
        last_error: LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        ..Snapshot::default()
    };
    if let Some(net) = app.try_state::<NetState>() {
        let guard = net.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = guard.as_ref() {
            let peers = session.peers();
            s.listening = true;
            s.port = Some(session.stats().port);
            s.peers = peers.len();
            s.connected = peers.iter().filter(|p| p.live).count();
        }
    }
    s
}

fn write(app: &AppHandle, s: &Snapshot, running: bool) {
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if running && STOPPED.load(Ordering::Relaxed) {
        return;
    }
    let Ok(dir) = app.path().app_config_dir() else {
        return;
    };
    let started = STARTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_else(now);
    let text = render(s, running, std::process::id(), started, now());
    if let Err(e) = write_atomic(&dir, &text) {
        eprintln!("[status] not written: {e}");
    }
    // Inside the lock, so no tick can slip in between this write and the flag.
    if !running {
        STOPPED.store(true, Ordering::Relaxed);
    }
}

/// Write now, from wherever something just changed.
pub fn poke(app: &AppHandle) {
    write(app, &gather(app), true);
}

/// Start the writer: once now, then on every change and every `HEARTBEAT`.
pub fn spawn(app: AppHandle) {
    STARTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(now);
    std::thread::spawn(move || {
        let mut last: Option<Snapshot> = None;
        let mut written = Instant::now();
        loop {
            if STOPPED.load(Ordering::Relaxed) {
                return;
            }
            let s = gather(&app);
            if last.as_ref() != Some(&s) || written.elapsed() >= HEARTBEAT {
                write(&app, &s, true);
                last = Some(s);
                written = Instant::now();
            }
            // Here as well as in the audio thread, which only runs while the
            // transport does: a stopped app still logs.
            #[cfg(target_os = "windows")]
            crate::log::rotate_if_big();
            std::thread::sleep(TICK);
        }
    });
}

/// The last word, on a clean exit: `running: false`, nothing listening.
pub fn exit(app: &AppHandle) {
    // Only the copy that ran `spawn` speaks for the app. A second launch that
    // got as far as exiting must not mark the running one stopped.
    if STARTED.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        return;
    }
    let s = Snapshot {
        dnd: crate::audio::DND.load(Ordering::Relaxed),
        last_error: LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        ..Snapshot::default()
    };
    write(app, &s, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_known_instants() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_765_324_800), "2025-12-10T00:00:00Z");
        assert_eq!(rfc3339(1_796_947_199), "2026-12-10T23:59:59Z");
    }

    #[test]
    fn render_has_every_field_skyhold_reads() {
        let s = Snapshot {
            dnd: true,
            listening: true,
            port: Some(9001),
            peers: 3,
            connected: 2,
            last_error: None,
        };
        let v: serde_json::Value = serde_json::from_str(&render(&s, true, 42, 0, 60)).unwrap();
        assert_eq!(v["schema"], 1);
        assert_eq!(v["app"], "zetta-com");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["pid"], 42);
        assert_eq!(v["running"], true);
        assert_eq!(v["started_at"], "1970-01-01T00:00:00Z");
        assert_eq!(v["updated_at"], "1970-01-01T00:01:00Z");
        assert_eq!(v["dnd"], true);
        assert_eq!(v["listening"], true);
        assert_eq!(v["port"], 9001);
        assert_eq!(v["peers"], 3);
        assert_eq!(v["connected"], 2);
        assert!(v["last_error"].is_null());
        assert_eq!(v.as_object().unwrap().len(), 13);

        let stopped = Snapshot {
            last_error: Some("bind: in use".into()),
            ..Snapshot::default()
        };
        let v: serde_json::Value =
            serde_json::from_str(&render(&stopped, false, 42, 0, 0)).unwrap();
        assert_eq!(v["running"], false);
        assert!(v["port"].is_null());
        assert_eq!(v["last_error"], "bind: in use");
    }

    #[test]
    fn write_atomic_replaces_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("zetta-com-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = write_atomic(&dir, "one").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "one");
        write_atomic(&dir, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        assert!(!dir.join("status.json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
