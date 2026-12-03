//! Media helpers: YouTube link detection and cache-aware downloading.

use anyhow::{Context, Result};
use futures::stream::{self, StreamExt};
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Ephemeral GitHub Releases inventory written by CI before generation.
pub const RELEASE_INVENTORY_FILE: &str = ".image-releases.remote.tsv";
/// Video extensions emitted by MTProto video downloads (`video_ext`).
const RELEASE_VIDEO_EXTS: &[&str] = &["mp4", "webm", "mov"];
/// Comment files at or above this threshold offload to the `media` GitHub
/// Release (when enabled) so large audio/archive attachments stay well under
/// GitHub's 100 MB Git blob limit on the `blog` branch.
#[cfg(feature = "mtproto")]
pub const MAX_LOCAL_COMMENT_BYTES: i64 = 50 * 1024 * 1024;

/// Total requests for a media file, including the initial attempt.
const MEDIA_FETCH_ATTEMPTS: usize = 10;
/// Start retrying after one second, with exponential backoff capped at 30 seconds.
const MEDIA_RETRY_BASE_DELAY: Duration = Duration::from_secs(1);
const MEDIA_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);

/// A single media download: fetch `url` into `dest`. `force` re-downloads even
/// if `dest` already exists (used for edited posts whose media may have changed).
#[derive(Debug, Clone)]
pub struct Job {
    pub url: String,
    pub dest: PathBuf,
    pub force: bool,
    /// When set, copy this already-downloaded local file (MTProto) into `dest`
    /// instead of fetching `url` over HTTP.
    pub local: Option<PathBuf>,
}

static YT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?:youtube\.com/(?:watch\?(?:[^ ]*&)?v=|embed/|shorts/|live/|v/)|youtu\.be/)([A-Za-z0-9_-]{6,})",
    )
    .unwrap()
});

/// Extract a YouTube video id from a single URL, if present.
pub fn youtube_id(url: &str) -> Option<String> {
    YT.captures(url).map(|c| c[1].to_string())
}

/// Return the **last** YouTube id across a set of links (links are in post
/// order, so the latest one wins when a post carries several).
pub fn youtube_from(links: &[String]) -> Option<String> {
    links.iter().rev().find_map(|l| youtube_id(l))
}

/// The Apple Podcasts **embed** URL for the last `podcasts.apple.com` link in a
/// post, if any: `…//podcasts.apple.com/…` → `…//embed.podcasts.apple.com/…`
/// (the path and `?i=<episode>` are kept). Links are in post order, latest wins.
pub fn apple_podcast_from(links: &[String]) -> Option<String> {
    links.iter().rev().find_map(|l| apple_podcast_embed(l))
}

fn apple_podcast_embed(url: &str) -> Option<String> {
    if url.contains("//embed.podcasts.apple.com/") {
        return Some(url.to_string());
    }
    url.contains("//podcasts.apple.com/")
        .then(|| url.replacen("//podcasts.apple.com/", "//embed.podcasts.apple.com/", 1))
}

static INSTAGRAM_POST: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"instagram\.com/(p|reel|tv)/([A-Za-z0-9_-]+)").unwrap());

/// The canonical Instagram post URL for the last instagram post/reel link in a
/// post, if any (used for the embed + liveness). Links are in post order.
pub fn instagram_from(links: &[String]) -> Option<String> {
    links.iter().rev().find_map(|l| {
        INSTAGRAM_POST
            .captures(l)
            .map(|c| format!("https://www.instagram.com/{}/{}/", &c[1], &c[2]))
    })
}

static YANDEX_TRACK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"music\.yandex\.[a-z]+/album/(\d+)/track/(\d+)").unwrap());

/// The Yandex Music iframe embed URL for the last track link in a post, if any:
/// `music.yandex.*/album/<a>/track/<t>` → `music.yandex.ru/iframe/#track/<t>/<a>`.
pub fn yandex_music_from(links: &[String]) -> Option<String> {
    links.iter().rev().find_map(|l| {
        YANDEX_TRACK
            .captures(l)
            .map(|c| format!("https://music.yandex.ru/iframe/#track/{}/{}", &c[2], &c[1]))
    })
}

static SPOTIFY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"open\.spotify\.com/(track|album|playlist|episode|show)/([A-Za-z0-9]+)").unwrap()
});

static WIKIDATA: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)wikidata\.org/(?:wiki|entity)/(Q\d+)").unwrap());

static BANDCAMP: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"https?://[a-z0-9][a-z0-9-]*\.bandcamp\.com/(?:album|track)/[a-z0-9-]+").unwrap()
});

/// The first Bandcamp album/track page URL linked from a post, if any — the
/// page is fetched later to resolve the embeddable player.
pub fn bandcamp_page(links: &[String]) -> Option<String> {
    links
        .iter()
        .find_map(|l| BANDCAMP.find(l).map(|m| m.as_str().to_string()))
}

static VK_PLAYLIST: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?:https?://)?(?:www\.)?vk\.com/(?:music/(?:playlist|album)/|audio_playlist)(-?\d+)_(\d+)(?:[/_]([0-9A-Za-z]+))?",
    )
    .unwrap()
});

/// The first VK music playlist/album URL linked from a post, if any.
pub fn vk_playlist_url(links: &[String]) -> Option<String> {
    links
        .iter()
        .find_map(|l| VK_PLAYLIST.find(l).map(|m| m.as_str().to_string()))
}

/// `(owner_id, playlist_id, access_key)` parsed from a VK playlist URL — the
/// arguments for `VK.Widgets.Playlist`. The access key is empty for a fully
/// public playlist.
pub fn vk_playlist_parts(url: &str) -> Option<(String, String, String)> {
    let c = VK_PLAYLIST.captures(url)?;
    Some((
        c[1].to_string(),
        c[2].to_string(),
        c.get(3).map_or(String::new(), |m| m.as_str().to_string()),
    ))
}

/// Every distinct Wikidata item id (`Q…`) linked from a post, in first-seen
/// order — one statements table is rendered per id.
pub fn wikidata_qids(links: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in links {
        for c in WIKIDATA.captures_iter(l) {
            let qid = c[1].to_ascii_uppercase();
            if !out.contains(&qid) {
                out.push(qid);
            }
        }
    }
    out
}

/// The Spotify **embed** URL for the last spotify link in a post, if any:
/// `open.spotify.com/<type>/<id>` → `open.spotify.com/embed/<type>/<id>`.
pub fn spotify_from(links: &[String]) -> Option<String> {
    links.iter().rev().find_map(|l| {
        SPOTIFY
            .captures(l)
            .map(|c| format!("https://open.spotify.com/embed/{}/{}", &c[1], &c[2]))
    })
}

static PINTEREST: Lazy<Regex> = Lazy::new(|| Regex::new(r"pinterest\.[a-z.]+/pin/(\d+)").unwrap());

/// The canonical Pinterest pin URL for the last pinterest pin link in a post.
pub fn pinterest_from(links: &[String]) -> Option<String> {
    links.iter().rev().find_map(|l| {
        PINTEREST
            .captures(l)
            .map(|c| format!("https://www.pinterest.com/pin/{}/", &c[1]))
    })
}

/// True if a filename looks like audio (by extension).
pub fn is_audio_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        ".mp3", ".ogg", ".oga", ".opus", ".m4a", ".wav", ".flac", ".aac",
    ]
    .iter()
    .any(|e| n.ends_with(e))
}

/// A "(not archived)" document to treat as the audio track (and drop once MTProto
/// has fetched it): an audio extension, **or** a title with no real file
/// extension — Telegram shows a podcast document's episode *title*, not a
/// filename (e.g. "Георгий … здоровьем"). A name ending in a real extension like
/// `.pdf` is a distinct file and is kept.
pub fn is_probably_audio_doc(name: &str) -> bool {
    is_audio_name(name) || !has_file_extension(name)
}

/// A "(not archived)" document that's an image — a pasted screenshot Telegram
/// stored as a *file* rather than a photo, so the web preview can't download it.
/// MTProto fetches these by default and shows them as photos. Matched by a common
/// image extension. Only used by the MTProto backend.
#[cfg(feature = "mtproto")]
pub fn is_probably_image_doc(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif", ".bmp"]
        .iter()
        .any(|e| n.ends_with(e))
}

fn has_file_extension(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((_, ext)) => {
            (1..=4).contains(&ext.chars().count()) && ext.chars().all(|c| c.is_ascii_alphanumeric())
        }
        None => false,
    }
}

/// Recognize a complete tar+xz archive or one of GNU `split`'s default
/// two-letter parts, such as `.tar.xzaa`, `.tar.xzab`, or `.tar.xzac`.
pub fn is_tar_xz(filename: &str) -> bool {
    tar_xz_ext(filename).is_some()
}

/// Return the normalized tar+xz extension (`"tar.xz"` or `"tar.xzaa"` etc.) if
/// `filename` is a tar+xz archive or GNU split part.
pub fn tar_xz_ext(filename: &str) -> Option<String> {
    let filename = filename.trim().to_ascii_lowercase();
    let (_, split_suffix) = filename.rsplit_once(".tar.xz")?;
    (split_suffix.is_empty()
        || (split_suffix.len() == 2 && split_suffix.bytes().all(|byte| byte.is_ascii_lowercase())))
    .then(|| format!("tar.xz{split_suffix}"))
}

/// Best-effort file extension from a URL (query string stripped).
pub fn ext_from_url(url: &str, default: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path
        .rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .map(|(_, e)| e)
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext.is_empty() || ext.len() > 5 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        default.to_string()
    } else {
        ext
    }
}

/// Download media into the post bundles. A file already present is skipped
/// (the committed bundle is the cache) unless `force` is set — Telegram CDN
/// URLs are tokenized and expire, so we persist the bytes, not the URL.
/// Failures are logged and tolerated — a backup run should never abort because
/// one file 404'd.
pub async fn download_all(
    client: &reqwest::Client,
    jobs: &[Job],
    concurrency: usize,
) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    let mut todo: Vec<Job> = Vec::new();
    for j in jobs {
        if !seen.insert(j.dest.clone()) {
            continue; // same destination requested twice this run
        }
        if j.dest.exists() && !j.force {
            continue; // already cached and not edited
        }
        todo.push(j.clone());
    }

    let total = todo.len();
    if total == 0 {
        tracing::info!("all media already present");
        return Ok(());
    }
    tracing::info!("downloading {} media files", total);

    let results = stream::iter(todo.into_iter().map(|j| {
        let client = client.clone();
        async move {
            match &j.local {
                Some(src) => copy_one(src, &j.dest)
                    .await
                    .with_context(|| format!("copying {}", src.display())),
                None => download_one(&client, &j.url, &j.dest)
                    .await
                    .with_context(|| format!("downloading {}", j.dest.display())),
            }
        }
    }))
    .buffer_unordered(concurrency.max(1))
    .collect::<Vec<_>>()
    .await;

    let errs = results.iter().filter(|r| r.is_err()).count();
    for r in results {
        if let Err(e) = r {
            tracing::warn!("media download failed: {:#}", e);
        }
    }
    if errs > 0 {
        tracing::warn!("{}/{} media downloads failed (continuing)", errs, total);
    }
    Ok(())
}

/// Copy a local file (an MTProto-fetched original) into a bundle, atomically.
async fn copy_one(src: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = dest.with_extension("part");
    tokio::fs::copy(src, &tmp).await?;
    tokio::fs::rename(&tmp, dest).await?;
    Ok(())
}

/// Download complete media with bounded retries before atomically replacing its cache.
async fn download_one(client: &reqwest::Client, url: &str, dest: &Path) -> Result<()> {
    download_one_with_retry_delay(client, url, dest, MEDIA_RETRY_BASE_DELAY).await
}

/// Retry transient HTTP and transport failures; a zero base delay keeps mock tests fast.
/// Destination paths identify failed files without exposing tokenized CDN URLs.
async fn download_one_with_retry_delay(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    retry_base_delay: Duration,
) -> Result<()> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    for attempt in 1..=MEDIA_FETCH_ATTEMPTS {
        let response = async {
            client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await
        }
        .await;
        let bytes = match response {
            Ok(bytes) => bytes,
            Err(error) if attempt < MEDIA_FETCH_ATTEMPTS && retryable_download_error(&error) => {
                let delay = media_retry_delay(retry_base_delay, attempt);
                tracing::warn!(
                    "downloading {} failed on attempt {attempt}/{MEDIA_FETCH_ATTEMPTS}: {}; retrying in {} ms",
                    dest.display(),
                    error.without_url(),
                    delay.as_millis()
                );
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                continue;
            }
            Err(error) => {
                return Err(error.without_url()).with_context(|| {
                    format!(
                        "downloading {} failed after {attempt} attempt(s)",
                        dest.display()
                    )
                });
            }
        };
        // Only a complete response reaches the temporary file. Failed refreshes
        // leave the previous destination intact, and incomplete writes are removed.
        let tmp = dest.with_extension("part");
        let result = async {
            tokio::fs::write(&tmp, &bytes).await?;
            tokio::fs::rename(&tmp, dest).await
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        return result.with_context(|| format!("saving downloaded media to {}", dest.display()));
    }

    unreachable!("the final media download attempt always returns")
}

/// Failure classification for bounded single-file downloads (used by comment
/// media archiving to distinguish permanent 4xx rejections from retryable errors).
#[derive(Debug)]
pub enum BoundedDownloadError {
    Permanent(anyhow::Error),
    Transient(anyhow::Error),
}

impl std::fmt::Display for BoundedDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Permanent(error) | Self::Transient(error) => write!(f, "{error:#}"),
        }
    }
}

/// Download a single media file atomically into `dest` within `per_file_timeout`
/// and `deadline`, rejecting empty responses and redacting URL tokens on errors.
pub async fn download_media_bounded(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    deadline: tokio::time::Instant,
    per_file_timeout: Duration,
) -> std::result::Result<u64, BoundedDownloadError> {
    download_media_bounded_with_retry_delay(
        client,
        url,
        dest,
        deadline,
        per_file_timeout,
        MEDIA_RETRY_BASE_DELAY,
    )
    .await
}

async fn download_media_bounded_with_retry_delay(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    deadline: tokio::time::Instant,
    per_file_timeout: Duration,
    retry_base_delay: Duration,
) -> std::result::Result<u64, BoundedDownloadError> {
    let until = deadline.min(tokio::time::Instant::now() + per_file_timeout);
    if tokio::time::Instant::now() >= until {
        return Err(BoundedDownloadError::Transient(anyhow::anyhow!(
            "no time budget remaining to download {}",
            dest.display()
        )));
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("creating directory for {}", dest.display()))
            .map_err(BoundedDownloadError::Transient)?;
    }
    for attempt in 1..=MEDIA_FETCH_ATTEMPTS {
        let now = tokio::time::Instant::now();
        if now >= until {
            return Err(BoundedDownloadError::Transient(anyhow::anyhow!(
                "downloading {} timed out before attempt {attempt}",
                dest.display()
            )));
        }
        let response = tokio::time::timeout_at(until, async {
            client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await
        })
        .await;
        let bytes = match response {
            Ok(Ok(bytes)) => {
                if bytes.is_empty() {
                    return Err(BoundedDownloadError::Permanent(anyhow::anyhow!(
                        "downloading {} returned an empty body",
                        dest.display()
                    )));
                }
                bytes
            }
            Ok(Err(error)) if retryable_download_error(&error) => {
                if attempt == MEDIA_FETCH_ATTEMPTS {
                    return Err(BoundedDownloadError::Transient(
                        anyhow::Error::from(error.without_url()).context(format!(
                            "downloading {} failed after {attempt} attempt(s)",
                            dest.display()
                        )),
                    ));
                }
                let delay = media_retry_delay(retry_base_delay, attempt);
                let remaining = until.saturating_duration_since(tokio::time::Instant::now());
                if remaining <= delay {
                    return Err(BoundedDownloadError::Transient(
                        anyhow::Error::from(error.without_url()).context(format!(
                            "downloading {} timed out during retry backoff",
                            dest.display()
                        )),
                    ));
                }
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                continue;
            }
            Ok(Err(error)) => {
                let err = anyhow::Error::from(error.without_url()).context(format!(
                    "downloading {} failed after {attempt} attempt(s)",
                    dest.display()
                ));
                return Err(BoundedDownloadError::Permanent(err));
            }
            Err(_) => {
                return Err(BoundedDownloadError::Transient(anyhow::anyhow!(
                    "downloading {} timed out",
                    dest.display()
                )));
            }
        };
        let ext = dest.extension().and_then(|e| e.to_str()).unwrap_or("media");
        let tmp = dest.with_extension(format!("{ext}.part"));
        let len = bytes.len() as u64;
        let result = async {
            tokio::fs::write(&tmp, &bytes).await?;
            tokio::fs::rename(&tmp, dest).await
        }
        .await;
        if result.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        result
            .with_context(|| format!("saving downloaded media to {}", dest.display()))
            .map_err(BoundedDownloadError::Transient)?;
        return Ok(len);
    }

    unreachable!("the final bounded media download attempt always returns")
}

/// Retry timeout/rate-limit/server responses and interrupted request or body transfers.
fn retryable_download_error(error: &reqwest::Error) -> bool {
    if let Some(status) = error.status() {
        return status == reqwest::StatusCode::REQUEST_TIMEOUT
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status.is_server_error();
    }
    error.is_connect()
        || error.is_timeout()
        || error.is_request()
        || error.is_body()
        || error.is_decode()
}

/// Calculate the capped exponential delay after a failed download attempt.
fn media_retry_delay(base_delay: Duration, attempt: usize) -> Duration {
    base_delay
        .saturating_mul(1_u32 << (attempt - 1))
        .min(MEDIA_RETRY_MAX_DELAY)
}

/// GitHub Releases base URL for offloaded videos and `.tar.xz` archives, when
/// enabled and backed by a GitHub repository.
pub fn video_release_base(s: &crate::config::Settings) -> Option<String> {
    (s.video_releases && s.repo_url.contains("github.com")).then(|| {
        format!(
            "{}/releases/download/media",
            s.repo_url.trim_end_matches('/')
        )
    })
}

/// On by default: fetch/reuse full videos for posts the web preview shows only
/// as a poster, unless disabled with `MTPROTO_VIDEOS=false`.
pub fn want_videos() -> bool {
    let value = std::env::var("MTPROTO_VIDEOS").ok();
    videos_enabled(value.as_deref())
}

pub fn videos_enabled(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}

/// True when a live YouTube or opt-in Instagram embed replaces attached videos.
pub fn embed_replaces_video(post: &crate::model::Post, keep_media: bool, instagram: bool) -> bool {
    !keep_media
        && ((post.youtube.is_some() && !post.youtube_dead)
            || (instagram && post.instagram.is_some() && !post.instagram_dead))
}

/// Load confirmed non-empty `media` GitHub Release assets from CI's inventory.
pub fn load_media_release_inventory(site: &Path) -> BTreeMap<String, u64> {
    let Ok(raw) = std::fs::read_to_string(site.join(RELEASE_INVENTORY_FILE)) else {
        return BTreeMap::new();
    };
    raw.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let tag = fields.next()?;
            let asset = fields.next()?;
            let bytes = fields.next()?.parse::<u64>().ok()?;
            (tag == "media" && !asset.is_empty() && bytes > 0 && fields.next().is_none())
                .then(|| (asset.to_string(), bytes))
        })
        .collect()
}

/// Look up a unique confirmed video asset `{primary_id}-{slot:02}.{ext}` in the
/// `media` Release inventory. Returns `None` when absent or ambiguous across
/// extensions so fallback never guesses.
pub fn find_released_video(
    inventory: &BTreeMap<String, u64>,
    primary_id: u64,
    slot: usize,
) -> Option<(String, u64)> {
    find_released_video_prefix(inventory, &format!("{primary_id}-{slot:02}"))
}

/// Look up a unique confirmed comment video asset
/// `comment-{peer_id}-{comment_id}-{slot:02}.{ext}` in the `media` Release
/// inventory.
pub fn find_released_comment_video(
    inventory: &BTreeMap<String, u64>,
    peer_id: i64,
    comment_id: i32,
    slot: usize,
) -> Option<(String, u64)> {
    let prefix = format!(
        "comment-{}-{}-{slot:02}",
        peer_id.unsigned_abs(),
        comment_id.unsigned_abs()
    );
    find_released_video_prefix(inventory, &prefix)
}

fn find_released_video_prefix(
    inventory: &BTreeMap<String, u64>,
    prefix: &str,
) -> Option<(String, u64)> {
    let mut found = None;
    for ext in RELEASE_VIDEO_EXTS {
        let candidate = format!("{prefix}.{ext}");
        if let Some(&bytes) = inventory.get(&candidate) {
            if bytes == 0 || found.is_some() {
                return None;
            }
            found = Some((candidate, bytes));
        }
    }
    found
}

/// Replace any remaining poster-only videos with already-confirmed `media`
/// GitHub Release assets. Runs after optional MTProto enrichment so videos stay
/// playable even when MTProto is unavailable, skipped, or stops early on a
/// backfill cap.
pub fn reuse_released_videos(
    posts: &mut [crate::model::Post],
    s: &crate::config::Settings,
) -> usize {
    if !want_videos() {
        return 0;
    }
    let Some(base) = video_release_base(s) else {
        return 0;
    };
    let inventory = load_media_release_inventory(&s.site);
    if inventory.is_empty() {
        return 0;
    }
    reuse_released_videos_with_inventory(posts, &base, &inventory, s.keep_media, s.instagram)
}

fn reuse_released_videos_with_inventory(
    posts: &mut [crate::model::Post],
    base: &str,
    inventory: &BTreeMap<String, u64>,
    keep_media: bool,
    instagram: bool,
) -> usize {
    let base = base.trim_end_matches('/');
    let mut reused = 0;
    for post in posts {
        if embed_replaces_video(post, keep_media, instagram) {
            continue;
        }
        for (i, item) in post.media.iter_mut().enumerate() {
            if !matches!(item, crate::model::Media::VideoPoster { .. }) {
                continue;
            }
            let Some((filename, bytes)) = find_released_video(inventory, post.primary_id, i + 1)
            else {
                continue;
            };
            *item = crate::model::Media::ReleaseVideo {
                url: format!("{base}/{filename}"),
                filename,
                bytes,
            };
            reused += 1;
        }
    }
    reused
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_variants() {
        assert_eq!(
            youtube_id("https://www.youtube.com/watch?v=uWSLHcAyy90"),
            Some("uWSLHcAyy90".to_string())
        );
        assert_eq!(
            youtube_id("https://youtu.be/6lPaEat4GgQ"),
            Some("6lPaEat4GgQ".to_string())
        );
        assert_eq!(
            youtube_id("https://www.youtube.com/shorts/abc123XYZ"),
            Some("abc123XYZ".to_string())
        );
        assert_eq!(youtube_id("https://example.com/watch?v=nope"), None);
    }

    #[test]
    fn probably_audio_doc_covers_titles() {
        // A podcast document shows a title, not a filename → treated as audio.
        assert!(is_probably_audio_doc(
            "Георгий Мевлудович Горгиладзе: занялся здоровьем"
        ));
        assert!(is_probably_audio_doc("Episode 5 — the best one"));
        assert!(is_probably_audio_doc("track.mp3"));
        // A distinct real file (non-audio extension) is kept.
        assert!(!is_probably_audio_doc("report.pdf"));
        assert!(!is_probably_audio_doc("archive.zip"));
    }

    #[cfg(feature = "mtproto")]
    #[test]
    fn probably_image_doc_matches_image_extensions() {
        // Pasted screenshots Telegram stores as files.
        assert!(is_probably_image_doc("image_2026-07-01_07-36-10.png"));
        assert!(is_probably_image_doc("Photo.JPG"));
        assert!(is_probably_image_doc("meme.webp"));
        // Non-images are left alone.
        assert!(!is_probably_image_doc("report.pdf"));
        assert!(!is_probably_image_doc("track.mp3"));
        assert!(!is_probably_image_doc("Episode 5 — the best one"));
    }

    #[test]
    fn wikidata_qids_dedup_and_normalize() {
        let links = vec![
            "see https://www.wikidata.org/wiki/Q42 and".into(),
            "http://wikidata.org/entity/q42".into(), // dup, lowercased
            "https://www.wikidata.org/wiki/Q5".into(),
            "https://example.com/Q999".into(), // not wikidata
        ];
        assert_eq!(
            wikidata_qids(&links),
            vec!["Q42".to_string(), "Q5".to_string()]
        );
        assert!(wikidata_qids(&["https://example.com".into()]).is_empty());
    }

    #[test]
    fn vk_playlist_parsing() {
        assert_eq!(
            vk_playlist_parts("https://vk.com/music/playlist/-147845620_1"),
            Some(("-147845620".into(), "1".into(), String::new()))
        );
        assert_eq!(
            vk_playlist_parts("https://vk.com/music/album/-2000123_456_abcDEF123"),
            Some(("-2000123".into(), "456".into(), "abcDEF123".into()))
        );
        assert_eq!(
            vk_playlist_url(&["x https://vk.com/audio_playlist-1_2/deadbeef y".into()]).as_deref(),
            Some("https://vk.com/audio_playlist-1_2/deadbeef")
        );
        assert_eq!(vk_playlist_url(&["https://vk.com/wall-1_2".into()]), None);
    }

    #[test]
    fn instagram_post_url() {
        assert_eq!(
            instagram_from(&["x https://www.instagram.com/p/DKOrF01i-_4/?utm=1".into()]).as_deref(),
            Some("https://www.instagram.com/p/DKOrF01i-_4/")
        );
        assert_eq!(
            instagram_from(&["https://instagram.com/reel/ABC123/".into()]).as_deref(),
            Some("https://www.instagram.com/reel/ABC123/")
        );
        assert_eq!(instagram_from(&["https://example.com/x".into()]), None);
    }

    #[test]
    fn spotify_embed_url() {
        assert_eq!(
            spotify_from(&[
                "listen https://open.spotify.com/track/1ZKipeRdw2frIZBd6Y0wNZ?si=x".into()
            ])
            .as_deref(),
            Some("https://open.spotify.com/embed/track/1ZKipeRdw2frIZBd6Y0wNZ")
        );
        assert_eq!(
            spotify_from(&["https://open.spotify.com/album/ABC123".into()]).as_deref(),
            Some("https://open.spotify.com/embed/album/ABC123")
        );
        assert_eq!(spotify_from(&["https://example.com/x".into()]), None);
    }

    #[test]
    fn pinterest_pin_url() {
        assert_eq!(
            pinterest_from(&["see https://www.pinterest.com/pin/1234567890/".into()]).as_deref(),
            Some("https://www.pinterest.com/pin/1234567890/")
        );
        assert_eq!(
            pinterest_from(&["https://pinterest.co.uk/pin/42/sent".into()]).as_deref(),
            Some("https://www.pinterest.com/pin/42/")
        );
        assert_eq!(pinterest_from(&["https://example.com/x".into()]), None);
    }

    #[test]
    fn yandex_music_embed_url() {
        assert_eq!(
            yandex_music_from(&["https://music.yandex.ru/album/22206733/track/103670414".into()])
                .as_deref(),
            Some("https://music.yandex.ru/iframe/#track/103670414/22206733")
        );
        assert_eq!(
            yandex_music_from(&["https://music.yandex.ru/album/1".into()]),
            None
        );
        assert_eq!(yandex_music_from(&["https://example.com/x".into()]), None);
    }

    #[test]
    fn apple_podcast_embed_url() {
        assert_eq!(
            apple_podcast_from(&["https://podcasts.apple.com/us/podcast/x/id123?i=456".into()]),
            Some("https://embed.podcasts.apple.com/us/podcast/x/id123?i=456".into())
        );
        // Latest link wins; non-apple links ignored.
        assert_eq!(
            apple_podcast_from(&[
                "https://podcasts.apple.com/a/id1".into(),
                "https://example.com/x".into(),
                "https://podcasts.apple.com/b/id2".into(),
            ])
            .as_deref(),
            Some("https://embed.podcasts.apple.com/b/id2")
        );
        assert_eq!(apple_podcast_from(&["https://example.com/x".into()]), None);
    }

    #[test]
    fn extensions() {
        assert_eq!(ext_from_url("https://cdn/file/x.jpg", "bin"), "jpg");
        assert_eq!(
            ext_from_url("https://cdn/file/x.mp4?token=abc", "bin"),
            "mp4"
        );
        assert_eq!(ext_from_url("https://cdn/file/noext", "jpg"), "jpg");
    }

    /// A CDN failure must not turn a recoverable video into a missing bundle file.
    #[tokio::test]
    async fn download_retries_transient_http_statuses() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, ResponseTemplate};

        let server = MockServer::start().await;
        let requests = AtomicUsize::new(0);
        Mock::given(method("GET"))
            .and(path("/video.mp4"))
            .respond_with(
                move |_: &Request| match requests.fetch_add(1, Ordering::SeqCst) {
                    0 => ResponseTemplate::new(500),
                    1 => ResponseTemplate::new(408),
                    2 => ResponseTemplate::new(429),
                    3 => ResponseTemplate::new(503),
                    _ => ResponseTemplate::new(200).set_body_string("VIDEO DATA"),
                },
            )
            .expect(5)
            .mount(&server)
            .await;
        let dest = std::env::temp_dir().join(format!("tg2-retry-500-{}.mp4", std::process::id()));
        tokio::fs::write(&dest, "OLD VIDEO").await.unwrap();

        download_one_with_retry_delay(
            &reqwest::Client::new(),
            &format!("{}/video.mp4", server.uri()),
            &dest,
            Duration::ZERO,
        )
        .await
        .unwrap();

        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"VIDEO DATA");
        assert!(!dest.with_extension("part").exists());
        tokio::fs::remove_file(dest).await.unwrap();
    }

    /// Exhausted transient failures preserve the existing file and redact CDN tokens.
    #[tokio::test]
    async fn download_stops_after_ten_attempts() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .expect(10)
            .mount(&server)
            .await;
        let dest =
            std::env::temp_dir().join(format!("tg2-retry-exhausted-{}.mp4", std::process::id()));
        tokio::fs::write(&dest, "OLD VIDEO").await.unwrap();

        let error = download_one_with_retry_delay(
            &reqwest::Client::new(),
            &format!("{}/secret-token/video.mp4?token=private", server.uri()),
            &dest,
            Duration::ZERO,
        )
        .await
        .unwrap_err();

        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("500 Internal Server Error"));
        assert!(diagnostic.contains("after 10 attempt(s)"));
        assert!(diagnostic.contains(dest.to_str().unwrap()));
        assert!(!diagnostic.contains("secret-token"));
        assert!(!diagnostic.contains("private"));
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"OLD VIDEO");
        assert!(!dest.with_extension("part").exists());
        tokio::fs::remove_file(dest).await.unwrap();
    }

    /// Permanent HTTP failures must stop after the first attempt without touching the cache.
    #[tokio::test]
    async fn download_does_not_retry_permanent_client_errors() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        for status in [400, 401, 403, 404] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
            let dest = std::env::temp_dir().join(format!(
                "tg2-retry-permanent-{status}-{}.mp4",
                std::process::id()
            ));
            tokio::fs::write(&dest, "OLD VIDEO").await.unwrap();

            let error = download_one_with_retry_delay(
                &reqwest::Client::new(),
                &format!("{}/video.mp4", server.uri()),
                &dest,
                Duration::ZERO,
            )
            .await
            .unwrap_err();

            assert!(format!("{error:#}").contains("after 1 attempt(s)"));
            assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"OLD VIDEO");
            assert!(!dest.with_extension("part").exists());
            tokio::fs::remove_file(dest).await.unwrap();
        }
    }

    /// Errors before headers and while decoding a response both require a fresh request.
    #[tokio::test]
    async fn download_retries_transport_and_body_failures() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, Request, ResponseTemplate};

        for failure in ["transport", "body"] {
            let server = MockServer::start().await;
            let failing_response = if failure == "transport" {
                Mock::given(method("GET")).respond_with_err(|_: &Request| {
                    std::io::Error::new(std::io::ErrorKind::ConnectionReset, "connection reset")
                })
            } else {
                Mock::given(method("GET")).respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-encoding", "gzip")
                        .set_body_string("broken gzip body"),
                )
            };
            failing_response
                .up_to_n_times(1)
                .with_priority(1)
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_string("VIDEO DATA"))
                .with_priority(2)
                .expect(1)
                .mount(&server)
                .await;
            let dest = std::env::temp_dir()
                .join(format!("tg2-retry-{failure}-{}.mp4", std::process::id()));
            let _ = tokio::fs::remove_file(&dest).await;

            download_one_with_retry_delay(
                &reqwest::Client::new(),
                &format!("{}/video.mp4", server.uri()),
                &dest,
                Duration::ZERO,
            )
            .await
            .unwrap();

            assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"VIDEO DATA");
            assert!(!dest.with_extension("part").exists());
            tokio::fs::remove_file(dest).await.unwrap();
        }
    }

    /// Backoff remains bounded even when all ten download attempts fail.
    #[test]
    fn media_retry_backoff_is_exponential_and_capped() {
        let delays = (1..MEDIA_FETCH_ATTEMPTS)
            .map(|attempt| media_retry_delay(MEDIA_RETRY_BASE_DELAY, attempt).as_secs())
            .collect::<Vec<_>>();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30, 30]);
    }

    #[tokio::test]
    async fn download_writes_then_caches() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/a.jpg"))
            .respond_with(ResponseTemplate::new(200).set_body_string("IMAGEDATA"))
            .expect(1) // fetched exactly once — the second run must hit the cache
            .mount(&server)
            .await;

        let dir = std::env::temp_dir().join(format!("tg2-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let job = Job {
            url: format!("{}/a.jpg", server.uri()),
            dest: dir.join("a.jpg"),
            force: false,
            local: None,
        };
        let client = reqwest::Client::new();
        download_all(&client, std::slice::from_ref(&job), 2)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&job.dest).unwrap(), b"IMAGEDATA");
        // dest now exists and force is off → the second call skips the download.
        download_all(&client, std::slice::from_ref(&job), 2)
            .await
            .unwrap();
        // The mock's expect(1) is verified when `server` drops.
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_post(id: u64, media: Vec<crate::model::Media>) -> crate::model::Post {
        use chrono::TimeZone;
        crate::model::Post {
            primary_id: id,
            ids: vec![id],
            channel: "chan".into(),
            date: chrono::FixedOffset::east_opt(0)
                .unwrap()
                .timestamp_opt(1_700_000_000, 0)
                .unwrap(),
            author: None,
            forwarded_from: None,
            forwarded_from_id: None,
            reply: None,
            poll: None,
            body_md: String::new(),
            tags: vec![],
            comment_tags: vec![],
            media,
            views: None,
            edited: false,
            reactions: vec![],
            links: vec![],
            youtube: None,
            apple_podcast: None,
            yandex_music: None,
            instagram: None,
            spotify: None,
            pinterest: None,
            youtube_dead: false,
            youtube_watchable: false,
            apple_dead: false,
            yandex_dead: false,
            instagram_dead: false,
            spotify_dead: false,
            pinterest_dead: false,
            pinterest_live: false,
            genius_song_id: None,
            bandcamp: None,
            vk_playlist: None,
            related: vec![],
            wikidata_html: vec![],
        }
    }

    #[test]
    fn media_release_inventory_loads_only_nonempty_media_rows() {
        let dir = std::env::temp_dir().join(format!("tg2-media-inv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(RELEASE_INVENTORY_FILE),
            concat!(
                "media\t2295-01.mp4\t18459966\n",
                "media\t176-01.mov\t310293498\n",
                "media\tempty.mp4\t0\n",
                "images-2000\t2295-01.mp4\t999\n",
                "media\tbad-cols.mp4\t10\textra\n",
                "media\tnot-a-number.mp4\tabc\n",
                "malformed\n",
            ),
        )
        .unwrap();

        let inv = load_media_release_inventory(&dir);
        assert_eq!(inv.len(), 2);
        assert_eq!(inv.get("2295-01.mp4"), Some(&18_459_966));
        assert_eq!(inv.get("176-01.mov"), Some(&310_293_498));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn find_released_video_matches_unique_extension_and_rejects_ambiguity() {
        let inv = BTreeMap::from([
            ("2295-01.mp4".into(), 18_459_966),
            ("176-01.mov".into(), 310_293_498),
            ("1406-02.webm".into(), 7_510_630),
            ("999-01.mp4".into(), 100),
            ("999-01.mov".into(), 200),
        ]);
        assert_eq!(
            find_released_video(&inv, 2295, 1),
            Some(("2295-01.mp4".into(), 18_459_966))
        );
        assert_eq!(
            find_released_video(&inv, 176, 1),
            Some(("176-01.mov".into(), 310_293_498))
        );
        assert_eq!(
            find_released_video(&inv, 1406, 2),
            Some(("1406-02.webm".into(), 7_510_630))
        );
        assert_eq!(find_released_video(&inv, 1406, 1), None);
        // Ambiguous mp4 + mov at the same slot must not guess.
        assert_eq!(find_released_video(&inv, 999, 1), None);
    }

    #[test]
    fn reuse_released_videos_restores_posters_and_respects_embeds() {
        use crate::model::Media;
        let inv = BTreeMap::from([
            ("2295-01.mp4".into(), 18_459_966),
            ("1406-02.mov".into(), 7_510_630),
            ("300-01.mp4".into(), 5_000_000),
            ("301-01.mp4".into(), 6_000_000),
        ]);
        let base = "https://github.com/o/r/releases/download/media";

        let mut p2295 = test_post(
            2295,
            vec![Media::VideoPoster {
                poster: Some("https://cdn.example/poster.jpg".into()),
                duration: Some("1:19".into()),
            }],
        );
        // Instagram link present, but opt-in instagram embed is off → still reuse.
        p2295.instagram = Some("https://www.instagram.com/p/DeyueN0tucw/".into());

        // Slot 2 after a photo → must match 1406-02.mov, keeping photo untouched.
        let p1406 = test_post(
            1406,
            vec![
                Media::Photo {
                    url: "https://cdn.example/p.jpg".into(),
                    key: Some("k".into()),
                },
                Media::VideoPoster {
                    poster: None,
                    duration: None,
                },
            ],
        );

        // Live YouTube link with keep_media = false → skip reuse.
        let mut p300 = test_post(
            300,
            vec![Media::VideoPoster {
                poster: None,
                duration: None,
            }],
        );
        p300.youtube = Some("dQw4w9WgXcQ".into());

        // Dead YouTube link → reuse restored video.
        let mut p301 = test_post(
            301,
            vec![Media::VideoPoster {
                poster: None,
                duration: None,
            }],
        );
        p301.youtube = Some("deadVideoId".into());
        p301.youtube_dead = true;

        let mut posts = vec![p2295, p1406, p300, p301];
        let reused = reuse_released_videos_with_inventory(&mut posts, base, &inv, false, false);
        assert_eq!(reused, 3);

        assert!(matches!(
            &posts[0].media[0],
            Media::ReleaseVideo { url, filename, bytes }
                if url == "https://github.com/o/r/releases/download/media/2295-01.mp4"
                    && filename == "2295-01.mp4"
                    && *bytes == 18_459_966
        ));
        assert!(matches!(&posts[1].media[0], Media::Photo { .. }));
        assert!(matches!(
            &posts[1].media[1],
            Media::ReleaseVideo { filename, bytes, .. }
                if filename == "1406-02.mov" && *bytes == 7_510_630
        ));
        assert!(matches!(&posts[2].media[0], Media::VideoPoster { .. }));
        assert!(matches!(
            &posts[3].media[0],
            Media::ReleaseVideo { filename, .. } if filename == "301-01.mp4"
        ));

        // When opt-in instagram embed IS enabled, live IG skips reuse unless keep_media.
        let mut ig = test_post(
            2295,
            vec![Media::VideoPoster {
                poster: None,
                duration: None,
            }],
        );
        ig.instagram = Some("https://www.instagram.com/p/DeyueN0tucw/".into());
        assert_eq!(
            reuse_released_videos_with_inventory(
                std::slice::from_mut(&mut ig),
                base,
                &inv,
                false,
                true
            ),
            0
        );
        assert_eq!(
            reuse_released_videos_with_inventory(
                std::slice::from_mut(&mut ig),
                base,
                &inv,
                true,
                true
            ),
            1
        );

        assert!(videos_enabled(None));
        assert!(videos_enabled(Some("true")));
        for off in ["0", "false", "FALSE", " no ", "off"] {
            assert!(!videos_enabled(Some(off)), "{off}");
        }
    }

    #[test]
    fn finds_released_comment_videos_and_tar_xz_extensions() {
        let inv = BTreeMap::from([
            ("comment-2033173701-2630-01.mp4".to_string(), 555_000u64),
            ("comment-77-12-01.mp4".to_string(), 100u64),
            ("comment-77-12-01.webm".to_string(), 200u64),
        ]);
        assert_eq!(
            find_released_comment_video(&inv, 2033173701, 2630, 1),
            Some(("comment-2033173701-2630-01.mp4".into(), 555_000))
        );
        // Ambiguous across extensions -> None.
        assert_eq!(find_released_comment_video(&inv, 77, 12, 1), None);
        assert_eq!(find_released_comment_video(&inv, 77, 99, 1), None);

        assert_eq!(tar_xz_ext("dump.tar.xz").as_deref(), Some("tar.xz"));
        assert_eq!(tar_xz_ext("DUMP.TAR.XZaa").as_deref(), Some("tar.xzaa"));
        assert_eq!(tar_xz_ext("archive.tar.gz"), None);
    }

    #[tokio::test]
    async fn bounded_download_distinguishes_permanent_empty_and_transient_errors() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/ok.mp4"))
            .respond_with(ResponseTemplate::new(200).set_body_string("BYTES"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/gone.mp4"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/empty.mp4"))
            .respond_with(ResponseTemplate::new(200).set_body_string(""))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/flaky.mp4"))
            .respond_with(ResponseTemplate::new(503))
            .expect(10)
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let dir = std::env::temp_dir().join(format!("tg2-bounded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let ok = download_media_bounded_with_retry_delay(
            &client,
            &format!("{}/ok.mp4", server.uri()),
            &dir.join("ok.mp4"),
            deadline,
            Duration::from_secs(10),
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(ok, 5);
        assert_eq!(std::fs::read(dir.join("ok.mp4")).unwrap(), b"BYTES");

        assert!(matches!(
            download_media_bounded_with_retry_delay(
                &client,
                &format!("{}/gone.mp4", server.uri()),
                &dir.join("gone.mp4"),
                deadline,
                Duration::from_secs(10),
                Duration::ZERO,
            )
            .await,
            Err(BoundedDownloadError::Permanent(_))
        ));
        assert!(matches!(
            download_media_bounded_with_retry_delay(
                &client,
                &format!("{}/empty.mp4", server.uri()),
                &dir.join("empty.mp4"),
                deadline,
                Duration::from_secs(10),
                Duration::ZERO,
            )
            .await,
            Err(BoundedDownloadError::Permanent(_))
        ));
        assert!(!dir.join("empty.mp4").exists());
        assert!(matches!(
            download_media_bounded_with_retry_delay(
                &client,
                &format!("{}/flaky.mp4", server.uri()),
                &dir.join("flaky.mp4"),
                deadline,
                Duration::from_secs(10),
                Duration::ZERO,
            )
            .await,
            Err(BoundedDownloadError::Transient(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
