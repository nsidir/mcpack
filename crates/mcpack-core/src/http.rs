use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::stream::{self, StreamExt};
use serde::de::DeserializeOwned;
use serde::Serialize;
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

use crate::error::{Error, IoContext, Result};
use crate::util;

pub const USER_AGENT: &str = concat!("mcpack/", env!("CARGO_PKG_VERSION"), " (automation-first minecraft launcher)");

/// How long an API answer may take. Downloads have no such limit, only one for standing still
/// (`read_timeout`): a large file on a slow line takes as long as it takes.
const API_TIMEOUT: Duration = Duration::from_secs(120);

/// The longest a server can make us wait before the next attempt.
const MAX_WAIT: Duration = Duration::from_secs(61);

const ATTEMPTS: u32 = 4;

/// One file to fetch.
#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub url: String,
    pub dest: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct DownloadStats {
    pub total: usize,
    pub downloaded: usize,
    pub bytes: u64,
}

#[derive(Clone)]
pub struct Http {
    client: reqwest::Client,
    concurrency: usize,
    sem: Arc<Semaphore>,
}

impl Http {
    pub fn new(concurrency: usize) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            // A stalled transfer fails (and is retried / taken from a mirror) instead of hanging.
            .read_timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self { client, concurrency, sem: Arc::new(Semaphore::new(concurrency.max(1))) })
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// GET JSON with retries. `build` is called per attempt so headers/query can be set.
    pub async fn json_with<T, F>(&self, url: &str, build: F) -> Result<T>
    where
        T: DeserializeOwned,
        F: Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    {
        let bytes = self.bytes_with(url, build).await?;
        serde_json::from_slice(&bytes).map_err(|e| {
            Error::Other(format!("invalid JSON from {url}: {e}"))
        })
    }

    pub async fn json<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        self.json_with(url, |r| r).await
    }

    pub async fn bytes(&self, url: &str) -> Result<Vec<u8>> {
        self.bytes_with(url, |r| r).await
    }

    pub async fn bytes_with<F>(&self, url: &str, build: F) -> Result<Vec<u8>>
    where
        F: Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    {
        self.send_with(reqwest::Method::GET, url, build).await
    }

    /// POST a JSON body and parse a JSON response, with the same retry policy as GETs.
    pub async fn post_json_with<T, B, F>(&self, url: &str, body: &B, build: F) -> Result<T>
    where
        T: DeserializeOwned,
        B: Serialize + ?Sized,
        F: Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    {
        let bytes = self.send_with(reqwest::Method::POST, url, |r| build(r.json(body))).await?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Other(format!("invalid JSON from {url}: {e}")))
    }

    async fn send_with<F>(&self, method: reqwest::Method, url: &str, build: F) -> Result<Vec<u8>>
    where
        F: Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
    {
        let mut last_err = None;
        let mut asked = None;
        for attempt in 0..ATTEMPTS {
            wait_before(attempt, asked.take()).await;
            let _permit = self.sem.acquire().await.expect("semaphore closed");
            let resp = match build(self.client.request(method.clone(), url).timeout(API_TIMEOUT)).send().await {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(Error::Http(e));
                    continue;
                }
            };
            let status = resp.status();
            asked = wait_asked_for(status.as_u16(), resp.headers());
            if status.is_success() {
                match resp.bytes().await {
                    Ok(b) => return Ok(b.to_vec()),
                    Err(e) => {
                        last_err = Some(Error::Http(e));
                        continue;
                    }
                }
            }
            let body = resp.text().await.unwrap_or_default();
            let err = Error::HttpStatus {
                status: status.as_u16(),
                url: url.to_string(),
                body: body.chars().take(500).collect(),
            };
            // Retry only on 429/5xx.
            if status.as_u16() == 429 || status.is_server_error() {
                last_err = Some(err);
                continue;
            }
            return Err(err);
        }
        Err(last_err.unwrap_or_else(|| Error::Other(format!("request failed: {url}"))))
    }

    /// Download one file to `dest`, verifying sha1 if given. Skips when an existing file
    /// already matches. Returns bytes downloaded (0 if skipped).
    pub async fn download(&self, item: &DownloadItem) -> Result<u64> {
        self.download_unless_valid(item, None).await
    }

    async fn download_unless_valid(&self, item: &DownloadItem, trusted_since: Option<SystemTime>) -> Result<u64> {
        if is_intact(item, trusted_since).await? {
            return Ok(0);
        }
        util::ensure_parent(&item.dest)?;
        match self.download_retrying(item).await {
            // Old loader metadata names repositories that moved or never had the file:
            // try the same maven path on the other well-known repositories.
            // (Also after timeouts and server errors: a struggling repository should not stall installs.)
            Err(e) if !matches!(e, Error::HashMismatch { .. }) => {
                for alt in maven_mirrors(&item.url) {
                    let alt_item = DownloadItem { url: alt, ..item.clone() };
                    if let Ok(n) = self.download_retrying(&alt_item).await {
                        return Ok(n);
                    }
                }
                Err(e)
            }
            r => r,
        }
    }

    async fn download_retrying(&self, item: &DownloadItem) -> Result<u64> {
        let mut last_err = None;
        let mut asked = None;
        for attempt in 0..ATTEMPTS {
            wait_before(attempt, asked.take()).await;
            match self.download_once(item, &mut asked).await {
                Ok(n) => return Ok(n),
                Err(e @ Error::HttpStatus { status, .. }) if status != 429 && status < 500 => return Err(e),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| Error::Other(format!("download failed: {}", item.url))))
    }

    async fn download_once(&self, item: &DownloadItem, asked: &mut Option<Duration>) -> Result<u64> {
        let _permit = self.sem.acquire().await.expect("semaphore closed");
        let resp = self.client.get(&item.url).send().await?;
        if !resp.status().is_success() {
            *asked = wait_asked_for(resp.status().as_u16(), resp.headers());
            return Err(Error::HttpStatus {
                status: resp.status().as_u16(),
                url: item.url.clone(),
                body: String::new(),
            });
        }
        let tmp = util::temp_sibling(&item.dest, "part");
        let r = self.save(resp, item, &tmp).await;
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        r
    }

    async fn save(&self, mut resp: reqwest::Response, item: &DownloadItem, tmp: &Path) -> Result<u64> {
        let mut file = tokio::fs::File::create(tmp).await.ctx(tmp)?;
        let mut hasher = Sha1::new();
        let mut total = 0u64;
        while let Some(chunk) = resp.chunk().await? {
            hasher.update(&chunk);
            total += chunk.len() as u64;
            file.write_all(&chunk).await.ctx(tmp)?;
        }
        file.flush().await.ctx(tmp)?;
        drop(file);
        let actual = hex::encode(hasher.finalize());
        match &item.sha1 {
            Some(expected) if !expected.eq_ignore_ascii_case(&actual) => {
                return Err(Error::HashMismatch { what: item.url.clone(), expected: expected.clone(), actual });
            }
            _ => {}
        }
        util::replace_file(tmp, &item.dest)?;
        Ok(total)
    }

    /// Download many files in parallel. Fails after all attempts finished, if any of them did.
    pub async fn download_all(&self, items: Vec<DownloadItem>) -> Result<DownloadStats> {
        self.download_all_with(items, None, &|_, _| {}).await
    }

    /// Like [`download_all`], reporting `(done, total)` as files complete.
    ///
    /// `trusted_since`: when all these files were last found to be right. Those not touched since are
    /// not read again, only their size is compared.
    pub async fn download_all_with(
        &self,
        mut items: Vec<DownloadItem>,
        trusted_since: Option<SystemTime>,
        progress: &(dyn Fn(usize, usize) + Sync),
    ) -> Result<DownloadStats> {
        // The same file can be listed twice; fetch it once.
        let mut seen = HashSet::new();
        items.retain(|i| seen.insert(i.dest.clone()));
        let total = items.len();
        let done = std::sync::atomic::AtomicUsize::new(0);
        let done = &done;
        let results: Vec<Result<u64>> = stream::iter(items.into_iter().map(|it| {
            let this = self.clone();
            async move {
                let r = this.download_unless_valid(&it, trusted_since).await;
                let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                progress(n, total);
                r
            }
        }))
        .buffer_unordered(self.concurrency.max(1) * 2)
        .collect()
        .await;
        let mut stats = DownloadStats { total, ..Default::default() };
        let mut errors = Vec::new();
        for r in results {
            match r {
                Ok(0) => {}
                Ok(n) => {
                    stats.downloaded += 1;
                    stats.bytes += n;
                }
                Err(e) => errors.push(e),
            }
        }
        let failed = errors.len();
        match errors.into_iter().next() {
            None => Ok(stats),
            Some(e) if failed == 1 => Err(e),
            Some(e) => Err(Error::Downloads { failed, total, first: Box::new(e) }),
        }
    }
}

/// Pause before attempt number `attempt`: as long as the server asked for, else longer each time.
async fn wait_before(attempt: u32, asked: Option<Duration>) {
    if attempt > 0 {
        tokio::time::sleep(asked.unwrap_or_else(|| Duration::from_millis(400 * 2u64.pow(attempt)))).await;
    }
}

/// "Too many requests" comes with the time until the next one is allowed (Modrinth: 300 a minute).
fn wait_asked_for(status: u16, headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    if !matches!(status, 429 | 503) {
        return None;
    }
    let secs = ["retry-after", "x-ratelimit-reset"].iter().find_map(|h| headers.get(*h)?.to_str().ok()?.trim().parse::<u64>().ok())?;
    Some(Duration::from_secs(secs + 1).min(MAX_WAIT))
}

/// Is the file there already? Hashes are computed off the async threads, several files at a time.
async fn is_intact(item: &DownloadItem, trusted_since: Option<SystemTime>) -> Result<bool> {
    let Ok(meta) = std::fs::metadata(&item.dest) else { return Ok(false) };
    if item.size.is_some_and(|s| s != meta.len()) {
        return Ok(false);
    }
    let Some(sha) = item.sha1.clone() else { return Ok(true) };
    if trusted_since.is_some_and(|t| meta.modified().is_ok_and(|m| m < t)) {
        return Ok(true);
    }
    let path = item.dest.clone();
    tokio::task::spawn_blocking(move || Ok(util::sha1_file(&path)?.eq_ignore_ascii_case(&sha)))
        .await
        .map_err(|e| Error::Other(e.to_string()))?
}

/// Maven repositories that mirror each other's artifacts for launcher libraries.
const MAVEN_REPOS: &[&str] = &[
    "https://libraries.minecraft.net/",
    "https://maven.minecraftforge.net/",
    "https://maven.neoforged.net/releases/",
    "https://maven.fabricmc.net/",
    // Mirror of the Forge maven; also has old Forge builds the main one stopped serving.
    "https://maven.creeperhost.net/",
    "https://repo1.maven.org/maven2/",
];

/// The same artifact path on the other known repositories (empty for non-maven URLs).
pub fn maven_mirrors(url: &str) -> Vec<String> {
    let known = MAVEN_REPOS.iter().find_map(|r| url.strip_prefix(r).map(|rest| (*r, rest)));
    let Some((repo, rest)) = known else { return vec![] };
    MAVEN_REPOS.iter().filter(|r| **r != repo).map(|r| format!("{r}{rest}")).collect()
}

/// Fast validity check: size match if known, else sha1 if known, else existence.
pub fn file_is_valid(path: &Path, sha1: Option<&str>, size: Option<u64>) -> Result<bool> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return Ok(false),
    };
    if let Some(size) = size {
        if meta.len() != size {
            return Ok(false);
        }
        // Size matches; for small files also verify the hash to catch corruption cheaply.
        if let Some(sha) = sha1 {
            if size < 4 * 1024 * 1024 {
                return Ok(util::sha1_file(path)?.eq_ignore_ascii_case(sha));
            }
        }
        return Ok(true);
    }
    if let Some(sha) = sha1 {
        return Ok(util::sha1_file(path)?.eq_ignore_ascii_case(sha));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_server::Server;

    fn item(url: String, dest: PathBuf, sha1: Option<&str>) -> DownloadItem {
        DownloadItem { url, dest, sha1: sha1.map(str::to_string), size: None }
    }

    #[tokio::test]
    async fn downloads_report_what_failed_and_leave_no_parts() {
        let s = Server::start(|path, _| match path {
            "/good.jar" => (200, b"good".to_vec()),
            "/wrong.jar" => (200, b"something else".to_vec()),
            _ => (404, vec![]),
        });
        let d = tempfile::tempdir().unwrap();
        let http = Http::new(4).unwrap();
        let sha = util::sha1_bytes(b"good");
        let good = item(s.url("/good.jar"), d.path().join("good.jar"), Some(&sha));
        let stats = http.download_all(vec![good.clone(), good.clone()]).await.unwrap();
        assert_eq!((stats.total, stats.downloaded), (1, 1));
        assert_eq!(http.download(&good).await.unwrap(), 0, "already there");

        let missing = |n: &str| item(s.url(&format!("/{n}")), d.path().join(n), None);
        let e = http.download_all(vec![missing("a"), good.clone()]).await.unwrap_err();
        assert!(matches!(e, Error::HttpStatus { status: 404, .. }), "{e}");
        let e = http.download_all(vec![missing("a"), missing("b"), good.clone()]).await.unwrap_err();
        assert_eq!(e.code(), "http");
        assert!(e.to_string().starts_with("2 of 3 downloads failed"), "{e}");

        let e = http.download_once(&item(s.url("/wrong.jar"), d.path().join("wrong.jar"), Some(&sha)), &mut None).await.unwrap_err();
        assert_eq!(e.code(), "hash_mismatch");
        let left: Vec<String> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["good.jar"]);
    }

    #[tokio::test]
    async fn damaged_files_are_fetched_again() {
        let s = Server::start(|_, _| (200, b"good".to_vec()));
        let d = tempfile::tempdir().unwrap();
        let http = Http::new(4).unwrap();
        let it = item(s.url("/good.jar"), d.path().join("good.jar"), Some(&util::sha1_bytes(b"good")));
        std::fs::write(&it.dest, "evil").unwrap();
        // Same size, checked before: taken as it is. Changed since (or never checked): read and replaced.
        let later = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(http.download_all_with(vec![it.clone()], Some(later), &|_, _| {}).await.unwrap().downloaded, 0);
        assert_eq!(http.download_all_with(vec![it.clone()], Some(SystemTime::UNIX_EPOCH), &|_, _| {}).await.unwrap().downloaded, 1);
        assert_eq!(std::fs::read(&it.dest).unwrap(), b"good");
    }

    #[test]
    fn servers_can_ask_for_patience() {
        let h = |k: &'static str, v: &'static str| {
            let mut m = reqwest::header::HeaderMap::new();
            m.insert(k, v.parse().unwrap());
            m
        };
        assert_eq!(wait_asked_for(429, &h("x-ratelimit-reset", "12")), Some(Duration::from_secs(13)));
        assert_eq!(wait_asked_for(503, &h("retry-after", "2")), Some(Duration::from_secs(3)));
        // Not for other answers, not for dates, never for long.
        assert_eq!(wait_asked_for(200, &h("x-ratelimit-reset", "12")), None);
        assert_eq!(wait_asked_for(429, &h("retry-after", "Fri, 01 Jan 2027 00:00:00 GMT")), None);
        assert_eq!(wait_asked_for(429, &h("x-ratelimit-reset", "1798838055")), Some(MAX_WAIT));
    }
}
