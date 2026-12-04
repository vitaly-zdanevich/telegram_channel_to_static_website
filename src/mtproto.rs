//! Optional MTProto backend (Cargo feature `mtproto`).
//!
//! The public `t.me/s/` preview never exposes voice/audio notes and serves only
//! a size-limited photo. Logging in as a *user* over MTProto (via `grammers`)
//! recovers both. This is strictly opt-in: it needs `TG_API_ID` + `TG_API_HASH`
//! and a session (`TG_SESSION` base64, or a `tg2zola.session` file created once
//! by `tg2zola login`). Without those, [`maybe_enrich`] keeps using the public
//! scraper and may reuse originals already confirmed in GitHub Releases.
#![allow(deprecated)]

use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use grammers_client::grammers_tl_types as tl;
use grammers_client::types::photo_sizes::PhotoSize;
use grammers_client::types::{Downloadable, Media as TlMedia, Peer};
use grammers_client::{Client, SignInError};
use grammers_mtsender::{InvocationError, SenderPool};
use grammers_session::defs::{PeerId, PeerRef};
use grammers_session::storages::TlSession;
use tokio::io::AsyncWriteExt;

use crate::config::Settings;
use crate::media::{
    embed_replaces_video, load_media_release_inventory, video_release_base, want_videos,
};
use crate::model::{Media, Post};

mod discussions;

/// Default on-disk session file (created by `tg2zola login`).
const SESSION_FILE: &str = "tg2zola.session";

/// Confirmed GitHub Release images, persisted on the `blog` branch only after
/// the workflow uploads every newly staged asset successfully.
const IMAGE_RELEASE_MANIFEST: &str = ".image-releases.json";
/// Candidate manifest written by enrichment and promoted by CI after upload.
const IMAGE_RELEASE_PENDING: &str = ".image-releases.pending.json";
/// Ephemeral inventory produced from GitHub's API before generation.
const IMAGE_RELEASE_INVENTORY: &str = ".image-releases.remote.tsv";
/// Ephemeral tree of `<release-tag>/<asset>` files for the CI upload step.
const IMAGE_RELEASE_STAGING: &str = ".image-releases";
/// GitHub permits 1,000 assets per release. A 500-message range has at most 500
/// media items, leaving headroom for future companion assets.
const IMAGE_RELEASE_BUCKET: i32 = 500;
/// Bound the first historical backfill so a six-hour hosted CI job can publish
/// completed work instead of timing out and restarting every image from zero.
const IMAGE_RELEASE_BACKFILL_PER_RUN: usize = 500;
const IMAGE_RELEASE_MANIFEST_VERSION: u8 = 2;
/// A stuck Telegram image request must not consume the rest of a hosted job.
const IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// Telegram's maximum `upload.getFile` response and the normal grammers chunk.
const IMAGE_DOWNLOAD_CHUNK_BYTES: usize = 512 * 1024;
/// Telegram download offsets and limits must be aligned to at least 4 KiB.
const IMAGE_DOWNLOAD_ALIGNMENT: u64 = 4 * 1024;
/// Retry empty or incomplete direct responses without looping forever.
const IMAGE_DOWNLOAD_CHUNK_ATTEMPTS: usize = 3;
/// Telegram's RPC code for retrying a file request in another data center.
const FILE_MIGRATE_ERROR: i32 = 303;
/// Likewise, preserve an already-staged batch if walking channel history stalls.
const MESSAGE_ITERATION_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ReleasedImage {
    message_id: i32,
    media_id: i64,
    declared_bytes: i64,
    tag: String,
    asset: String,
    bytes: u64,
    /// Identity from the current public preview. Records without one can be
    /// reused with live MTProto metadata, but never guessed into a web slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<ReleasedImageSource>,
    /// Exact photo rendition; absent in legacy records and image documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    photo_variant: Option<PhotoVariant>,
}

/// A rendition's identity must include resolution, not just its byte count:
/// different-sized photos can have equal compressed lengths.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct PhotoVariant {
    kind: String,
    width: i32,
    height: i32,
    bytes: i64,
}

impl PhotoVariant {
    /// Reject inline thumbnails and invalid metadata before selecting a file.
    fn from_size(size: &PhotoSize) -> Option<Self> {
        let (width, height, bytes) = match size {
            PhotoSize::Size(size) => (size.width, size.height, i64::from(size.size)),
            PhotoSize::Progressive(size) => (
                size.width,
                size.height,
                i64::from(size.sizes.iter().copied().max().unwrap_or(0)),
            ),
            _ => return None,
        };
        let variant = Self {
            kind: size.photo_type(),
            width,
            height,
            bytes,
        };
        variant.valid().then_some(variant)
    }

    fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.bytes > 0
            && !self.kind.is_empty()
            && self.kind.bytes().all(|byte| byte.is_ascii_alphanumeric())
    }

    /// Path-safe identity shared by local caches and immutable Release assets.
    fn suffix(&self) -> String {
        format!(
            "-{}-{}x{}-{}",
            self.kind, self.width, self.height, self.bytes
        )
    }
}

/// Bind the selected location and expected length together so an exact-size
/// download can never request one rendition but validate another one's bytes.
struct ImageDownload {
    location: tl::enums::InputFileLocation,
    dc_id: i32,
    declared_bytes: i64,
    photo_variant: Option<PhotoVariant>,
}

impl Downloadable for ImageDownload {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(self.location.clone())
    }

    fn size(&self) -> Option<usize> {
        usize::try_from(self.declared_bytes)
            .ok()
            .filter(|size| *size > 0)
    }
}

/// Select downloadable photos by pixel area, breaking ties by byte count and
/// type for deterministic results. Image documents retain their original file.
fn image_download(media: &TlMedia) -> Result<ImageDownload> {
    let dc_id = image_media_dc_id(media).context("original image has no Telegram data center")?;
    let (location, declared_bytes, photo_variant) = match media {
        TlMedia::Photo(photo) => {
            let (size, variant) = photo
                .thumbs()
                .into_iter()
                .filter_map(|size| PhotoVariant::from_size(&size).map(|variant| (size, variant)))
                .max_by_key(|(_, variant)| {
                    (
                        i64::from(variant.width) * i64::from(variant.height),
                        variant.bytes,
                        variant.kind.clone(),
                    )
                })
                .context("photo has no downloadable positive-resolution variant")?;
            (size.to_raw_input_location(), variant.bytes, Some(variant))
        }
        TlMedia::Document(document) => (document.to_raw_input_location(), document.size(), None),
        _ => bail!("unsupported original image media"),
    };
    Ok(ImageDownload {
        location: location.context("original image has no Telegram download location")?,
        dc_id,
        declared_bytes,
        photo_variant,
    })
}

/// Resolve exact size-aware download metadata (`precise: true` chunking) for
/// any MTProto photo, document, or sticker.
fn exact_media_download(media: &TlMedia) -> Result<ImageDownload> {
    match media {
        TlMedia::Photo(_) | TlMedia::Document(_) => image_download(media),
        TlMedia::Sticker(sticker) => {
            let dc_id = image_media_dc_id(media).context("sticker has no Telegram data center")?;
            let location = sticker
                .document
                .to_raw_input_location()
                .context("sticker has no Telegram download location")?;
            Ok(ImageDownload {
                location,
                dc_id,
                declared_bytes: sticker.document.size(),
                photo_variant: None,
            })
        }
        _ => bail!("unsupported exact-download media"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ReleasedImageSource {
    Photo { web_key: String },
    Document { filename: String },
}

impl ReleasedImage {
    fn matches(&self, media_id: i64, target: &ImageReleaseTarget) -> bool {
        self.media_id == media_id
            && self.tag == target.tag
            && self.asset == target.asset
            && self.bytes > 0
            && (self.declared_bytes <= 0 || self.bytes == self.declared_bytes as u64)
    }

    /// Reuse photos only when saved metadata proves the selected rendition.
    /// Image documents have no photo variant and retain their original bytes.
    fn matches_download(&self, download: &ImageDownload) -> bool {
        self.declared_bytes == download.declared_bytes
            && self.bytes > 0
            && (download.declared_bytes <= 0 || self.bytes == download.declared_bytes as u64)
            && self.photo_variant == download.photo_variant
    }

    fn target(&self, repo: &str) -> Option<ImageReleaseTarget> {
        let ext = self.asset.rsplit_once('.')?.1;
        if !matches!(
            ext,
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "bmp"
        ) {
            return None;
        }
        let legacy = image_release_target(repo, self.message_id, self.media_id, ext);
        if self.tag == legacy.tag && self.asset == legacy.asset {
            return Some(legacy);
        }
        let variant = self
            .photo_variant
            .as_ref()
            .filter(|variant| variant.valid())?;
        let target = photo_release_target(repo, self.message_id, self.media_id, ext, Some(variant));
        (self.tag == target.tag && self.asset == target.asset).then_some(target)
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ImageReleaseManifest {
    version: u8,
    channel: String,
    images: Vec<ReleasedImage>,
}

#[derive(Debug)]
struct ImageReleaseTarget {
    tag: String,
    asset: String,
    url: String,
}

enum ArchivedImage {
    Local(PathBuf),
    Release(String),
    Deferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CappedBackfillAction {
    Process,
    ProcessThenStop,
    Skip,
    Stop,
}

/// Drain only the still-unseen IDs of the grouped post that exhausted the
/// backfill cap. Telegram iterates IDs downward, but grouped IDs need not be
/// contiguous, so unrelated intervening messages are skipped rather than used
/// as a reason to stop early.
struct CappedPostDrain {
    remaining_ids: BTreeSet<i32>,
}

impl CappedPostDrain {
    fn after_message(grouped_ids: &[u64], current_id: i32) -> Option<Self> {
        let remaining_ids = grouped_ids
            .iter()
            .map(|id| *id as i32)
            .filter(|id| *id < current_id)
            .collect::<BTreeSet<_>>();
        (!remaining_ids.is_empty()).then_some(Self { remaining_ids })
    }

    fn action(&mut self, message_id: i32) -> CappedBackfillAction {
        // Any larger expected ID has already been passed by the descending
        // iterator and is unavailable; keep looking for lower grouped IDs.
        self.remaining_ids.retain(|known| *known <= message_id);
        if self.remaining_ids.remove(&message_id) {
            if self.remaining_ids.is_empty() {
                CappedBackfillAction::ProcessThenStop
            } else {
                CappedBackfillAction::Process
            }
        } else if self.remaining_ids.is_empty() {
            CappedBackfillAction::Stop
        } else {
            CappedBackfillAction::Skip
        }
    }
}

impl ArchivedImage {
    fn into_media(self, key: Option<String>) -> Option<Media> {
        match self {
            Self::Local(path) => Some(Media::LocalPhoto { path, key }),
            Self::Release(url) => Some(Media::ReleasePhoto { url }),
            Self::Deferred => None,
        }
    }
}

fn api_id() -> Result<i32> {
    std::env::var("TG_API_ID")
        .context("TG_API_ID not set")?
        .trim()
        .parse()
        .context("TG_API_ID must be an integer")
}

fn api_hash() -> Result<String> {
    Ok(std::env::var("TG_API_HASH")
        .context("TG_API_HASH not set")?
        .trim()
        .to_string())
}

fn session_file() -> PathBuf {
    std::env::var("TG_SESSION_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(SESSION_FILE))
}

/// Load a session: `TG_SESSION` (base64) if set, else the session file, else new.
fn load_session() -> Result<TlSession> {
    if let Ok(s) = std::env::var("TG_SESSION") {
        let s = s.trim();
        if !s.is_empty() {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(s)
                .context("TG_SESSION is not valid base64")?;
            return TlSession::load(&bytes).map_err(|e| anyhow!("loading TG_SESSION: {e:?}"));
        }
    }
    let p = session_file();
    if p.exists() {
        TlSession::load_file(&p).with_context(|| format!("loading session {}", p.display()))
    } else {
        Ok(TlSession::new())
    }
}

/// Build a connected client (background runner spawned) plus the shared session
/// handle, which the runner writes auth/DC data into and `login` persists.
fn build_client() -> Result<(Client, Arc<TlSession>)> {
    let session = Arc::new(load_session()?);
    let pool = SenderPool::new(Arc::clone(&session), api_id()?);
    let client = Client::new(&pool);
    let SenderPool { runner, .. } = pool;
    // Detached: drives I/O for the lifetime of this run.
    tokio::spawn(runner.run());
    Ok((client, session))
}

fn prompt(msg: &str) -> Result<String> {
    print!("{msg}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

/// `tg2zola login` — one-time interactive login. Saves the session file and
/// prints the base64 `TG_SESSION` string for a GitHub Actions secret.
pub async fn login() -> Result<()> {
    let (client, session) = build_client()?;
    if !client.is_authorized().await? {
        let phone = match std::env::var("TG_PHONE") {
            Ok(p) if !p.trim().is_empty() => p.trim().to_string(),
            _ => prompt("Phone number (international, e.g. +12025550123): ")?,
        };
        let hash = api_hash()?;
        let token = client
            .request_login_code(&phone, &hash)
            .await
            .context("requesting login code")?;
        let code = prompt("Login code (sent to you in Telegram): ")?;
        match client.sign_in(&token, &code).await {
            Ok(_) => {}
            Err(SignInError::PasswordRequired(password_token)) => {
                let hint = password_token.hint().unwrap_or("");
                let pw = rpassword::prompt_password(format!("2FA password (hint: {hint}): "))
                    .context("reading 2FA password")?;
                client
                    .check_password(password_token, pw.trim())
                    .await
                    .context("checking 2FA password")?;
            }
            Err(e) => return Err(anyhow!("sign in failed: {e}")),
        }
        println!("Logged in.");
    } else {
        println!("Already authorized (existing session).");
    }

    // NB: grammers' `TlSession::save_to_file` opens write-only without `create`,
    // so it fails when the file doesn't exist yet. Write the bytes ourselves.
    let p = session_file();
    let bytes = session.save();
    std::fs::write(&p, &bytes).with_context(|| format!("saving session to {}", p.display()))?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    println!("\nSession saved to {}", p.display());
    println!("\nStore this as the TG_SESSION secret for CI:\n{b64}\n");
    Ok(())
}

/// Result of optional MTProto enrichment.
pub struct EnrichOutcome {
    /// Whether MTProto enriched posts (or reused confirmed Release-backed originals).
    pub used: bool,
    /// Whether MTProto attempted discussion syncing during this run (including
    /// when it stopped early on flood-wait/timeout), so the web fallback won't
    /// issue duplicate discussion requests.
    pub discussions_synced: bool,
}

/// Best-effort enrichment. Skips silently when MTProto isn't configured; logs a
/// warning (and continues with the web-only result) on any failure — a backup
/// run must never abort because the optional backend had a problem.
pub async fn maybe_enrich(posts: &mut [Post], s: &Settings) -> EnrichOutcome {
    if std::env::var("TG_API_ID").is_err() || std::env::var("TG_API_HASH").is_err() {
        return EnrichOutcome {
            used: reuse_released_images(posts, s) > 0,
            discussions_synced: false,
        };
    }
    let mut extras = String::new();
    if want_photos() {
        extras.push_str(" + original photos");
    }
    if want_videos() {
        extras.push_str(" + videos");
    }
    if want_files() {
        extras.push_str(" + attachments");
    }
    tracing::info!("MTProto: configured — fetching audio{extras}");
    let mut discussions_synced = false;
    match enrich(posts, s, &mut discussions_synced).await {
        Ok(()) => EnrichOutcome {
            used: true,
            discussions_synced,
        },
        Err(e) => {
            tracing::warn!("MTProto enrichment skipped: {:#}", e);
            EnrichOutcome {
                used: reuse_released_images(posts, s) > 0,
                discussions_synced,
            }
        }
    }
}

/// Original photos and image documents are archived by default. Keeping the
/// environment switch as an opt-out lets storage-constrained deployments turn
/// them off without making lossy web-preview images the archival default.
fn want_photos() -> bool {
    let value = std::env::var("MTPROTO_IMAGES").ok();
    photos_enabled(value.as_deref())
}

fn photos_enabled(value: Option<&str>) -> bool {
    !matches!(
        value.map(str::trim),
        Some("0") | Some("false") | Some("no") | Some("off")
    )
}

/// GitHub repository used for Release-backed originals. The existing
/// `VIDEO_RELEASES`/`--no-video-releases` switch remains the backwards-compatible
/// control for all media kept outside the published Pages tree. Restrict this to
/// GitHub Actions, where the bundled workflow can actually upload the staging
/// tree; a local generation keeps its originals in the local site instead.
fn image_release_repo(s: &Settings) -> Option<&str> {
    (s.video_releases
        && s.repo_url.contains("github.com")
        && std::env::var_os("GITHUB_ACTIONS").is_some())
    .then(|| s.repo_url.trim_end_matches('/'))
}

fn image_release_target(
    repo: &str,
    message_id: i32,
    media_id: i64,
    ext: &str,
) -> ImageReleaseTarget {
    photo_release_target(repo, message_id, media_id, ext, None)
}

/// New photo renditions get new URLs, including equal-byte-size replacements.
/// The workflow uploads them before deploying and cleans superseded assets later.
fn photo_release_target(
    repo: &str,
    message_id: i32,
    media_id: i64,
    ext: &str,
    variant: Option<&PhotoVariant>,
) -> ImageReleaseTarget {
    let bucket = message_id.div_euclid(IMAGE_RELEASE_BUCKET) * IMAGE_RELEASE_BUCKET;
    let tag = format!("images-{bucket:04}");
    let suffix = variant.map(PhotoVariant::suffix).unwrap_or_default();
    let asset = format!("telegram-image-{message_id}-{media_id}{suffix}.{ext}");
    let url = format!(
        "{}/releases/download/{tag}/{asset}",
        repo.trim_end_matches('/')
    );
    ImageReleaseTarget { tag, asset, url }
}

/// Rendition-qualified photo caches cannot mistake a same-length thumbnail for
/// a higher-resolution original. Image-document cache names remain unchanged.
fn image_cache_path(
    cache: &Path,
    media_id: i64,
    ext: &str,
    variant: Option<&PhotoVariant>,
) -> PathBuf {
    let suffix = variant.map(PhotoVariant::suffix).unwrap_or_default();
    cache.join(format!("image-{media_id}{suffix}.{ext}"))
}

type ImageReleaseInventory = BTreeMap<(String, String), u64>;

/// Load the workflow's API-derived view of remote Release assets. The manifest
/// is only a claim; this inventory is the proof that an asset of the expected
/// size currently exists before generated pages may link to it.
fn load_image_release_inventory(site: &Path) -> ImageReleaseInventory {
    let path = site.join(IMAGE_RELEASE_INVENTORY);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    raw.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let tag = fields.next()?;
            let asset = fields.next()?;
            let bytes = fields.next()?.parse().ok()?;
            (fields.next().is_none() && !tag.is_empty() && !asset.is_empty())
                .then(|| ((tag.to_string(), asset.to_string()), bytes))
        })
        .collect()
}

fn image_is_in_inventory(image: &ReleasedImage, inventory: &ImageReleaseInventory) -> bool {
    inventory
        .get(&(image.tag.clone(), image.asset.clone()))
        .is_some_and(|bytes| *bytes == image.bytes)
}

fn load_image_release_manifest(site: &Path, channel: &str) -> BTreeMap<i32, ReleasedImage> {
    let path = site.join(IMAGE_RELEASE_MANIFEST);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let manifest: ImageReleaseManifest = match serde_json::from_str(&raw) {
        Ok(manifest) => manifest,
        Err(error) => {
            tracing::warn!("ignoring malformed {}: {error}", path.display());
            return BTreeMap::new();
        }
    };
    if manifest.version != IMAGE_RELEASE_MANIFEST_VERSION || manifest.channel != channel {
        tracing::warn!("ignoring {} for version/channel mismatch", path.display());
        return BTreeMap::new();
    }
    let inventory = load_image_release_inventory(site);
    let total = manifest.images.len();
    let images: BTreeMap<_, _> = manifest
        .images
        .into_iter()
        .filter(|image| image_is_in_inventory(image, &inventory))
        .map(|image| (image.message_id, image))
        .collect();
    if images.len() != total {
        tracing::warn!(
            "ignoring {} image Release record(s) missing from the remote inventory",
            total - images.len()
        );
    }
    images
}

/// Replace only the exact web source recorded when this original was archived.
/// Never append or fall back to position: either would resurrect removed media
/// or shift originals onto the wrong slots in an edited album.
fn apply_released_image(
    media: &mut [Media],
    record: &ReleasedImage,
    target: ImageReleaseTarget,
) -> bool {
    let index = match record.source.as_ref() {
        Some(ReleasedImageSource::Photo { web_key }) => media
            .iter()
            .position(|item| matches!(item, Media::Photo { key: Some(key), .. } if key == web_key)),
        Some(ReleasedImageSource::Document { filename }) => media.iter().position(|item| {
            matches!(item, Media::DocumentRef { filename: current, message_id }
                if crate::media::is_probably_image_doc(current)
                    && current == filename
                    && *message_id == Some(record.message_id as u64))
        }),
        None => None,
    };
    let Some(index) = index else { return false };
    media[index] = Media::ReleasePhoto { url: target.url };
    true
}

fn reuse_released_images(posts: &mut [Post], s: &Settings) -> usize {
    if !want_photos() {
        return 0;
    }
    let Some(repo) = image_release_repo(s) else {
        return 0;
    };
    let releases = load_image_release_manifest(&s.site, &s.channel);
    let mut reused = 0;
    for post in posts {
        let mut records: Vec<_> = post
            .ids
            .iter()
            .filter_map(|id| {
                let message_id = *id as i32;
                releases.get(&message_id).and_then(|record| {
                    record
                        .target(repo)
                        .map(|target| (message_id, record, target))
                })
            })
            .collect();
        records.sort_by_key(|(message_id, _, _)| *message_id);
        for (_, record, target) in records {
            reused += usize::from(apply_released_image(&mut post.media, record, target));
        }
    }
    if reused > 0 {
        tracing::info!(
            "MTProto: reused {reused} original image(s) from GitHub Releases without a live session"
        );
    }
    reused
}

fn write_pending_image_release_manifest(
    site: &Path,
    channel: &str,
    images: &BTreeMap<i32, ReleasedImage>,
) -> Result<()> {
    let manifest = ImageReleaseManifest {
        version: IMAGE_RELEASE_MANIFEST_VERSION,
        channel: channel.to_string(),
        images: images.values().cloned().collect(),
    };
    let path = site.join(IMAGE_RELEASE_PENDING);
    let part = site.join(format!("{IMAGE_RELEASE_PENDING}.part"));
    let mut bytes = serde_json::to_vec_pretty(&manifest)?;
    bytes.push(b'\n');
    std::fs::write(&part, bytes).with_context(|| format!("writing {}", part.display()))?;
    std::fs::rename(&part, &path).with_context(|| format!("promoting {}", path.display()))?;
    Ok(())
}

/// Total bytes of Release-backed original images referenced by the persisted or
/// pending manifest. Used by the About page without re-downloading those assets.
pub fn released_image_bytes(site: &Path) -> u64 {
    if let Ok(raw) = std::fs::read_to_string(site.join(IMAGE_RELEASE_PENDING)) {
        if let Ok(manifest) = serde_json::from_str::<ImageReleaseManifest>(&raw) {
            return manifest.images.iter().map(|image| image.bytes).sum();
        }
    }
    let Ok(raw) = std::fs::read_to_string(site.join(IMAGE_RELEASE_MANIFEST)) else {
        return 0;
    };
    let Ok(manifest) = serde_json::from_str::<ImageReleaseManifest>(&raw) else {
        return 0;
    };
    let inventory = load_image_release_inventory(site);
    manifest
        .images
        .iter()
        .filter(|image| image_is_in_inventory(image, &inventory))
        .map(|image| image.bytes)
        .sum()
}

async fn stage_image_release(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let _ = tokio::fs::remove_file(destination).await;
    if tokio::fs::hard_link(source, destination).await.is_ok() {
        return Ok(());
    }
    let part = destination.with_extension(format!(
        "{}.part",
        destination
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("image")
    ));
    tokio::fs::copy(source, &part).await?;
    tokio::fs::rename(&part, destination).await?;
    Ok(())
}

/// Download exactly Telegram's declared image bytes, resuming safe chunks.
///
/// A missing file starts at offset zero. Any shorter prefix is rolled back to a
/// full chunk boundary so resumed requests cannot cross Telegram's 1 MiB
/// request boundaries. A response is written only when it contains the complete
/// logical chunk, preventing gaps from being published.
async fn complete_exact_image_download<Fetch, FetchFuture>(
    path: &Path,
    declared_bytes: u64,
    mut fetch: Fetch,
) -> Result<()>
where
    Fetch: FnMut(u64, usize) -> FetchFuture,
    FetchFuture: Future<Output = Result<Vec<u8>>>,
{
    let mut downloaded_bytes = match tokio::fs::metadata(path).await {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    if downloaded_bytes > declared_bytes {
        bail!(
            "partial image has {downloaded_bytes} bytes, more than its declared {declared_bytes} bytes"
        );
    }
    if downloaded_bytes == declared_bytes {
        return Ok(());
    }

    let chunk_bytes = IMAGE_DOWNLOAD_CHUNK_BYTES as u64;
    let aligned_bytes = downloaded_bytes / chunk_bytes * chunk_bytes;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(true)
        .open(path)
        .await?;
    if aligned_bytes != downloaded_bytes {
        file.set_len(aligned_bytes).await?;
        downloaded_bytes = aligned_bytes;
    }

    while downloaded_bytes < declared_bytes {
        let logical_bytes = usize::try_from(
            (declared_bytes - downloaded_bytes).min(IMAGE_DOWNLOAD_CHUNK_BYTES as u64),
        )?;
        for attempt in 1..=IMAGE_DOWNLOAD_CHUNK_ATTEMPTS {
            let chunk = fetch(downloaded_bytes, logical_bytes).await?;
            let response_bytes = chunk.len();
            if chunk.len() == logical_bytes {
                file.write_all(&chunk).await?;
                downloaded_bytes += chunk.len() as u64;
                break;
            }
            if attempt == IMAGE_DOWNLOAD_CHUNK_ATTEMPTS {
                bail!(
                    "image chunk at offset {downloaded_bytes} returned {response_bytes} bytes, expected {logical_bytes}, after {attempt} attempts"
                );
            }
        }
    }
    file.flush().await?;
    Ok(())
}

/// Owning Telegram data center for media handled by the exact-download path.
fn image_media_dc_id(media: &TlMedia) -> Option<i32> {
    match media {
        TlMedia::Photo(photo) => photo.raw.photo.as_ref().and_then(|photo| match photo {
            tl::enums::Photo::Photo(photo) => Some(photo.dc_id),
            _ => None,
        }),
        TlMedia::Document(document) => {
            document
                .raw
                .document
                .as_ref()
                .and_then(|document| match document {
                    tl::enums::Document::Document(document) => Some(document.dc_id),
                    _ => None,
                })
        }
        TlMedia::Sticker(sticker) => {
            sticker
                .document
                .raw
                .document
                .as_ref()
                .and_then(|document| match document {
                    tl::enums::Document::Document(document) => Some(document.dc_id),
                    _ => None,
                })
        }
        _ => None,
    }
}

/// Round a logical final chunk up to Telegram's wire-level alignment.
fn image_download_wire_limit(logical_bytes: usize) -> i32 {
    let alignment = IMAGE_DOWNLOAD_ALIGNMENT as usize;
    let rounded = logical_bytes.div_ceil(alignment) * alignment;
    rounded.min(IMAGE_DOWNLOAD_CHUNK_BYTES) as i32
}

/// Copy the user's authorization to an image's media data center when needed.
async fn copy_image_download_authorization(client: &Client, dc_id: i32) -> Result<()> {
    let tl::enums::auth::ExportedAuthorization::Authorization(exported) = client
        .invoke(&tl::functions::auth::ExportAuthorization { dc_id })
        .await
        .context("exporting Telegram authorization for an image data center")?;
    client
        .invoke_in_dc(
            dc_id,
            &tl::functions::auth::ImportAuthorization {
                id: exported.id,
                bytes: exported.bytes,
            },
        )
        .await
        .context("importing Telegram authorization for an image data center")?;
    Ok(())
}

/// Fetch one size-aware image chunk directly from its owning data center.
///
/// `precise` permits the final request to use a smaller aligned limit instead
/// of the 512 KiB request that returned an empty result for affected photos.
async fn fetch_exact_image_chunk(
    client: &Client,
    download: &ImageDownload,
    offset: u64,
    logical_bytes: usize,
) -> Result<Vec<u8>> {
    let mut dc_id = download.dc_id;
    let request = tl::functions::upload::GetFile {
        precise: true,
        cdn_supported: false,
        location: download.location.clone(),
        offset: i64::try_from(offset)?,
        limit: image_download_wire_limit(logical_bytes),
    };
    let mut copied_authorization = false;
    let mut migrations = 0usize;

    loop {
        match client.invoke_in_dc(dc_id, &request).await {
            Ok(tl::enums::upload::File::File(file)) => return Ok(file.bytes),
            Ok(tl::enums::upload::File::CdnRedirect(_)) => {
                bail!("Telegram redirected an image despite CDN support being disabled")
            }
            Err(InvocationError::Rpc(error))
                if error.name == "AUTH_KEY_UNREGISTERED" && !copied_authorization =>
            {
                copy_image_download_authorization(client, dc_id).await?;
                copied_authorization = true;
            }
            Err(InvocationError::Rpc(error))
                if error.code == FILE_MIGRATE_ERROR && migrations < 2 =>
            {
                dc_id = i32::try_from(
                    error
                        .value
                        .context("Telegram image migration omitted its target data center")?,
                )?;
                copied_authorization = false;
                migrations += 1;
            }
            Err(error) => {
                return Err(error).context("fetching an exact original-image chunk");
            }
        }
    }
}

/// Bound one direct image-chunk fetch without limiting the whole image.
async fn fetch_exact_image_chunk_with_timeout(
    client: &Client,
    download: &ImageDownload,
    offset: u64,
    logical_bytes: usize,
) -> Result<Vec<u8>> {
    match tokio::time::timeout(
        IMAGE_DOWNLOAD_TIMEOUT,
        fetch_exact_image_chunk(client, download, offset, logical_bytes),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => bail!(
            "fetching original-image chunk at offset {offset} timed out after {} seconds",
            IMAGE_DOWNLOAD_TIMEOUT.as_secs()
        ),
    }
}

/// Download atomically so a cancelled or timed-out request cannot leave a
/// partial file that a later attempt mistakes for a complete cached original.
async fn download_image_to_cache(
    client: &Client,
    download: &ImageDownload,
    destination: &Path,
    message_id: i32,
) -> Result<()> {
    let declared_bytes = download.declared_bytes;
    if let Ok(metadata) = tokio::fs::metadata(destination).await {
        let bytes = metadata.len();
        if bytes > 0 && (declared_bytes <= 0 || bytes == declared_bytes as u64) {
            return Ok(());
        }
        tracing::warn!(
            "message {message_id}: discarding incomplete image cache ({} bytes, expected {declared_bytes})",
            bytes
        );
        let _ = tokio::fs::remove_file(destination).await;
    }
    let part = destination.with_extension(format!(
        "{}.part",
        destination
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("image")
    ));
    let _ = tokio::fs::remove_file(&part).await;
    let result = if declared_bytes > 0 {
        complete_exact_image_download(&part, declared_bytes as u64, |offset, logical_bytes| {
            fetch_exact_image_chunk_with_timeout(client, download, offset, logical_bytes)
        })
        .await
    } else {
        match tokio::time::timeout(
            IMAGE_DOWNLOAD_TIMEOUT,
            client.download_media(download, &part),
        )
        .await
        {
            Ok(result) => result.context("downloading size-unknown image through grammers"),
            Err(_) => Err(anyhow!(
                "size-unknown image download timed out after {} seconds",
                IMAGE_DOWNLOAD_TIMEOUT.as_secs()
            )),
        }
    };
    if let Err(error) = result {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(error)
            .with_context(|| format!("downloading original image from message {message_id}"));
    }
    let downloaded_bytes = tokio::fs::metadata(&part).await?.len();
    if downloaded_bytes == 0 || (declared_bytes > 0 && downloaded_bytes != declared_bytes as u64) {
        let _ = tokio::fs::remove_file(&part).await;
        bail!(
            "message {message_id}: downloaded {downloaded_bytes} image bytes, expected {declared_bytes}"
        );
    }
    tokio::fs::rename(&part, destination)
        .await
        .with_context(|| format!("finishing original image from message {message_id}"))?;
    Ok(())
}

/// Best-effort cache write for optional non-image MTProto media. Uses exact
/// `precise: true` chunked downloads so Telegram never truncates files at the
/// last 512 KiB boundary (or returns 0 bytes for files smaller than 512 KiB).
async fn download_optional_media_to_cache(
    client: &Client,
    media: &TlMedia,
    destination: &Path,
    message_id: i32,
    kind: &str,
) -> bool {
    if let Ok(download) = exact_media_download(media) {
        if let Some(parent) = destination.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        match download_image_to_cache(client, &download, destination, message_id).await {
            Ok(()) => return true,
            Err(error) => {
                tracing::warn!("message {message_id}: optional {kind} skipped: {error:#}");
                return false;
            }
        }
    }
    if destination.exists() {
        return true;
    }
    let part = destination.with_extension(format!(
        "{}.part",
        destination
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("media")
    ));
    let _ = tokio::fs::remove_file(&part).await;
    if let Err(error) = client.download_media(media, &part).await {
        let _ = tokio::fs::remove_file(&part).await;
        tracing::warn!("message {message_id}: optional {kind} skipped: {error}");
        return false;
    }
    if let Err(error) = tokio::fs::rename(&part, destination).await {
        let _ = tokio::fs::remove_file(&part).await;
        tracing::warn!("message {message_id}: could not finish optional {kind}: {error}");
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
async fn archive_image(
    client: &Client,
    media: &TlMedia,
    site: &Path,
    cache: &Path,
    repo: Option<&str>,
    releases: &mut BTreeMap<i32, ReleasedImage>,
    manifest_dirty: &mut bool,
    release_downloads_left: &mut usize,
    message_id: i32,
    media_id: i64,
    ext: &str,
    source: Option<ReleasedImageSource>,
) -> Result<ArchivedImage> {
    let download = image_download(media)?;
    let declared_bytes = download.declared_bytes;
    if let Some(repo) = repo {
        if !release_image_size_allowed(declared_bytes) {
            bail!("message {message_id}: original image is at/over the 2 GiB Release limit");
        }
        if let Some(record) = releases.get_mut(&message_id) {
            if let Some(target) = record.target(repo) {
                if record.matches(media_id, &target) && record.matches_download(&download) {
                    if record.source != source {
                        record.source = source;
                        *manifest_dirty = true;
                    }
                    return Ok(ArchivedImage::Release(target.url));
                }
            }
            if let Some(variant) = &download.photo_variant {
                tracing::info!(
                    "message {message_id}: archived photo needs rendition {} ({}x{}, {} bytes)",
                    variant.kind,
                    variant.width,
                    variant.height,
                    variant.bytes
                );
            }
        }
        // The record no longer proves the selected media item and rendition.
        // Remove the stale claim even when this run has no backfill slot left.
        if releases.remove(&message_id).is_some() {
            *manifest_dirty = true;
        }
        if *release_downloads_left == 0 {
            return Ok(ArchivedImage::Deferred);
        }

        let target = photo_release_target(
            repo,
            message_id,
            media_id,
            ext,
            download.photo_variant.as_ref(),
        );
        let cached = image_cache_path(cache, media_id, ext, download.photo_variant.as_ref());
        download_image_to_cache(client, &download, &cached, message_id).await?;
        let bytes = tokio::fs::metadata(&cached).await?.len();
        if bytes >= MAX_FILE_BYTES as u64 {
            bail!("message {message_id}: downloaded original image is at/over the 2 GiB Release limit");
        }
        let staged = site
            .join(IMAGE_RELEASE_STAGING)
            .join(&target.tag)
            .join(&target.asset);
        stage_image_release(&cached, &staged)
            .await
            .with_context(|| format!("staging original image from message {message_id}"))?;
        releases.insert(
            message_id,
            ReleasedImage {
                message_id,
                media_id,
                declared_bytes,
                tag: target.tag,
                asset: target.asset,
                bytes,
                source,
                photo_variant: download.photo_variant,
            },
        );
        *manifest_dirty = true;
        *release_downloads_left -= 1;
        return Ok(ArchivedImage::Release(target.url));
    }

    let path = image_cache_path(cache, media_id, ext, download.photo_variant.as_ref());
    download_image_to_cache(client, &download, &path, message_id).await?;
    Ok(ArchivedImage::Local(path))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ArchivedVideo {
    Local(PathBuf),
    Release {
        url: String,
        filename: String,
        bytes: u64,
    },
}

/// Check whether the `seen_index`-th video document encountered while walking a
/// post in descending message-ID order already exists in the `media` GitHub
/// Release with the exact declared byte length.
fn confirmed_released_video(
    post: &Post,
    seen_index: usize,
    ext: &str,
    declared_bytes: i64,
    release_base: &str,
    media_releases: &BTreeMap<String, u64>,
) -> Option<(usize, ArchivedVideo)> {
    let expected_bytes = u64::try_from(declared_bytes).ok().filter(|b| *b > 0)?;
    if post.media.iter().any(|m| matches!(m, Media::Video { .. })) {
        return None;
    }
    let poster_slots: Vec<usize> = post
        .media
        .iter()
        .enumerate()
        .filter_map(|(i, m)| matches!(m, Media::VideoPoster { .. }).then_some(i + 1))
        .collect();
    let max_slot = *poster_slots.last()?;
    let has_preceding_audio_ref = post.media[..max_slot - 1].iter().any(|m| {
        matches!(
            m,
            Media::DocumentRef { filename, .. } if crate::media::is_probably_audio_doc(filename)
        )
    });
    if has_preceding_audio_ref {
        return None;
    }
    let slot_index = poster_slots.len().checked_sub(1 + seen_index)?;
    let slot = poster_slots[slot_index];
    let filename = format!("{}-{slot:02}.{ext}", post.primary_id);
    let &remote_bytes = media_releases.get(&filename)?;
    (remote_bytes == expected_bytes).then(|| {
        (
            slot,
            ArchivedVideo::Release {
                url: format!("{}/{filename}", release_base.trim_end_matches('/')),
                filename,
                bytes: remote_bytes,
            },
        )
    })
}

/// Replace poster-only video slots with MTProto results. Slot-bound Release
/// videos land only on their exact slot so an interrupted walk can never shift
/// a later video into an earlier slot; locally downloaded videos fill remaining
/// poster slots in ascending message-ID order.
fn apply_video_archives(media: &mut [Media], mut items: Vec<(i32, Option<usize>, ArchivedVideo)>) {
    let mut local = Vec::new();
    for (id, slot, video) in items.drain(..) {
        match (slot, video) {
            (
                Some(slot),
                ArchivedVideo::Release {
                    url,
                    filename,
                    bytes,
                },
            ) => {
                if let Some(target @ Media::VideoPoster { .. }) =
                    slot.checked_sub(1).and_then(|i| media.get_mut(i))
                {
                    *target = Media::ReleaseVideo {
                        url,
                        filename,
                        bytes,
                    };
                }
            }
            (_, ArchivedVideo::Local(path)) => local.push((id, path)),
            (
                None,
                ArchivedVideo::Release {
                    url,
                    filename,
                    bytes,
                },
            ) => {
                if let Some(target) = media
                    .iter_mut()
                    .find(|m| matches!(m, Media::VideoPoster { .. }))
                {
                    *target = Media::ReleaseVideo {
                        url,
                        filename,
                        bytes,
                    };
                }
            }
        }
    }
    local.sort_by_key(|(id, _)| *id);
    let mut locals = local.into_iter().map(|(_, p)| p);
    for m in media.iter_mut() {
        if matches!(m, Media::VideoPoster { .. }) {
            if let Some(path) = locals.next() {
                *m = Media::LocalVideo { path };
            }
        }
    }
}

/// On by default: also download *every other* attachment (pdf, zip, rar, … and
/// images when `MTPROTO_IMAGES` is off) the web preview can't fetch, as a
/// downloadable file. Disable with `MTPROTO_FILES=false`. Large videos stay
/// behind `MTPROTO_VIDEOS` for the hosting budget, so they're never fetched here.
fn want_files() -> bool {
    !matches!(
        std::env::var("MTPROTO_FILES").ok().as_deref(),
        Some("0") | Some("false") | Some("no") | Some("off")
    )
}

/// Telegram attachments above this size are skipped, preserving the historical
/// behavior that accepted an exactly-2-GiB local file. Release-backed original
/// images use the stricter helper below because GitHub requires `< 2 GiB`.
const MAX_FILE_BYTES: i64 = 2 * 1024 * 1024 * 1024;

fn local_file_size_allowed(bytes: i64) -> bool {
    bytes <= MAX_FILE_BYTES
}

fn release_image_size_allowed(bytes: i64) -> bool {
    bytes < MAX_FILE_BYTES
}

/// Per-post-index MTProto audio: (cache path, original filename, label).
type AudioFor = HashMap<usize, Vec<(PathBuf, Option<String>, Option<String>)>>;

fn forwarded_channel_post(header: tl::enums::MessageFwdHeader) -> Option<(i64, i32)> {
    let tl::enums::MessageFwdHeader::Header(header) = header;
    let tl::enums::Peer::Channel(channel) = header.from_id? else {
        return None;
    };
    let post_id = header.channel_post.filter(|id| *id > 0)?;
    Some((channel.channel_id, post_id))
}

fn telegram_post_url(username: &str, post_id: i32) -> Option<String> {
    let username = username.trim().trim_start_matches('@');
    (!username.is_empty() && post_id > 0).then(|| format!("https://t.me/{username}/{post_id}"))
}

fn telegram_post_id(url: &str) -> Option<i32> {
    let after_scheme = url.split("//").nth(1)?;
    let mut segments = after_scheme.split('/');
    let host = segments.next()?.to_ascii_lowercase();
    if !matches!(host.as_str(), "t.me" | "telegram.me" | "telegram.dog") {
        return None;
    }
    segments
        .rfind(|segment| !segment.is_empty() && *segment != "s")?
        .split(['?', '#'])
        .next()?
        .parse()
        .ok()
}

/// True when MTProto should resolve the forwarded source URL from `message_id`
/// for `post` — matching the constituent forwarded message even when an earlier
/// non-forwarded lead message (e.g. a tags-only caption) is `primary_id`.
fn needs_forward_url(post: &Post, message_id: i32) -> bool {
    let target_id = post.forwarded_from_id.unwrap_or(post.primary_id) as i32;
    message_id == target_id
        && post
            .forwarded_from
            .as_ref()
            .is_some_and(|f| f.url.as_deref().and_then(telegram_post_id).is_none())
}

fn pinterest_photo_is_hidden(
    pinterest_enabled: bool,
    keep_image: bool,
    has_pin: bool,
    pin_live: bool,
    pin_dead: bool,
    attached_photos: usize,
) -> bool {
    pinterest_enabled && !keep_image && has_pin && pin_live && !pin_dead && attached_photos == 1
}

/// A confirmed Pinterest widget replaces this sole photo at render time, so
/// downloading and publishing its MTProto original would only waste storage.
fn pinterest_hides_single_photo(post: &Post, s: &Settings) -> bool {
    let attached_photos = post
        .media
        .iter()
        .filter(|media| {
            matches!(
                media,
                Media::Photo { .. } | Media::LocalPhoto { .. } | Media::ReleasePhoto { .. }
            )
        })
        .count();
    pinterest_photo_is_hidden(
        s.pinterest,
        s.pinterest_keep_image,
        post.pinterest.is_some(),
        post.pinterest_live,
        post.pinterest_dead,
        attached_photos,
    )
}

async fn resolve_forward_source(
    client: &Client,
    archive_peer: tl::enums::InputPeer,
    archive_message_id: i32,
    source_channel_id: i64,
) -> Result<Option<String>> {
    let response = client
        .invoke(&tl::functions::channels::GetChannels {
            id: vec![tl::enums::InputChannel::FromMessage(
                tl::types::InputChannelFromMessage {
                    peer: archive_peer,
                    msg_id: archive_message_id,
                    channel_id: source_channel_id,
                },
            )],
        })
        .await?;
    let source_id = PeerId::channel(source_channel_id);
    Ok(response
        .chats()
        .into_iter()
        .map(Peer::from_raw)
        .find(|peer| peer.id() == source_id)
        .and_then(|peer| peer.username().map(str::to_owned)))
}

fn same_filename(a: &str, b: &str) -> bool {
    let normalize = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    normalize(a) == normalize(b)
}

fn set_release_source(
    releases: &mut BTreeMap<i32, ReleasedImage>,
    manifest_dirty: &mut bool,
    message_id: i32,
    source: ReleasedImageSource,
) {
    let Some(record) = releases.get_mut(&message_id) else {
        return;
    };
    if record.source.as_ref() != Some(&source) {
        record.source = Some(source);
        *manifest_dirty = true;
    }
}

/// Apply live MTProto photo results while retaining every deferred/error slot.
/// Consuming those placeholders is what keeps a partly archived album aligned.
fn apply_photo_archives(
    media: &mut Vec<Media>,
    mut items: Vec<(i32, ArchivedImage)>,
    releases: &mut BTreeMap<i32, ReleasedImage>,
    manifest_dirty: &mut bool,
) {
    items.sort_by_key(|(message_id, _)| *message_id);
    let mut originals = items.into_iter();
    for item in media.iter_mut() {
        let Media::Photo { key, .. } = item else {
            continue;
        };
        let Some((message_id, image)) = originals.next() else {
            break;
        };
        if matches!(&image, ArchivedImage::Release(_)) {
            if let Some(web_key) = key.clone() {
                set_release_source(
                    releases,
                    manifest_dirty,
                    message_id,
                    ReleasedImageSource::Photo { web_key },
                );
            }
        }
        if let Some(archived) = image.into_media(key.clone()) {
            *item = archived;
        }
    }
    // A live session may expose a photo omitted by the public preview. Show it
    // now, but leave its manifest source empty so fallback never guesses a slot.
    media.extend(originals.filter_map(|(_, image)| image.into_media(None)));
}

/// Apply image documents in Telegram message order. A deferred item still
/// claims its matching placeholder, preventing a later same-named document from
/// shifting into the wrong slot when a backfill boundary splits the group.
fn apply_document_archives(media: &mut Vec<Media>, mut items: Vec<(i32, String, ArchivedImage)>) {
    items.sort_by_key(|(message_id, _, _)| *message_id);
    let mut claimed = std::collections::HashSet::new();
    for (message_id, name, image) in items {
        let linked = media.iter().enumerate().position(|(index, item)| {
            !claimed.contains(&index)
                && matches!(item, Media::DocumentRef { message_id: Some(current), .. }
                    if *current == message_id as u64)
        });
        let exact = || {
            media.iter().enumerate().position(|(index, item)| {
                !claimed.contains(&index)
                    && matches!(item, Media::DocumentRef { filename, .. }
                    if same_filename(filename, &name))
            })
        };
        let fallback = || {
            media.iter().enumerate().position(|(index, item)| {
                !claimed.contains(&index)
                    && matches!(item, Media::DocumentRef { filename, .. }
                        if crate::media::is_probably_image_doc(filename))
            })
        };
        let index = linked.or_else(exact).or_else(fallback);
        if let Some(index) = index {
            claimed.insert(index);
        }
        let Some(archived) = image.into_media(None) else {
            continue;
        };
        match index {
            Some(index) => media[index] = archived,
            None => media.push(archived),
        }
    }
}

trait EnrichPhases {
    fn enrich_media(&mut self) -> impl Future<Output = Result<bool>>;
    fn sync_discussions(&self) -> impl Future<Output = Result<()>>;
}

/// Run MTProto media enrichment before optional discussion sync so a discussion
/// rate limit or timeout can never discard fetched media, while still running
/// discussions when an image backfill reaches its cap.
async fn run_enrich_phases(
    phases: &mut impl EnrichPhases,
    run_discussions: bool,
    discussions_synced: &mut bool,
) -> Result<()> {
    let history_interrupted = phases.enrich_media().await?;
    if run_discussions {
        if history_interrupted {
            tracing::warn!(
                "MTProto: skipping discussion sync after interrupted channel history walk"
            );
        } else {
            *discussions_synced = true;
            if let Err(error) = phases.sync_discussions().await {
                tracing::warn!("MTProto: discussion sync skipped: {error:#}");
            }
        }
    }
    Ok(())
}

struct LiveEnrich<'a> {
    client: &'a Client,
    peer: &'a Peer,
    posts: &'a mut [Post],
    settings: &'a Settings,
}

impl EnrichPhases for LiveEnrich<'_> {
    fn enrich_media(&mut self) -> impl Future<Output = Result<bool>> {
        enrich_media(self.client, self.peer, self.posts, self.settings)
    }

    fn sync_discussions(&self) -> impl Future<Output = Result<()>> {
        discussions::sync(self.client, self.peer, self.posts, self.settings)
    }
}

async fn enrich(posts: &mut [Post], s: &Settings, discussions_synced: &mut bool) -> Result<()> {
    let (client, _session) = build_client()?;
    if !client.is_authorized().await? {
        bail!(
            "no valid session — run `tg2zola login` first (or set TG_SESSION); \
             api_id/api_hash alone can't authenticate"
        );
    }

    let peer = client
        .resolve_username(&s.channel)
        .await
        .with_context(|| format!("resolving @{}", s.channel))?
        .with_context(|| format!("channel @{} not found", s.channel))?;

    let mut live = LiveEnrich {
        client: &client,
        peer: &peer,
        posts,
        settings: s,
    };
    run_enrich_phases(&mut live, s.discussions, discussions_synced).await
}

async fn enrich_media(
    client: &Client,
    peer: &Peer,
    posts: &mut [Post],
    s: &Settings,
) -> Result<bool> {
    let archive_peer: PeerRef = peer.into();
    let archive_input_peer: tl::enums::InputPeer = archive_peer.into();

    // message id -> index into `posts` (each post bundles one or more ids).
    let mut id_to_post: HashMap<i32, usize> = HashMap::new();
    for (i, p) in posts.iter().enumerate() {
        for id in &p.ids {
            id_to_post.insert(*id as i32, i);
        }
    }

    let cache = s.site.join(".mtproto-cache");
    tokio::fs::create_dir_all(&cache).await.ok();
    let photos = want_photos();
    let videos = want_videos();
    let files = want_files();
    let release_repo = image_release_repo(s);
    let mut released_images = release_repo
        .map(|_| load_image_release_manifest(&s.site, &s.channel))
        .unwrap_or_default();
    let video_release_base = video_release_base(s);
    let media_releases = video_release_base
        .as_deref()
        .map(|_| load_media_release_inventory(&s.site))
        .unwrap_or_default();
    let mut release_manifest_dirty = false;
    let mut release_downloads_left = IMAGE_RELEASE_BACKFILL_PER_RUN;
    let reactions = s.reactions;
    // Reactions before custom-emoji resolution, keyed by post index, plus the
    // custom-emoji document ids to resolve to their `alt` glyph in one batch.
    let mut raw_reactions: HashMap<usize, Vec<(RawReaction, u64)>> = HashMap::new();
    let mut custom_emoji_ids: Vec<i64> = Vec::new();

    // (cache path, original filename, label) per post.
    let mut audio_for: AudioFor = HashMap::new();
    let mut photo_for: HashMap<usize, Vec<(i32, ArchivedImage)>> = HashMap::new();
    let mut video_for: HashMap<usize, Vec<(i32, Option<usize>, ArchivedVideo)>> = HashMap::new();
    let mut video_seen_for: HashMap<usize, usize> = HashMap::new();
    // Pasted images stored as *documents*: original filename + archive location.
    let mut doc_image_for: HashMap<usize, Vec<(i32, String, ArchivedImage)>> = HashMap::new();
    // Any other attachment (pdf/zip/rar/…) to archive as a download: (name, path).
    let mut doc_file_for: HashMap<usize, Vec<(String, PathBuf)>> = HashMap::new();
    // Source channel id -> public username (or None when it cannot be resolved).
    let mut forward_sources: HashMap<i64, Option<String>> = HashMap::new();
    let (
        mut n_audio,
        mut n_photo,
        mut n_video,
        mut n_reused_video,
        mut n_doc_image,
        mut n_file,
        mut n_deferred_image,
    ) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);

    let mut iter = client.iter_messages(archive_peer);
    let mut capped_post_drain: Option<CappedPostDrain> = None;
    let mut history_interrupted = false;
    loop {
        let msg = match tokio::time::timeout(MESSAGE_ITERATION_TIMEOUT, iter.next()).await {
            Ok(Ok(Some(message))) => message,
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                tracing::warn!("MTProto: stopped walking channel history after an error: {error}");
                history_interrupted = true;
                break;
            }
            Err(_) => {
                tracing::warn!(
                    "MTProto: stopped walking channel history after waiting {} seconds; preserving the completed image batch",
                    MESSAGE_ITERATION_TIMEOUT.as_secs()
                );
                history_interrupted = true;
                break;
            }
        };
        let id = msg.id();
        let mut finish_after_current = false;
        if let Some(drain) = capped_post_drain.as_mut() {
            match drain.action(id) {
                CappedBackfillAction::Process => {}
                CappedBackfillAction::ProcessThenStop => finish_after_current = true,
                CappedBackfillAction::Skip => continue,
                CappedBackfillAction::Stop => break,
            }
        }
        let Some(&pi) = id_to_post.get(&id) else {
            continue;
        };
        // The web preview sometimes shows only an unlinked forwarded-from name.
        // MTProto carries the exact source channel + source message id.
        if needs_forward_url(&posts[pi], id) {
            if let Some((source_channel_id, source_post_id)) =
                msg.forward_header().and_then(forwarded_channel_post)
            {
                let username = if let Some(cached) = forward_sources.get(&source_channel_id) {
                    cached.clone()
                } else {
                    let resolved = resolve_forward_source(
                        client,
                        archive_input_peer.clone(),
                        id,
                        source_channel_id,
                    )
                    .await;
                    let username = match resolved {
                        Ok(username) => username,
                        Err(e) => {
                            tracing::debug!("message {id}: forwarded source lookup failed: {e}");
                            None
                        }
                    };
                    forward_sources.insert(source_channel_id, username.clone());
                    username
                };
                if let Some(url) = username
                    .as_deref()
                    .and_then(|u| telegram_post_url(u, source_post_id))
                {
                    if let Some(forward) = posts[pi].forwarded_from.as_mut() {
                        forward.url = Some(url);
                    }
                }
            }
        }
        // Reactions (web preview never exposes them). A grouped post keeps the
        // first message's reactions. Done before the media-only `continue` below
        // so a text-only post's reactions are captured too.
        if reactions && !raw_reactions.contains_key(&pi) {
            let rx = raw_reactions_of(&msg);
            if !rx.is_empty() {
                for (r, _) in &rx {
                    if let RawReaction::Custom(id) = r {
                        custom_emoji_ids.push(*id);
                    }
                }
                raw_reactions.insert(pi, rx);
            }
        }
        let Some(media) = msg.media() else { continue };
        match &media {
            TlMedia::Document(doc) => {
                if !local_file_size_allowed(doc.size()) {
                    tracing::warn!(
                        "message {id}: skipping {:.1} GB attachment (over the 2 GiB limit)",
                        doc.size() as f64 / (1024.0 * 1024.0 * 1024.0)
                    );
                    continue;
                }
                let mime = doc.mime_type().unwrap_or("");
                if mime.starts_with("audio/") {
                    // A YouTube / Apple Podcasts link stands in for the audio —
                    // skip the (often large) download to save space, unless
                    // keep_media is set.
                    if !s.keep_media
                        && ((posts[pi].youtube.is_some() && !posts[pi].youtube_dead)
                            || (posts[pi].apple_podcast.is_some() && !posts[pi].apple_dead)
                            || (posts[pi].yandex_music.is_some() && !posts[pi].yandex_dead))
                    {
                        continue;
                    }
                    let dest = cache.join(format!("{id}.{}", audio_ext(mime)));
                    if !download_optional_media_to_cache(client, &media, &dest, id, "audio").await {
                        continue;
                    }
                    // Original filename + full (untruncated) title/performer.
                    let orig_name = {
                        let n = doc.name().trim();
                        (!n.is_empty()).then(|| n.to_string())
                    };
                    let label = audio_label(doc.audio_title(), doc.performer());
                    audio_for
                        .entry(pi)
                        .or_default()
                        .push((dest, orig_name, label));
                    n_audio += 1;
                } else if mime.starts_with("video/") {
                    // Videos are handled here (fetched by default unless an embed
                    // replaces them) — never archived as a generic file below.
                    if videos {
                        // Only the *unavailable* videos (shown as a poster) are worth
                        // fetching; a web-downloadable Media::Video already has its file.
                        let has_poster = posts[pi]
                            .media
                            .iter()
                            .any(|m| matches!(m, Media::VideoPoster { .. }));
                        // A live YouTube/Instagram embed stands in for the video — skip
                        // the (large) download unless keep_media is set. Instagram only
                        // counts when its embed is enabled (opt-in).
                        let embed_replaces =
                            embed_replaces_video(&posts[pi], s.keep_media, s.instagram);
                        if has_poster && !embed_replaces {
                            let seen_index = {
                                let count = video_seen_for.entry(pi).or_insert(0);
                                let current = *count;
                                *count += 1;
                                current
                            };
                            let ext = video_ext(mime);
                            if let Some((slot, archived)) =
                                video_release_base.as_deref().and_then(|base| {
                                    confirmed_released_video(
                                        &posts[pi],
                                        seen_index,
                                        ext,
                                        doc.size(),
                                        base,
                                        &media_releases,
                                    )
                                })
                            {
                                video_for
                                    .entry(pi)
                                    .or_default()
                                    .push((id, Some(slot), archived));
                                n_video += 1;
                                n_reused_video += 1;
                            } else {
                                let dest = cache.join(format!("{id}.{ext}"));
                                if !download_optional_media_to_cache(
                                    client, &media, &dest, id, "video",
                                )
                                .await
                                {
                                    continue;
                                }
                                video_for.entry(pi).or_default().push((
                                    id,
                                    None,
                                    ArchivedVideo::Local(dest),
                                ));
                                n_video += 1;
                            }
                        }
                    }
                } else if let Some(image_extension) = photos
                    .then(|| image_document_ext(mime, doc.name()))
                    .flatten()
                {
                    // A pasted image Telegram stored as a *file* — the web preview
                    // can't download it (shown "(not archived)"), so fetch it and
                    // show it as a photo. Original images are on by default.
                    let name = doc.name().trim().to_string();
                    let source = posts[pi].media.iter().find_map(|item| {
                        let Media::DocumentRef {
                            filename,
                            message_id,
                        } = item
                        else {
                            return None;
                        };
                        (*message_id == Some(id as u64)
                            && crate::media::is_probably_image_doc(filename)
                            && same_filename(filename, &name))
                        .then(|| ReleasedImageSource::Document {
                            filename: filename.clone(),
                        })
                    });
                    let image = match archive_image(
                        client,
                        &media,
                        &s.site,
                        &cache,
                        release_repo,
                        &mut released_images,
                        &mut release_manifest_dirty,
                        &mut release_downloads_left,
                        id,
                        doc.id(),
                        image_extension,
                        source,
                    )
                    .await
                    {
                        Ok(image) => image,
                        Err(error) => {
                            tracing::warn!(
                                "message {id}: original image document skipped: {error:#}"
                            );
                            ArchivedImage::Deferred
                        }
                    };
                    if matches!(&image, ArchivedImage::Deferred) {
                        n_deferred_image += 1;
                    } else {
                        n_doc_image += 1;
                    }
                    doc_image_for.entry(pi).or_default().push((id, name, image));
                } else if files {
                    // Every other attachment (pdf/zip/rar/…), plus images when
                    // MTPROTO_IMAGES is off — archive it as a downloadable file.
                    let name = doc.name().trim().to_string();
                    let dest = cache.join(format!("{id}.{}", file_ext(&name)));
                    if !download_optional_media_to_cache(client, &media, &dest, id, "attachment")
                        .await
                    {
                        continue;
                    }
                    doc_file_for.entry(pi).or_default().push((name, dest));
                    n_file += 1;
                }
            }
            TlMedia::Photo(photo) if photos => {
                if pinterest_hides_single_photo(&posts[pi], s) {
                    tracing::debug!(
                        "message {id}: skipping original photo replaced by its Pinterest widget"
                    );
                    continue;
                }
                let image = match archive_image(
                    client,
                    &media,
                    &s.site,
                    &cache,
                    release_repo,
                    &mut released_images,
                    &mut release_manifest_dirty,
                    &mut release_downloads_left,
                    id,
                    photo.id(),
                    "jpg",
                    None,
                )
                .await
                {
                    Ok(image) => image,
                    Err(error) => {
                        tracing::warn!("message {id}: original photo skipped: {error:#}");
                        ArchivedImage::Deferred
                    }
                };
                if matches!(&image, ArchivedImage::Deferred) {
                    n_deferred_image += 1;
                } else {
                    n_photo += 1;
                }
                photo_for.entry(pi).or_default().push((id, image));
            }
            _ => {}
        }
        if finish_after_current {
            tracing::info!(
                "MTProto: original-image backfill batch is full; finished its grouped post"
            );
            break;
        }
        if release_repo.is_some() && release_downloads_left == 0 && capped_post_drain.is_none() {
            let Some(drain) = CappedPostDrain::after_message(&posts[pi].ids, id) else {
                tracing::info!(
                    "MTProto: original-image backfill batch is full; stopping after its current post"
                );
                break;
            };
            capped_post_drain = Some(drain);
        }
    }

    // Append audio (new media the web never had); MTProto got the real file, so
    // drop the web's redundant "(not archived)" placeholder for the same track.
    for (pi, items) in audio_for {
        posts[pi].media.retain(|m| {
            !matches!(m, Media::DocumentRef { filename, .. } if crate::media::is_probably_audio_doc(filename))
        });
        for (path, name, title) in items {
            posts[pi]
                .media
                .push(Media::LocalAudio { path, name, title });
        }
    }
    // Replace each web Photo with the original, retaining deferred/error slots
    // so a cap boundary can never shift an album's images.
    for (pi, items) in photo_for {
        apply_photo_archives(
            &mut posts[pi].media,
            items,
            &mut released_images,
            &mut release_manifest_dirty,
        );
    }
    // Replace each poster-only video with the confirmed Release asset or
    // freshly downloaded original.
    for (pi, items) in video_for {
        apply_video_archives(&mut posts[pi].media, items);
    }
    // Replace each "(not archived)" image document with the fetched original.
    // Message ordering disambiguates duplicate filenames and deferred slots.
    for (pi, items) in doc_image_for {
        apply_document_archives(&mut posts[pi].media, items);
    }
    // Archive every other attachment as a downloadable file, replacing its
    // "(not archived)" reference (matched by filename, else the first
    // non-audio/non-image reference in the post).
    for (pi, items) in doc_file_for {
        for (name, path) in items {
            let media = &mut posts[pi].media;
            let idx = media
                .iter()
                .position(|m| {
                    matches!(m, Media::DocumentRef { filename, .. } if same_filename(filename, &name))
                })
                .or_else(|| {
                    media.iter().position(|m| {
                        matches!(m, Media::DocumentRef { filename, .. }
                            if !crate::media::is_probably_audio_doc(filename)
                                && !crate::media::is_probably_image_doc(filename))
                    })
                });
            match idx {
                Some(i) => media[i] = Media::LocalDocument { path, name },
                None => media.push(Media::LocalDocument { path, name }),
            }
        }
    }
    // Resolve custom-emoji reactions to their unicode `alt` glyph (one batch),
    // then attach each post's reactions.
    let alt = resolve_custom_emoji_alts(client, &mut custom_emoji_ids).await;
    let mut n_reactions = 0usize;
    for (pi, raw) in raw_reactions {
        let resolved: Vec<(String, u64)> = raw
            .into_iter()
            .filter_map(|(r, count)| match r {
                RawReaction::Glyph(g) => Some((g, count)),
                RawReaction::Custom(id) => alt.get(&id).cloned().map(|g| (g, count)),
            })
            .collect();
        if !resolved.is_empty() {
            posts[pi].reactions = resolved;
            n_reactions += 1;
        }
    }

    tracing::info!(
        "MTProto: {n_audio} audio file(s), {n_photo} original photo(s), \
         {n_doc_image} image file(s), {n_video} video(s), {n_file} attachment(s), \
        {n_reactions} post(s) with reactions"
    );
    if n_reused_video > 0 {
        tracing::info!(
            "MTProto: reused {n_reused_video} video(s) already confirmed in GitHub Releases"
        );
    }
    if n_deferred_image > 0 {
        tracing::info!(
            "MTProto: deferred {n_deferred_image} original image(s) to a later backfill run"
        );
    }
    if release_manifest_dirty {
        write_pending_image_release_manifest(&s.site, &s.channel, &released_images)?;
        tracing::info!(
            "MTProto: staged original images across {} GitHub Release bucket(s)",
            released_images
                .values()
                .map(|image| image.tag.as_str())
                .collect::<std::collections::HashSet<_>>()
                .len()
        );
    }
    Ok(history_interrupted)
}

/// A label above the player from the audio track's title (+ performer). Used
/// only when the title looks *complete*: many podcast files carry a title tag
/// Telegram/the encoder already truncated with `…`, and the post caption
/// normally has the full title anyway — so a truncated tag is worse than none.
fn audio_label(title: Option<String>, performer: Option<String>) -> Option<String> {
    let t = title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .filter(|s| !s.ends_with('…') && !s.ends_with("..."))?;
    match performer
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(p) => Some(format!("{p} — {t}")),
        None => Some(t),
    }
}

/// File extension for an audio MIME type (voice notes are `audio/ogg`).
fn audio_ext(mime: &str) -> &'static str {
    match mime {
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/x-m4a" | "audio/aac" => "m4a",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/flac" => "flac",
        _ => "bin",
    }
}

/// File extension for a video MIME type.
fn video_ext(mime: &str) -> &'static str {
    match mime {
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        _ => "mp4",
    }
}

/// File extension for an image MIME type (pasted-image documents).
fn image_ext(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        _ => "jpg",
    }
}

/// Recognize image documents before deciding whether to render them inline.
///
/// Telegram normally supplies an `image/*` MIME type. The filename argument is
/// retained here because some clients upload image bytes as a generic document.
fn image_document_ext(mime: &str, filename: &str) -> Option<&'static str> {
    if mime.starts_with("image/") {
        return Some(image_ext(mime));
    }
    let extension = filename.rsplit_once('.')?.1.to_ascii_lowercase();
    match extension.as_str() {
        "jpg" => Some("jpg"),
        "jpeg" => Some("jpeg"),
        "png" => Some("png"),
        "gif" => Some("gif"),
        "webp" => Some("webp"),
        "avif" => Some("avif"),
        "bmp" => Some("bmp"),
        _ => None,
    }
}

/// Extension for an attachment's cache file, taken from its filename (lowercased,
/// alphanumeric, ≤8 chars); `bin` when there's no usable extension.
fn file_ext(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| {
            (1..=8).contains(&e.chars().count()) && e.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| "bin".to_string())
}

/// A reaction before custom-emoji resolution: a ready glyph, or a custom-emoji
/// document id awaiting its `alt` fallback.
enum RawReaction {
    Glyph(String),
    Custom(i64),
}

/// Reaction counts for a message: standard emojis and paid (⭐) become glyphs
/// immediately; custom emojis carry their document id for a later batch lookup.
fn raw_reactions_of(msg: &grammers_client::types::Message) -> Vec<(RawReaction, u64)> {
    let tl::enums::Message::Message(m) = &msg.raw else {
        return Vec::new();
    };
    let Some(tl::enums::MessageReactions::Reactions(r)) = &m.reactions else {
        return Vec::new();
    };
    r.results
        .iter()
        .filter_map(|rc| {
            let tl::enums::ReactionCount::Count(rc) = rc;
            let count = rc.count.max(0) as u64;
            match &rc.reaction {
                tl::enums::Reaction::Emoji(e) => {
                    Some((RawReaction::Glyph(e.emoticon.clone()), count))
                }
                tl::enums::Reaction::Paid => Some((RawReaction::Glyph("⭐".to_string()), count)),
                tl::enums::Reaction::CustomEmoji(c) => {
                    Some((RawReaction::Custom(c.document_id), count))
                }
                tl::enums::Reaction::Empty => None,
            }
        })
        .collect()
}

/// Resolve custom-emoji document ids to their unicode `alt` glyph, in batches.
/// Best-effort: ids that fail to resolve (or have no alt) are simply dropped.
async fn resolve_custom_emoji_alts(client: &Client, ids: &mut Vec<i64>) -> HashMap<i64, String> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    ids.sort_unstable();
    ids.dedup();
    for chunk in ids.chunks(200) {
        let req = tl::functions::messages::GetCustomEmojiDocuments {
            document_id: chunk.to_vec(),
        };
        match client.invoke(&req).await {
            Ok(docs) => {
                for doc in docs {
                    let tl::enums::Document::Document(doc) = doc else {
                        continue;
                    };
                    for attr in &doc.attributes {
                        if let tl::enums::DocumentAttribute::CustomEmoji(ce) = attr {
                            if !ce.alt.is_empty() {
                                out.insert(doc.id, ce.alt.clone());
                            }
                        }
                    }
                }
            }
            Err(e) => tracing::info!("MTProto: custom-emoji reaction lookup failed: {e}"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic Telegram metadata: dimensions mirror the report, while byte
    /// counts are deliberately chosen to make file-size ranking select badly.
    fn photo_resolution_fixture() -> TlMedia {
        TlMedia::Photo(grammers_client::types::Photo::from_raw(
            tl::types::Photo {
                has_stickers: false,
                id: 42,
                access_hash: 0,
                file_reference: Vec::new(),
                date: 0,
                sizes: vec![
                    tl::types::PhotoSize {
                        r#type: "x".into(),
                        w: 800,
                        h: 505,
                        size: 47_861,
                    }
                    .into(),
                    tl::types::PhotoSizeProgressive {
                        r#type: "y".into(),
                        w: 875,
                        h: 552,
                        sizes: vec![8_000, 45_000, 20_000],
                    }
                    .into(),
                ],
                video_sizes: None,
                dc_id: 2,
            }
            .into(),
        ))
    }

    /// Modify only advertised sizes, retaining a consistent mock photo identity.
    fn fixture_photo_sizes(media: &mut TlMedia) -> &mut Vec<tl::enums::PhotoSize> {
        let TlMedia::Photo(photo) = media else {
            panic!("expected photo")
        };
        let Some(tl::enums::Photo::Photo(photo)) = photo.raw.photo.as_mut() else {
            panic!("expected photo metadata");
        };
        &mut photo.sizes
    }

    /// A valid legacy manifest entry whose exact bytes were confirmed remotely.
    fn legacy_photo_record(bytes: i64) -> ReleasedImage {
        let target = image_release_target("https://github.com/o/r", 2210, 42, "jpg");
        ReleasedImage {
            message_id: 2210,
            media_id: 42,
            declared_bytes: bytes,
            tag: target.tag,
            asset: target.asset,
            bytes: bytes as u64,
            source: None,
            photo_variant: None,
        }
    }

    #[test]
    fn original_photo_prefers_resolution_over_compressed_bytes() {
        let media = photo_resolution_fixture();
        let download = image_download(&media).unwrap();
        let Some(tl::enums::InputFileLocation::InputPhotoFileLocation(location)) =
            download.to_raw_input_location()
        else {
            panic!("expected a photo download location");
        };
        assert_eq!(location.thumb_size, "y");
        assert_eq!(download.declared_bytes, 45_000);
        assert_eq!(download.size(), Some(45_000));
        assert_eq!(download.dc_id, 2);
        let variant = download.photo_variant.unwrap();
        assert_eq!((variant.width, variant.height), (875, 552));
    }

    #[test]
    fn release_original_does_not_reuse_a_different_size_for_the_same_media() {
        let target = image_release_target("https://github.com/o/r", 2210, 42, "jpg");
        let record = ReleasedImage {
            message_id: 2210,
            media_id: 42,
            declared_bytes: 45_000,
            tag: target.tag.clone(),
            asset: target.asset.clone(),
            bytes: 47_861,
            source: None,
            photo_variant: None,
        };
        assert!(!record.matches(42, &target));
    }

    #[test]
    fn photo_selection_ignores_inline_and_invalid_sizes_and_uses_pixel_area() {
        let mut media = photo_resolution_fixture();
        let sizes = fixture_photo_sizes(&mut media);
        sizes.push(
            tl::types::PhotoCachedSize {
                r#type: "c".into(),
                w: 3000,
                h: 3000,
                bytes: vec![0; 60_000],
            }
            .into(),
        );
        for (kind, width, height, bytes) in [
            ("w", 2000, 100, 80_000), // Wider, but fewer pixels.
            ("z", 3000, 3000, 0),
            ("n", 3000, 3000, -1),
            ("h", 3000, -1, 80_000),
            ("../unsafe", 3000, 3000, 80_000),
        ] {
            sizes.push(
                tl::types::PhotoSize {
                    r#type: kind.into(),
                    w: width,
                    h: height,
                    size: bytes,
                }
                .into(),
            );
        }
        assert_eq!(
            image_download(&media).unwrap().photo_variant.unwrap().kind,
            "y"
        );
        fixture_photo_sizes(&mut media).drain(..2);
        assert_eq!(
            image_download(&media).unwrap().photo_variant.unwrap().kind,
            "w"
        );
        fixture_photo_sizes(&mut media).remove(1);
        assert!(image_download(&media).is_err());
    }

    #[test]
    fn photo_selection_breaks_resolution_ties_by_bytes_then_type() {
        let mut media = photo_resolution_fixture();
        let sizes = fixture_photo_sizes(&mut media);
        for kind in ["a", "b"] {
            sizes.push(
                tl::types::PhotoSize {
                    r#type: kind.into(),
                    w: 875,
                    h: 552,
                    size: 46_000,
                }
                .into(),
            );
        }
        assert_eq!(
            image_download(&media).unwrap().photo_variant.unwrap().kind,
            "b"
        );
        fixture_photo_sizes(&mut media).reverse();
        assert_eq!(
            image_download(&media).unwrap().photo_variant.unwrap().kind,
            "b"
        );
    }

    #[test]
    fn image_document_download_preserves_the_file_instead_of_its_thumbnail() {
        let media = TlMedia::from_raw(
            tl::types::MessageMediaDocument {
                nopremium: false,
                spoiler: false,
                video: false,
                round: false,
                voice: false,
                document: Some(
                    tl::types::Document {
                        id: 42,
                        access_hash: 0,
                        file_reference: Vec::new(),
                        date: 0,
                        mime_type: "image/png".into(),
                        size: 16_967_122,
                        thumbs: Some(vec![tl::types::PhotoSize {
                            r#type: "x".into(),
                            w: 800,
                            h: 505,
                            size: 47_861,
                        }
                        .into()]),
                        video_thumbs: None,
                        dc_id: 4,
                        attributes: Vec::new(),
                    }
                    .into(),
                ),
                alt_documents: None,
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
            }
            .into(),
        )
        .unwrap();
        let download = image_download(&media).unwrap();
        let Some(tl::enums::InputFileLocation::InputDocumentFileLocation(location)) =
            download.to_raw_input_location()
        else {
            panic!("expected original document location");
        };
        assert_eq!(location.id, 42);
        assert!(location.thumb_size.is_empty());
        assert_eq!(download.declared_bytes, 16_967_122);
        assert_eq!(download.dc_id, 4);
        assert_eq!(download.photo_variant, None);
        assert_eq!(
            image_cache_path(Path::new("cache"), 42, "png", None),
            Path::new("cache/image-42.png")
        );
        assert!(legacy_photo_record(download.declared_bytes).matches_download(&download));
    }

    #[test]
    fn release_photo_reuse_requires_recorded_rendition_metadata() {
        let mut media = photo_resolution_fixture();
        let record = legacy_photo_record(47_861);
        let selected = image_download(&media).unwrap();
        assert!(!record.matches_download(&selected));

        // Even matching byte rankings cannot substitute for saved metadata.
        fixture_photo_sizes(&mut media).truncate(1);
        let selected = image_download(&media).unwrap();
        assert!(!record.matches_download(&selected));
        let mut annotated = record.clone();
        annotated.photo_variant = selected.photo_variant.clone();
        assert!(annotated.matches_download(&selected));
        assert_eq!(
            annotated.target("https://github.com/o/r").unwrap().asset,
            record.asset
        );

        // Old JSON without rendition metadata remains readable in manifest v2.
        let json = serde_json::to_string(&record).unwrap();
        assert!(!json.contains("photo_variant"));
        assert_eq!(
            serde_json::from_str::<ReleasedImage>(&json)
                .unwrap()
                .photo_variant,
            None
        );
    }

    /// A dormant unverified photo must take the normal download path if it is
    /// needed again; a verified image keeps its old URL without using a slot.
    #[tokio::test]
    async fn archive_requires_verified_metadata_to_reuse_an_existing_photo_url() {
        let dir =
            std::env::temp_dir().join(format!("tg2zola-unverified-photo-{}", std::process::id()));
        let cache = dir.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let mut media = photo_resolution_fixture();
        fixture_photo_sizes(&mut media).truncate(1);
        let selected = image_download(&media).unwrap();
        let unverified = legacy_photo_record(selected.declared_bytes);
        let old_url = unverified.target("https://github.com/o/r").unwrap().url;
        let mut releases = BTreeMap::from([(2210, unverified.clone())]);
        let pool = SenderPool::new(Arc::new(TlSession::new()), 1);
        let client = Client::new(&pool);
        drop(pool); // No Telegram connection: reuse and deferral must be local.
        let mut dirty = false;
        let mut budget = 0;
        let archived = archive_image(
            &client,
            &media,
            &dir,
            &cache,
            Some("https://github.com/o/r"),
            &mut releases,
            &mut dirty,
            &mut budget,
            2210,
            42,
            "jpg",
            None,
        )
        .await
        .unwrap();
        assert!(matches!(archived, ArchivedImage::Deferred));
        assert!(releases.is_empty());
        assert!(dirty);

        // A completed record retains its legacy asset name and can refresh the
        // exact web-source identity without changing its rendition metadata.
        let mut verified = unverified;
        verified.photo_variant = selected.photo_variant.clone();
        releases.insert(2210, verified);
        dirty = false;
        let source = Some(ReleasedImageSource::Photo {
            web_key: "updated-web-key".into(),
        });
        let archived = archive_image(
            &client,
            &media,
            &dir,
            &cache,
            Some("https://github.com/o/r"),
            &mut releases,
            &mut dirty,
            &mut budget,
            2210,
            42,
            "jpg",
            source.clone(),
        )
        .await
        .unwrap();
        assert!(matches!(archived, ArchivedImage::Release(url) if url == old_url));
        assert!(dirty);
        assert_eq!(budget, 0);
        assert_eq!(releases[&2210].photo_variant, selected.photo_variant);
        assert_eq!(releases[&2210].source, source);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn equal_byte_photo_renditions_have_distinct_cache_and_release_identities() {
        let selected = image_download(&photo_resolution_fixture()).unwrap();
        let variant = selected.photo_variant.as_ref().unwrap();
        let mut smaller = variant.clone();
        smaller.width = 800;
        smaller.height = 505;
        let old_target =
            photo_release_target("https://github.com/o/r", 2210, 42, "jpg", Some(&smaller));
        let new_target =
            photo_release_target("https://github.com/o/r", 2210, 42, "jpg", Some(variant));
        assert_ne!(old_target.url, new_target.url);
        let cache = Path::new("cache");
        assert_ne!(
            image_cache_path(cache, 42, "jpg", Some(&smaller)),
            image_cache_path(cache, 42, "jpg", Some(variant))
        );
        assert_ne!(
            image_cache_path(cache, 42, "jpg", None),
            image_cache_path(cache, 42, "jpg", Some(variant))
        );
        let mut record = legacy_photo_record(selected.declared_bytes);
        assert!(!record.matches_download(&selected));
        record.photo_variant = Some(smaller);
        assert!(!record.matches_download(&selected));
        record.photo_variant = Some(variant.clone());
        record.asset = new_target.asset.clone();
        assert!(record.matches_download(&selected));
        assert_eq!(
            record.target("https://github.com/o/r").unwrap().url,
            new_target.url
        );
        record.photo_variant.as_mut().unwrap().kind = "../../bad".into();
        assert!(record.target("https://github.com/o/r").is_none());
    }

    /// Exercise production selection, cache lookup, staging, reuse and fallback
    /// with an offline client. Any attempted Telegram request fails this test.
    #[tokio::test]
    async fn archive_upgrades_same_size_legacy_photo_and_reuses_the_new_rendition() {
        let dir =
            std::env::temp_dir().join(format!("tg2zola-photo-rendition-{}", std::process::id()));
        let cache = dir.join("cache");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&cache).unwrap();
        let mut media = photo_resolution_fixture();
        let sizes = fixture_photo_sizes(&mut media);
        let tl::enums::PhotoSize::Size(small) = &mut sizes[0] else {
            unreachable!()
        };
        small.size = 45_000;
        // Ordering must not let the same-sized smaller rendition be reused.
        sizes.reverse();
        let selected = image_download(&media).unwrap();
        let old_cache = image_cache_path(&cache, 42, "jpg", None);
        std::fs::write(&old_cache, vec![1; 45_000]).unwrap();
        let new_cache = image_cache_path(&cache, 42, "jpg", selected.photo_variant.as_ref());
        let expected = vec![2; 45_000];
        std::fs::write(&new_cache, &expected).unwrap();
        let pool = SenderPool::new(Arc::new(TlSession::new()), 1);
        let client = Client::new(&pool);
        drop(pool); // No runner, credentials or network access.
        let mut releases = BTreeMap::from([(2210, legacy_photo_record(45_000))]);
        let mut dirty = false;
        let mut budget = 1;
        let archived = archive_image(
            &client,
            &media,
            &dir,
            &cache,
            Some("https://github.com/o/r"),
            &mut releases,
            &mut dirty,
            &mut budget,
            2210,
            42,
            "jpg",
            None,
        )
        .await
        .unwrap();
        let ArchivedImage::Release(url) = archived else {
            panic!("expected Release photo")
        };
        assert!(url.ends_with("/telegram-image-2210-42-y-875x552-45000.jpg"));
        let record = releases.get(&2210).unwrap();
        assert_eq!(
            std::fs::read(
                dir.join(IMAGE_RELEASE_STAGING)
                    .join(&record.tag)
                    .join(&record.asset)
            )
            .unwrap(),
            expected
        );
        assert_eq!(std::fs::read(&old_cache).unwrap(), vec![1; 45_000]);
        assert_eq!(record.photo_variant, selected.photo_variant);
        assert!(dirty);
        assert_eq!(budget, 0);

        // A confirmed rendition is reused even after the download budget ends.
        dirty = false;
        let reused = archive_image(
            &client,
            &media,
            &dir,
            &cache,
            Some("https://github.com/o/r"),
            &mut releases,
            &mut dirty,
            &mut budget,
            2210,
            42,
            "jpg",
            None,
        )
        .await
        .unwrap();
        assert!(matches!(reused, ArchivedImage::Release(reused_url) if reused_url == url));
        assert!(!dirty);

        // Persisted rendition URLs remain usable without live Telegram access.
        releases.get_mut(&2210).unwrap().source = Some(ReleasedImageSource::Photo {
            web_key: "web-key".into(),
        });
        write_pending_image_release_manifest(&dir, "channel", &releases).unwrap();
        std::fs::rename(
            dir.join(IMAGE_RELEASE_PENDING),
            dir.join(IMAGE_RELEASE_MANIFEST),
        )
        .unwrap();
        let record = releases.get(&2210).unwrap();
        std::fs::write(
            dir.join(IMAGE_RELEASE_INVENTORY),
            format!("{}\t{}\t{}\n", record.tag, record.asset, record.bytes),
        )
        .unwrap();
        let loaded = load_image_release_manifest(&dir, "channel");
        let record = loaded.get(&2210).unwrap();
        let mut web = vec![Media::Photo {
            url: "https://cdn.example/preview.jpg".into(),
            key: Some("web-key".into()),
        }];
        assert!(apply_released_image(
            &mut web,
            record,
            record.target("https://github.com/o/r").unwrap()
        ));
        assert!(matches!(&web[0], Media::ReleasePhoto { url: fallback } if fallback == &url));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn forward_header(
        from_id: Option<tl::enums::Peer>,
        channel_post: Option<i32>,
    ) -> tl::enums::MessageFwdHeader {
        tl::enums::MessageFwdHeader::Header(tl::types::MessageFwdHeader {
            imported: false,
            saved_out: false,
            from_id,
            from_name: None,
            date: 0,
            channel_post,
            post_author: None,
            saved_from_peer: None,
            saved_from_msg_id: None,
            saved_from_id: None,
            saved_from_name: None,
            saved_date: None,
            psa_type: None,
        })
    }

    #[test]
    fn extracts_forwarded_channel_message() {
        let header = forward_header(
            Some(tl::enums::Peer::Channel(tl::types::PeerChannel {
                channel_id: 42,
            })),
            Some(534),
        );
        assert_eq!(forwarded_channel_post(header), Some((42, 534)));
        assert_eq!(
            telegram_post_url("@durov", 534).as_deref(),
            Some("https://t.me/durov/534")
        );
        assert_eq!(telegram_post_id("https://t.me/durov/534"), Some(534));
        assert_eq!(telegram_post_id("https://t.me/durov"), None);
    }

    #[test]
    fn forward_without_public_channel_post_stays_unlinked() {
        let user = forward_header(
            Some(tl::enums::Peer::User(tl::types::PeerUser { user_id: 42 })),
            None,
        );
        assert_eq!(forwarded_channel_post(user), None);
        assert_eq!(telegram_post_url("", 534), None);
        assert_eq!(telegram_post_url("durov", 0), None);
    }

    #[test]
    fn forward_url_lookup_targets_merged_forwarded_message_id() {
        let html = r#"
            <div class="tgme_widget_message_wrap">
              <div class="tgme_widget_message js-widget_message" data-post="chan/2301">
                <a class="tgme_widget_message_owner_name">My Channel</a>
                <div class="tgme_widget_message_text"><a href="?q=%23animal">#animal</a></div>
                <div class="tgme_widget_message_date"><time datetime="2026-11-28T22:04:24+00:00"></time></div>
              </div>
            </div>
            <div class="tgme_widget_message_wrap">
              <div class="tgme_widget_message js-widget_message" data-post="chan/2302">
                <a class="tgme_widget_message_owner_name">My Channel</a>
                <span class="tgme_widget_message_forwarded_from_name">нейрофуррятина</span>
                <div class="tgme_widget_message_text">hello</div>
                <div class="tgme_widget_message_date"><time datetime="2026-11-28T22:04:24+00:00"></time></div>
              </div>
            </div>
        "#;
        let (msgs, _) = crate::parse::parse_page(html, "chan").unwrap();
        let mut posts = crate::group::group(msgs, 1);
        assert_eq!(posts.len(), 1);
        let post = &mut posts[0];
        assert_eq!(post.primary_id, 2301);
        assert_eq!(post.forwarded_from_id, Some(2302));
        assert!(!needs_forward_url(post, 2301));
        assert!(needs_forward_url(post, 2302));

        // Once resolved to a concrete Telegram post URL, no further lookup is needed.
        post.forwarded_from.as_mut().unwrap().url = Some("https://t.me/neurofurry/1112".into());
        assert!(!needs_forward_url(post, 2302));

        // Fallback to primary_id when forwarded_from_id is unset.
        post.forwarded_from.as_mut().unwrap().url = None;
        post.forwarded_from_id = None;
        assert!(needs_forward_url(post, 2301));
        assert!(!needs_forward_url(post, 2302));
    }

    #[test]
    fn attachment_filename_matching_collapses_whitespace() {
        assert!(same_filename(
            "F 1-75-0012 0003.jpg",
            "F 1-75-0012  0003.jpg"
        ));
        assert!(!same_filename("0003.jpg", "0005.jpg"));
    }

    #[test]
    fn generic_mime_png_document_is_still_an_inline_image() {
        assert_eq!(
            image_document_ext("application/octet-stream", "image_2026-07-01_07-36-10.png"),
            Some("png")
        );
        assert_eq!(
            image_document_ext("application/octet-stream", "archive.zip"),
            None
        );
    }

    #[test]
    fn original_photos_default_on_with_explicit_opt_out() {
        for value in [
            None,
            Some(""),
            Some("1"),
            Some("true"),
            Some("yes"),
            Some("on"),
            Some("unexpected"),
        ] {
            assert!(photos_enabled(value), "{value:?} should enable originals");
        }
        for value in [
            Some("0"),
            Some("false"),
            Some(" false "),
            Some("no"),
            Some("off"),
        ] {
            assert!(!photos_enabled(value), "{value:?} should disable originals");
        }
    }

    #[tokio::test]
    async fn exact_image_download_recovers_a_file_smaller_than_one_chunk() {
        let path = std::env::temp_dir().join(format!(
            "tg2zola-small-exact-image-download-{}",
            std::process::id()
        ));
        let expected = (0..91_732)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&path, []).unwrap();
        let fetched = expected.clone();
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fetch_attempts = Arc::clone(&attempts);

        complete_exact_image_download(&path, expected.len() as u64, move |offset, limit| {
            let start = offset as usize;
            let end = start + limit;
            let chunk = if fetch_attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Vec::new()
            } else {
                fetched[start..end].to_vec()
            };
            async move { Ok(chunk) }
        })
        .await
        .unwrap();

        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn exact_image_download_recovers_a_partial_final_chunk() {
        let path = std::env::temp_dir().join(format!(
            "tg2zola-partial-exact-image-download-{}",
            std::process::id()
        ));
        let expected = (0..714_554)
            .map(|index| (index % 241) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&path, &expected[..IMAGE_DOWNLOAD_CHUNK_BYTES]).unwrap();
        let fetched = expected.clone();

        complete_exact_image_download(&path, expected.len() as u64, move |offset, limit| {
            let start = offset as usize;
            let end = start + limit;
            let chunk = fetched[start..end].to_vec();
            async move { Ok(chunk) }
        })
        .await
        .unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), expected);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn exact_image_download_creates_post_1879_sized_file_from_zero() {
        let path = std::env::temp_dir().join(format!(
            "tg2zola-post-1879-exact-image-download-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let declared_bytes = 16_967_122_u64;
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let fetch_requests = Arc::clone(&requests);

        complete_exact_image_download(&path, declared_bytes, move |offset, logical_bytes| {
            fetch_requests.lock().unwrap().push((offset, logical_bytes));
            let chunk = (0..logical_bytes)
                .map(|index| ((offset + index as u64) % 251) as u8)
                .collect();
            async move { Ok(chunk) }
        })
        .await
        .unwrap();

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 33);
        assert_eq!(requests[0], (0, IMAGE_DOWNLOAD_CHUNK_BYTES));
        assert_eq!(
            requests[32],
            (16_777_216, declared_bytes as usize - 16_777_216)
        );
        let downloaded = std::fs::read(&path).unwrap();
        assert_eq!(downloaded.len(), declared_bytes as usize);
        assert!(downloaded
            .iter()
            .enumerate()
            .all(|(index, byte)| *byte == (index % 251) as u8));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn exact_image_download_shrinks_and_aligns_the_final_wire_request() {
        assert_eq!(image_download_wire_limit(1), 4_096);
        assert_eq!(image_download_wire_limit(18_298), 20_480);
        assert_eq!(image_download_wire_limit(91_732), 94_208);
        assert_eq!(image_download_wire_limit(190_266), 192_512);
        assert_eq!(image_download_wire_limit(236_678), 237_568);
        assert_eq!(
            image_download_wire_limit(IMAGE_DOWNLOAD_CHUNK_BYTES),
            IMAGE_DOWNLOAD_CHUNK_BYTES as i32
        );
    }

    #[test]
    fn exact_media_download_handles_documents_and_stickers() {
        let make_doc = |id: i64, mime: &str, size: i64, dc_id: i32, attrs| {
            TlMedia::from_raw(tl::enums::MessageMedia::Document(
                tl::types::MessageMediaDocument {
                    nopremium: false,
                    spoiler: false,
                    video: false,
                    round: false,
                    voice: false,
                    document: Some(
                        tl::types::Document {
                            id,
                            access_hash: 1,
                            file_reference: vec![1, 2, 3],
                            date: 0,
                            mime_type: mime.into(),
                            size,
                            thumbs: None,
                            video_thumbs: None,
                            dc_id,
                            attributes: attrs,
                        }
                        .into(),
                    ),
                    alt_documents: None,
                    video_cover: None,
                    video_timestamp: None,
                    ttl_seconds: None,
                },
            ))
            .unwrap()
        };

        let video = make_doc(2630, "video/mp4", 9_673_862, 2, vec![]);
        let video_dl = exact_media_download(&video).unwrap();
        assert_eq!(video_dl.dc_id, 2);
        assert_eq!(video_dl.declared_bytes, 9_673_862);
        assert!(video_dl.photo_variant.is_none());

        let sticker = make_doc(
            2273,
            "image/webp",
            18_298,
            4,
            vec![tl::types::DocumentAttributeSticker {
                mask: false,
                alt: "😀".into(),
                stickerset: tl::enums::InputStickerSet::Empty,
                mask_coords: None,
            }
            .into()],
        );
        assert!(matches!(sticker, TlMedia::Sticker(_)));
        let sticker_dl = exact_media_download(&sticker).unwrap();
        assert_eq!(sticker_dl.dc_id, 4);
        assert_eq!(sticker_dl.declared_bytes, 18_298);
        assert!(sticker_dl.photo_variant.is_none());
    }

    #[tokio::test]
    async fn exact_media_download_completes_comment_2630_and_sub_chunk_sizes() {
        for declared_bytes in [9_673_862_u64, 18_298_u64] {
            let path = std::env::temp_dir().join(format!(
                "tg2zola-comment-media-{declared_bytes}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&path);
            let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
            let fetch_requests = Arc::clone(&requests);

            complete_exact_image_download(&path, declared_bytes, move |offset, logical_bytes| {
                fetch_requests.lock().unwrap().push((
                    offset,
                    logical_bytes,
                    image_download_wire_limit(logical_bytes),
                ));
                let chunk = (0..logical_bytes)
                    .map(|index| ((offset + index as u64) % 251) as u8)
                    .collect();
                async move { Ok(chunk) }
            })
            .await
            .unwrap();

            let reqs = requests.lock().unwrap();
            if declared_bytes == 9_673_862 {
                assert_eq!(reqs.len(), 19);
                assert_eq!(reqs[18], (9_437_184, 236_678, 237_568));
            } else {
                assert_eq!(reqs.len(), 1);
                assert_eq!(reqs[0], (0, 18_298, 20_480));
            }
            let downloaded = std::fs::read(&path).unwrap();
            assert_eq!(downloaded.len(), declared_bytes as usize);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn image_release_targets_are_sharded_and_immutable() {
        let low = image_release_target("https://github.com/o/r", 499, 9001, "jpg");
        let next = image_release_target("https://github.com/o/r", 500, 9002, "png");

        assert_eq!(low.tag, "images-0000");
        assert_eq!(low.asset, "telegram-image-499-9001.jpg");
        assert_eq!(
            low.url,
            "https://github.com/o/r/releases/download/images-0000/telegram-image-499-9001.jpg"
        );
        assert_eq!(next.tag, "images-0500");
        assert_eq!(next.asset, "telegram-image-500-9002.png");
    }

    #[test]
    fn only_release_images_use_the_strict_two_gibibyte_limit() {
        assert!(release_image_size_allowed(MAX_FILE_BYTES - 1));
        assert!(!release_image_size_allowed(MAX_FILE_BYTES));
        assert!(local_file_size_allowed(MAX_FILE_BYTES));
        assert!(!local_file_size_allowed(MAX_FILE_BYTES + 1));
    }

    #[test]
    fn release_manifest_reuses_only_the_same_telegram_media() {
        let target = image_release_target("https://github.com/o/r", 1367, 42, "jpg");
        let record = ReleasedImage {
            message_id: 1367,
            media_id: 42,
            declared_bytes: 123,
            tag: target.tag.clone(),
            asset: target.asset.clone(),
            bytes: 123,
            source: Some(ReleasedImageSource::Photo {
                web_key: "photo-key".into(),
            }),
            photo_variant: None,
        };

        assert!(record.matches(42, &target));
        assert!(!record.matches(43, &target));
        let replacement = image_release_target("https://github.com/o/r", 1367, 43, "jpg");
        assert!(!record.matches(42, &replacement));
    }

    #[test]
    fn image_release_manifest_round_trips_and_counts_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "tg2zola-image-release-manifest-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut images = BTreeMap::new();
        let target = image_release_target("https://github.com/o/r", 1367, 42, "jpg");
        images.insert(
            1367,
            ReleasedImage {
                message_id: 1367,
                media_id: 42,
                declared_bytes: 123,
                tag: target.tag.clone(),
                asset: target.asset.clone(),
                bytes: 456,
                source: Some(ReleasedImageSource::Photo {
                    web_key: "photo-key".into(),
                }),
                photo_variant: None,
            },
        );

        write_pending_image_release_manifest(&dir, "channel", &images).unwrap();
        assert_eq!(released_image_bytes(&dir), 456);
        std::fs::rename(
            dir.join(IMAGE_RELEASE_PENDING),
            dir.join(IMAGE_RELEASE_MANIFEST),
        )
        .unwrap();
        assert!(load_image_release_manifest(&dir, "channel").is_empty());
        assert_eq!(released_image_bytes(&dir), 0);
        std::fs::write(
            dir.join(IMAGE_RELEASE_INVENTORY),
            format!("{}\t{}\t456\n", target.tag, target.asset),
        )
        .unwrap();
        let loaded = load_image_release_manifest(&dir, "channel");
        assert_eq!(loaded.get(&1367).unwrap().media_id, 42);
        assert_eq!(released_image_bytes(&dir), 456);
        assert!(load_image_release_manifest(&dir, "other").is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fallback_replaces_only_exact_web_sources_and_never_appends() {
        let photo_target = image_release_target("https://github.com/o/r", 1367, 42, "jpg");
        let photo = ReleasedImage {
            message_id: 1367,
            media_id: 42,
            declared_bytes: 123,
            tag: photo_target.tag.clone(),
            asset: photo_target.asset.clone(),
            bytes: 123,
            source: Some(ReleasedImageSource::Photo {
                web_key: "kept-photo".into(),
            }),
            photo_variant: None,
        };
        let document_target = image_release_target("https://github.com/o/r", 1368, 43, "png");
        let document = ReleasedImage {
            message_id: 1368,
            media_id: 43,
            declared_bytes: 124,
            tag: document_target.tag.clone(),
            asset: document_target.asset.clone(),
            bytes: 124,
            source: Some(ReleasedImageSource::Document {
                filename: "pasted image.png".into(),
            }),
            photo_variant: None,
        };
        let mut media = vec![
            Media::Photo {
                url: "https://cdn.example/replaced.jpg".into(),
                key: Some("replacement-photo".into()),
            },
            Media::Photo {
                url: "https://cdn.example/kept.jpg".into(),
                key: Some("kept-photo".into()),
            },
            Media::DocumentRef {
                filename: "pasted image.png".into(),
                message_id: Some(1369),
            },
            Media::DocumentRef {
                filename: "pasted image.png".into(),
                message_id: Some(1368),
            },
        ];

        assert!(apply_released_image(&mut media, &photo, photo_target));
        assert!(apply_released_image(&mut media, &document, document_target));
        assert!(
            matches!(&media[0], Media::Photo { key: Some(key), .. } if key == "replacement-photo")
        );
        assert!(matches!(&media[1], Media::ReleasePhoto { .. }));
        assert!(matches!(
            &media[2],
            Media::DocumentRef {
                filename,
                message_id: Some(1369)
            } if filename == "pasted image.png"
        ));
        assert!(matches!(&media[3], Media::ReleasePhoto { .. }));

        let mut renamed_document = vec![Media::DocumentRef {
            filename: "pasted  image.png".into(),
            message_id: Some(1368),
        }];
        let target = image_release_target("https://github.com/o/r", 1368, 43, "png");
        assert!(!apply_released_image(
            &mut renamed_document,
            &document,
            target
        ));

        let mut absent = Vec::new();
        let target = image_release_target("https://github.com/o/r", 1367, 42, "jpg");
        assert!(!apply_released_image(&mut absent, &photo, target));
        assert!(
            absent.is_empty(),
            "fallback must not resurrect removed media"
        );
    }

    #[test]
    fn deferred_album_slots_do_not_shift_release_images() {
        let target = image_release_target("https://github.com/o/r", 12, 42, "jpg");
        let mut releases = BTreeMap::from([(
            12,
            ReleasedImage {
                message_id: 12,
                media_id: 42,
                declared_bytes: 123,
                tag: target.tag,
                asset: target.asset,
                bytes: 123,
                source: None,
                photo_variant: None,
            },
        )]);
        let mut media = vec![
            Media::Photo {
                url: "https://cdn.example/a.jpg".into(),
                key: Some("a".into()),
            },
            Media::Photo {
                url: "https://cdn.example/b.jpg".into(),
                key: Some("b".into()),
            },
            Media::Photo {
                url: "https://cdn.example/c.jpg".into(),
                key: Some("c".into()),
            },
        ];
        let mut dirty = false;

        apply_photo_archives(
            &mut media,
            vec![
                (13, ArchivedImage::Deferred),
                (12, ArchivedImage::Release("https://release/b.jpg".into())),
                (11, ArchivedImage::Deferred),
            ],
            &mut releases,
            &mut dirty,
        );

        assert!(matches!(&media[0], Media::Photo { key: Some(key), .. } if key == "a"));
        assert!(matches!(&media[1], Media::ReleasePhoto { url } if url.ends_with("/b.jpg")));
        assert!(matches!(&media[2], Media::Photo { key: Some(key), .. } if key == "c"));
        assert_eq!(
            releases.get(&12).unwrap().source,
            Some(ReleasedImageSource::Photo {
                web_key: "b".into()
            })
        );
        assert!(dirty);
    }

    #[test]
    fn capped_backfill_skips_intervening_messages_until_group_is_complete() {
        let mut drain = CappedPostDrain::after_message(&[1787, 1797], 1797)
            .expect("the lower grouped ID remains after the cap is reached");

        assert_eq!(drain.action(1796), CappedBackfillAction::Skip);
        assert_eq!(drain.action(1790), CappedBackfillAction::Skip);
        assert_eq!(drain.action(1787), CappedBackfillAction::ProcessThenStop);
        assert_eq!(drain.action(1786), CappedBackfillAction::Stop);
    }

    #[test]
    fn duplicate_document_names_follow_linked_message_ids() {
        let mut media = vec![
            Media::DocumentRef {
                filename: "image.png".into(),
                message_id: Some(12),
            },
            Media::DocumentRef {
                filename: "image.png".into(),
                message_id: Some(11),
            },
        ];

        apply_document_archives(
            &mut media,
            vec![
                (
                    12,
                    "image.png".into(),
                    ArchivedImage::Release("https://release/newer.png".into()),
                ),
                (
                    11,
                    "image.png".into(),
                    ArchivedImage::Release("https://release/older.png".into()),
                ),
            ],
        );

        assert!(matches!(&media[0], Media::ReleasePhoto { url } if url.ends_with("/newer.png")));
        assert!(matches!(&media[1], Media::ReleasePhoto { url } if url.ends_with("/older.png")));
    }

    #[test]
    fn confirmed_pinterest_widget_skips_only_its_single_hidden_photo() {
        assert!(pinterest_photo_is_hidden(true, false, true, true, false, 1));
        assert!(!pinterest_photo_is_hidden(true, true, true, true, false, 1));
        assert!(!pinterest_photo_is_hidden(
            true, false, true, false, false, 1
        ));
        assert!(!pinterest_photo_is_hidden(true, false, true, true, true, 1));
        assert!(!pinterest_photo_is_hidden(
            true, false, true, true, false, 2
        ));
    }

    fn video_test_post(id: u64, media: Vec<Media>) -> Post {
        use chrono::TimeZone;
        Post {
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
    fn confirmed_released_video_requires_exact_size_extension_and_slot() {
        let base = "https://github.com/o/r/releases/download/media";
        let inv = BTreeMap::from([
            ("2295-01.mp4".into(), 18_459_966),
            ("1406-02.mov".into(), 7_510_630),
            ("500-01.mp4".into(), 1_000),
            ("500-02.mp4".into(), 2_000),
        ]);

        let p2295 = video_test_post(
            2295,
            vec![Media::VideoPoster {
                poster: None,
                duration: Some("1:19".into()),
            }],
        );
        assert_eq!(
            confirmed_released_video(&p2295, 0, "mp4", 18_459_966, base, &inv),
            Some((
                1,
                ArchivedVideo::Release {
                    url: format!("{base}/2295-01.mp4"),
                    filename: "2295-01.mp4".into(),
                    bytes: 18_459_966,
                }
            ))
        );
        // Byte-length mismatch (e.g. edited post with replaced video) must re-download.
        assert_eq!(
            confirmed_released_video(&p2295, 0, "mp4", 18_459_967, base, &inv),
            None
        );
        // Extension mismatch must re-download.
        assert_eq!(
            confirmed_released_video(&p2295, 0, "mov", 18_459_966, base, &inv),
            None
        );

        // Video after photo uses slot 2.
        let p1406 = video_test_post(
            1406,
            vec![
                Media::Photo {
                    url: "https://cdn/p.jpg".into(),
                    key: None,
                },
                Media::VideoPoster {
                    poster: None,
                    duration: None,
                },
            ],
        );
        assert_eq!(
            confirmed_released_video(&p1406, 0, "mov", 7_510_630, base, &inv).map(|(slot, _)| slot),
            Some(2)
        );

        // Two poster videos walked in descending ID order map seen 0 → slot 2, seen 1 → slot 1.
        let p500 = video_test_post(
            500,
            vec![
                Media::VideoPoster {
                    poster: None,
                    duration: None,
                },
                Media::VideoPoster {
                    poster: None,
                    duration: None,
                },
            ],
        );
        assert_eq!(
            confirmed_released_video(&p500, 0, "mp4", 2_000, base, &inv).map(|(slot, _)| slot),
            Some(2)
        );
        assert_eq!(
            confirmed_released_video(&p500, 1, "mp4", 1_000, base, &inv).map(|(slot, _)| slot),
            Some(1)
        );

        // Mixed web Video + VideoPoster is rejected to avoid slot ambiguity.
        let mixed = video_test_post(
            500,
            vec![
                Media::Video {
                    url: "https://cdn/v.mp4".into(),
                },
                Media::VideoPoster {
                    poster: None,
                    duration: None,
                },
            ],
        );
        assert_eq!(
            confirmed_released_video(&mixed, 0, "mp4", 2_000, base, &inv),
            None
        );

        // Preceding audio DocumentRef may be removed by audio_for, shifting slots → rejected.
        let with_audio = video_test_post(
            1406,
            vec![
                Media::DocumentRef {
                    filename: "track.mp3".into(),
                    message_id: None,
                },
                Media::VideoPoster {
                    poster: None,
                    duration: None,
                },
            ],
        );
        assert_eq!(
            confirmed_released_video(&with_audio, 0, "mov", 7_510_630, base, &inv),
            None
        );
    }

    #[test]
    fn apply_video_archives_keeps_slot_alignment_when_interrupted_or_mixed() {
        let mut interrupted = vec![
            Media::VideoPoster {
                poster: None,
                duration: None,
            },
            Media::VideoPoster {
                poster: None,
                duration: None,
            },
        ];
        // Only the second video (slot 2) was seen before an interrupted walk.
        apply_video_archives(
            &mut interrupted,
            vec![(
                501,
                Some(2),
                ArchivedVideo::Release {
                    url: "https://release/500-02.mp4".into(),
                    filename: "500-02.mp4".into(),
                    bytes: 2_000,
                },
            )],
        );
        assert!(matches!(&interrupted[0], Media::VideoPoster { .. }));
        assert!(matches!(
            &interrupted[1],
            Media::ReleaseVideo { filename, bytes, .. }
                if filename == "500-02.mp4" && *bytes == 2_000
        ));

        // Mixed: slot 2 reused from Release, slot 1 freshly downloaded locally.
        let mut mixed = vec![
            Media::VideoPoster {
                poster: None,
                duration: None,
            },
            Media::VideoPoster {
                poster: None,
                duration: None,
            },
        ];
        apply_video_archives(
            &mut mixed,
            vec![
                (
                    501,
                    Some(2),
                    ArchivedVideo::Release {
                        url: "https://release/500-02.mp4".into(),
                        filename: "500-02.mp4".into(),
                        bytes: 2_000,
                    },
                ),
                (
                    500,
                    None,
                    ArchivedVideo::Local(PathBuf::from("/tmp/500.mp4")),
                ),
            ],
        );
        assert!(matches!(
            &mixed[0],
            Media::LocalVideo { path } if path == Path::new("/tmp/500.mp4")
        ));
        assert!(matches!(
            &mixed[1],
            Media::ReleaseVideo { filename, .. } if filename == "500-02.mp4"
        ));
    }

    #[tokio::test]
    async fn discussion_timeout_or_flood_wait_never_discards_media_enrichment() {
        struct FakeEnrich {
            posts: Vec<Post>,
            media_result: Option<Result<bool>>,
            discussion_result: std::sync::Mutex<Option<Result<()>>>,
            order: std::sync::Mutex<Vec<&'static str>>,
        }

        impl EnrichPhases for FakeEnrich {
            async fn enrich_media(&mut self) -> Result<bool> {
                self.order.lock().unwrap().push("media");
                let res = self.media_result.take().unwrap();
                if res.is_ok() {
                    if let Some(post) = self.posts.first_mut() {
                        if let Some(first) = post.media.first_mut() {
                            *first = Media::LocalVideo {
                                path: PathBuf::from("/tmp/2295.mp4"),
                            };
                        }
                    }
                }
                res
            }

            async fn sync_discussions(&self) -> Result<()> {
                self.order.lock().unwrap().push("discussions");
                if let Some(post) = self.posts.first() {
                    if let Some(first) = post.media.first() {
                        assert!(matches!(first, Media::LocalVideo { .. }));
                    }
                }
                self.discussion_result.lock().unwrap().take().unwrap()
            }
        }

        let timeout_err = tokio::time::timeout(Duration::ZERO, std::future::pending::<()>())
            .await
            .unwrap_err();
        let flood_err = anyhow::Error::from(grammers_mtsender::InvocationError::Rpc(
            grammers_mtsender::RpcError::from(tl::types::RpcError {
                error_code: 420,
                error_message: "FLOOD_WAIT_18".into(),
            }),
        ));

        for discussion_err in [
            anyhow::Error::from(timeout_err).context("discussion fetch timed out"),
            flood_err,
        ] {
            let mut fake = FakeEnrich {
                posts: vec![video_test_post(
                    2295,
                    vec![Media::VideoPoster {
                        poster: Some("https://cdn/01.jpg".into()),
                        duration: Some("1:19".into()),
                    }],
                )],
                media_result: Some(Ok(false)),
                discussion_result: std::sync::Mutex::new(Some(Err(discussion_err))),
                order: std::sync::Mutex::new(Vec::new()),
            };
            let mut synced = false;
            run_enrich_phases(&mut fake, true, &mut synced)
                .await
                .expect("discussion failure must not abort media enrichment");

            assert_eq!(*fake.order.lock().unwrap(), vec!["media", "discussions"]);
            assert!(synced);
            assert!(matches!(
                &fake.posts[0].media[0],
                Media::LocalVideo { path } if path == Path::new("/tmp/2295.mp4")
            ));
        }

        // An interrupted media walk preserves collected media and skips discussions.
        let mut interrupted = FakeEnrich {
            posts: vec![video_test_post(2295, vec![])],
            media_result: Some(Ok(true)),
            discussion_result: std::sync::Mutex::new(Some(Ok(()))),
            order: std::sync::Mutex::new(Vec::new()),
        };
        let mut synced = false;
        run_enrich_phases(&mut interrupted, true, &mut synced)
            .await
            .unwrap();
        assert_eq!(*interrupted.order.lock().unwrap(), vec!["media"]);
        assert!(!synced);

        // Disabled discussions skips discussion sync even after a clean media walk.
        let mut disabled = FakeEnrich {
            posts: vec![video_test_post(2295, vec![])],
            media_result: Some(Ok(false)),
            discussion_result: std::sync::Mutex::new(Some(Ok(()))),
            order: std::sync::Mutex::new(Vec::new()),
        };
        let mut synced = false;
        run_enrich_phases(&mut disabled, false, &mut synced)
            .await
            .unwrap();
        assert_eq!(*disabled.order.lock().unwrap(), vec!["media"]);
        assert!(!synced);

        // A media-phase error propagates without running discussions.
        let mut failed_media = FakeEnrich {
            posts: vec![video_test_post(2295, vec![])],
            media_result: Some(Err(anyhow!("media error"))),
            discussion_result: std::sync::Mutex::new(Some(Ok(()))),
            order: std::sync::Mutex::new(Vec::new()),
        };
        let mut synced = false;
        assert!(run_enrich_phases(&mut failed_media, true, &mut synced)
            .await
            .is_err());
        assert_eq!(*failed_media.order.lock().unwrap(), vec!["media"]);
        assert!(!synced);
    }
}
