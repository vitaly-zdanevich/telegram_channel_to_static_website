//! Last complete snapshots of public channel-post discussions. This small JSON
//! file lives outside the published tree but inside the `blog` branch backup;
//! older successfully committed text remains in Git when a snapshot changes.

use anyhow::{Context, Result};
use scraper::{ElementRef, Html, Node};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::model::Post;

/// Relative path inside the Zola site directory where locally archived comment
/// media files live (`site/static/comment-media/` -> published at `/comment-media/`).
pub const COMMENT_MEDIA_DIR: &str = "static/comment-media";

/// Escape arbitrary Telegram text for both HTML text and quoted attributes.
pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&#39;")
        .replace('"', "&quot;")
}

/// Only passive public links are allowed inside archived comment content.
pub fn safe_link(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| matches!(url.scheme(), "http" | "https" | "mailto"))
}

/// Where an archived comment media file is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentMediaStorage {
    /// Stored locally in `site/static/comment-media/<file>`.
    Local,
    /// Offloaded to the repository's `media` GitHub Release (staged in
    /// `site/.video-releases/<file>` before upload).
    Release,
}

fn default_local_storage() -> CommentMediaStorage {
    CommentMediaStorage::Local
}

fn is_local_storage(storage: &CommentMediaStorage) -> bool {
    *storage == CommentMediaStorage::Local
}

/// Which backend archived (or evaluated) a comment media item, so a web-only
/// sync pass never downgrades higher-quality media already archived by MTProto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentMediaSource {
    Web,
    Mtproto,
}

/// One media attachment on a discussion comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommentMedia {
    Photo {
        file: String,
        #[serde(
            default = "default_local_storage",
            skip_serializing_if = "is_local_storage"
        )]
        storage: CommentMediaStorage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<CommentMediaSource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        web_key: Option<String>,
    },
    Sticker {
        file: String,
        #[serde(
            default = "default_local_storage",
            skip_serializing_if = "is_local_storage"
        )]
        storage: CommentMediaStorage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<CommentMediaSource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        web_key: Option<String>,
    },
    Video {
        file: String,
        #[serde(
            default = "default_local_storage",
            skip_serializing_if = "is_local_storage"
        )]
        storage: CommentMediaStorage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<CommentMediaSource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<u64>,
    },
    /// Poster-only video (e.g. too large for Telegram's public web embed).
    VideoPoster {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration: Option<String>,
    },
    Audio {
        file: String,
        #[serde(
            default = "default_local_storage",
            skip_serializing_if = "is_local_storage"
        )]
        storage: CommentMediaStorage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<CommentMediaSource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<u64>,
    },
    Document {
        file: String,
        name: String,
        #[serde(
            default = "default_local_storage",
            skip_serializing_if = "is_local_storage"
        )]
        storage: CommentMediaStorage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<CommentMediaSource>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<u64>,
    },
    /// Media present on Telegram that could not be archived (poll, contact,
    /// location, animated `.tgs` sticker, >2 GiB file, web-only non-downloadable
    /// file, or permanent download error).
    Unarchived {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<CommentMediaSource>,
    },
}

impl CommentMedia {
    /// Stored filename, when this item references a local or Release file.
    pub fn file(&self) -> Option<&str> {
        match self {
            Self::Photo { file, .. }
            | Self::Sticker { file, .. }
            | Self::Video { file, .. }
            | Self::Audio { file, .. }
            | Self::Document { file, .. } => Some(file.as_str()),
            Self::VideoPoster { file, .. } => file.as_deref(),
            Self::Unarchived { .. } => None,
        }
    }

    /// Storage tier for items that reference a file.
    pub fn storage(&self) -> Option<CommentMediaStorage> {
        match self {
            Self::Photo { storage, .. }
            | Self::Sticker { storage, .. }
            | Self::Video { storage, .. }
            | Self::Audio { storage, .. }
            | Self::Document { storage, .. } => Some(*storage),
            Self::VideoPoster { file: Some(_), .. } => Some(CommentMediaStorage::Local),
            Self::VideoPoster { file: None, .. } | Self::Unarchived { .. } => None,
        }
    }

    /// Backend that produced this item, if known.
    pub fn source(&self) -> Option<CommentMediaSource> {
        match self {
            Self::Photo { source, .. }
            | Self::Sticker { source, .. }
            | Self::Video { source, .. }
            | Self::Audio { source, .. }
            | Self::Document { source, .. }
            | Self::Unarchived { source, .. } => *source,
            Self::VideoPoster { .. } => Some(CommentMediaSource::Web),
        }
    }

    /// Recorded byte size, if known.
    pub fn bytes(&self) -> Option<u64> {
        match self {
            Self::Photo { bytes, .. }
            | Self::Sticker { bytes, .. }
            | Self::Video { bytes, .. }
            | Self::Audio { bytes, .. }
            | Self::Document { bytes, .. } => *bytes,
            Self::VideoPoster { .. } | Self::Unarchived { .. } => None,
        }
    }

    /// True when this item holds an archived media asset (not a poster-only or
    /// unarchived fallback).
    pub fn is_archived(&self) -> bool {
        matches!(
            self,
            Self::Photo { .. }
                | Self::Sticker { .. }
                | Self::Video { .. }
                | Self::Audio { .. }
                | Self::Document { .. }
        )
    }
}

/// Validate a single path-safe ASCII filename for comment media (no path
/// separators, traversal, whitespace, quotes, or hidden dot-prefixes).
pub fn safe_media_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn sanitize_ext(ext: &str) -> String {
    let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if !ext.is_empty()
        && ext.len() <= 12
        && !ext.starts_with('.')
        && !ext.ends_with('.')
        && !ext.contains("..")
        && ext.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
    {
        ext
    } else {
        "bin".to_owned()
    }
}

/// Deterministic ASCII filename for an archived comment media attachment.
pub fn comment_media_filename(peer_id: i64, comment_id: i32, slot: usize, ext: &str) -> String {
    format!(
        "comment-{}-{}-{slot:02}.{}",
        peer_id.unsigned_abs(),
        comment_id.unsigned_abs(),
        sanitize_ext(ext)
    )
}

/// Deterministic ASCII filename for a comment video poster thumbnail.
pub fn comment_poster_filename(peer_id: i64, comment_id: i32, slot: usize, ext: &str) -> String {
    format!(
        "comment-{}-{}-{slot:02}-poster.{}",
        peer_id.unsigned_abs(),
        comment_id.unsigned_abs(),
        sanitize_ext(ext)
    )
}

/// On-disk path for a locally archived comment media file.
pub fn local_media_path(site: &Path, file: &str) -> PathBuf {
    site.join(COMMENT_MEDIA_DIR).join(file)
}

/// On-disk staging path for a Release-backed comment media file.
pub fn release_staging_path(site: &Path, file: &str) -> PathBuf {
    site.join(".video-releases").join(file)
}

/// Check whether a Release-backed comment asset is available (either non-empty
/// in `.video-releases/` staging or confirmed in the `media` Release inventory).
/// Returns the confirmed byte count when available.
pub fn release_file_available(
    site: &Path,
    file: &str,
    video_release_base: Option<&str>,
    media_releases: &BTreeMap<String, u64>,
) -> Option<u64> {
    video_release_base?;
    if !safe_media_filename(file) {
        return None;
    }
    let staged = release_staging_path(site, file);
    match std::fs::metadata(&staged) {
        Ok(meta) => (meta.is_file() && meta.len() > 0).then_some(meta.len()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            media_releases.get(file).copied().filter(|&b| b > 0)
        }
        Err(_) => None,
    }
}

/// True when the backing file for a `CommentMedia` item is present on disk (for
/// `Local`) or staged/confirmed in the `media` Release (for `Release`).
pub fn media_file_available(
    site: &Path,
    item: &CommentMedia,
    video_release_base: Option<&str>,
    media_releases: &BTreeMap<String, u64>,
) -> bool {
    let (Some(file), Some(storage)) = (item.file(), item.storage()) else {
        return false;
    };
    if !safe_media_filename(file) {
        return false;
    }
    match storage {
        CommentMediaStorage::Local => local_media_path(site, file)
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0),
        CommentMediaStorage::Release => {
            release_file_available(site, file, video_release_base, media_releases).is_some()
        }
    }
}

/// Comment text, reply metadata, ownership, and archived media attachments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: i32,
    pub author: String,
    /// RFC 3339 publication timestamp in UTC.
    pub date: String,
    /// Untrusted Telegram entity HTML, sanitized again at the rendering boundary.
    pub body_html: String,
    pub reply_to: Option<i32>,
    pub has_media: bool,
    /// Archived (or explicitly unarchivable) media attachments on this comment.
    /// Empty when `has_media == false` or on legacy snapshots created before
    /// comment media archiving existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<CommentMedia>,
    /// True when posted by the broadcast channel or linked discussion-group
    /// admin (anonymous group admin or posting as the channel/group). `None`
    /// only on legacy v1 snapshots created before ownership tracking existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_channel: Option<bool>,
}

/// Hashtag extraction result for a single comment's HTML body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentTags {
    /// Distinct hashtags in order of appearance, without the leading `#`.
    pub tags: Vec<String>,
    /// True when the comment body has at least one hashtag and contains nothing
    /// else besides hashtags, whitespace, and inline/line-break formatting.
    pub tags_only: bool,
}

impl Comment {
    /// Whether this comment was posted by the broadcast channel or its linked
    /// discussion-group admin. Legacy snapshots (`by_channel == None`) recorded
    /// anonymous group-admin comments (`from_id == None`) as `"Unknown author"`.
    pub fn is_by_channel(&self) -> bool {
        match self.by_channel {
            Some(by_channel) => by_channel,
            None => self.author == "Unknown author",
        }
    }

    /// True when this is a channel/admin comment whose body contains only
    /// hashtags (no prose, links, quotes, spoilers, or media attachments).
    pub fn is_tags_only_owner_comment(&self) -> bool {
        self.is_by_channel() && !self.has_media && extract_hashtags(&self.body_html).tags_only
    }
}

fn is_tag_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_hashtag_href(href: &str) -> bool {
    href.starts_with("?q=")
        || href.contains("q=%23")
        || (href.contains("/s/") && href.contains("%23"))
}

fn push_unique(tags: &mut Vec<String>, tag: &str) {
    if !tags.iter().any(|existing| existing == tag) {
        tags.push(tag.to_owned());
    }
}

/// Scan a single text node for Telegram-style `#hashtag` tokens while tracking
/// whether any non-hashtag, non-whitespace content is present.
fn scan_text_hashtags(
    text: &str,
    prev_char: &mut Option<char>,
    tags: &mut Vec<String>,
    has_other: &mut bool,
) {
    let mut iter = text.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if ch.is_whitespace() {
            *prev_char = Some(ch);
            continue;
        }
        if ch == '#' && prev_char.is_none_or(|p| !is_tag_char(p)) {
            let after_hash = idx + ch.len_utf8();
            let mut end = after_hash;
            let mut last = None;
            while let Some(&(next_idx, next_ch)) = iter.peek() {
                if is_tag_char(next_ch) {
                    iter.next();
                    end = next_idx + next_ch.len_utf8();
                    last = Some(next_ch);
                } else {
                    break;
                }
            }
            let candidate = &text[after_hash..end];
            if !candidate.is_empty() && candidate.chars().any(char::is_alphabetic) {
                push_unique(tags, candidate);
                // Consume optional Telegram channel-scoped suffix `#tag@channel`.
                if let Some(&(_, '@')) = iter.peek() {
                    let mut clone = iter.clone();
                    clone.next();
                    let mut suffix_last = None;
                    while let Some(&(_, u_ch)) = clone.peek() {
                        if u_ch.is_ascii_alphanumeric() || u_ch == '_' {
                            clone.next();
                            suffix_last = Some(u_ch);
                        } else {
                            break;
                        }
                    }
                    if let Some(sl) = suffix_last {
                        iter = clone;
                        *prev_char = Some(sl);
                        continue;
                    }
                }
                *prev_char = last;
                continue;
            }
            *has_other = true;
            *prev_char = last.or(Some(ch));
            continue;
        }
        *has_other = true;
        *prev_char = Some(ch);
    }
}

fn walk_hashtags(
    element: ElementRef<'_>,
    prev_char: &mut Option<char>,
    tags: &mut Vec<String>,
    has_other: &mut bool,
) {
    for node in element.children() {
        match node.value() {
            Node::Text(text) => scan_text_hashtags(text, prev_char, tags, has_other),
            Node::Element(_) => {
                let child = ElementRef::wrap(node).unwrap();
                let name = child.value().name();
                match name {
                    "script" | "style" | "svg" | "math" | "iframe" | "object" | "embed"
                    | "template" => {
                        // Drop active/unsafe containers completely (matches sanitizer).
                    }
                    "code" | "pre" | "blockquote" | "details" | "summary" => {
                        // Never lift hashtags out of code, quotes, or spoilers,
                        // and never treat comments containing them as tags-only.
                        *has_other = true;
                        *prev_char = Some(' ');
                    }
                    "span" if child.value().attr("class") == Some("tg-spoiler") => {
                        *has_other = true;
                        *prev_char = Some(' ');
                    }
                    "a" => {
                        let href = child.value().attr("href").unwrap_or("");
                        if is_hashtag_href(href) {
                            let text = child.text().collect::<String>();
                            let tag = text.trim().trim_start_matches('#').trim();
                            if !tag.is_empty()
                                && tag.chars().all(is_tag_char)
                                && tag.chars().any(char::is_alphabetic)
                            {
                                push_unique(tags, tag);
                                *prev_char = tag.chars().last();
                            } else {
                                *has_other = true;
                                *prev_char = Some(' ');
                            }
                        } else {
                            // External/regular links carry non-tag content and may
                            // contain URL fragments like `#L13` that are not tags.
                            *has_other = true;
                            *prev_char = Some(' ');
                        }
                    }
                    "br" => {
                        *prev_char = Some('\n');
                    }
                    "p" => {
                        *prev_char = Some('\n');
                        walk_hashtags(child, prev_char, tags, has_other);
                        *prev_char = Some('\n');
                    }
                    _ => {
                        walk_hashtags(child, prev_char, tags, has_other);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Extract hashtags from comment HTML and determine whether the comment body
/// consists solely of hashtags (ignoring whitespace and simple inline markup).
pub fn extract_hashtags(body_html: &str) -> CommentTags {
    let fragment = Html::parse_fragment(body_html);
    let mut prev_char = None;
    let mut tags = Vec::new();
    let mut has_other = false;
    walk_hashtags(
        fragment.root_element(),
        &mut prev_char,
        &mut tags,
        &mut has_other,
    );
    let tags_only = !tags.is_empty() && !has_other;
    CommentTags { tags, tags_only }
}

/// Distinct hashtags written in channel/admin comments across a post's threads.
pub fn owner_tags(threads: &[Discussion]) -> Vec<String> {
    let mut tags = Vec::new();
    for thread in threads {
        for comment in &thread.comments {
            if comment.is_by_channel() {
                for tag in extract_hashtags(&comment.body_html).tags {
                    push_unique(&mut tags, &tag);
                }
            }
        }
    }
    tags
}

/// Promote hashtags from channel/admin comments into each post's `tags` and
/// `comment_tags` (without duplicating tags the post already carries).
pub fn promote_owner_tags(posts: &mut [Post], archive: &Archive) {
    for post in posts {
        let Some(threads) = archive.posts.get(&post.primary_id) else {
            continue;
        };
        for tag in owner_tags(threads) {
            if !post.tags.iter().any(|existing| existing == &tag) {
                post.tags.push(tag.clone());
                post.comment_tags.push(tag);
            }
        }
    }
}

/// Comments that should remain visible when rendering a thread (hiding
/// tags-only channel/admin comments whose tags were promoted to the post).
pub fn visible_comments(thread: &Discussion) -> Vec<&Comment> {
    thread
        .comments
        .iter()
        .filter(|comment| !comment.is_tags_only_owner_comment())
        .collect()
}

/// True when any comment in these cached threads predates `by_channel` tracking.
#[cfg(test)]
pub fn is_legacy_thread(threads: &[Discussion]) -> bool {
    threads
        .iter()
        .any(|thread| thread.comments.iter().any(|c| c.by_channel.is_none()))
}

/// True when a cached thread should be prioritized for re-syncing ahead of
/// ordinary backlog rotation:
/// - legacy comments missing `by_channel` ownership metadata,
/// - when `download_media` is enabled: legacy `has_media` comments without
///   `media` entries, archived files missing from disk/Release inventory, or
///   (on MTProto runs) web-only `Unarchived` / `VideoPoster` placeholders that
///   MTProto can upgrade.
#[allow(clippy::too_many_arguments)]
pub fn thread_needs_refresh(
    threads: &[Discussion],
    site: &Path,
    download_media: bool,
    mtproto: bool,
    want_videos: bool,
    video_release_base: Option<&str>,
    media_releases: &BTreeMap<String, u64>,
) -> bool {
    threads.iter().any(|thread| {
        thread.comments.iter().any(|c| {
            if c.by_channel.is_none() {
                return true;
            }
            if !download_media {
                return false;
            }
            if c.has_media && c.media.is_empty() {
                return true;
            }
            c.media.iter().any(|item| match item {
                CommentMedia::Unarchived { source, .. } => {
                    mtproto && *source == Some(CommentMediaSource::Web)
                }
                CommentMedia::VideoPoster { file, .. } => {
                    (mtproto && want_videos)
                        || file.is_some()
                            && !media_file_available(site, item, video_release_base, media_releases)
                }
                _ => !media_file_available(site, item, video_release_base, media_releases),
            })
        })
    })
}

/// Collect previously cached comments for `post_id` keyed by `(peer_id, comment_id)`.
pub fn previous_comments(archive: &Archive, post_id: u64) -> BTreeMap<(i64, i32), Comment> {
    let mut out = BTreeMap::new();
    if let Some(threads) = archive.posts.get(&post_id) {
        for thread in threads {
            for comment in &thread.comments {
                out.insert((thread.peer_id, comment.id), comment.clone());
            }
        }
    }
    out
}

/// Remove orphaned files in `site/static/comment-media/` that are no longer
/// referenced by any comment in `archive` (e.g. deleted/edited comments, deleted
/// posts, or disabled discussions).
pub fn prune_media(site: &Path, archive: &Archive) -> Result<usize> {
    let dir = site.join(COMMENT_MEDIA_DIR);
    if !dir.exists() {
        return Ok(0);
    }
    let keep: HashSet<&str> = archive
        .posts
        .values()
        .flat_map(|threads| threads.iter())
        .flat_map(|thread| thread.comments.iter())
        .flat_map(|comment| comment.media.iter())
        .filter(|item| item.storage() == Some(CommentMediaStorage::Local))
        .filter_map(CommentMedia::file)
        .filter(|file| safe_media_filename(file))
        .collect();
    let mut removed = 0usize;
    let mut remaining = 0usize;
    for entry in std::fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let keep_entry = path.is_file() && name.to_str().is_some_and(|n| keep.contains(n));
        if keep_entry {
            remaining += 1;
        } else if path.is_file() {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            removed += 1;
        } else if path.is_dir() {
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("removing {}", path.display()))?;
            removed += 1;
        }
    }
    if remaining == 0 {
        let _ = std::fs::remove_dir(&dir);
    }
    Ok(removed)
}

/// A resolved discussion root. Message IDs are unique only within `peer_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discussion {
    pub peer_id: i64,
    pub root_id: i32,
    /// Original public channel message used for Telegram comment deep links.
    pub post_id: u64,
    pub comments: Vec<Comment>,
}

/// Channel-scoped snapshots keyed by the generated post's primary message ID.
/// No fetch timestamps; a cursor lets bounded syncs revisit every old thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    pub version: u8,
    pub channel: String,
    pub posts: BTreeMap<u64, Vec<Discussion>>,
    /// Resume a bounded sync here, wrapping around after the oldest backlog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_post_id: Option<u64>,
    /// Highest post ID checked so far, so newly published posts are prioritized
    /// ahead of older backlog rotation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_post_id: Option<u64>,
}

impl Archive {
    /// Start a channel-scoped archive, including when discussions are disabled.
    pub fn empty(channel: &str) -> Self {
        Self {
            version: 1,
            channel: channel.to_owned(),
            posts: BTreeMap::new(),
            next_post_id: None,
            newest_post_id: None,
        }
    }

    /// Missing snapshots are expected on the first build; other errors must not
    /// be mistaken for an empty successful fetch and overwrite the backup.
    pub fn load(site: &Path, channel: &str) -> Result<Self> {
        let path = site.join(".discussions.json");
        let raw = match std::fs::read(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::empty(channel))
            }
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        let archive: Self =
            serde_json::from_slice(&raw).with_context(|| format!("parsing {}", path.display()))?;
        anyhow::ensure!(
            archive.version == 1,
            "unsupported discussion snapshot version {}",
            archive.version
        );
        anyhow::ensure!(
            archive.channel == channel,
            "discussion snapshot belongs to another channel"
        );
        Ok(archive)
    }

    /// Replace the snapshot atomically so a failed write leaves the old copy.
    pub fn save(&self, site: &Path) -> Result<()> {
        std::fs::create_dir_all(site)?;
        let path = site.join(".discussions.json");
        let temporary = site.join(".discussions.json.tmp");
        let mut raw = serde_json::to_vec_pretty(self)?;
        raw.push(b'\n');
        std::fs::write(&temporary, raw)
            .with_context(|| format!("writing {}", temporary.display()))?;
        std::fs::rename(&temporary, &path)
            .with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exercise persisted snapshots, including edits/deletions and load errors.
    #[test]
    fn snapshots_round_trip_and_reject_other_channels_or_invalid_data() {
        let site = std::env::temp_dir().join(format!("tg2zola-discussions-{}", std::process::id()));
        std::fs::create_dir_all(&site).unwrap();
        let mut archive = Archive::empty("example");
        archive.posts.insert(
            42,
            vec![Discussion {
                peer_id: 123,
                root_id: 7,
                post_id: 42,
                comments: vec![Comment {
                    id: 8,
                    author: "Alice".into(),
                    date: "2026-10-12T12:00:00Z".into(),
                    body_html: "First version".into(),
                    reply_to: None,
                    has_media: false,
                    media: vec![],
                    by_channel: Some(false),
                }],
            }],
        );
        archive.save(&site).unwrap();
        assert_eq!(Archive::load(&site, "example").unwrap(), archive);
        assert!(Archive::load(&site, "another_channel").is_err());

        archive.posts.get_mut(&42).unwrap()[0].comments[0].body_html = "Edited".into();
        archive.save(&site).unwrap();
        assert_eq!(Archive::load(&site, "example").unwrap(), archive);
        archive.posts.get_mut(&42).unwrap()[0].comments.clear();
        archive.save(&site).unwrap();
        assert_eq!(Archive::load(&site, "example").unwrap(), archive);

        std::fs::write(site.join(".discussions.json"), "{broken").unwrap();
        assert!(Archive::load(&site, "example").is_err());
        std::fs::remove_file(site.join(".discussions.json")).unwrap();
        assert_eq!(
            Archive::load(&site, "example").unwrap(),
            Archive::empty("example")
        );
        std::fs::remove_dir_all(site).unwrap();
    }

    #[test]
    fn extracts_hashtags_and_identifies_tags_only_bodies() {
        let pure = extract_hashtags("#game<br>#counter_strike\n#warcraft3");
        assert_eq!(pure.tags, vec!["game", "counter_strike", "warcraft3"]);
        assert!(pure.tags_only);

        let formatted = extract_hashtags("<b>#music</b> <i>#нагенерыши</i>");
        assert_eq!(formatted.tags, vec!["music", "нагенерыши"]);
        assert!(formatted.tags_only);

        let scoped = extract_hashtags("#game@vitaly_zdanevich_chan");
        assert_eq!(scoped.tags, vec!["game"]);
        assert!(scoped.tags_only);

        let with_prose =
            extract_hashtags("CityInfo was faster... and it is.\n\n#yandex\n#yandex_map");
        assert_eq!(with_prose.tags, vec!["yandex", "yandex_map"]);
        assert!(!with_prose.tags_only);

        let with_quote_and_link = extract_hashtags(
            "#music\n#tema_kresta\n<blockquote>#ignored_quote</blockquote>\n<a href='https://example.test/#L13'>https://example.test/#L13</a>",
        );
        assert_eq!(with_quote_and_link.tags, vec!["music", "tema_kresta"]);
        assert!(!with_quote_and_link.tags_only);

        let with_entities_and_code = extract_hashtags(
            "I&#39;ve tried C# and #123 and <code>#include</code> and <pre>#define</pre>",
        );
        assert!(with_entities_and_code.tags.is_empty());
        assert!(!with_entities_and_code.tags_only);

        let with_punctuation = extract_hashtags("#game?");
        assert_eq!(with_punctuation.tags, vec!["game"]);
        assert!(!with_punctuation.tags_only);
    }

    #[test]
    fn owner_tags_and_visibility_respect_channel_ownership_and_legacy_snapshots() {
        let mk = |id: i32, author: &str, body: &str, has_media: bool, by_channel: Option<bool>| {
            Comment {
                id,
                author: author.into(),
                date: "2026-11-04T06:06:28+00:00".into(),
                body_html: body.into(),
                reply_to: None,
                has_media,
                media: vec![],
                by_channel,
            }
        };
        let thread = Discussion {
            peer_id: 2033173701,
            root_id: 10,
            post_id: 2200,
            comments: vec![
                // Explicit owner, tags-only -> promoted + hidden.
                mk(1, "Channel Chat", "#game\n#warcraft3", false, Some(true)),
                // Explicit owner, tags + media -> promoted + visible.
                mk(2, "Channel Chat", "#video_game", true, Some(true)),
                // Explicit owner, prose + tags -> promoted + visible.
                mk(3, "Channel Chat", "Great mod #cs", false, Some(true)),
                // Non-owner, tags-only -> NOT promoted + visible.
                mk(4, "Reader", "#spam", false, Some(false)),
                // Non-owner with Unknown author -> NOT promoted + visible.
                mk(5, "Unknown author", "#also_spam", false, Some(false)),
                // Legacy v1 anonymous-admin snapshot (`by_channel: None`, `"Unknown author"`).
                mk(6, "Unknown author", "#legacy_tag", false, None),
                // Legacy v1 named reader (`by_channel: None`).
                mk(7, "Mrtko", "#reader_legacy", false, None),
            ],
        };
        assert_eq!(
            owner_tags(std::slice::from_ref(&thread)),
            vec!["game", "warcraft3", "video_game", "cs", "legacy_tag"]
        );
        let visible_ids: Vec<i32> = visible_comments(&thread).iter().map(|c| c.id).collect();
        assert_eq!(visible_ids, vec![2, 3, 4, 5, 7]);
        assert!(is_legacy_thread(&[thread]));
    }

    #[test]
    fn comment_media_round_trips_and_loads_legacy_snapshots_without_media_field() {
        let legacy_json = r#"{
            "version": 1,
            "channel": "demo",
            "posts": {
                "2175": [{
                    "peer_id": 2033173701,
                    "root_id": 2629,
                    "post_id": 2175,
                    "comments": [{
                        "id": 2630,
                        "author": "Chat",
                        "date": "2026-09-21T09:29:45+00:00",
                        "body_html": "text",
                        "reply_to": 2629,
                        "has_media": true,
                        "by_channel": true
                    }]
                }]
            }
        }"#;
        let archive: Archive = serde_json::from_str(legacy_json).unwrap();
        let comment = &archive.posts[&2175][0].comments[0];
        assert!(comment.has_media);
        assert!(comment.media.is_empty());

        let rich = CommentMedia::Video {
            file: "comment-2033173701-2630-01.mp4".into(),
            storage: CommentMediaStorage::Release,
            source: Some(CommentMediaSource::Web),
            media_id: Some(99),
            bytes: Some(12345),
        };
        let encoded = serde_json::to_string(&rich).unwrap();
        let decoded: CommentMedia = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, rich);
    }

    #[test]
    fn safe_media_filename_rejects_traversal_and_unsafe_characters() {
        assert!(safe_media_filename("comment-2033173701-2630-01.mp4"));
        assert!(safe_media_filename("comment-77-12-01.tar.xz"));
        for bad in [
            "",
            ".hidden",
            "../evil.jpg",
            "a/b.jpg",
            r"a\b.jpg",
            "foo..bar.jpg",
            "a b.jpg",
            "a\"onerror=1.jpg",
            "a'b.jpg",
        ] {
            assert!(!safe_media_filename(bad), "unexpectedly accepted: {bad}");
        }
        assert_eq!(
            comment_media_filename(77, 12, 1, "TAR.XZ"),
            "comment-77-12-01.tar.xz"
        );
        assert_eq!(
            comment_media_filename(77, 12, 2, "../bad"),
            "comment-77-12-02.bin"
        );
        assert_eq!(
            comment_poster_filename(77, 12, 1, "jpg"),
            "comment-77-12-01-poster.jpg"
        );
    }

    #[test]
    fn prune_media_keeps_referenced_local_files_and_removes_orphans() {
        let site = std::env::temp_dir().join(format!("tg2zola-prune-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&site);
        let dir = site.join(COMMENT_MEDIA_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("comment-77-12-01.jpg"), b"keep").unwrap();
        std::fs::write(dir.join("comment-77-13-01-poster.jpg"), b"keep-poster").unwrap();
        std::fs::write(dir.join("comment-77-99-01.jpg"), b"orphan").unwrap();
        std::fs::write(dir.join("comment-77-12-01.jpg.part"), b"partial").unwrap();

        let mut archive = Archive::empty("demo");
        archive.posts.insert(
            1,
            vec![Discussion {
                peer_id: 77,
                root_id: 10,
                post_id: 1,
                comments: vec![
                    Comment {
                        id: 12,
                        author: "A".into(),
                        date: "2026-10-12T12:00:00+00:00".into(),
                        body_html: String::new(),
                        reply_to: Some(10),
                        has_media: true,
                        media: vec![CommentMedia::Photo {
                            file: "comment-77-12-01.jpg".into(),
                            storage: CommentMediaStorage::Local,
                            source: Some(CommentMediaSource::Web),
                            media_id: None,
                            bytes: Some(4),
                            web_key: None,
                        }],
                        by_channel: Some(false),
                    },
                    Comment {
                        id: 13,
                        author: "B".into(),
                        date: "2026-10-12T12:01:00+00:00".into(),
                        body_html: String::new(),
                        reply_to: Some(10),
                        has_media: true,
                        media: vec![CommentMedia::VideoPoster {
                            file: Some("comment-77-13-01-poster.jpg".into()),
                            duration: Some("0:22".into()),
                        }],
                        by_channel: Some(false),
                    },
                ],
            }],
        );

        assert_eq!(prune_media(&site, &archive).unwrap(), 2);
        assert!(dir.join("comment-77-12-01.jpg").is_file());
        assert!(dir.join("comment-77-13-01-poster.jpg").is_file());
        assert!(!dir.join("comment-77-99-01.jpg").exists());
        assert!(!dir.join("comment-77-12-01.jpg.part").exists());

        // Emptying archive removes the directory completely.
        assert_eq!(prune_media(&site, &Archive::empty("demo")).unwrap(), 2);
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&site);
    }

    #[test]
    fn thread_needs_refresh_detects_legacy_missing_and_mtproto_upgrades() {
        let site =
            std::env::temp_dir().join(format!("tg2zola-refresh-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&site);
        let dir = site.join(COMMENT_MEDIA_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("comment-77-12-01.jpg"), b"img").unwrap();
        let inv = BTreeMap::from([("comment-77-14-01.mp4".to_string(), 999u64)]);
        let mk_thread = |has_media: bool, media: Vec<CommentMedia>| {
            vec![Discussion {
                peer_id: 77,
                root_id: 10,
                post_id: 1,
                comments: vec![Comment {
                    id: 12,
                    author: "A".into(),
                    date: "2026-10-12T12:00:00+00:00".into(),
                    body_html: String::new(),
                    reply_to: Some(10),
                    has_media,
                    media,
                    by_channel: Some(false),
                }],
            }]
        };

        // Legacy has_media with empty media -> refresh when download_media is on, not when off.
        let legacy = mk_thread(true, vec![]);
        assert!(thread_needs_refresh(
            &legacy, &site, true, false, true, None, &inv
        ));
        assert!(!thread_needs_refresh(
            &legacy, &site, false, false, true, None, &inv
        ));

        // Present local photo -> no refresh needed.
        let present = mk_thread(
            true,
            vec![CommentMedia::Photo {
                file: "comment-77-12-01.jpg".into(),
                storage: CommentMediaStorage::Local,
                source: Some(CommentMediaSource::Web),
                media_id: None,
                bytes: Some(3),
                web_key: None,
            }],
        );
        assert!(!thread_needs_refresh(
            &present, &site, true, false, true, None, &inv
        ));

        // Missing local photo -> refresh needed.
        let missing = mk_thread(
            true,
            vec![CommentMedia::Photo {
                file: "comment-77-12-99.jpg".into(),
                storage: CommentMediaStorage::Local,
                source: Some(CommentMediaSource::Web),
                media_id: None,
                bytes: Some(3),
                web_key: None,
            }],
        );
        assert!(thread_needs_refresh(
            &missing, &site, true, false, true, None, &inv
        ));

        // Confirmed Release video -> no refresh needed when release base is active.
        let released = mk_thread(
            true,
            vec![CommentMedia::Video {
                file: "comment-77-14-01.mp4".into(),
                storage: CommentMediaStorage::Release,
                source: Some(CommentMediaSource::Web),
                media_id: None,
                bytes: Some(999),
            }],
        );
        assert!(!thread_needs_refresh(
            &released,
            &site,
            true,
            false,
            true,
            Some("https://github.com/o/r/releases/download/media"),
            &inv
        ));
        assert!(thread_needs_refresh(
            &released, &site, true, false, true, None, &inv
        ));

        // Web unarchived -> web doesn't loop, MTProto upgrades once; MTProto unarchived never loops.
        let web_unarchived = mk_thread(
            true,
            vec![CommentMedia::Unarchived {
                label: Some("song.mp3".into()),
                source: Some(CommentMediaSource::Web),
            }],
        );
        assert!(!thread_needs_refresh(
            &web_unarchived,
            &site,
            true,
            false,
            true,
            None,
            &inv
        ));
        assert!(thread_needs_refresh(
            &web_unarchived,
            &site,
            true,
            true,
            true,
            None,
            &inv
        ));

        let mtproto_unarchived = mk_thread(
            true,
            vec![CommentMedia::Unarchived {
                label: None,
                source: Some(CommentMediaSource::Mtproto),
            }],
        );
        assert!(!thread_needs_refresh(
            &mtproto_unarchived,
            &site,
            true,
            true,
            true,
            None,
            &inv
        ));

        let _ = std::fs::remove_dir_all(&site);
    }
}
