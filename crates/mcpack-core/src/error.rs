use std::path::Path;

use thiserror::Error;

use crate::resolve::ManualDownload;

/// All errors produced by mcpack-core. Every variant has a stable machine-readable
/// [`Error::code`] so automation (and AI agents) can branch on it.
#[derive(Debug, Error)]
pub enum Error {
    #[error("io error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("http error: {}", with_causes(.0))]
    Http(#[from] reqwest::Error),
    #[error("http {status} for {url}: {body}")]
    HttpStatus { status: u16, url: String, body: String },
    #[error("{failed} of {total} downloads failed; the first one: {first}")]
    Downloads { failed: usize, total: usize, first: Box<Error> },
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("toml parse error: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("toml edit error: {0}")]
    TomlEdit(#[from] toml_edit::TomlError),
    #[error("toml serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("hash mismatch for {what}: expected {expected}, got {actual}")]
    HashMismatch { what: String, expected: String, actual: String },
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("resolution failed: {0}")]
    Resolve(String),
    #[error("launch failed: {0}")]
    Launch(String),
    #[error("agent error: {0}")]
    Agent(String),
    #[error("missing configuration: {0}")]
    Config(String),
    /// Files whose authors only allow downloads from their web page, and which are not there yet.
    #[error("{}", manual_message(.0))]
    ManualDownload(Vec<ManualDownload>),
    /// A launch was to ask first before it changes worlds for good.
    #[error("{}", .0.iter().map(|w| w.warning()).collect::<Vec<_>>().join("; "))]
    WorldsAtRisk(Vec<crate::worlds::AtRisk>),
    /// Somebody stopped it before it was done.
    #[error("{0} was cancelled")]
    Cancelled(&'static str),
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// Stable short code, e.g. `not_found`, `resolve`, `http`.
    pub fn code(&self) -> &'static str {
        match self {
            Error::Io { .. } => "io",
            Error::Http(_) | Error::HttpStatus { .. } => "http",
            Error::Downloads { first, .. } => first.code(),
            Error::Json(_) => "json",
            Error::TomlDe(_) | Error::TomlEdit(_) | Error::TomlSer(_) => "toml",
            Error::Zip(_) => "zip",
            Error::HashMismatch { .. } => "hash_mismatch",
            Error::NotFound(_) => "not_found",
            Error::Invalid(_) => "invalid",
            Error::Resolve(_) => "resolve",
            Error::Launch(_) => "launch",
            Error::Agent(_) => "agent",
            Error::Config(_) => "config",
            Error::ManualDownload(_) => "manual_download",
            Error::WorldsAtRisk(_) => "worlds_at_risk",
            Error::Cancelled(_) => "cancelled",
            Error::Other(_) => "other",
        }
    }

    /// What the message says in words, for programs: the files of `manual_download`, the worlds of `worlds_at_risk`.
    pub fn details(&self) -> Option<serde_json::Value> {
        match self {
            Error::ManualDownload(files) => Some(serde_json::json!({ "files": files })),
            Error::WorldsAtRisk(worlds) => Some(serde_json::json!({ "worlds": worlds })),
            _ => None,
        }
    }

    pub fn io(path: impl AsRef<Path>, source: std::io::Error) -> Self {
        Error::Io { path: path.as_ref().display().to_string(), source }
    }
}

/// "error sending request for url (…)" alone does not say why; the causes do (no such host, timed out).
fn with_causes(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    let mut cause = std::error::Error::source(e);
    while let Some(c) = cause {
        let c_text = c.to_string();
        if !s.contains(&c_text) {
            s.push_str(": ");
            s.push_str(&c_text);
        }
        cause = c.source();
    }
    s
}

fn manual_message(files: &[ManualDownload]) -> String {
    let list: Vec<String> = files
        .iter()
        .map(|m| match &m.page_url {
            Some(u) => format!("{} ({u})", m.filename),
            None => m.filename.clone(),
        })
        .collect();
    format!(
        "{} must be downloaded by hand, because the author only allows it from the web page: {}. Save {} to your Downloads folder or <pack>/manual and try again",
        if files.len() == 1 { "1 file".to_string() } else { format!("{} files", files.len()) },
        list.join(", "),
        if files.len() == 1 { "it" } else { "them" },
    )
}

pub type Result<T> = std::result::Result<T, Error>;

/// Attach a path to `std::io::Error`s.
pub trait IoContext<T> {
    fn ctx(self, path: impl AsRef<Path>) -> Result<T>;
}

impl<T> IoContext<T> for std::result::Result<T, std::io::Error> {
    fn ctx(self, path: impl AsRef<Path>) -> Result<T> {
        self.map_err(|e| Error::io(path, e))
    }
}
