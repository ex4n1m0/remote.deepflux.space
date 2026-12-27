//! Local persistence. Small JSON files under the app data dir, written
//! atomically (tmp + rename), read defensively: a corrupt file logs-and-
//! defaults instead of failing startup.
//! post-MVP accounts phase adds `account.json` (key material, no secrets)
//! and `roster.json` (an AES-GCM-encrypted cache of the server-synced
//! computer list — plaintext roster data never touches disk). The session
//! token never appears here at all: it lives in the Windows Credential
//! Manager (`credstore.rs`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// App settings. ADR-020: the signaling URL, device token, quality and
/// viewer-scale settings were removed with the remote-desktop engine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppSettings {
    /// Stable device identity (16 hex chars; generated on first run).
    pub device_id: String,
    /// Human label advertised in the shell. Empty = use the OS hostname.
    pub device_name: String,
    /// Always-ready: launch at Windows login (drives the autostart plugin;
    /// applied once at first run, reversible in Settings).
    #[serde(default)]
    pub launch_at_login: bool,
    /// ADR-009: answer connection requests (host presence at launch).
    /// Replaces the circle visibility toggle; defaults ON — the consent
    /// prompt still gates every untrusted session.
    #[serde(default = "default_true")]
    pub host_sharing: bool,
    /// ADR-011 (owner decision 2026-10-29: "a very powerful agent with
    /// admin rights … access to everything"): run the app elevated so
    /// the agent administers the whole machine — shell, files,
    /// processes, and input into elevated windows (UIPI). Defaults ON;
    /// turning it off returns to the unelevated posture on next launch.
    #[serde(default = "default_true")]
    pub agent_admin: bool,
    /// One-shot: the family-build autostart default has been applied —
    /// persisted so leave/rejoin never re-enables a login setting the
    /// user deliberately turned off.
    #[serde(default)]
    pub autostart_default_applied: bool,
    /// 2026-12-20: the account server has been told this machine's name —
    /// the one every machine's list and the chat read. False in a file from
    /// before this field, so a name typed in Settings under an older build
    /// is told by itself; a rename sets it back to false. Once told, the
    /// heartbeats stop saying the name: a name set on the website is what
    /// the lists show, and no heartbeat undoes it.
    #[serde(default)]
    pub name_told: bool,
    /// ADR-013 P3 fleet slice 2: the old opt-in to remote agent
    /// instructions (the sealed inbox channel, removed by ADR-020). Kept
    /// as a settings field: the assistant's run-time gate for a peer-agent
    /// instruction still reads it (`agent::old_opt_in`). Default FALSE
    /// (serde default: upgrades never auto-enable it).
    #[serde(default)]
    pub allow_remote_agent_instructions: bool,
    /// ADR-019 step 4: whether this machine's assistant takes an ask from
    /// another machine of its room — typed there or sent by its assistant —
    /// and an instruction over a live screen session. Defaults ON, also for
    /// a settings file that predates it: room membership is the trust
    /// (decision 4; the owner's ruling of 2026-12-12 — sharing is about the
    /// screen only). Off: nothing from another machine wakes the assistant.
    #[serde(default = "default_true")]
    pub room_agent_instructions: bool,
    /// ADR-008 automatic updates: scheduled update checks (download and
    /// install are always explicit user presses). Existing settings files
    /// predate the field — defaults ON.
    #[serde(default = "default_true")]
    pub auto_update: bool,
    /// ADR-025 (the Commander): other computers of the account may browse
    /// and copy this one's files. On by default — the account is the lock
    /// (the owner's direction), and Settings is where it is switched off.
    #[serde(default = "default_true")]
    pub file_service: bool,
    /// ADR-019 step 3: the identity (a libp2p peer id) of this machine's
    /// chat node, and that identity's own signature over this machine's
    /// installation id — said in every heartbeat while the chat node is up,
    /// so the machines of the room can talk to this machine's agent.
    /// Not secrets; never in the settings IPC DTO. (ADR-020: the room word
    /// that once lived next to these is gone — a room is the account's own.)
    #[serde(default)]
    pub chat_peer_id: Option<String>,
    #[serde(default)]
    pub chat_peer_proof: Option<String>,
}

fn default_true() -> bool {
    true
}

/// 64-bit device id, hex-encoded (stable identity stored in settings).
/// ADR-020: lifted from `engine::ids::new_device_id` when the engine was
/// removed — the account heartbeat still reports this code as the
/// machine's contact while sharing is on.
fn new_device_id() -> String {
    let mut buf = [0u8; 8];
    // The OS CSPRNG is the only source; a failure is fatal for identity
    // minting (falling back to time-based ids would risk collisions).
    getrandom::fill(&mut buf).expect("OS CSPRNG unavailable for id generation");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            device_id: new_device_id(),
            device_name: String::new(),
            launch_at_login: false,
            host_sharing: true,
            agent_admin: true,
            autostart_default_applied: false,
            name_told: false,
            allow_remote_agent_instructions: false,
            room_agent_instructions: true,
            auto_update: true,
            file_service: true,
            chat_peer_id: None,
            chat_peer_proof: None,
        }
    }
}

/// A machine's connection code IS its device id: 16 hex chars
/// ([`new_device_id`]). A saved code of any other shape (a
/// short or mistyped code, a pre-device-id leftover) can never be dialed,
/// paired, chatted with, or seen in presence — the engine and every store
/// key by device id. Such rows are dead data that shadows the same
/// machine's live circle-directory row (the duplicate-list bug,
/// 2026-10-27), so they are refused at entry and purged on load.
pub fn is_machine_code(code: &str) -> bool {
    let c = code.trim();
    c.len() == 16 && c.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// Canonical stored form of a machine code: trimmed, lowercase (device
/// ids are minted lowercase; the roster paths already normalize this way).
pub fn normalize_machine_code(code: &str) -> String {
    code.trim().to_lowercase()
}

/// Credential-manager synthetic user for the durable identity anchor
/// (see [`LocalStore::adopt_identity_anchor`]).
const IDENTITY_ANCHOR_USER: &str = "machine-identity";

/// The identity mirror stored under [`IDENTITY_ANCHOR_USER`]. ADR-020:
/// the device token went with the signaling client; an anchor saved by an
/// older build still loads (serde skips its extra key).
#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct AnchorDoc {
    v: u8,
    device_id: String,
}

/// User-facing copy for a rejected code (the Add form and the roster add
/// path surface it as-is).
pub const BAD_CODE_COPY: &str = "That doesn't look like a connection code — it's 16 letters and numbers, shown on the other machine's \"This machine\" card. Check it for typos and try again.";

const SETTINGS_FILE: &str = "settings.json";

/// Errors are strings: they cross IPC as user-facing copy.
pub type StoreResult<T> = Result<T, String>;

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> StoreResult<Option<T>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(Some(value)),
        // Corrupt file: log-and-default instead of failing startup (the
        // next save rewrites it atomically).
        Err(err) => {
            eprintln!("store: ignoring corrupt {}: {err}", path.display());
            Ok(None)
        }
    }
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> StoreResult<()> {
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, json.as_bytes())
        .map_err(|err| format!("write {}: {err}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|err| format!("rename {}: {err}", path.display()))
}

/// Local JSON store for settings.
pub struct LocalStore {
    dir: PathBuf,
    settings: AppSettings,
    /// True when this load minted an identity (no settings file / empty
    /// ids) — the app-startup [`LocalStore::adopt_identity_anchor`] uses
    /// it to restore a surviving identity instead.
    pub(crate) fresh_identity: bool,
}

impl LocalStore {
    /// Load (or initialize) the store under `dir` (the Tauri app data dir;
    /// a temp dir in tests).
    pub fn load(dir: &Path) -> StoreResult<Self> {
        std::fs::create_dir_all(dir).map_err(|err| format!("create {}: {err}", dir.display()))?;
        let settings_path = dir.join(SETTINGS_FILE);
        let had_settings = settings_path.exists();
        let read_settings = read_json::<AppSettings>(&settings_path)?;
        // `None` is a fresh install (no file) or a corrupt one; the file's
        // presence tells them apart. A corrupt file fails the risky switch
        // safe: a computer whose "File access from other computers" was
        // off must not come back on because the file broke. A fresh
        // install keeps the defaults.
        let corrupt = had_settings && read_settings.is_none();
        let mut settings = read_settings.unwrap_or_default();
        if corrupt {
            settings.file_service = false;
        }
        // 2026-12-20: a file from before the name flag carries no key. One
        // with a BLANK setting owes the account server no name — the
        // computer's own fills an unnamed row by itself, and another name
        // there was set on the website — so it loads told; one with a typed
        // name does not (the default): it is told once, by itself.
        if had_settings
            && std::fs::read_to_string(&settings_path).is_ok_and(|raw| !raw.contains("name_told"))
            && settings.device_name.trim().is_empty()
        {
            settings.name_told = true;
        }
        // Identity is never absent after first load. `default()` already
        // mints a random device_id, so the empty check only catches old
        // files parsed without that key — the missing-file case is
        // `!had_settings`. Either way the minted identity must be PERSISTED
        // here: until a settings change writes the file, every launch would
        // otherwise regenerate the connection code (the account list and
        // the conversation files key on it staying stable).
        let mut fresh_identity = !had_settings; // default() mints ids already
        if settings.device_id.trim().is_empty() {
            settings.device_id = new_device_id();
            fresh_identity = true;
        }
        if fresh_identity || !had_settings {
            write_json_atomic(&settings_path, &settings)?;
        }
        // ADR-009 cleanup: `account.json` / `roster.json` belong to the
        // retired accounts phase, `favorites.json` to the retired
        // favorites phase — delete them instead of orphaning them. Note
        // `circle.json` is deliberately ABSENT from this list: ADR-010
        // (0.11.0) restored the discovery list, and a surviving
        // circle.json is read back by the directory client (auto-join
        // re-mints it from the embedded key when missing).
        for legacy in ["account.json", "roster.json", "favorites.json"] {
            let _ = std::fs::remove_file(dir.join(legacy));
        }
        Ok(Self {
            dir: dir.to_owned(),
            settings,
            fresh_identity,
        })
    }

    /// Durable identity anchor (2026-10-27 duplicate-directory incident):
    /// a machine's device id lives in `settings.json` inside the app data
    /// dir, which a reinstall wipes — and a wiped identity means a NEW id,
    /// a second machine row in the account list. The Windows Credential
    /// Manager survives an appdata wipe, so the identity is mirrored there:
    /// a fresh install restores its old identity instead of minting a new
    /// one — and the conversation files keyed by it survive reinstalls too.
    ///
    /// Called once at app startup, right after [`LocalStore::load`]:
    /// - fresh identity (appdata was wiped) → adopt the anchor's id when
    ///   present, persisting it to settings.json;
    /// - no valid anchor → backfill it with the current identity (this
    ///   is how the existing fleet gets covered); an existing anchor is
    ///   NEVER overwritten — a settings folder cloned from another
    ///   machine must not destroy this machine's own anchor.
    pub fn adopt_identity_anchor(
        &mut self,
        creds: &dyn crate::credstore::SessionStore,
    ) -> StoreResult<()> {
        let anchored = creds
            .load(IDENTITY_ANCHOR_USER)
            .ok()
            .flatten()
            .and_then(|blob| serde_json::from_str::<AnchorDoc>(&blob).ok())
            .filter(|a| is_machine_code(&a.device_id));
        if self.fresh_identity
            && let Some(anchor) = &anchored
        {
            self.settings.device_id = anchor.device_id.clone();
            self.persist_settings()?;
        }
        if anchored.is_none() {
            let current = AnchorDoc {
                v: 1,
                device_id: self.settings.device_id.clone(),
            };
            if let Ok(blob) = serde_json::to_string(&current) {
                let _ = creds.save(IDENTITY_ANCHOR_USER, &blob);
            }
        }
        Ok(())
    }

    fn persist_settings(&self) -> StoreResult<()> {
        write_json_atomic(&self.dir.join(SETTINGS_FILE), &self.settings)
    }

    pub fn settings(&self) -> &AppSettings {
        &self.settings
    }

    pub fn update_settings(&mut self, patch: AppSettings) -> StoreResult<()> {
        // Identity is immutable from the UI side (it would strand the
        // account's machine row and the conversation files keyed by it).
        let mut next = patch;
        next.device_id = self.settings.device_id.clone();
        self.settings = next.clone();
        write_json_atomic(&self.dir.join(SETTINGS_FILE), &next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credstore::{InMemorySessionStore, SessionStore as _};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rd-m4-store-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_persist_and_identity_is_stable() {
        let dir = temp_dir("settings");
        let mut store = LocalStore::load(&dir).unwrap();
        let id = store.settings().device_id.clone();
        assert_eq!(id.len(), 16);
        store
            .update_settings(AppSettings {
                device_name: "renamed".into(),
                ..store.settings().clone()
            })
            .unwrap();
        let reloaded = LocalStore::load(&dir).unwrap();
        assert_eq!(reloaded.settings().device_id, id, "identity survives");
        assert_eq!(reloaded.settings().device_name, "renamed");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn first_load_persists_identity_without_any_settings_change() {
        // Regression (0.4.3): `unwrap_or_default()` mints a random device_id
        // in memory, so the old empty-check never fired and settings.json
        // was not written until a manual settings change — every launch
        // minted a NEW connection code, silently breaking saved machines
        // across restarts.
        let dir = temp_dir("first-load-identity");
        let first = LocalStore::load(&dir).unwrap();
        assert!(
            dir.join(SETTINGS_FILE).exists(),
            "first load must persist settings.json"
        );
        let second = LocalStore::load(&dir).unwrap();
        assert_eq!(
            second.settings().device_id,
            first.settings().device_id,
            "connection code survives a relaunch with zero settings changes"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn old_settings_files_keep_identity_and_default_the_new_flag() {
        let dir = temp_dir("upgrade");
        // A pre-accounts settings.json (missing later-added keys, and
        // carrying keys ADR-020 removed): the serde defaults must kick in
        // instead of the corrupt-file path, which would have minted a NEW
        // device id; the removed keys are skipped, never an error.
        std::fs::write(
            dir.join(SETTINGS_FILE),
            serde_json::json!({
                "device_id": "0123456789abcdef",
                "device_name": "old install",
                "signaling_base_url": "",
                "default_quality": "balanced",
                "default_viewer_scale": "fit",
                "device_token": "aabb",
            })
            .to_string(),
        )
        .unwrap();
        let store = LocalStore::load(&dir).unwrap();
        assert_eq!(store.settings().device_id, "0123456789abcdef");
        assert!(!store.settings().launch_at_login, "default off");
        assert!(store.settings().room_agent_instructions, "default on");
        // The identity survives a reload untouched.
        let reloaded = LocalStore::load(&dir).unwrap();
        assert_eq!(reloaded.settings().device_id, "0123456789abcdef");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The download-sites setting is gone (the owner, 2026-12-20: the agent
    /// has the power to do anything the human asks for inside the app). A
    /// settings file written before it went still carries the key: the file
    /// loads as ever — the key is skipped, never an error — and every other
    /// setting is what the file says or its default.
    #[test]
    fn a_settings_file_that_still_carries_the_download_sites_loads() {
        let dir = temp_dir("old-download-sites");
        std::fs::write(
            dir.join(SETTINGS_FILE),
            serde_json::json!({
                "device_id": "0123456789abcdef",
                "device_name": "old install",
                "agent_download_domains": ["example.com"],
            })
            .to_string(),
        )
        .unwrap();
        let store = LocalStore::load(&dir).unwrap();
        assert_eq!(
            *store.settings(),
            AppSettings {
                device_id: "0123456789abcdef".to_owned(),
                device_name: "old install".to_owned(),
                ..AppSettings::default()
            },
            "the retired key is skipped; the rest is the file's or the default"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 0.21.0 (the owner, 2026-12-26, revising their 2026-12-19 list): the
    /// per-machine switch of ADR-020 is gone, and every computer of the
    /// account takes the other computers' agents (the owner's ruling of
    /// 2026-12-22). A settings file written by a build that had the switch
    /// still carries its map — with a machine turned OFF in it. The file
    /// loads as ever, the key is skipped, and nothing in it narrows any
    /// machine now: the room's own switch is what it is in the file, and on
    /// by default.
    #[test]
    fn a_settings_file_that_still_carries_the_old_per_machine_switch_loads() {
        let dir = temp_dir("old-per-machine-switch");
        std::fs::write(
            dir.join(SETTINGS_FILE),
            serde_json::json!({
                "device_id": "0123456789abcdef",
                "device_name": "old install",
                "agent_listens": { "install-1": true, "install-2": false },
            })
            .to_string(),
        )
        .unwrap();
        let store = LocalStore::load(&dir).unwrap();
        assert_eq!(
            *store.settings(),
            AppSettings {
                device_id: "0123456789abcdef".to_owned(),
                device_name: "old install".to_owned(),
                ..AppSettings::default()
            },
            "the retired map is skipped; every other setting is the file's or its default"
        );
        assert!(
            store.settings().room_agent_instructions,
            "a machine of the account is accepted by default"
        );
        assert_eq!(
            serde_json::to_value(store.settings())
                .unwrap()
                .get("agent_listens"),
            None,
            "and the retired map is not written back"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A settings file that is there but cannot be read back fails the
    /// risky switch safe (found in review): a computer whose "File access
    /// from other computers" was off must not come back on because the
    /// file broke. A missing file is a fresh install — the default stands.
    #[test]
    fn a_corrupt_settings_file_leaves_file_access_off() {
        let dir = temp_dir("corrupt-settings");
        std::fs::write(dir.join(SETTINGS_FILE), b"{ not settings any more").unwrap();
        let store = LocalStore::load(&dir).unwrap();
        assert!(!store.settings().file_service, "fails safe, not open");
        std::fs::remove_dir_all(&dir).ok();

        let fresh = temp_dir("fresh-settings");
        assert!(
            LocalStore::load(&fresh).unwrap().settings().file_service,
            "a fresh install keeps the default"
        );
        std::fs::remove_dir_all(&fresh).ok();
    }

    /// 2026-12-20: a settings file from before the name flag carries no
    /// key. One with a typed name loads with it not told (so it is told
    /// once); one with a blank setting loads told — the computer's own name
    /// fills an unnamed row by itself, and a name set on the website stays.
    /// The flag is kept once written.
    #[test]
    fn a_settings_file_from_before_the_name_flag_loads_by_its_name() {
        let write = |dir: &Path, name: &str| {
            std::fs::write(
                dir.join(SETTINGS_FILE),
                serde_json::json!({ "device_id": "0123456789abcdef", "device_name": name })
                    .to_string(),
            )
            .unwrap();
        };
        let typed = temp_dir("old-name-flag");
        write(&typed, "Studio PC");
        let mut store = LocalStore::load(&typed).unwrap();
        assert_eq!(store.settings().device_name, "Studio PC");
        assert!(!store.settings().name_told, "not told yet");
        let mut next = store.settings().clone();
        next.name_told = true;
        store.update_settings(next).unwrap();
        assert!(
            LocalStore::load(&typed).unwrap().settings().name_told,
            "kept once written"
        );
        let blank = temp_dir("old-name-flag-blank");
        write(&blank, "");
        assert!(
            LocalStore::load(&blank).unwrap().settings().name_told,
            "nothing to tell"
        );
        std::fs::remove_dir_all(&typed).ok();
        std::fs::remove_dir_all(&blank).ok();
    }

    /// ADR-019 step 4: a settings file that predates the room's switch takes
    /// asks — while the OLD opt-in, the sealed inbox, stays off for a file
    /// that predates it. 0.21.0: the room's switch is read by no gate any
    /// more (every computer of an account takes the others' asks), but it
    /// lives on in the settings for the files that carry it — and one that
    /// carries it as false still loads.
    #[test]
    fn an_old_settings_file_with_the_room_switch_off_still_loads() {
        let dir = temp_dir("room-switch");
        let write = |extra: serde_json::Value| {
            let mut doc = serde_json::json!({
                "device_id": "0123456789abcdef",
                "device_name": "old install",
            });
            for (key, value) in extra.as_object().expect("an object") {
                doc[key] = value.clone();
            }
            std::fs::write(dir.join(SETTINGS_FILE), doc.to_string()).unwrap();
        };
        // Before either switch existed.
        write(serde_json::json!({}));
        let store = LocalStore::load(&dir).unwrap();
        assert!(store.settings().room_agent_instructions, "on by default");
        assert!(
            !store.settings().allow_remote_agent_instructions,
            "the old opt-in stays off"
        );
        // A file from before the room's switch, with the old one on.
        write(serde_json::json!({ "allow_remote_agent_instructions": true }));
        let store = LocalStore::load(&dir).unwrap();
        assert!(store.settings().room_agent_instructions);
        assert!(store.settings().allow_remote_agent_instructions);
        // Turned off before 0.21.0: the file still loads, and the value is
        // kept as it was written — it only gates nothing now.
        write(serde_json::json!({
            "allow_remote_agent_instructions": true,
            "room_agent_instructions": false,
        }));
        let store = LocalStore::load(&dir).unwrap();
        assert!(
            !store.settings().room_agent_instructions,
            "kept as written: no gate reads it"
        );
        assert!(store.settings().allow_remote_agent_instructions);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn identity_anchor_restores_identity_after_appdata_wipe() {
        // The 2026-10-27 incident: a reinstall wipes appdata → a minted
        // new id registers a SECOND machine row for the same machine.
        // The anchor (Credential Manager survives the wipe) must restore
        // the old identity instead.
        let dir = temp_dir("anchor-restore");
        let creds = InMemorySessionStore::default();
        let id = {
            let mut store = LocalStore::load(&dir).unwrap();
            assert!(store.fresh_identity);
            store.adopt_identity_anchor(&creds).unwrap();
            store.settings().device_id.clone()
        };
        assert_anchor(&creds, &id);
        // "Reinstall": appdata gone, credential store intact.
        std::fs::remove_dir_all(&dir).unwrap();
        let store = LocalStore::load(&dir).unwrap();
        assert!(store.fresh_identity, "wiped appdata mints fresh");
        let mut store = store;
        store.adopt_identity_anchor(&creds).unwrap();
        assert_eq!(store.settings().device_id, id, "old id restored");
        let reloaded = LocalStore::load(&dir).unwrap();
        assert_eq!(reloaded.settings().device_id, id, "restored id persisted");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn identity_anchor_backfills_but_never_overwrites() {
        // Existing installs (no anchor yet) get backfilled with their
        // current identity; an existing anchor is never clobbered — even
        // by a settings folder cloned from another machine.
        let dir = temp_dir("anchor-backfill");
        let creds = InMemorySessionStore::default();
        let mut store = LocalStore::load(&dir).unwrap();
        let id = store.settings().device_id.clone();
        assert!(creds.load(IDENTITY_ANCHOR_USER).unwrap().is_none());
        store.adopt_identity_anchor(&creds).unwrap();
        assert_anchor(&creds, &id);

        // Foreign settings.json (folder cloned from another machine):
        // adopting must NOT overwrite this machine's anchor.
        let mut foreign = store.settings().clone();
        foreign.device_id = "1111111111111111".to_owned();
        write_json_atomic(&dir.join(SETTINGS_FILE), &foreign).unwrap();
        let mut store = LocalStore::load(&dir).unwrap();
        assert!(!store.fresh_identity);
        store.adopt_identity_anchor(&creds).unwrap();
        assert_anchor(&creds, &id);
        assert_eq!(store.settings().device_id, "1111111111111111");
        std::fs::remove_dir_all(&dir).ok();
    }

    fn assert_anchor(creds: &InMemorySessionStore, device_id: &str) {
        let blob = creds
            .load(IDENTITY_ANCHOR_USER)
            .unwrap()
            .expect("anchor saved");
        let anchor: AnchorDoc = serde_json::from_str(&blob).unwrap();
        assert_eq!(anchor.device_id, device_id);
    }

    #[test]
    fn corrupt_files_default_instead_of_failing() {
        let dir = temp_dir("corrupt");
        std::fs::write(dir.join(SETTINGS_FILE), "{not json").unwrap();
        let store = LocalStore::load(&dir).unwrap();
        assert!(!store.settings().device_id.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn retired_files_are_cleaned_up_on_load() {
        // ADR-009: account.json/roster.json (accounts era) and
        // favorites.json (favorites era) must not linger as dead data on
        // upgraded machines. circle.json is NOT retired anymore (ADR-010
        // restored the discovery list) — it must survive the load.
        let dir = temp_dir("legacy-files");
        std::fs::write(dir.join("account.json"), "{\"v\":1}").unwrap();
        std::fs::write(dir.join("roster.json"), "{\"v\":1}").unwrap();
        std::fs::write(dir.join("favorites.json"), "{\"favorites\":[]}").unwrap();
        std::fs::write(dir.join("circle.json"), "{\"v\":1}").unwrap();
        let _ = LocalStore::load(&dir).unwrap();
        assert!(!dir.join("account.json").exists());
        assert!(!dir.join("roster.json").exists());
        assert!(!dir.join("favorites.json").exists());
        assert!(dir.join("circle.json").exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
