use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_DIR_NAME: &str = "Rocket ADE";
pub const LEGACY_DIR_NAME: &str = "rocket-rag";
pub const DB_FILE: &str = "rocket-rag.db";
pub const BOOTSTRAP_FILE: &str = "bootstrap.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalMode {
    /// FTS5 keyword + Linked Notes only (0 MB ML RAM, 0 model downloads).
    FtsOnly,
    /// FTS5 + on-demand MiniLM 384-d worker (exits after idle timeout).
    HybridLight,
    /// FTS5 + on-demand nomic 768-d worker (max recall, exits after idle timeout).
    HybridAccurate,
}

impl Default for RetrievalMode {
    fn default() -> Self {
        Self::FtsOnly
    }
}

impl RetrievalMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FtsOnly => "fts_only",
            Self::HybridLight => "hybrid_light",
            Self::HybridAccurate => "hybrid_accurate",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim() {
            "hybrid_light" => Self::HybridLight,
            "hybrid_accurate" => Self::HybridAccurate,
            _ => Self::FtsOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataDirSource {
    Env,
    Bootstrap,
    Legacy,
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    #[serde(default)]
    pub setup_done: bool,
    #[serde(default)]
    pub retrieval_mode: RetrievalMode,
}

impl Default for BootstrapConfig {
    fn default() -> Self {
        Self {
            data_dir: None,
            setup_done: false,
            retrieval_mode: RetrievalMode::FtsOnly,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirResolution {
    pub dir: PathBuf,
    pub source: DataDirSource,
    pub warning: Option<String>,
    pub setup_done: bool,
    pub retrieval_mode: RetrievalMode,
}

#[derive(Debug, Clone)]
pub struct SystemPaths {
    pub user_data_env: Option<String>,
    pub local_app_data: PathBuf,
    pub app_data: PathBuf,
}

impl SystemPaths {
    pub fn from_env() -> Self {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        let local_app_data = non_empty_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let app_data = non_empty_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));

        let user_data_env = std::env::var("ROCKET_RAG_USER_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Self {
            user_data_env,
            local_app_data,
            app_data,
        }
    }
}

fn non_empty_os(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn bootstrap_path(sys: &SystemPaths) -> PathBuf {
    sys.local_app_data.join(DEFAULT_DIR_NAME).join(BOOTSTRAP_FILE)
}

pub fn default_data_dir(sys: &SystemPaths) -> PathBuf {
    sys.local_app_data.join(DEFAULT_DIR_NAME)
}

pub fn legacy_data_dir(sys: &SystemPaths) -> PathBuf {
    sys.app_data.join(LEGACY_DIR_NAME)
}

pub fn is_strict_absolute_path(raw: &str) -> bool {
    let p = Path::new(raw);
    if cfg!(windows) {
        let mut comps = p.components();
        matches!(
            (comps.next(), comps.next()),
            (
                Some(Component::Prefix(prefix)),
                Some(Component::RootDir)
            ) if matches!(
                prefix.kind(),
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _)
            )
        )
    } else {
        p.is_absolute()
    }
}

pub fn read_bootstrap(sys: &SystemPaths) -> Option<BootstrapConfig> {
    let mut text = fs::read_to_string(bootstrap_path(sys)).ok()?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    serde_json::from_str::<BootstrapConfig>(&text).ok()
}

pub fn read_bootstrap_data_dir(sys: &SystemPaths) -> Option<PathBuf> {
    let cfg = read_bootstrap(sys)?;
    let raw = cfg.data_dir?.trim().to_string();
    if raw.is_empty() || !is_strict_absolute_path(&raw) {
        return None;
    }
    Some(PathBuf::from(raw))
}

pub fn write_bootstrap(sys: &SystemPaths, cfg: &BootstrapConfig) -> Result<PathBuf, String> {
    if let Some(ref raw) = cfg.data_dir {
        check_writable(Path::new(raw))?;
    }
    let path = bootstrap_path(sys);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create bootstrap directory {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Cannot serialize bootstrap config: {e}"))?;
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    fs::write(&tmp, json.as_bytes())
        .map_err(|e| format!("Cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path)
        .or_else(|_| {
            let _ = fs::remove_file(&path);
            fs::rename(&tmp, &path)
        })
        .map_err(|e| format!("Cannot save {}: {e}", path.display()))?;
    Ok(path)
}

pub fn check_writable(dir: &Path) -> Result<PathBuf, String> {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Choose a folder.".into());
    }
    if !is_strict_absolute_path(trimmed) {
        return Err("Use a full path, for example D:\\RocketData.".into());
    }
    let target = PathBuf::from(trimmed);
    fs::create_dir_all(&target)
        .map_err(|e| format!("Cannot write to {}: {e}", target.display()))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe = target.join(format!(".rocket-write-test-{}-{nanos}", std::process::id()));
    fs::write(&probe, b"ok")
        .map_err(|e| format!("Cannot write to {}: {e}", target.display()))?;
    let _ = fs::remove_file(&probe);
    Ok(target)
}

pub fn detect_existing_db(dir: &Path) -> bool {
    dir.join(DB_FILE).is_file()
}

pub fn resolve_data_dir_with(sys: &SystemPaths) -> DataDirResolution {
    let bootstrap = read_bootstrap(sys);
    let setup_done = bootstrap.as_ref().is_some_and(|b| b.setup_done);
    let retrieval_mode = bootstrap
        .as_ref()
        .map(|b| b.retrieval_mode)
        .unwrap_or_default();

    if let Some(ref from_env) = sys.user_data_env {
        return DataDirResolution {
            dir: PathBuf::from(from_env),
            source: DataDirSource::Env,
            warning: None,
            // Env override (dev/CI/tests) bypasses interactive onboarding.
            setup_done: true,
            retrieval_mode,
        };
    }

    let mut warning = None;
    if let Some(configured) = read_bootstrap_data_dir(sys) {
        match check_writable(&configured) {
            Ok(dir) => {
                return DataDirResolution {
                    dir,
                    source: DataDirSource::Bootstrap,
                    warning: None,
                    setup_done,
                    retrieval_mode,
                };
            }
            Err(err) => {
                warning = Some(format!(
                    "Configured data folder is not usable ({err}); falling back."
                ));
            }
        }
    }

    let legacy = legacy_data_dir(sys);
    if legacy.join(DB_FILE).is_file() {
        return DataDirResolution {
            dir: legacy,
            source: DataDirSource::Legacy,
            warning,
            setup_done,
            retrieval_mode,
        };
    }

    DataDirResolution {
        dir: default_data_dir(sys),
        source: DataDirSource::Default,
        warning,
        setup_done,
        retrieval_mode,
    }
}

pub fn resolve_data_dir() -> DataDirResolution {
    resolve_data_dir_with(&SystemPaths::from_env())
}

/// True when the user has not completed first-run data-folder onboarding and
/// `ROCKET_RAG_USER_DATA_DIR` is not explicitly set.
pub fn needs_onboarding_with(sys: &SystemPaths) -> bool {
    if sys.user_data_env.is_some() {
        return false;
    }
    !resolve_data_dir_with(sys).setup_done
}

pub fn needs_onboarding() -> bool {
    needs_onboarding_with(&SystemPaths::from_env())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempSandbox {
        root: PathBuf,
    }

    impl TempSandbox {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let root = std::env::temp_dir().join(format!(
                "rocket-storage-datadir-{name}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn sys(&self, user_data_env: Option<&str>) -> SystemPaths {
            let local_app_data = self.root.join("Local");
            let app_data = self.root.join("Roaming");
            fs::create_dir_all(&local_app_data).unwrap();
            fs::create_dir_all(&app_data).unwrap();
            SystemPaths {
                user_data_env: user_data_env.map(str::to_string),
                local_app_data,
                app_data,
            }
        }
    }

    impl Drop for TempSandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn write_legacy_db(sys: &SystemPaths) {
        let dir = legacy_data_dir(sys);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(DB_FILE), b"x").unwrap();
    }

    fn write_bootstrap_raw(sys: &SystemPaths, raw: &str) {
        let p = bootstrap_path(sys);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, raw.as_bytes()).unwrap();
    }

    #[test]
    fn default_needs_onboarding_until_saved() {
        let sb = TempSandbox::new("default");
        let sys = sb.sys(None);
        assert!(needs_onboarding_with(&sys));
        let res = resolve_data_dir_with(&sys);
        assert_eq!(res.source, DataDirSource::Default);
        assert_eq!(res.dir, sys.local_app_data.join(DEFAULT_DIR_NAME));
        assert!(!res.setup_done);

        let chosen = sb.root.join("MyRocketData");
        write_bootstrap(
            &sys,
            &BootstrapConfig {
                data_dir: Some(chosen.to_string_lossy().into_owned()),
                setup_done: true,
                retrieval_mode: RetrievalMode::HybridLight,
            },
        )
        .unwrap();

        assert!(!needs_onboarding_with(&sys));
        let res2 = resolve_data_dir_with(&sys);
        assert_eq!(res2.source, DataDirSource::Bootstrap);
        assert_eq!(res2.dir, chosen);
        assert!(res2.setup_done);
        assert_eq!(res2.retrieval_mode, RetrievalMode::HybridLight);
    }

    #[test]
    fn legacy_db_is_kept_when_unconfigured() {
        let sb = TempSandbox::new("legacy");
        let sys = sb.sys(None);
        write_legacy_db(&sys);
        let res = resolve_data_dir_with(&sys);
        assert_eq!(res.source, DataDirSource::Legacy);
        assert_eq!(res.dir, sys.app_data.join(LEGACY_DIR_NAME));
    }

    #[test]
    fn env_wins_over_bootstrap_and_skips_onboarding() {
        let sb = TempSandbox::new("env");
        let env_dir = sb.root.join("envdir");
        let sys = sb.sys(Some(&env_dir.to_string_lossy()));
        assert!(!needs_onboarding_with(&sys));
        let res = resolve_data_dir_with(&sys);
        assert_eq!(res.source, DataDirSource::Env);
        assert_eq!(res.dir, env_dir);
    }

    #[test]
    fn malformed_bom_and_unwritable_bootstrap() {
        let sb = TempSandbox::new("bom");
        let sys = sb.sys(None);

        write_bootstrap_raw(&sys, "{ nope");
        assert!(read_bootstrap_data_dir(&sys).is_none());

        let bom_dir = sb.root.join("bom_target");
        let json = serde_json::json!({
            "dataDir": bom_dir.to_string_lossy(),
            "setupDone": true
        })
        .to_string();
        write_bootstrap_raw(&sys, &format!("\u{feff}{json}"));
        assert_eq!(read_bootstrap_data_dir(&sys), Some(bom_dir));

        let blocker = sb.root.join("afile");
        fs::write(&blocker, b"not a dir").unwrap();
        let bad = blocker.join("sub");
        write_bootstrap_raw(
            &sys,
            &serde_json::json!({ "dataDir": bad.to_string_lossy() }).to_string(),
        );
        let res = resolve_data_dir_with(&sys);
        assert_eq!(res.source, DataDirSource::Default);
        assert!(res.warning.as_deref().unwrap_or("").contains("not usable"));
    }
}
