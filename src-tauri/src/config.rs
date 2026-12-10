//! Transport settings, on disk.
//!
//! These live on the Rust side rather than in the webview's localStorage
//! because the app has to be able to bind before any window has loaded. A PC
//! whose only job is to listen should come up receiving, without anyone
//! clicking anything — that is how v1's listener behaved, and requiring a
//! button press was a regression dressed up as a feature.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

/// The port everything binds unless a config says otherwise.
pub const DEFAULT_PORT: u16 = 9001;

/// Deliberately **not** `#[derive(Default)]`.
///
/// `#[serde(default = "…")]` only fills a field that is *missing from a file
/// being parsed*. A derived `Default` ignores those attributes entirely and
/// hands back `u16::default()` and `String::default()` — so
/// `config::load(app).unwrap_or_default()`, which is the path taken on a fresh
/// install where no file exists yet, produced `port: 0` and an **empty
/// talk_shortcut**. An empty spec makes `keys::bind` return early, so the first
/// run of a push-to-talk application had no push-to-talk key, and nothing
/// anywhere reported it: the shortcut list only lists keys that were attempted.
impl Default for Config {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            peer: String::new(),
            manual: Vec::new(),
            labels: HashMap::new(),
            volumes: HashMap::new(),
            talk_shortcut: default_talk_shortcut(),
            shortcuts: HashMap::new(),
            order: Vec::new(),
            passphrase: String::new(),
            input_device: None,
            output_device: None,
            presets: default_presets(),
            start_delay: default_start_delay(),
            headphones: false,
            sounds: Sounds::default(),
            watched: Vec::new(),
            groups: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub port: u16,
    pub peer: String,
    /// Addresses typed in manually, kept alongside whatever mDNS finds.
    ///
    /// Discovery is not enough on its own: plenty of networks filter mDNS, a PC
    /// on another subnet is never discovered, and v1 kept a hand-maintained
    /// roster for exactly those reasons. A typed address is also the only fix
    /// for the v1 case of a machine whose name would not resolve at all.
    ///
    /// `default` so a config written before this field existed still loads —
    /// otherwise adding a setting would silently reset everyone's port.
    #[serde(default)]
    pub manual: Vec<String>,

    /// Your own name for a machine, by address — "Rafi" rather than "DEVS002".
    ///
    /// A PC name is what the machine calls itself, which is rarely what you
    /// call the person sitting at it. This wins over both the discovered name
    /// and the one carried in heartbeats, because it is the only one somebody
    /// chose on purpose.
    #[serde(default)]
    pub labels: HashMap<String, String>,

    /// Hold this to talk. A single key by default so it can be *held*, and one
    /// nothing else tends to claim.
    #[serde(default = "default_talk_shortcut")]
    pub talk_shortcut: String,

    /// Rebound keys, by the id `keys::EDITABLE` gives them. Absent means the
    /// default, so a config written before a key existed still loads and a
    /// default can be improved later without overriding somebody's choice.
    #[serde(default)]
    pub shortcuts: HashMap<String, String>,

    /// The order PCs are shown in, by address, and so the order `Ctrl+1…9`
    /// counts in. Anything not listed follows, by name.
    ///
    /// Chosen rather than alphabetical because the numbers are only worth
    /// learning if they hold still. Sorted by name, the person you talk to most
    /// is whichever letter they happen to start with, and adding one machine
    /// renumbers everybody after it.
    #[serde(default)]
    pub order: Vec<String>,

    /// The room passphrase. Empty means no room: everything travels in the
    /// clear, which is what this was before.
    ///
    /// Shared by every machine that should hear each other, the way a WiFi
    /// password is. Stored in plain text here because the app has to be able to
    /// derive the key without anyone present to type it — a PC whose whole job
    /// is to listen comes up receiving with nobody sitting at it.
    #[serde(default)]
    pub passphrase: String,

    /// Microphone and speakers by name, or the system default when empty.
    ///
    /// Worth choosing rather than always taking the default: the default input
    /// on a Windows PC is regularly a webcam microphone or a virtual device
    /// left behind by a meeting app, and the failure is silent — the stream
    /// opens, the counters move, and nobody hears anything.
    #[serde(default)]
    pub input_device: Option<String>,
    #[serde(default)]
    pub output_device: Option<String>,

    /// Canned messages, each on its own key. This is what "auto message" means
    /// here: a short editable list sent with one keystroke and no typing —
    /// not auto-replies, and not scheduled announcements.
    #[serde(default = "default_presets")]
    pub presets: Vec<Preset>,

    /// Seconds to wait before binding, when Windows started the app at login.
    ///
    /// Zero disables it. Only applied on a login start — pressing Start, or
    /// launching by hand, binds immediately, because then there is somebody
    /// watching who can read the error.
    #[serde(default = "default_start_delay")]
    pub start_delay: u64,

    /// Keep hearing others while talking. Only safe on headphones: with
    /// speakers it puts everyone's voice back into this microphone. Off unless
    /// somebody turns it on, and per machine, because it is a fact about the
    /// desk rather than about the room. See `audio::HEADPHONES`.
    #[serde(default)]
    pub headphones: bool,

    /// Which sounds play, and how loud. Kept here rather than in the webview's
    /// storage so it survives a reinstall the way every other setting does.
    #[serde(default)]
    pub sounds: Sounds,

    /// Machines, by address, whose going offline and coming back is worth a
    /// tone. Chosen per PC: a tone for every machine in an office is a tone
    /// every time anyone shuts down, and nobody listens to that for a week.
    #[serde(default)]
    pub watched: Vec<String>,

    /// Named sets of machines to talk or write to together — "Devs", "Front
    /// desk". By address, like labels, so a renamed PC stays in its groups.
    #[serde(default)]
    pub groups: Vec<Group>,

    /// How loud each person is to this listener, 0.0 to 2.0, by address like
    /// labels. Missing means 1.0. See `audio::GAINS`.
    #[serde(default)]
    pub volumes: HashMap<String, f32>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    /// Who the group is, as opposed to what it is called.
    ///
    /// An id rather than the name, because the aim follows the group: renaming
    /// "Devs" to "Dev team" while it is selected must keep talking to the same
    /// people. Keyed by name, a rename looked exactly like a delete plus an add,
    /// and the window fell back to everyone. Carrying a rename through as an
    /// extra argument would have worked for one edit at a time and for nothing
    /// else — an id survives any edit, from anywhere, without being told.
    ///
    /// Empty in a config written before groups had one; `load` fills it in and
    /// writes it back, so it is stable from the first launch that reads it.
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub members: Vec<String>,
}

/// A fresh group id: eight random bytes as hex. Random rather than counted,
/// because two windows — or a hand-edited file — must never mint the same one.
pub fn new_group_id() -> String {
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() {
        // Practically unreachable, and still worth an id: the clock is unique
        // enough among the handful of groups one machine has.
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        b = (n as u64).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Give every group without an id one. True when anything changed, so the
/// caller knows the file needs writing back.
pub fn fill_group_ids(groups: &mut [Group]) -> bool {
    let mut changed = false;
    for g in groups.iter_mut().filter(|g| g.id.trim().is_empty()) {
        g.id = new_group_id();
        changed = true;
    }
    changed
}

/// Check and tidy the groups the window wants saved.
///
/// Refuses rather than repairs. This used to drop a blank name or a repeat
/// silently — so renaming B to "Devs", when A was already "Devs", deleted B and
/// everyone in it, and the window showed it vanish with no word why. A plain
/// error keeps the editor open with the name still in it.
///
/// Names compare without case, since "devs" and "Devs" side by side in the
/// strip are two chips nobody can tell apart. Members are sorted and deduped:
/// `dedup` alone only removes neighbours, and the window adds them in click
/// order.
pub fn clean_groups(groups: Vec<Group>) -> std::result::Result<Vec<Group>, String> {
    let mut clean: Vec<Group> = Vec::new();
    for mut g in groups {
        g.name = g.name.trim().to_string();
        if g.name.is_empty() {
            return Err("A group needs a name.".into());
        }
        let lower = g.name.to_lowercase();
        if clean.iter().any(|c| c.name.to_lowercase() == lower) {
            return Err(format!("There is already a group called {}.", g.name));
        }
        g.members.sort();
        g.members.dedup();
        clean.push(g);
    }
    fill_group_ids(&mut clean);
    Ok(clean)
}

/// One switch per sound and one volume for all of them.
///
/// The defaults are the ones that stay quiet unless something needs you. The
/// key click is off because on speakers your microphone is already open when it
/// plays, so it goes out to the room.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Sounds {
    /// A message arrived while the window was not being looked at.
    pub message: bool,
    /// Somebody started talking to you.
    pub voice: bool,
    /// Your own talk key, down and up.
    pub key: bool,
    /// A watched PC went offline or came back.
    pub presence: bool,
    /// 0.0 to 1.0.
    pub volume: f32,
}

impl Default for Sounds {
    fn default() -> Self {
        Self {
            message: true,
            voice: true,
            key: false,
            presence: true,
            volume: 0.7,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub label: String,
    pub text: String,
    /// Empty means the preset exists but has no key — useful, since there are
    /// only so many combinations worth spending.
    #[serde(default)]
    pub shortcut: String,
}

fn default_talk_shortcut() -> String {
    "F8".to_string()
}

/// Ten seconds, counted from the moment Windows launches the app — which is
/// already after the boot itself, so this is only the tail: WiFi associating and
/// the audio endpoints being enumerated, both of which finish after the login
/// shell has run its Run key.
///
/// Not a timeout on the socket. That binds `0.0.0.0` and succeeds with no
/// network at all, which is exactly why the failure this guards against is
/// silent — what is actually early is `discovery`, which registers its
/// advertisement against whichever interfaces exist at that instant, and audio,
/// which picks a device from whatever has enumerated so far. Both come up
/// looking fine and simply find nobody.
///
/// Waiting is an admission of a race rather than a fix for one. The alternative
/// is polling the network stack for "ready", and there is no definition of ready
/// that mDNS and WASAPI both agree with.
fn default_start_delay() -> u64 {
    10
}

/// Empty on purpose.
///
/// This is a tool for directing people, not for chatting with them, so shipped
/// pleasantries were wrong. The mechanism stays — anyone who wants a key that
/// fires "come to my desk" can add one — but nothing is invented on their
/// behalf.
fn default_presets() -> Vec<Preset> {
    Vec::new()
}

fn path(app: &AppHandle) -> Result<PathBuf> {
    let dir = app
        .path()
        .app_config_dir()
        .context("no app config directory")?;
    fs::create_dir_all(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir.join("transport.json"))
}

/// A port given on the command line, which wins over the saved one and is not
/// written back.
///
/// Two instances on one machine share this config file, so without an override
/// the second one either fails to bind or saves its port over the first's. That
/// only happens while testing, and it is exactly when it is most confusing.
///
/// `zetta-com.exe --port 9002`
/// Did Windows start this at login, rather than a person?
///
/// The autostart plugin is told to append this when it writes the Run entry, so
/// the flag is set by the same code that created the entry — nothing has to be
/// kept in step with a registry value written months ago.
pub fn autostarted() -> bool {
    std::env::args().skip(1).any(|a| a == AUTOSTART_FLAG)
}

/// Passed to the plugin and looked for by [`autostarted`]. One constant, so the
/// two cannot drift apart — a typo here would be a flag nobody ever sees set.
pub const AUTOSTART_FLAG: &str = "--autostart";

pub fn port_override() -> Option<u16> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--port" {
            return args.next().and_then(|v| v.parse().ok());
        }
        if let Some(v) = a.strip_prefix("--port=") {
            return v.parse().ok();
        }
    }
    None
}

/// What `--dnd` asked for. Another program (a dashboard) switches do-not-disturb by
/// launching the app again with it: the single-instance callback hands the
/// argument to the running copy, and the second process exits without a window.
///
/// `zetta-com.exe --dnd on|off|toggle` (or `--dnd=on`)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DndArg {
    On,
    Off,
    Toggle,
}

impl DndArg {
    /// The state DND should end up in, given the state it is in now.
    pub fn apply(self, now: bool) -> bool {
        match self {
            DndArg::On => true,
            DndArg::Off => false,
            DndArg::Toggle => !now,
        }
    }
}

/// `--dnd` from an argument list, the program name first, as both
/// `std::env::args` and the single-instance callback give it. An unknown value
/// is `None` rather than a guess: a typo must not switch anything.
pub fn dnd_arg<S: AsRef<str>>(args: &[S]) -> Option<DndArg> {
    let mut it = args.iter().skip(1).map(|a| a.as_ref());
    while let Some(a) = it.next() {
        let val = if a == "--dnd" {
            it.next()
        } else if let Some(v) = a.strip_prefix("--dnd=") {
            Some(v)
        } else {
            continue;
        };
        return match val.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("on") => Some(DndArg::On),
            Some("off") => Some(DndArg::Off),
            Some("toggle") => Some(DndArg::Toggle),
            _ => None,
        };
    }
    None
}

/// `None` when there is nothing saved yet, or when what is saved cannot be
/// read. A corrupt config must not stop the app launching — it just means the
/// window opens stopped, which is recoverable manually.
pub fn load(app: &AppHandle) -> Option<Config> {
    let p = path(app).ok()?;
    let raw = fs::read_to_string(&p).ok()?;
    match serde_json::from_str::<Config>(&raw) {
        Ok(mut c) => {
            // Drop the pleasantries an earlier build shipped. Removing them
            // from the defaults did nothing for anyone who had already run it,
            // because they were written to disk on the first successful bind.
            const SHIPPED: [&str; 3] = ["On my way", "Lunch?", "Call me"];
            c.presets.retain(|p| {
                !SHIPPED.contains(&p.text.as_str()) && !SHIPPED.contains(&p.label.as_str())
            });

            // Repair a config written before `Config` had a real `Default`.
            // The derived one produced an empty talk shortcut, and any save
            // after that wrote the empty string to disk — where serde reads it
            // back happily, because the field is present. Fixing the default
            // alone would leave every machine that has already run the app
            // without a push-to-talk key, permanently and silently.
            if c.talk_shortcut.trim().is_empty() {
                eprintln!("[config] talk shortcut was empty, restoring the default");
                c.talk_shortcut = default_talk_shortcut();
            }
            if c.port == 0 {
                c.port = DEFAULT_PORT;
            }

            // Groups saved before they had ids get them now, and the file is
            // written at once. Minting them on every read instead would give
            // the same group a new id each time, and an aim that held the old
            // one would find its group gone.
            if fill_group_ids(&mut c.groups) {
                if let Err(e) = save(app, &c) {
                    eprintln!("[config] group ids not saved: {e:#}");
                }
            }

            Some(c)
        }
        Err(e) => {
            eprintln!("[config] ignoring unreadable {}: {e}", p.display());
            None
        }
    }
}

pub fn save(app: &AppHandle, cfg: &Config) -> Result<()> {
    let p = path(app)?;
    let json = serde_json::to_string_pretty(cfg)?;
    fs::write(&p, json).with_context(|| format!("writing {}", p.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dnd_arg_reads_every_spelling_and_refuses_a_typo() {
        let p = |s: &[&str]| dnd_arg(s);
        assert_eq!(p(&["zetta-com.exe", "--dnd", "on"]), Some(DndArg::On));
        assert_eq!(p(&["x", "--dnd", "OFF"]), Some(DndArg::Off));
        assert_eq!(p(&["x", "--port", "9002", "--dnd=toggle"]), Some(DndArg::Toggle));
        assert_eq!(p(&["x", "--dnd", "maybe"]), None);
        assert_eq!(p(&["x", "--dnd"]), None);
        assert_eq!(p(&["x", "--autostart"]), None);
        // The program name is never read as an argument.
        assert_eq!(p(&["--dnd=on"]), None);
        assert_eq!(p(&[]), None);
    }

    #[test]
    fn dnd_arg_applies_to_the_current_state() {
        for now in [false, true] {
            assert!(DndArg::On.apply(now));
            assert!(!DndArg::Off.apply(now));
            assert_eq!(DndArg::Toggle.apply(now), !now);
        }
    }

    #[test]
    fn a_config_from_before_sounds_existed_still_loads() {
        let old = r#"{"port":9001,"peer":"","manual":[],"talkShortcut":"F8"}"#;
        let cfg: Config = serde_json::from_str(old).unwrap();
        assert!(!cfg.headphones);
        assert!(cfg.watched.is_empty());
        assert!(cfg.sounds.message && cfg.sounds.voice && !cfg.sounds.key);
    }

    #[test]
    fn a_config_from_before_volumes_existed_loads_with_none() {
        let old = r#"{"port":9001,"peer":"","manual":[],"talkShortcut":"F8"}"#;
        let cfg: Config = serde_json::from_str(old).unwrap();
        assert!(cfg.volumes.is_empty());
    }

    #[test]
    fn groups_saved_before_ids_existed_load_and_get_one() {
        let old = r#"{"port":9001,"peer":"","manual":[],"talkShortcut":"F8",
            "groups":[{"name":"Devs","members":["10.0.0.1:9001"]},
                      {"name":"Desk","members":[]}]}"#;
        let mut cfg: Config = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.groups[0].name, "Devs");
        assert!(cfg.groups[0].id.is_empty());
        assert!(fill_group_ids(&mut cfg.groups));
        assert!(!cfg.groups[0].id.is_empty());
        assert_ne!(cfg.groups[0].id, cfg.groups[1].id);
        // A second pass changes nothing, so ids are stable once written.
        let before = cfg.groups.clone();
        assert!(!fill_group_ids(&mut cfg.groups));
        assert_eq!(cfg.groups, before);
    }

    fn group(id: &str, name: &str, members: &[&str]) -> Group {
        Group {
            id: id.into(),
            name: name.into(),
            members: members.iter().map(|m| m.to_string()).collect(),
        }
    }

    #[test]
    fn a_repeated_name_is_refused_not_dropped() {
        let e = clean_groups(vec![group("a", "Devs", &[]), group("b", " devs ", &[])]);
        assert_eq!(e.unwrap_err(), "There is already a group called devs.");
    }

    #[test]
    fn a_blank_name_is_refused() {
        assert!(clean_groups(vec![group("a", "  ", &[])]).is_err());
    }

    #[test]
    fn members_are_deduped_even_when_not_adjacent() {
        let g = clean_groups(vec![group("a", "Devs", &["x", "y", "x"])]).unwrap();
        assert_eq!(g[0].members, ["x", "y"]);
        assert_eq!(g[0].id, "a");
    }

    #[test]
    fn a_new_group_gets_an_id() {
        let g = clean_groups(vec![group("", "Desk", &[])]).unwrap();
        assert_eq!(g[0].id.len(), 16);
    }

    #[test]
    fn a_half_written_sounds_block_keeps_the_rest_at_default() {
        let s: Sounds = serde_json::from_str(r#"{"voice":false}"#).unwrap();
        assert!(!s.voice);
        assert!(s.message && s.presence);
        assert_eq!(s.volume, 0.7);
    }
}
