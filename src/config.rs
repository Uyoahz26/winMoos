//! Validated configuration and bounded, atomic JSON persistence.
//!
//! Missing files use defaults. Malformed or oversized files are errors, never an
//! invitation to silently replace the user's settings. `save` checks the old file
//! again immediately before replacement and refuses a concurrently changed file.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_APP_ENTRIES: usize = 128;
const MAX_APP_NAME_CHARS: usize = 260;
static SAVE_LOCK: Mutex<()> = Mutex::new(());
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub enabled: bool,
    pub min_interval_ms: u32,
    pub min_delta: i32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_interval_ms: 8,
            min_delta: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    pub smooth_time_ms: f64,
    pub speed_mul: f64,
    pub accel_enabled: bool,
    pub accel_min_rate: f64,
    pub accel_max_rate: f64,
    pub accel_max_gain: f64,
    pub accel_gamma: f64,
    pub min_interval_ms: u32,
    pub min_delta: i32,
    pub max_pending_units: f64,
    pub max_tail_ms: u32,
    pub horizontal: bool,
    pub invert_y: bool,
    pub invert_x: bool,
    pub bypass_fine_input: bool,
    pub autostart: bool,
    pub dark_mode: bool,
    /// Follow the Windows app theme. When true, `dark_mode` is ignored.
    pub follow_system: bool,
    pub excluded_apps: Vec<String>,
    pub per_app: BTreeMap<String, AppConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            smooth_time_ms: 100.0,
            speed_mul: 1.0,
            accel_enabled: true,
            accel_min_rate: 4.0,
            accel_max_rate: 25.0,
            accel_max_gain: 3.0,
            accel_gamma: 1.5,
            min_interval_ms: 8,
            min_delta: 1,
            max_pending_units: 1440.0,
            max_tail_ms: 700,
            horizontal: true,
            invert_y: false,
            invert_x: false,
            bypass_fine_input: true,
            autostart: false,
            dark_mode: false,
            follow_system: true,
            excluded_apps: Vec::new(),
            per_app: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Rates are 120-unit wheel notches per second; all displacement is in wheel
    /// units. Bounds deliberately leave room for tuning without allowing numeric
    /// overflow, unbounded queues, or multi-minute output tails.
    pub fn validate(&self) -> Result<(), String> {
        finite_range("smooth_time_ms", self.smooth_time_ms, 1.0, 2000.0)?;
        finite_range("speed_mul", self.speed_mul, 0.05, 10.0)?;
        finite_range("accel_min_rate", self.accel_min_rate, 0.0, 1000.0)?;
        finite_range("accel_max_rate", self.accel_max_rate, 0.1, 2000.0)?;
        if self.accel_max_rate <= self.accel_min_rate {
            return Err("accel_max_rate must be greater than accel_min_rate".into());
        }
        finite_range("accel_max_gain", self.accel_max_gain, 1.0, 10.0)?;
        finite_range("accel_gamma", self.accel_gamma, 0.1, 8.0)?;
        finite_range("max_pending_units", self.max_pending_units, 1.0, 120_000.0)?;
        validate_output_limits(self.min_interval_ms, self.min_delta)?;
        if !(1..=10_000).contains(&self.max_tail_ms) {
            return Err("max_tail_ms must be between 1 and 10000".into());
        }
        if self.min_interval_ms > self.max_tail_ms {
            return Err("min_interval_ms must not exceed max_tail_ms".into());
        }
        if self.excluded_apps.len() > MAX_APP_ENTRIES || self.per_app.len() > MAX_APP_ENTRIES {
            return Err("excluded_apps and per_app each allow at most 128 entries".into());
        }

        // Conservative serialized-size budget, including escaping of Windows
        // backslashes and per-entry JSON overhead. No allocation on the engine's
        // common validation path (empty application lists).
        let mut json_budget = 4096usize;
        for app in &self.excluded_apps {
            validate_app_name(app)?;
            json_budget += escaped_size(app) + 4;
        }
        for (name, app) in &self.per_app {
            validate_app_name(name)?;
            validate_output_limits(app.min_interval_ms, app.min_delta)?;
            if app.min_interval_ms > self.max_tail_ms {
                return Err(format!("per_app interval for {name:?} exceeds max_tail_ms"));
            }
            json_budget += escaped_size(name) + 128;
        }
        if json_budget > MAX_CONFIG_BYTES {
            return Err("application settings exceed the 64 KiB configuration budget".into());
        }
        Ok(())
    }

    /// Unknown names intentionally select balanced. Presets never enable the
    /// hook: callers applying a preset should preserve their current `enabled`.
    pub fn preset(name: &str) -> Self {
        let mut config = Self::default();
        match name.trim().to_ascii_lowercase().as_str() {
            "reading" => {
                config.smooth_time_ms = 160.0;
                config.accel_enabled = false;
                config.speed_mul = 0.85;
            }
            "fast" => {
                config.smooth_time_ms = 65.0;
                config.speed_mul = 1.3;
                config.accel_min_rate = 3.0;
                config.accel_max_rate = 20.0;
                config.accel_max_gain = 3.5;
            }
            _ => {}
        }
        config
    }
}

fn finite_range(name: &str, value: f64, min: f64, max: f64) -> Result<(), String> {
    if !value.is_finite() || value < min || value > max {
        Err(format!("{name} must be finite and between {min} and {max}"))
    } else {
        Ok(())
    }
}

fn validate_output_limits(interval: u32, delta: i32) -> Result<(), String> {
    if !(1..=1000).contains(&interval) {
        return Err("min_interval_ms must be between 1 and 1000".into());
    }
    if !(1..=120_000).contains(&delta) {
        return Err("min_delta must be between 1 and 120000".into());
    }
    Ok(())
}

fn escaped_size(value: &str) -> usize {
    value.len() + value.bytes().filter(|byte| *byte == b'\\').count()
}

/// Accept executable basenames or absolute Windows/Unix paths, not patterns,
/// relative traversal, directories, device namespaces, or alternate data streams.
fn validate_app_name(value: &str) -> Result<(), String> {
    let bad = || {
        "invalid application name/path: use a basename or absolute path, at most 260 characters, without traversal, controls or wildcards".to_string()
    };
    if value.is_empty()
        || value.chars().take(MAX_APP_NAME_CHARS + 1).count() > MAX_APP_NAME_CHARS
        || value.trim() != value
        || value
            .chars()
            .any(|c| c.is_control() || "<>\"|?*".contains(c))
        || value.ends_with(['/', '\\'])
    {
        return Err(bad());
    }
    let bytes = value.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    if value
        .char_indices()
        .any(|(i, c)| c == ':' && !(drive_absolute && i == 1))
    {
        return Err(bad());
    }
    if (value.contains('/') || value.contains('\\'))
        && !drive_absolute
        && !value.starts_with('/')
        && !value.starts_with("\\\\")
    {
        return Err(bad());
    }
    let mut components = value.split(['/', '\\']).filter(|part| !part.is_empty());
    if components
        .clone()
        .any(|part| part == "." || part == ".." || part.ends_with('.') || part.ends_with(' '))
    {
        return Err(bad());
    }
    if value.starts_with("\\\\") && components.by_ref().count() < 3 {
        return Err(bad());
    }
    Ok(())
}

/// `%APPDATA%/winMoos/config.json`. The home-based fallback also permits use in
/// cross-platform tools without depending on Windows or a third-party crate.
pub fn config_path() -> PathBuf {
    let nonempty_env = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let base = nonempty_env("APPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            nonempty_env("USERPROFILE")
                .map(|home| PathBuf::from(home).join("AppData").join("Roaming"))
        })
        .or_else(|| nonempty_env("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("winMoos").join("config.json")
}

pub fn load() -> Result<Config, String> {
    load_at(&config_path())
}

pub fn save(config: &Config) -> Result<(), String> {
    save_at(&config_path(), config)
}

fn decode(bytes: &[u8]) -> Result<Config, String> {
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err("configuration exceeds 64 KiB".into());
    }
    let config: Config = serde_json::from_slice(bytes)
        .map_err(|e| format!("invalid configuration JSON (original file preserved): {e}"))?;
    config.validate()?;
    Ok(config)
}

fn existing_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot inspect {}: {e}", path.display())),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!(
            "configuration is not a regular file: {}",
            path.display()
        ));
    }
    if metadata.len() > MAX_CONFIG_BYTES as u64 {
        return Err("configuration exceeds 64 KiB; original file preserved".into());
    }
    let file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    decode(&bytes)?;
    Ok(Some(bytes))
}

fn load_at(path: &Path) -> Result<Config, String> {
    match existing_bytes(path)? {
        Some(bytes) => decode(&bytes),
        None => Ok(Config::default()),
    }
}

struct TemporaryFile(PathBuf);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        // On success the rename has already removed this name. On all other
        // paths remove only the unique temporary file owned by this operation.
        let _ = fs::remove_file(&self.0);
    }
}

fn create_temporary(parent: &Path) -> Result<(TemporaryFile, File), String> {
    for _ in 0..32 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = parent.join(format!(
            ".config.{}.{}.{}.tmp",
            std::process::id(),
            timestamp,
            sequence
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((TemporaryFile(path), file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot create temporary configuration: {e}")),
        }
    }
    Err("cannot reserve a unique temporary configuration file".into())
}

fn save_at(path: &Path, config: &Config) -> Result<(), String> {
    config.validate()?;
    let mut bytes = serde_json::to_vec_pretty(config)
        .map_err(|e| format!("cannot serialize configuration: {e}"))?;
    bytes.push(b'\n');
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err("serialized configuration exceeds 64 KiB".into());
    }
    let _lock = SAVE_LOCK
        .lock()
        .map_err(|_| "configuration save lock was poisoned".to_string())?;
    let before = existing_bytes(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "configuration path has no parent directory".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create configuration directory: {e}"))?;
    let (temporary, mut file) = create_temporary(parent)?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("cannot flush temporary configuration: {e}"))?;
    drop(file); // Windows replacement must not retain our write handle.

    // A corrupt file appearing in the meantime also fails validation here.
    if existing_bytes(path)? != before {
        return Err("configuration changed while saving; original file preserved".into());
    }
    replace_atomically(&temporary.0, path)?;
    #[cfg(unix)]
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| format!("configuration replaced, but directory sync failed: {e}"))?;
    Ok(())
}

#[cfg(windows)]
fn replace_atomically(from: &Path, to: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let wide = |path: &Path| -> Result<Vec<u16>, String> {
        let mut result: Vec<u16> = path.as_os_str().encode_wide().collect();
        if result.contains(&0) {
            return Err("configuration path contains a NUL character".into());
        }
        result.push(0);
        Ok(result)
    };
    let from = wide(from)?;
    let to = wide(to)?;
    // SAFETY: Both buffers are owned, NUL-terminated UTF-16 paths and remain
    // alive for the synchronous call. Flags are documented MoveFileExW flags;
    // neither a pointer nor a Windows handle escapes this function.
    let ok = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(format!(
            "cannot replace configuration: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_atomically(from: &Path, to: &Path) -> Result<(), String> {
    // Both names are in the same directory/filesystem; POSIX rename replaces
    // atomically. This path also keeps persistence tests independent of Win32.
    fs::rename(from, to).map_err(|e| format!("cannot replace configuration: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let id = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "winmoos-config-test-{}-{stamp}-{id}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn config(&self) -> PathBuf {
            self.0.join("config.json")
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn defaults_and_partial_json() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c, Config::default());
        assert!(!c.enabled);
        assert_eq!(c.smooth_time_ms, 100.0);
        assert_eq!(c.max_pending_units, 1440.0);
        assert!(c.validate().is_ok());
        let c: Config = serde_json::from_str(r#"{"per_app":{"reader.exe":{}}}"#).unwrap();
        assert_eq!(c.per_app["reader.exe"], AppConfig::default());
        assert!(c.per_app["reader.exe"].enabled);
    }

    #[test]
    fn json_round_trip_and_presets() {
        for name in ["reading", "balanced", "fast", "unknown", " FAST "] {
            let c = Config::preset(name);
            assert!(!c.enabled);
            c.validate().unwrap();
            assert_eq!(decode(&serde_json::to_vec(&c).unwrap()).unwrap(), c);
        }
    }

    #[test]
    fn rejects_nonfinite_and_invalid_numeric_values() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0, 1e100] {
            let c = Config {
                smooth_time_ms: value,
                ..Config::default()
            };
            assert!(c.validate().is_err());
        }
        let mut c = Config::default();
        c.accel_max_rate = c.accel_min_rate;
        assert!(c.validate().is_err());
        c = Config::default();
        c.min_delta = -1;
        assert!(c.validate().is_err());
        c = Config::default();
        c.max_tail_ms = 1;
        assert!(c.validate().is_err());
    }

    #[test]
    fn validates_application_paths_and_limits() {
        for name in [
            "reader.exe",
            r"C:\Program Files\Reader\reader.exe",
            r"\\host\share\reader.exe",
            "/opt/reader",
        ] {
            let c = Config {
                excluded_apps: vec![name.into()],
                ..Config::default()
            };
            c.validate().unwrap();
        }
        for name in [
            "",
            "..",
            " reader.exe",
            "a\0.exe",
            r"..\reader.exe",
            r"C:\a\..\x.exe",
            "*.exe",
            "C:reader.exe",
            r"C:\x.exe:stream",
            "bad\n.exe",
            "x.",
        ] {
            let c = Config {
                excluded_apps: vec![name.into()],
                ..Config::default()
            };
            assert!(c.validate().is_err(), "accepted {name:?}");
        }
        let c = Config {
            excluded_apps: vec!["a.exe".into(); 129],
            ..Config::default()
        };
        assert!(c.validate().is_err());
        let c = Config {
            excluded_apps: vec!["a".repeat(261)],
            ..Config::default()
        };
        assert!(c.validate().is_err());
        let c = Config {
            excluded_apps: vec!["字".repeat(260)],
            ..Config::default()
        };
        assert!(c.validate().is_ok());
    }

    #[test]
    fn validates_per_app_output_settings() {
        let mut c = Config::default();
        c.per_app.insert(
            "a.exe".into(),
            AppConfig {
                min_interval_ms: 0,
                ..AppConfig::default()
            },
        );
        assert!(c.validate().is_err());
        c.per_app.get_mut("a.exe").unwrap().min_interval_ms = 8;
        c.per_app.get_mut("a.exe").unwrap().min_delta = 0;
        assert!(c.validate().is_err());
    }

    #[test]
    fn missing_file_is_default_without_creating_it() {
        let directory = TestDirectory::new();
        assert_eq!(load_at(&directory.config()).unwrap(), Config::default());
        assert!(!directory.config().exists());
    }

    #[test]
    fn atomic_save_replaces_valid_file_without_leaving_temporaries() {
        let directory = TestDirectory::new();
        let path = directory.config();
        save_at(&path, &Config::default()).unwrap();
        let mut replacement = Config::preset("fast");
        replacement.enabled = true;
        save_at(&path, &replacement).unwrap();
        assert_eq!(load_at(&path).unwrap(), replacement);
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }

    #[test]
    fn corrupt_existing_file_is_never_overwritten() {
        let directory = TestDirectory::new();
        for bytes in [
            b"{broken".as_slice(),
            b"{\"speed_mul\":-1}",
            b"{\"typo\":true}",
            b"",
        ] {
            fs::write(directory.config(), bytes).unwrap();
            assert!(load_at(&directory.config()).is_err());
            assert!(save_at(&directory.config(), &Config::default()).is_err());
            assert_eq!(fs::read(directory.config()).unwrap(), bytes);
        }
    }

    #[test]
    fn oversized_existing_file_is_preserved() {
        let directory = TestDirectory::new();
        let bytes = vec![b' '; MAX_CONFIG_BYTES + 1];
        fs::write(directory.config(), &bytes).unwrap();
        assert!(load_at(&directory.config()).is_err());
        assert!(save_at(&directory.config(), &Config::default()).is_err());
        assert_eq!(fs::read(directory.config()).unwrap(), bytes);
    }

    #[test]
    fn invalid_save_does_not_change_existing_file() {
        let directory = TestDirectory::new();
        save_at(&directory.config(), &Config::default()).unwrap();
        let before = fs::read(directory.config()).unwrap();
        let c = Config {
            speed_mul: f64::NAN,
            ..Config::default()
        };
        assert!(save_at(&directory.config(), &c).is_err());
        assert_eq!(fs::read(directory.config()).unwrap(), before);
    }
}
