use serde::{Deserialize, Serialize};

use crate::error::{Error, IoContext, Result};
use crate::paths::Paths;

/// Global launcher settings from `<home>/config.toml`, overridable by env vars.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalConfig {
    /// CurseForge API key (`CURSEFORGE_API_KEY` env overrides).
    pub curseforge_api_key: Option<String>,
    /// Another address for the CurseForge API, e.g. a mirror (`MCPACK_CURSEFORGE_API` env overrides).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curseforge_api: Option<String>,
    /// The same for Modrinth (`MCPACK_MODRINTH_API`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modrinth_api: Option<String>,
    /// Default offline username.
    pub username: String,
    /// Max parallel downloads.
    pub download_concurrency: usize,
    /// Prefer this Java executable over Mojang-provided runtimes.
    pub java_path: Option<String>,
    /// Snapshots that are kept of every pack, besides those made by hand (0: make none).
    pub history_limit: usize,
    /// Keys, sound and language that are changed in one pack are changed in all of them.
    pub share_settings: bool,
    /// Why `config.toml` was not used, if it cannot be read.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            curseforge_api_key: None,
            curseforge_api: None,
            modrinth_api: None,
            username: "Player".into(),
            download_concurrency: 24,
            java_path: None,
            history_limit: crate::history::DEFAULT_LIMIT,
            share_settings: false,
            problem: None,
        }
    }
}

impl GlobalConfig {
    /// What `config.toml` says, without the environment: the part that may be written back to it.
    pub fn load_file(paths: &Paths) -> Result<Self> {
        let file = paths.config_file();
        match std::fs::read(&file) {
            Ok(text) => Ok(toml::from_str(&crate::util::TextFile::decode(text).text)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(GlobalConfig::default()),
            Err(e) => Err(e).ctx(&file),
        }
    }

    /// The settings to work with. A launcher that does not start because of a typing error in this file
    /// is no help: the defaults are used then, and [`problem`](Self::problem) tells so.
    pub fn load(paths: &Paths) -> Self {
        let mut cfg = Self::load_file(paths).unwrap_or_else(|e| {
            let problem = format!("{} cannot be read, so the default settings are used: {e}", paths.config_file().display());
            tracing::warn!("{problem}");
            Self { problem: Some(problem), ..Self::default() }
        });
        if let Ok(k) = std::env::var("CURSEFORGE_API_KEY") {
            if !k.trim().is_empty() {
                cfg.curseforge_api_key = Some(k.trim().to_string());
            }
        }
        for (var, api) in [("MCPACK_CURSEFORGE_API", &mut cfg.curseforge_api), ("MCPACK_MODRINTH_API", &mut cfg.modrinth_api)] {
            if let Some(a) = std::env::var(var).ok().filter(|a| !a.trim().is_empty()) {
                *api = Some(a.trim().to_string());
            }
        }
        if let Ok(u) = std::env::var("MCPACK_USERNAME") {
            if !u.trim().is_empty() {
                cfg.username = u.trim().to_string();
            }
        }
        if let Ok(j) = std::env::var("MCPACK_JAVA") {
            if !j.trim().is_empty() {
                cfg.java_path = Some(j.trim().to_string());
            }
        }
        if cfg.download_concurrency == 0 {
            cfg.download_concurrency = 8;
        }
        cfg
    }

    /// The file to change a setting in. One that cannot be read is kept under another name.
    pub fn load_to_edit(paths: &Paths) -> Result<Self> {
        match Self::load_file(paths) {
            Err(Error::TomlDe(_)) => {
                let (file, aside) = (paths.config_file(), paths.home.join("config.toml.damaged"));
                std::fs::copy(&file, &aside).ctx(&aside)?;
                Ok(Self::default())
            }
            other => other,
        }
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        crate::util::write_private(&paths.config_file(), toml::to_string_pretty(self)?.as_bytes())
    }
}
