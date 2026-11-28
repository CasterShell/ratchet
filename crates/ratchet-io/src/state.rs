//! The state directory: event log, session records, overrides, breaker.
//! OWNER C.
//!
//! Layout under `paths::state_dir(root)`:
//!
//! ```text
//! events.jsonl                 one `Event` per line
//! overrides.json               one `Overrides` object
//! sessions/<session-id>.jsonl  `SessionEntry` lines: base, evidence, stop, warned
//! sessions/<session-id>.fail   one byte appended per internal error (breaker)
//! sessions/<session-id>.open   one line per fail-open not yet labelled
//! manifest.json                what `init`/`sync` wrote, for `uninstall`
//! ```
//!
//! Appends are single `O_APPEND` writes of at most `MAX_APPEND_BYTES`; no
//! locks; a torn or unparseable line is ignored when reading. Session ids
//! are sanitised to `[A-Za-z0-9_-]` for file names.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Context, Result};
use ratchet_core::types::{
    Event, EventKind, Overrides, SessionEntry, SessionState, BREAKER_DISABLE_SESSIONS,
    BREAKER_THRESHOLD, MAX_APPEND_BYTES,
};
use serde::de::DeserializeOwned;

const EVENTS_FILE: &str = "events.jsonl";
const EVENTS_ROTATED_FILE: &str = "events.jsonl.1";
const OVERRIDES_FILE: &str = "overrides.json";
const DISABLED_FILE: &str = "disabled";
const SESSIONS_DIR: &str = "sessions";
/// Log files larger than this are not read (they are append-only and tiny
/// in practice; this only bounds memory on a damaged file).
const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;
/// When `events.jsonl` reaches this size, prune its oldest half atomically
/// (or rotate to `events.jsonl.1` if already past `MAX_LOG_BYTES`) so
/// `read_events` / `ratchet status` never silently empty at 64 MiB.
const EVENTS_ROTATE_BYTES: u64 = 48 * 1024 * 1024;

/// Milliseconds since the Unix epoch.
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A session id as a file name: `[A-Za-z0-9_-]`, at most 128 bytes.
fn file_id(session_id: &str) -> String {
    let mut id: String = session_id
        .chars()
        .take(128)
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    if id.is_empty() {
        id.push('_');
    }
    id
}

fn session_file(state_dir: &Path, session_id: &str, ext: &str) -> PathBuf {
    state_dir.join(SESSIONS_DIR).join(format!("{}.{ext}", file_id(session_id)))
}

/// One `O_APPEND` write of `bytes`, creating the file and, only when
/// needed, its directory.
fn append_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_APPEND_BYTES {
        bail!("record of {} bytes exceeds the append limit", bytes.len());
    }
    let open = || OpenOptions::new().append(true).create(true).open(path);
    let mut file = match open() {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            open()?
        }
        Err(e) => return Err(e.into()),
    };
    file.write_all(bytes)?;
    Ok(())
}

fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Parses every complete, valid line; a torn or foreign line is skipped.
fn read_lines<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    let bytes = match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
        Ok(m) if m.len() > MAX_LOG_BYTES => bail!("{} is too large to read", path.display()),
        Ok(_) => match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        },
    };
    Ok(bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect())
}

/// Writes `bytes` to `path` through a temporary file and a rename, keeping
/// the permissions of an existing file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent directory")?;
    fs::create_dir_all(parent)?;
    let name = path.file_name().context("path has no file name")?.to_string_lossy();
    let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if let Ok(meta) = fs::metadata(path) {
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("writing {}", path.display()))
}

/// Keeps `events.jsonl` below `max_bytes`: if it is already larger than
/// `MAX_LOG_BYTES`, rotates it to `events.jsonl.1`; otherwise prunes the oldest
/// half of complete lines atomically so recent history is preserved.
fn maybe_rotate_events(state_dir: &Path, rotate_at: u64) {
    let path = state_dir.join(EVENTS_FILE);
    let Ok(meta) = fs::metadata(&path) else { return };
    if meta.len() < rotate_at {
        return;
    }
    if meta.len() > MAX_LOG_BYTES {
        let _ = fs::rename(&path, state_dir.join(EVENTS_ROTATED_FILE));
        return;
    }
    let Ok(bytes) = fs::read(&path) else {
        let _ = fs::rename(&path, state_dir.join(EVENTS_ROTATED_FILE));
        return;
    };
    let half = bytes.len() / 2;
    let cut_at = match bytes[half..].iter().position(|b| *b == b'\n') {
        Some(rel) => half + rel + 1,
        None => {
            // Single oversized line or no newline in second half: rotate away.
            let _ = fs::rename(&path, state_dir.join(EVENTS_ROTATED_FILE));
            return;
        }
    };
    let kept = &bytes[cut_at..];
    if write_atomic(&path, kept).is_err() {
        let _ = fs::rename(&path, state_dir.join(EVENTS_ROTATED_FILE));
    }
}

/// Appends one event to `events.jsonl`, creating the directory if needed.
/// Rotates or prunes the oldest half when approaching `MAX_LOG_BYTES`.
pub fn append_event(state_dir: &Path, event: &Event) -> Result<()> {
    let mut line = serde_json::to_vec(event)?;
    if line.len() + 1 > MAX_APPEND_BYTES {
        // Only `detail` is unbounded; cut it until the line fits.
        let mut event = event.clone();
        let mut keep = event.detail.len();
        while line.len() + 1 > MAX_APPEND_BYTES && keep > 0 {
            keep = keep.min(MAX_APPEND_BYTES) / 2;
            event.detail = cut(&event.detail, keep).to_owned();
            line = serde_json::to_vec(&event)?;
        }
    }
    line.push(b'\n');
    let path = state_dir.join(EVENTS_FILE);
    append_bytes(&path, &line)?;
    maybe_rotate_events(state_dir, EVENTS_ROTATE_BYTES);
    Ok(())
}

/// Reads every parseable event, oldest first. A missing file is empty.
pub fn read_events(state_dir: &Path) -> Result<Vec<Event>> {
    read_lines(&state_dir.join(EVENTS_FILE))
}

/// Appends one entry to `sessions/<session-id>.jsonl`.
pub fn append_session(state_dir: &Path, session_id: &str, entry: &SessionEntry) -> Result<()> {
    let mut line = serde_json::to_vec(entry)?;
    if line.len() + 1 > MAX_APPEND_BYTES {
        if let SessionEntry::Evidence(ev) = entry {
            let mut ev = ev.clone();
            ev.command = cut(&ev.command, 512).to_owned();
            line = serde_json::to_vec(&SessionEntry::Evidence(ev))?;
        }
    }
    line.push(b'\n');
    append_bytes(&session_file(state_dir, session_id, "jsonl"), &line)
}

/// Loads and folds a session file (`SessionState::from_entries`). A missing
/// file gives the default state (no record).
pub fn load_session(state_dir: &Path, session_id: &str) -> Result<SessionState> {
    let entries: Vec<SessionEntry> = read_lines(&session_file(state_dir, session_id, "jsonl"))?;
    Ok(SessionState::from_entries(entries))
}

fn session_entries(state_dir: &Path) -> Result<Vec<fs::DirEntry>> {
    match fs::read_dir(state_dir.join(SESSIONS_DIR)) {
        Ok(rd) => Ok(rd.filter_map(|e| e.ok()).collect()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Session ids that have a file, sorted.
pub fn list_sessions(state_dir: &Path) -> Result<Vec<String>> {
    let mut ids: Vec<String> = session_entries(state_dir)?
        .iter()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".jsonl").map(str::to_owned))
        .collect();
    ids.sort();
    Ok(ids)
}

/// Deletes session files older than `max_age_days` (14 by default callers).
/// Returns how many were removed.
pub fn prune_sessions(state_dir: &Path, max_age_days: u64) -> Result<usize> {
    let max_age = Duration::from_secs(max_age_days.saturating_mul(86_400));
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in session_entries(state_dir)? {
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
        let old = now.duration_since(modified).map(|age| age > max_age).unwrap_or(false);
        if old && fs::remove_file(entry.path()).is_ok() && entry.path().extension().is_some_and(|e| e == "jsonl") {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Reads `overrides.json`. Missing or corrupt gives the default.
pub fn load_overrides(state_dir: &Path) -> Overrides {
    fs::read(state_dir.join(OVERRIDES_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes `overrides.json` by atomic rename. The `disabled` marker file
/// that hooks test with one `stat` follows `Overrides::disabled`.
pub fn save_overrides(state_dir: &Path, overrides: &Overrides) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(overrides)?;
    bytes.push(b'\n');
    write_atomic(&state_dir.join(OVERRIDES_FILE), &bytes)?;
    let marker = state_dir.join(DISABLED_FILE);
    if overrides.disabled {
        fs::write(&marker, b"")?;
    } else if let Err(e) = fs::remove_file(&marker) {
        if e.kind() != ErrorKind::NotFound {
            return Err(e.into());
        }
    }
    Ok(())
}

/// One `stat`: true when Ratchet is switched off on this machine until
/// `ratchet on` (three consecutive tripped sessions).
pub fn disabled(state_dir: &Path) -> bool {
    state_dir.join(DISABLED_FILE).symlink_metadata().is_ok()
}

/// One `stat`: true when this session's breaker has tripped
/// (`sessions/<id>.fail` holds at least `BREAKER_THRESHOLD` bytes).
pub fn breaker_tripped(state_dir: &Path, session_id: &str) -> bool {
    fs::metadata(session_file(state_dir, session_id, "fail"))
        .map(|m| m.len() >= u64::from(BREAKER_THRESHOLD))
        .unwrap_or(false)
}

/// Records one internal error or deadline overrun for the session: appends a
/// byte to `sessions/<id>.fail`, a `FailOpen` event to `events.jsonl` and a
/// line to `sessions/<id>.open`. When this trips the breaker it bumps
/// `Overrides::tripped_sessions` and sets `disabled` at
/// `BREAKER_DISABLE_SESSIONS`. Never fails (errors are swallowed).
///
/// `dedup` names the tool call (`tool_use_id`): when several handlers run
/// for one call (two `if` patterns matching a compound command) and all
/// fail, the call is counted once.
pub fn record_fail_open(state_dir: &Path, session_id: &str, surface: &str, reason: &str, dedup: Option<&str>) {
    if let Some(key) = dedup.filter(|k| !k.is_empty()) {
        let marker = session_file(state_dir, session_id, &format!("call-{}", file_id(key)));
        let create = || OpenOptions::new().write(true).create_new(true).open(&marker);
        match create() {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if let Some(parent) = marker.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if matches!(create(), Err(e) if e.kind() == ErrorKind::AlreadyExists) {
                    return;
                }
            }
            Err(_) => {}
        }
    }
    let reason = cut(reason, 300).replace(['\n', '\r'], " ");
    let fail = session_file(state_dir, session_id, "fail");
    let _ = append_bytes(&fail, b"x");
    let _ = append_event(
        state_dir,
        &Event {
            ts: now_secs(),
            kind: EventKind::FailOpen,
            session_id: session_id.to_owned(),
            surface: surface.to_owned(),
            rule_id: None,
            detail: reason.clone(),
        },
    );
    let _ = append_bytes(
        &session_file(state_dir, session_id, "open"),
        format!("{surface}: {reason}\n").as_bytes(),
    );
    let tripped_now = fs::metadata(&fail)
        .map(|m| m.len() == u64::from(BREAKER_THRESHOLD))
        .unwrap_or(false);
    if tripped_now {
        let mut overrides = load_overrides(state_dir);
        overrides.tripped_sessions = overrides.tripped_sessions.saturating_add(1);
        if overrides.tripped_sessions >= BREAKER_DISABLE_SESSIONS {
            overrides.disabled = true;
        }
        let _ = save_overrides(state_dir, &overrides);
    }
}

/// Notes once per session that `checks.yaml` is invalid, or has checks that
/// were skipped: one `Deferral` event, no breaker byte, never `disabled`.
/// Returns true when the user line for it has not been shown yet in this
/// session (`mark_config_shown` records that it has).
pub fn note_config_problem(state_dir: &Path, session_id: &str, surface: &str, detail: &str) -> bool {
    let warned = load_session(state_dir, session_id).map(|s| s.warned).unwrap_or_default();
    if !warned.contains("config-logged") {
        let _ = append_event(
            state_dir,
            &Event {
                ts: now_secs(),
                kind: EventKind::Deferral,
                session_id: session_id.to_owned(),
                surface: surface.to_owned(),
                rule_id: None,
                detail: format!("rules: {}", cut(detail, 300).replace(['\n', '\r'], " ")),
            },
        );
        let _ = append_session(state_dir, session_id, &SessionEntry::Warned { key: "config-logged".to_owned() });
    }
    !warned.contains("config")
}

/// Records that the config line was shown; false when that cannot be
/// written (the caller then does not show it, so it cannot repeat forever).
pub fn mark_config_shown(state_dir: &Path, session_id: &str) -> bool {
    append_session(state_dir, session_id, &SessionEntry::Warned { key: "config".to_owned() }).is_ok()
}

/// Called after an invocation that worked: a session that is not tripped
/// ends the run of consecutive tripped sessions. Costs nothing unless a
/// breaker tripped before (the caller passes the overrides it loaded).
pub fn note_healthy(state_dir: &Path, overrides: &Overrides) {
    if overrides.tripped_sessions > 0 && !overrides.disabled {
        let mut reset = overrides.clone();
        reset.tripped_sessions = 0;
        let _ = save_overrides(state_dir, &reset);
    }
}

/// Takes the pending label for the session: the number of fail-open events
/// not yet shown, or `None` (one `stat` in the clean case). The marker is
/// removed, and the label is shown at most once per session (a `Warned`
/// entry with key `label`).
pub fn take_label(state_dir: &Path, session_id: &str) -> Option<usize> {
    let open = session_file(state_dir, session_id, "open");
    fs::symlink_metadata(&open).ok()?;
    let count = fs::read(&open).map(|b| b.iter().filter(|c| **c == b'\n').count()).unwrap_or(0);
    let _ = fs::remove_file(&open);
    if count == 0 {
        return None;
    }
    let shown = load_session(state_dir, session_id).map(|s| s.warned.contains("label")).unwrap_or(true);
    if shown {
        return None;
    }
    append_session(state_dir, session_id, &SessionEntry::Warned { key: "label".to_owned() }).ok()?;
    Some(count)
}

/// Removes the whole state directory (`ratchet uninstall`).
pub fn remove_state(state_dir: &Path) -> Result<()> {
    match fs::remove_dir_all(state_dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", state_dir.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use ratchet_core::types::{SessionRecord, StopRecord, TestEvidence};

    fn event(detail: &str) -> Event {
        Event {
            ts: 1,
            kind: EventKind::Violation,
            session_id: "s".into(),
            surface: "PreToolUse".into(),
            rule_id: Some("pnpm-only".into()),
            detail: detail.into(),
        }
    }

    #[test]
    fn events_round_trip_and_survive_a_torn_line() {
        let dir = temp_dir("state-events").join("nested/state");
        assert!(read_events(&dir).unwrap().is_empty());
        append_event(&dir, &event("npm i")).unwrap();
        append_event(&dir, &event("npm ci")).unwrap();
        // A torn last line and a foreign line in the middle.
        let path = dir.join(EVENTS_FILE);
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("not json\n{\"ts\":3,\"kind\":\"viol");
        fs::write(&path, text).unwrap();
        let events = read_events(&dir).unwrap();
        assert_eq!(events, vec![event("npm i"), event("npm ci")]);
        // The next append starts on the torn line; later ones are intact.
        append_event(&dir, &event("a")).unwrap();
        append_event(&dir, &event("b")).unwrap();
        let events = read_events(&dir).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[2], event("b"));
    }

    #[test]
    fn long_details_are_cut_to_the_append_limit() {
        let dir = temp_dir("state-long");
        append_event(&dir, &event(&"é\"\\".repeat(20_000))).unwrap();
        let text = fs::read_to_string(dir.join(EVENTS_FILE)).unwrap();
        assert!(text.len() <= MAX_APPEND_BYTES);
        let events = read_events(&dir).unwrap();
        assert_eq!(events.len(), 1);
        assert!(!events[0].detail.is_empty());
    }

    #[test]
    fn session_file_folds_and_ids_are_sanitised() {
        let dir = temp_dir("state-session");
        let id = "../../etc/x y";
        assert_eq!(load_session(&dir, id).unwrap(), SessionState::default());
        let record = SessionRecord { session_id: id.into(), base: "abc".into(), started_at: 5, started_at_ms: 0, late: false };
        append_session(&dir, id, &SessionEntry::Base(record.clone())).unwrap();
        append_session(&dir, id, &SessionEntry::Base(SessionRecord { base: "zzz".into(), ..record.clone() })).unwrap();
        let evidence = TestEvidence { ts: 6, command: "pnpm test".into(), family: "pnpm test".into(), success: true, ..Default::default() };
        append_session(&dir, id, &SessionEntry::Evidence(evidence.clone())).unwrap();
        append_session(&dir, id, &SessionEntry::Warned { key: "r1".into() }).unwrap();
        append_session(
            &dir,
            id,
            &SessionEntry::Stop(StopRecord { ts: 7, digest: "d".into(), rule_ids: vec![], blocked: true, block_key: Some("k".into()), block_keys: vec![] }),
        )
        .unwrap();
        let state = load_session(&dir, id).unwrap();
        assert_eq!(state.record, Some(record));
        assert_eq!(state.evidence, vec![evidence]);
        assert!(state.warned.contains("r1") && state.blocked_keys.contains("k"));
        assert_eq!(list_sessions(&dir).unwrap(), vec!["______etc_x_y".to_owned()]);
        assert!(dir.join("sessions/______etc_x_y.jsonl").is_file());

        // Corrupt content is skipped, not an error.
        fs::write(session_file(&dir, "bad", "jsonl"), b"\xff\xfe\n{}\n[1,2]\n{\"type\":\"nope\"}\n").unwrap();
        assert_eq!(load_session(&dir, "bad").unwrap(), SessionState::default());

        // An oversized evidence command is cut, not dropped.
        let long = TestEvidence { command: "x".repeat(10_000), ..Default::default() };
        append_session(&dir, "long", &SessionEntry::Evidence(long)).unwrap();
        assert_eq!(load_session(&dir, "long").unwrap().evidence[0].command.len(), 512);
    }

    #[test]
    fn prune_removes_only_old_files() {
        let dir = temp_dir("state-prune");
        append_session(&dir, "s1", &SessionEntry::Warned { key: "a".into() }).unwrap();
        assert_eq!(prune_sessions(&dir, 14).unwrap(), 0);
        assert_eq!(list_sessions(&dir).unwrap().len(), 1);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(prune_sessions(&dir, 0).unwrap(), 1);
        assert!(list_sessions(&dir).unwrap().is_empty());
        assert_eq!(prune_sessions(&temp_dir("state-prune-missing"), 0).unwrap(), 0);
    }

    #[test]
    fn overrides_round_trip_and_tolerate_corruption() {
        let dir = temp_dir("state-overrides");
        assert_eq!(load_overrides(&dir), Overrides::default());
        let mut o = Overrides::default();
        o.wrong.insert("pnpm-only".into());
        o.disabled = true;
        save_overrides(&dir, &o).unwrap();
        assert_eq!(load_overrides(&dir), o);
        assert!(disabled(&dir));
        o.disabled = false;
        save_overrides(&dir, &o).unwrap();
        assert!(!disabled(&dir));
        fs::write(dir.join(OVERRIDES_FILE), b"{ not json").unwrap();
        assert_eq!(load_overrides(&dir), Overrides::default());
    }

    #[test]
    fn breaker_trips_at_three_and_disables_after_three_sessions() {
        let dir = temp_dir("state-breaker");
        assert!(!breaker_tripped(&dir, "s1"));
        record_fail_open(&dir, "s1", "Stop", "git: deadline\nexceeded", None);
        record_fail_open(&dir, "s1", "Stop", "again", None);
        assert!(!breaker_tripped(&dir, "s1"));
        record_fail_open(&dir, "s1", "PreToolUse", "third", None);
        assert!(breaker_tripped(&dir, "s1"));
        assert!(!breaker_tripped(&dir, "s2"));
        assert_eq!(load_overrides(&dir).tripped_sessions, 1);
        let events = read_events(&dir).unwrap();
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|e| e.kind == EventKind::FailOpen));
        assert_eq!(events[0].detail, "git: deadline exceeded");

        // The label is taken once per session.
        assert_eq!(take_label(&dir, "s1"), Some(3));
        assert_eq!(take_label(&dir, "s1"), None);
        record_fail_open(&dir, "s1", "Stop", "fourth", None);
        assert_eq!(take_label(&dir, "s1"), None);
        assert_eq!(take_label(&dir, "clean"), None);

        // A healthy session resets the run; three in a row disable.
        note_healthy(&dir, &load_overrides(&dir));
        assert_eq!(load_overrides(&dir).tripped_sessions, 0);
        for s in ["a", "b", "c"] {
            assert!(!disabled(&dir));
            for _ in 0..3 {
                record_fail_open(&dir, s, "Stop", "x", None);
            }
        }
        assert!(disabled(&dir) && load_overrides(&dir).disabled);

        remove_state(&dir).unwrap();
        remove_state(&dir).unwrap();
        assert!(!dir.exists());
    }

    /// Review finding: two handlers failing on one tool call counted twice
    /// toward the breaker; an invalid checks.yaml counted at all.
    #[test]
    fn one_call_counts_once_and_config_problems_never_trip() {
        let dir = temp_dir("state-dedup");
        record_fail_open(&dir, "s", "PreToolUse", "x", Some("toolu_1"));
        record_fail_open(&dir, "s", "PreToolUse", "x", Some("toolu_1"));
        record_fail_open(&dir, "s", "PreToolUse", "x", Some("toolu_2"));
        assert!(!breaker_tripped(&dir, "s"));
        assert_eq!(read_events(&dir).unwrap().len(), 2);
        record_fail_open(&dir, "s", "PreToolUse", "x", Some("toolu_3"));
        assert!(breaker_tripped(&dir, "s"));

        let dir = temp_dir("state-config");
        // The line stays due until a handler that can show it marks it.
        for _ in 0..10 {
            assert!(note_config_problem(&dir, "c", "PreToolUse", "invalid YAML"));
        }
        assert!(mark_config_shown(&dir, "c"));
        assert!(!note_config_problem(&dir, "c", "Stop", "invalid YAML"));
        assert!(note_config_problem(&dir, "c2", "Stop", "invalid YAML"));
        assert!(!breaker_tripped(&dir, "c") && !disabled(&dir));
        assert_eq!(load_overrides(&dir), Overrides::default());
        let events = read_events(&dir).unwrap();
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|e| e.kind == EventKind::Deferral && e.detail == "rules: invalid YAML"));
    }

    #[test]
    fn events_rotate_when_approaching_limit() {
        let dir = temp_dir("state-rotate");
        for i in 0..30 {
            let mut ev = event(&format!("detail-{i:03}-{}", "x".repeat(40)));
            ev.ts = i as u64 + 1;
            append_event(&dir, &ev).unwrap();
        }
        let before = read_events(&dir).unwrap();
        assert_eq!(before.len(), 30);
        let size_before = fs::metadata(dir.join(EVENTS_FILE)).unwrap().len();
        assert!(size_before > 1024);

        // Prune oldest half when over threshold.
        maybe_rotate_events(&dir, 1024);
        let after = read_events(&dir).unwrap();
        let size_after = fs::metadata(dir.join(EVENTS_FILE)).unwrap().len();
        assert!(size_after < size_before, "size should shrink: {size_after} < {size_before}");
        assert!(!after.is_empty() && after.len() < before.len(), "kept newest half: {}", after.len());
        // The newest event is preserved intact.
        assert_eq!(after.last(), before.last());
        // Monotonic timestamps preserved.
        assert!(after.windows(2).all(|w| w[0].ts < w[1].ts));
    }

    #[test]
    fn unwritable_state_never_panics() {
        // A file where the directory should be.
        let base = temp_dir("state-unwritable");
        let dir = base.join("file");
        fs::write(&dir, b"x").unwrap();
        record_fail_open(&dir, "s", "Stop", "x", None);
        assert!(append_event(&dir, &event("x")).is_err());
        assert!(!breaker_tripped(&dir, "s"));
        assert_eq!(take_label(&dir, "s"), None);
        assert_eq!(load_overrides(&dir), Overrides::default());
    }
}
