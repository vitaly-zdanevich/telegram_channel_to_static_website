//! Public web-embed fetcher for Telegram channel-post discussions.
//!
//! Fetches comments without MTProto credentials from Telegram's public
//! `https://t.me/<channel>/<id>?embed=1&discussion=1` widget, paginating older
//! comments via the widget's public `loadComments` endpoint when needed.
//! Complete snapshots are persisted to `site/.discussions.json` in the exact
//! same schema used by the optional MTProto discussion fetcher.

use anyhow::{bail, Context, Result};
use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::{Client, StatusCode};
use scraper::{ElementRef, Html, Node, Selector};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;
use url::Url;

use crate::config::Settings;
use crate::discussions::{
    comment_media_filename, comment_poster_filename, escape_html, local_media_path,
    media_file_available, previous_comments, release_file_available, release_staging_path,
    safe_link, thread_needs_refresh, Archive, Comment, CommentMedia, CommentMediaSource,
    CommentMediaStorage, Discussion,
};
use crate::media::{
    download_media_bounded, ext_from_url, find_released_comment_video,
    load_media_release_inventory, tar_xz_ext, video_release_base, want_videos,
    BoundedDownloadError,
};
use crate::model::Post;

const MAX_POSTS_PER_RUN: usize = 100;
const MAX_PAGES_PER_THREAD: usize = 50;
const MAX_CONSECUTIVE_UNAVAILABLE: usize = 10;
const DEADLINE_SECS: u64 = 180;
const REQUEST_TIMEOUT_SECS: u64 = 15;
const COMMENT_MEDIA_TIMEOUT_SECS: u64 = 60;
const DEFAULT_DELAY_MS: u64 = 150;
const COMMENTS_LIMIT: usize = 100;

static S_FORM: Lazy<Selector> = Lazy::new(|| Selector::parse("form.js-new_message_form").unwrap());
static S_INPUT: Lazy<Selector> = Lazy::new(|| Selector::parse("input[name]").unwrap());
static S_NO_MESSAGES: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tme_no_messages_found").unwrap());
static S_MESSAGE: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tgme_widget_message[data-post-id]").unwrap());
static S_DATA_POST: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tgme_widget_message[data-post]").unwrap());
static S_MORE_BEFORE: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".js-messages_more[data-before]").unwrap());
static S_AUTHOR_NAME: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tgme_widget_message_author_name").unwrap());
static S_TIME: Lazy<Selector> = Lazy::new(|| Selector::parse("time[datetime]").unwrap());
static S_SCRIPT: Lazy<Selector> = Lazy::new(|| Selector::parse("script").unwrap());
static S_VIDEO_TAG: Lazy<Selector> = Lazy::new(|| Selector::parse("video").unwrap());
static S_VIDEO_THUMB: Lazy<Selector> = Lazy::new(|| {
    Selector::parse(".tgme_widget_message_video_thumb, .tgme_widget_message_roundvideo_thumb")
        .unwrap()
});
static S_VIDEO_DUR: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".message_video_duration").unwrap());
static S_AUDIO_TAG: Lazy<Selector> = Lazy::new(|| Selector::parse("audio").unwrap());
static S_VOICE: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tgme_widget_message_voice").unwrap());
static S_DOC_TITLE: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tgme_widget_message_document_title").unwrap());
static S_DOC_EXTRA: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tgme_widget_message_document_extra").unwrap());
static S_DOC_AUDIO_ICON: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tgme_widget_message_document_icon.audio").unwrap());
static S_STICKER: Lazy<Selector> =
    Lazy::new(|| Selector::parse(".tgme_widget_message_sticker").unwrap());
static S_IMG: Lazy<Selector> = Lazy::new(|| Selector::parse("img").unwrap());

static API_URL_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r#""api_url"\s*:\s*"([^"]+)""#).unwrap());
static BG_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"background-image\s*:\s*url\(['\x22]?(?P<u>[^'\x22)]+)['\x22]?\)").unwrap()
});

const MEDIA_CLASSES: &[&str] = &[
    "tgme_widget_message_grouped_wrap",
    "tgme_widget_message_photo_wrap",
    "tgme_widget_message_video_player",
    "tgme_widget_message_roundvideo_player",
    "tgme_widget_message_voice_player",
    "tgme_widget_message_document_wrap",
    "tgme_widget_message_sticker_wrap",
    "tgme_widget_message_poll",
    "tgme_widget_message_contact_wrap",
    "tgme_widget_message_location_wrap",
];

#[derive(Debug)]
struct StopError {
    reason: String,
}

impl std::fmt::Display for StopError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for StopError {}

fn should_stop(error: &anyhow::Error) -> bool {
    error.is::<StopError>() || error.is::<tokio::time::error::Elapsed>()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WebMedia {
    Photo {
        url: String,
        key: Option<String>,
    },
    Sticker {
        url: String,
        key: Option<String>,
    },
    Video {
        url: String,
    },
    VideoPoster {
        poster: Option<String>,
        duration: Option<String>,
    },
    Audio {
        url: String,
        title: Option<String>,
    },
    Document {
        url: String,
        name: String,
    },
    Unarchived {
        label: Option<String>,
    },
}

#[derive(Debug, Clone)]
struct ParsedComment {
    id: i32,
    author: String,
    author_username: Option<String>,
    date: String,
    body_html: String,
    reply_to: Option<i32>,
    has_media: bool,
    media: Vec<WebMedia>,
}

#[derive(Debug)]
enum EmbedPage {
    Unavailable,
    Thread {
        peer_token: String,
        peer_id: i64,
        root_id: i32,
        discussion_hash: String,
        api_url: Option<String>,
        before_id: Option<i32>,
        comments: Vec<ParsedComment>,
    },
}

#[derive(Debug)]
enum PostFetch {
    Unavailable,
    Threads(Vec<Discussion>),
}

#[derive(Debug, Deserialize)]
struct LoadCommentsResponse {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    comments_html: String,
}

/// Caches verified linked discussion-group usernames per `peer_id` so each
/// discussion group is proved at most once across an entire build.
#[derive(Default)]
struct GroupVerifier {
    verified_group: HashMap<i64, String>,
    checked_negative: HashSet<(i64, String)>,
}

struct WebMediaOptions<'a> {
    site: &'a Path,
    download_media: bool,
    video_release_base: Option<&'a str>,
    media_releases: &'a BTreeMap<String, u64>,
}

/// Fetch public discussion threads via `https://t.me/<channel>/<id>?embed=1&discussion=1`
/// and persist complete snapshots into `site/.discussions.json`.
pub async fn sync(client: &Client, posts: &[Post], s: &Settings) -> Result<()> {
    let release_base = video_release_base(s);
    sync_with_base(
        client,
        posts,
        &s.site,
        &s.channel,
        "https://t.me",
        Duration::from_millis(DEFAULT_DELAY_MS),
        MAX_POSTS_PER_RUN,
        s.download_media,
        release_base.as_deref(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn sync_with_base(
    client: &Client,
    posts: &[Post],
    site: &Path,
    channel: &str,
    base_url: &str,
    delay: Duration,
    max_posts: usize,
    download_media: bool,
    video_release_base: Option<&str>,
) -> Result<()> {
    let base_url = base_url.trim_end_matches('/');
    let mut archive = Archive::load(site, channel)?;
    let original = archive.clone();
    let live: BTreeSet<u64> = posts.iter().map(|post| post.primary_id).collect();
    archive.posts.retain(|post_id, _| live.contains(post_id));

    let media_releases = video_release_base
        .map(|_| load_media_release_inventory(site))
        .unwrap_or_default();
    let media_opts = WebMediaOptions {
        site,
        download_media,
        video_release_base,
        media_releases: &media_releases,
    };

    let schedule = build_schedule(posts, &archive, &media_opts);
    let mut verifier = GroupVerifier::default();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(DEADLINE_SECS);
    let mut attempted = 0usize;
    let mut completed = 0usize;
    let mut consecutive_unavailable = 0usize;
    let mut stopped: Option<anyhow::Error> = None;

    for (post, in_rotation) in schedule {
        if attempted >= max_posts || tokio::time::Instant::now() >= deadline {
            break;
        }
        attempted += 1;
        let previous = previous_comments(&archive, post.primary_id);
        let result = fetch_post(
            client,
            base_url,
            channel,
            post,
            &previous,
            &media_opts,
            &mut verifier,
            delay,
            deadline,
        )
        .await;
        match result {
            Ok(PostFetch::Threads(threads)) => {
                consecutive_unavailable = 0;
                if threads.is_empty() {
                    archive.posts.remove(&post.primary_id);
                } else {
                    archive.posts.insert(post.primary_id, threads);
                }
                advance_cursors(&mut archive, post.primary_id, in_rotation);
                completed += 1;
            }
            Ok(PostFetch::Unavailable) => {
                consecutive_unavailable += 1;
                archive.posts.remove(&post.primary_id);
                advance_cursors(&mut archive, post.primary_id, in_rotation);
                completed += 1;
                if archive.posts.is_empty()
                    && consecutive_unavailable >= MAX_CONSECUTIVE_UNAVAILABLE
                {
                    tracing::info!(
                        "discussions (web): no linked discussion group after {consecutive_unavailable} probes; stopping"
                    );
                    break;
                }
            }
            Err(error) => {
                tracing::warn!(
                    "discussions (web): post {} kept previous snapshot: {error:#}",
                    post.primary_id
                );
                if should_stop(&error) {
                    stopped = Some(error);
                    break;
                }
                advance_cursors(&mut archive, post.primary_id, in_rotation);
            }
        }
    }

    if completed == posts.len() {
        archive.next_post_id = None;
    }

    let saved = if archive != original {
        archive.save(site)
    } else {
        Ok(())
    };
    if let Some(error) = stopped {
        if let Err(save_error) = saved {
            tracing::warn!("discussions (web): could not save completed snapshots: {save_error:#}");
        }
        return Err(error);
    }
    saved?;
    tracing::info!(
        "discussions (web): checked {completed} post discussion snapshot(s) ({attempted} attempted)"
    );
    Ok(())
}

/// Order posts for a bounded sync pass:
/// 1. Legacy cached threads whose comments predate `by_channel` tracking.
/// 2. Brand-new posts above `newest_post_id` (newest first).
/// 3. Descending rotating pass from `next_post_id` down to oldest, wrapping to newest.
///
/// The boolean indicates whether the post belongs to phase 3 (so `next_post_id`
/// only tracks backlog rotation rather than jumping on priority items).
fn build_schedule<'a>(
    posts: &'a [Post],
    archive: &Archive,
    media_opts: &WebMediaOptions<'_>,
) -> Vec<(&'a Post, bool)> {
    let mut desc: Vec<&Post> = posts.iter().collect();
    desc.sort_by_key(|post| std::cmp::Reverse(post.primary_id));

    let mut seen: HashSet<u64> = HashSet::new();
    let mut out: Vec<(&Post, bool)> = Vec::with_capacity(desc.len());

    // 1. Upgrade legacy snapshots (`by_channel == None`, unarchived legacy
    //    `has_media`, or missing local/Release files) first.
    for &post in &desc {
        if archive.posts.get(&post.primary_id).is_some_and(|threads| {
            thread_needs_refresh(
                threads,
                media_opts.site,
                media_opts.download_media,
                false,
                want_videos(),
                media_opts.video_release_base,
                media_opts.media_releases,
            )
        }) && seen.insert(post.primary_id)
        {
            out.push((post, false));
        }
    }

    // 2. Check newly published posts ahead of older backlog rotation.
    if let Some(newest) = archive.newest_post_id {
        for &post in &desc {
            if post.primary_id > newest && seen.insert(post.primary_id) {
                out.push((post, false));
            }
        }
    }

    // 3. Rotating descending pass starting at `next_post_id` (or newest).
    let mut rotation = desc;
    if let Some(next) = archive.next_post_id {
        let pivot = rotation.partition_point(|post| post.primary_id > next);
        rotation.rotate_left(pivot);
    }
    for post in rotation {
        if seen.insert(post.primary_id) {
            out.push((post, true));
        }
    }
    out
}

fn advance_cursors(archive: &mut Archive, post_id: u64, in_rotation: bool) {
    archive.newest_post_id = Some(
        archive
            .newest_post_id
            .map_or(post_id, |current| current.max(post_id)),
    );
    if in_rotation {
        archive.next_post_id = post_id.checked_sub(1);
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_post(
    client: &Client,
    base_url: &str,
    channel: &str,
    post: &Post,
    previous: &BTreeMap<(i64, i32), Comment>,
    media_opts: &WebMediaOptions<'_>,
    verifier: &mut GroupVerifier,
    delay: Duration,
    deadline: tokio::time::Instant,
) -> Result<PostFetch> {
    let mut threads: BTreeMap<(i64, i32), Discussion> = BTreeMap::new();
    let mut saw_available = false;

    for &msg_id in &post.ids {
        let url = format!(
            "{base_url}/{channel}/{msg_id}?embed=1&discussion=1&comments_limit={COMMENTS_LIMIT}"
        );
        let html = get_text(client, &url, delay, deadline).await?;
        let page = parse_embed_page(&html, base_url)?;
        let EmbedPage::Thread {
            peer_token,
            peer_id,
            root_id,
            discussion_hash,
            api_url,
            mut before_id,
            comments: initial_comments,
        } = page
        else {
            continue;
        };
        saw_available = true;

        let key = (peer_id, root_id);
        if threads.contains_key(&key) {
            continue;
        }

        let mut all_comments: BTreeMap<i32, ParsedComment> = BTreeMap::new();
        for comment in initial_comments {
            all_comments.insert(comment.id, comment);
        }

        if before_id.is_some() {
            let api = api_url.context("discussion page has older comments but no valid api_url")?;
            let mut pages = 0usize;
            while let Some(cursor) = before_id {
                pages += 1;
                anyhow::ensure!(
                    pages <= MAX_PAGES_PER_THREAD,
                    "discussion pagination exceeded {MAX_PAGES_PER_THREAD} pages"
                );
                let resp = load_more_comments(
                    client,
                    &api,
                    &peer_token,
                    root_id,
                    &discussion_hash,
                    cursor,
                    delay,
                    deadline,
                )
                .await?;
                let (older_comments, next_before) = parse_comments_fragment(&resp.comments_html);
                if let Some(next) = next_before {
                    anyhow::ensure!(
                        next > 0 && next < cursor,
                        "discussion pagination cursor did not advance ({next} >= {cursor})"
                    );
                }
                for comment in older_comments {
                    anyhow::ensure!(
                        comment.id > 0 && comment.id < cursor,
                        "discussion page overlaps cursor ({} >= {cursor})",
                        comment.id
                    );
                    all_comments.insert(comment.id, comment);
                }
                before_id = next_before;
            }
        }

        if all_comments.is_empty() {
            continue;
        }

        let mut resolved = Vec::with_capacity(all_comments.len());
        for comment in all_comments.into_values() {
            let by_channel = verify_author(
                client,
                base_url,
                channel,
                msg_id,
                peer_id,
                root_id,
                comment.author_username.as_deref(),
                verifier,
                delay,
                deadline,
            )
            .await?;
            let media = resolve_web_comment_media(
                client,
                peer_id,
                comment.id,
                &comment.media,
                previous.get(&(peer_id, comment.id)),
                media_opts,
                deadline,
            )
            .await;
            resolved.push(Comment {
                id: comment.id,
                author: comment.author,
                date: comment.date,
                body_html: comment.body_html,
                reply_to: comment.reply_to,
                has_media: comment.has_media,
                media,
                by_channel: Some(by_channel),
            });
        }

        threads.insert(
            key,
            Discussion {
                peer_id,
                root_id,
                post_id: msg_id,
                comments: resolved,
            },
        );
    }

    if !saw_available {
        return Ok(PostFetch::Unavailable);
    }
    Ok(PostFetch::Threads(threads.into_values().collect()))
}

#[allow(clippy::too_many_arguments)]
async fn verify_author(
    client: &Client,
    base_url: &str,
    channel: &str,
    post_id: u64,
    peer_id: i64,
    root_id: i32,
    author_username: Option<&str>,
    verifier: &mut GroupVerifier,
    delay: Duration,
    deadline: tokio::time::Instant,
) -> Result<bool> {
    let Some(candidate) = author_username else {
        return Ok(false);
    };
    let cand_lower = candidate.to_ascii_lowercase();
    if cand_lower == channel.to_ascii_lowercase() {
        return Ok(true);
    }
    if let Some(group) = verifier.verified_group.get(&peer_id) {
        return Ok(*group == cand_lower);
    }
    if verifier
        .checked_negative
        .contains(&(peer_id, cand_lower.clone()))
    {
        return Ok(false);
    }

    // Prove that `candidate` is the channel's linked discussion group by checking
    // its auto-forwarded root message `/{candidate}/{root_id}?embed=1`.
    let probe_url = format!("{base_url}/{cand_lower}/{root_id}?embed=1");
    let html = get_text(client, &probe_url, delay, deadline).await?;
    let verified = is_verified_discussion_root(&html, &cand_lower, root_id, channel, post_id);
    if verified {
        verifier.verified_group.insert(peer_id, cand_lower);
    } else {
        verifier.checked_negative.insert((peer_id, cand_lower));
    }
    Ok(verified)
}

/// Verify that `html` from `/{candidate}/{root_id}?embed=1` is the auto-forwarded
/// root message in the linked discussion group for `channel`/`post_id`.
fn is_verified_discussion_root(
    html: &str,
    candidate_lower: &str,
    root_id: i32,
    channel: &str,
    post_id: u64,
) -> bool {
    let doc = Html::parse_document(html);
    let expected_post = format!("{candidate_lower}/{root_id}");
    let Some(msg) = doc.select(&S_DATA_POST).find(|el| {
        el.value()
            .attr("data-post")
            .is_some_and(|post| post.eq_ignore_ascii_case(&expected_post))
    }) else {
        return false;
    };
    let Some(bubble) = direct_child_with_class(msg, "tgme_widget_message_bubble") else {
        return false;
    };
    let Some(author_div) = direct_child_with_class(bubble, "tgme_widget_message_author") else {
        return false;
    };
    let Some(href) = author_div
        .select(&S_AUTHOR_NAME)
        .next()
        .and_then(|el| el.value().attr("href"))
    else {
        return false;
    };
    matches_channel_or_post_href(href, channel, post_id)
}

fn matches_channel_or_post_href(href: &str, channel: &str, post_id: u64) -> bool {
    let Ok(url) = Url::parse(href) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(mut segments) = url.path_segments() else {
        return false;
    };
    let Some(first) = segments.next() else {
        return false;
    };
    if !first.eq_ignore_ascii_case(channel) {
        return false;
    }
    match segments.next() {
        None | Some("") => true,
        Some(second) => second == post_id.to_string() && segments.next().is_none_or(str::is_empty),
    }
}

async fn get_text(
    client: &Client,
    url: &str,
    delay: Duration,
    deadline: tokio::time::Instant,
) -> Result<String> {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let until =
        deadline.min(tokio::time::Instant::now() + Duration::from_secs(REQUEST_TIMEOUT_SECS));
    let response = tokio::time::timeout_at(until, client.get(url).send())
        .await
        .context("discussion HTTP fetch timed out")?
        .with_context(|| format!("fetching {url}"))?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(StopError {
            reason: format!("HTTP {status} from {url}"),
        }
        .into());
    }
    if !status.is_success() {
        bail!("HTTP {status} from {url}");
    }
    tokio::time::timeout_at(until, response.text())
        .await
        .context("reading discussion response body timed out")?
        .with_context(|| format!("reading {url}"))
}

#[allow(clippy::too_many_arguments)]
async fn load_more_comments(
    client: &Client,
    api_url: &str,
    peer_token: &str,
    root_id: i32,
    discussion_hash: &str,
    before_id: i32,
    delay: Duration,
    deadline: tokio::time::Instant,
) -> Result<LoadCommentsResponse> {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("method", "loadComments")
        .append_pair("peer", peer_token)
        .append_pair("top_msg_id", &root_id.to_string())
        .append_pair("discussion_hash", discussion_hash)
        .append_pair("before_id", &before_id.to_string())
        .finish();
    let until =
        deadline.min(tokio::time::Instant::now() + Duration::from_secs(REQUEST_TIMEOUT_SECS));
    let response = tokio::time::timeout_at(
        until,
        client
            .post(api_url)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header("X-Requested-With", "XMLHttpRequest")
            .body(body)
            .send(),
    )
    .await
    .context("loadComments request timed out")?
    .with_context(|| format!("posting {api_url}"))?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(StopError {
            reason: format!("HTTP {status} from {api_url}"),
        }
        .into());
    }
    if !status.is_success() {
        bail!("HTTP {status} from {api_url}");
    }
    let payload: LoadCommentsResponse = tokio::time::timeout_at(until, response.json())
        .await
        .context("reading loadComments JSON timed out")?
        .with_context(|| format!("parsing loadComments JSON from {api_url}"))?;
    if !payload.ok {
        bail!(
            "loadComments returned error: {}",
            payload.error.as_deref().unwrap_or("unknown")
        );
    }
    Ok(payload)
}

fn parse_embed_page(html: &str, base_url: &str) -> Result<EmbedPage> {
    let doc = Html::parse_document(html);
    let Some(form) = doc.select(&S_FORM).next() else {
        if doc.select(&S_NO_MESSAGES).next().is_some() {
            return Ok(EmbedPage::Unavailable);
        }
        bail!("unexpected discussion embed HTML (no discussion form)");
    };

    let mut peer_token = None;
    let mut top_msg_id = None;
    let mut discussion_hash = String::new();
    for input in form.select(&S_INPUT) {
        let name = input.value().attr("name").unwrap_or("");
        let value = input.value().attr("value").unwrap_or("");
        match name {
            "peer" if !value.is_empty() => peer_token = Some(value.to_owned()),
            "top_msg_id" if !value.is_empty() => top_msg_id = value.parse::<i32>().ok(),
            "discussion_hash" => discussion_hash = value.to_owned(),
            _ => {}
        }
    }

    let peer_token = peer_token.context("discussion form missing peer token")?;
    let peer_id = parse_peer_id(&peer_token).context("invalid discussion peer token")?;
    let root_id = top_msg_id
        .filter(|&id| id > 0)
        .context("invalid discussion top_msg_id")?;

    let api_url = extract_api_url(&doc, base_url);
    let before_id = extract_before_id(doc.root_element());
    let comments = extract_comments(doc.root_element());

    Ok(EmbedPage::Thread {
        peer_token,
        peer_id,
        root_id,
        discussion_hash,
        api_url,
        before_id,
        comments,
    })
}

fn parse_comments_fragment(html: &str) -> (Vec<ParsedComment>, Option<i32>) {
    let fragment = Html::parse_fragment(html);
    let root = fragment.root_element();
    (extract_comments(root), extract_before_id(root))
}

fn parse_peer_id(token: &str) -> Option<i64> {
    let digits = token.strip_prefix('c').unwrap_or(token).split('_').next()?;
    digits.parse::<i64>().ok().filter(|&id| id > 0)
}

fn extract_api_url(doc: &Html, base_url: &str) -> Option<String> {
    let base = Url::parse(base_url).ok()?;
    for script in doc.select(&S_SCRIPT) {
        let text = script.text().collect::<String>();
        let Some(cap) = API_URL_RE.captures(&text) else {
            continue;
        };
        let raw = cap[1].replace("\\/", "/");
        let Ok(parsed) = base.join(&raw) else {
            continue;
        };
        if parsed.scheme() == base.scheme()
            && parsed.host_str() == base.host_str()
            && parsed.port_or_known_default() == base.port_or_known_default()
        {
            return Some(parsed.to_string());
        }
    }
    None
}

fn extract_before_id(root: ElementRef<'_>) -> Option<i32> {
    root.select(&S_MORE_BEFORE)
        .next()
        .and_then(|el| el.value().attr("data-before"))
        .and_then(|val| val.parse::<i32>().ok())
        .filter(|&id| id > 0)
}

fn extract_comments(root: ElementRef<'_>) -> Vec<ParsedComment> {
    let mut comments = Vec::new();
    for msg in root.select(&S_MESSAGE) {
        let Some(id) = msg
            .value()
            .attr("data-post-id")
            .and_then(|val| val.parse::<i32>().ok())
            .filter(|&id| id > 0)
        else {
            continue;
        };
        let Some(bubble) = direct_child_with_class(msg, "tgme_widget_message_bubble") else {
            continue;
        };

        let (author, author_username) =
            direct_child_with_class(bubble, "tgme_widget_message_author")
                .and_then(|div| div.select(&S_AUTHOR_NAME).next())
                .map(|el| {
                    let text = el.text().collect::<String>();
                    let name = text.trim();
                    let author = if name.is_empty() {
                        "Deleted account".to_owned()
                    } else {
                        name.to_owned()
                    };
                    let username = el.value().attr("href").and_then(tme_username);
                    (author, username)
                })
                .unwrap_or_else(|| ("Deleted account".to_owned(), None));

        let reply_to = direct_children(bubble)
            .find(|el| {
                has_class(el, "tgme_widget_message_reply")
                    && !has_class(el, "tgme_widget_message_reply_template")
            })
            .and_then(|el| el.value().attr("data-reply-to"))
            .and_then(|val| val.parse::<i32>().ok())
            .filter(|&rid| rid > 0);

        let body_html = direct_children(bubble)
            .find(|el| {
                has_class(el, "tgme_widget_message_text") && has_class(el, "js-message_text")
            })
            .map(|el| {
                let mut out = String::new();
                serialize_embed_body(el, &mut out);
                out
            })
            .unwrap_or_default();

        let date = direct_child_with_class(bubble, "tgme_widget_message_footer")
            .and_then(|footer| footer.select(&S_TIME).next())
            .and_then(|time| time.value().attr("datetime"))
            .unwrap_or("")
            .to_owned();

        let media = extract_bubble_media(bubble);
        let has_media = !media.is_empty();

        comments.push(ParsedComment {
            id,
            author,
            author_username,
            date,
            body_html,
            reply_to,
            has_media,
            media,
        });
    }
    comments
}

fn direct_children(el: ElementRef<'_>) -> impl Iterator<Item = ElementRef<'_>> {
    el.children().filter_map(ElementRef::wrap)
}

fn has_class(el: &ElementRef<'_>, class: &str) -> bool {
    el.value().classes().any(|existing| existing == class)
}

fn direct_child_with_class<'a>(el: ElementRef<'a>, class: &str) -> Option<ElementRef<'a>> {
    direct_children(el).find(|child| has_class(child, class))
}

fn is_non_media_bubble_child(el: &ElementRef<'_>) -> bool {
    has_class(el, "tgme_widget_message_reply")
        || has_class(el, "tgme_widget_message_reply_template")
        || has_class(el, "tgme_widget_message_link_preview")
        || has_class(el, "tgme_widget_message_author")
        || has_class(el, "tgme_widget_message_text")
        || has_class(el, "tgme_widget_message_footer")
        || has_class(el, "tgme_widget_message_reactions")
}

fn extract_bubble_media(bubble: ElementRef<'_>) -> Vec<WebMedia> {
    let mut out = Vec::new();
    let mut saw_media_class = false;
    for child in direct_children(bubble) {
        if is_non_media_bubble_child(&child) {
            continue;
        }
        if subtree_has_media_class(child) {
            saw_media_class = true;
        }
        collect_media_items(child, &mut out);
    }
    if out.is_empty() && saw_media_class {
        out.push(WebMedia::Unarchived { label: None });
    }
    out
}

fn collect_media_items(el: ElementRef<'_>, out: &mut Vec<WebMedia>) {
    if has_class(&el, "tgme_widget_message_grouped_wrap") {
        let before = out.len();
        for child in direct_children(el) {
            collect_media_items(child, out);
        }
        if out.len() == before {
            out.push(WebMedia::Unarchived { label: None });
        }
        return;
    }
    if has_class(&el, "tgme_widget_message_photo_wrap") {
        match bg_url(el.value().attr("style")) {
            Some(url) => out.push(WebMedia::Photo {
                url,
                key: media_key_from_class(el.value().attr("class")),
            }),
            None => out.push(WebMedia::Unarchived { label: None }),
        }
        return;
    }
    if has_class(&el, "tgme_widget_message_video_player")
        || has_class(&el, "tgme_widget_message_roundvideo_player")
    {
        let mut seen = HashSet::new();
        let mut found_video = false;
        for video in el.select(&S_VIDEO_TAG) {
            if let Some(src) = video.value().attr("src").filter(|u| is_http_url(u)) {
                if seen.insert(src.to_owned()) {
                    out.push(WebMedia::Video {
                        url: src.to_owned(),
                    });
                    found_video = true;
                }
            }
        }
        if !found_video {
            let poster = el
                .select(&S_VIDEO_THUMB)
                .next()
                .and_then(|t| bg_url(t.value().attr("style")))
                .or_else(|| bg_url(el.value().attr("style")));
            let duration = el
                .select(&S_VIDEO_DUR)
                .next()
                .map(|d| collapse_ws(&d.text().collect::<String>()))
                .filter(|s| !s.is_empty());
            out.push(WebMedia::VideoPoster { poster, duration });
        }
        return;
    }
    if has_class(&el, "tgme_widget_message_voice_player")
        || has_class(&el, "tgme_widget_message_voice")
        || el.value().name() == "audio"
    {
        let mut seen = HashSet::new();
        let mut found_audio = false;
        if el.value().name() == "audio" {
            if let Some(src) = el.value().attr("src").filter(|u| is_http_url(u)) {
                if seen.insert(src.to_owned()) {
                    out.push(WebMedia::Audio {
                        url: src.to_owned(),
                        title: None,
                    });
                    found_audio = true;
                }
            }
        }
        for audio in el.select(&S_AUDIO_TAG) {
            if let Some(src) = audio.value().attr("src").filter(|u| is_http_url(u)) {
                if seen.insert(src.to_owned()) {
                    out.push(WebMedia::Audio {
                        url: src.to_owned(),
                        title: None,
                    });
                    found_audio = true;
                }
            }
        }
        let voice_nodes = std::iter::once(el)
            .filter(|node| has_class(node, "tgme_widget_message_voice"))
            .chain(el.select(&S_VOICE));
        for voice in voice_nodes {
            for attr in ["src", "data-src", "data-audio"] {
                if let Some(src) = voice
                    .value()
                    .attr(attr)
                    .filter(|u| is_http_url(u) && is_audio_url(u))
                {
                    if seen.insert(src.to_owned()) {
                        out.push(WebMedia::Audio {
                            url: src.to_owned(),
                            title: None,
                        });
                        found_audio = true;
                    }
                }
            }
        }
        if !found_audio {
            out.push(WebMedia::Unarchived { label: None });
        }
        return;
    }
    if has_class(&el, "tgme_widget_message_document_wrap") {
        let title = el
            .select(&S_DOC_TITLE)
            .next()
            .map(|t| collapse_ws(&t.text().collect::<String>()))
            .filter(|s| !s.is_empty());
        let extra = el
            .select(&S_DOC_EXTRA)
            .next()
            .map(|t| collapse_ws(&t.text().collect::<String>()))
            .filter(|s| !s.is_empty());
        if let Some(href) = el.value().attr("href").filter(|h| is_downloadable(h)) {
            out.push(WebMedia::Document {
                url: href.to_owned(),
                name: title.unwrap_or_else(|| "file".to_owned()),
            });
        } else {
            let is_audio_doc = el.select(&S_DOC_AUDIO_ICON).next().is_some();
            let label = match (is_audio_doc, extra, title) {
                (true, Some(perf), Some(track)) => Some(format!("{perf} — {track}")),
                (_, _, title) => title,
            };
            out.push(WebMedia::Unarchived { label });
        }
        return;
    }
    if has_class(&el, "tgme_widget_message_sticker_wrap")
        || has_class(&el, "tgme_widget_message_sticker")
    {
        if let Some(src) = el
            .select(&S_VIDEO_TAG)
            .filter_map(|v| v.value().attr("src"))
            .find(|u| is_http_url(u))
        {
            out.push(WebMedia::Video {
                url: src.to_owned(),
            });
            return;
        }
        let sticker_el = if has_class(&el, "tgme_widget_message_sticker") {
            Some(el)
        } else {
            el.select(&S_STICKER).next()
        };
        if let Some(s) = sticker_el {
            if let Some(url) = bg_url(s.value().attr("style")).or_else(|| {
                s.value()
                    .attr("data-webp")
                    .filter(|u| is_http_url(u))
                    .map(str::to_owned)
            }) {
                out.push(WebMedia::Sticker {
                    url,
                    key: media_key_from_class(s.value().attr("class")),
                });
                return;
            }
        }
        if let Some(src) = el
            .select(&S_IMG)
            .filter_map(|img| img.value().attr("src"))
            .find(|u| is_http_url(u))
        {
            out.push(WebMedia::Sticker {
                url: src.to_owned(),
                key: None,
            });
            return;
        }
        out.push(WebMedia::Unarchived { label: None });
        return;
    }
    if has_class(&el, "tgme_widget_message_poll")
        || has_class(&el, "tgme_widget_message_contact_wrap")
        || has_class(&el, "tgme_widget_message_location_wrap")
    {
        out.push(WebMedia::Unarchived { label: None });
        return;
    }
    if el.value().name() == "video" {
        if let Some(src) = el.value().attr("src").filter(|u| is_http_url(u)) {
            out.push(WebMedia::Video {
                url: src.to_owned(),
            });
        }
        return;
    }
    for child in direct_children(el) {
        collect_media_items(child, out);
    }
}

fn subtree_has_media_class(el: ElementRef<'_>) -> bool {
    if MEDIA_CLASSES.iter().any(|cls| has_class(&el, cls)) {
        return true;
    }
    direct_children(el).any(subtree_has_media_class)
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn is_downloadable(href: &str) -> bool {
    is_http_url(href) && !href.contains("//t.me/") && !href.contains("//telegram.")
}

fn is_audio_url(url: &str) -> bool {
    let u = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    [".ogg", ".oga", ".mp3", ".m4a", ".wav", ".opus"]
        .iter()
        .any(|e| u.ends_with(e))
}

fn bg_url(style: Option<&str>) -> Option<String> {
    let style = style?;
    BG_URL_RE
        .captures(style)
        .and_then(|c| c.name("u"))
        .map(|m| m.as_str().to_owned())
        .filter(|u| is_http_url(u))
}

fn media_key_from_class(class: Option<&str>) -> Option<String> {
    let class = class?;
    let ids: Vec<&str> = class
        .split_whitespace()
        .filter(|t| t.chars().any(|c| c.is_ascii_digit()))
        .filter(|t| t.chars().all(|c| c.is_ascii_digit() || c == '_'))
        .collect();
    (!ids.is_empty()).then(|| ids.join("_"))
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn doc_ext(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| {
            (1..=8).contains(&e.chars().count()) && e.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| "bin".to_owned())
}

async fn resolve_web_comment_media(
    client: &Client,
    peer_id: i64,
    comment_id: i32,
    items: &[WebMedia],
    previous: Option<&Comment>,
    opts: &WebMediaOptions<'_>,
    deadline: tokio::time::Instant,
) -> Vec<CommentMedia> {
    if items.is_empty() {
        return Vec::new();
    }
    if !opts.download_media {
        if let Some(prev) = previous.filter(|p| !p.media.is_empty()) {
            return prev.media.clone();
        }
        return Vec::new();
    }
    // Never downgrade already-archived media (e.g. an MTProto audio/video/document)
    // back to a web poster or unarchived placeholder on a web-only run.
    if items.len() == 1
        && matches!(
            &items[0],
            WebMedia::Unarchived { .. } | WebMedia::VideoPoster { .. }
        )
    {
        if let Some(prev) = previous {
            let has_valid_archived = prev.media.iter().any(CommentMedia::is_archived)
                && prev.media.iter().all(|m| {
                    !m.is_archived()
                        || media_file_available(
                            opts.site,
                            m,
                            opts.video_release_base,
                            opts.media_releases,
                        )
                });
            if has_valid_archived {
                return prev.media.clone();
            }
        }
    }

    let timeout = Duration::from_secs(COMMENT_MEDIA_TIMEOUT_SECS);
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let slot = idx + 1;
        let prev_slot = previous.and_then(|p| p.media.get(idx));
        match item {
            WebMedia::Photo { url, key } => {
                if let Some(prev @ CommentMedia::Photo { web_key, .. }) = prev_slot {
                    let available = media_file_available(
                        opts.site,
                        prev,
                        opts.video_release_base,
                        opts.media_releases,
                    );
                    if available
                        && (prev.source() == Some(CommentMediaSource::Mtproto)
                            || key.is_none()
                            || web_key == key)
                    {
                        out.push(prev.clone());
                        continue;
                    }
                }
                let ext = ext_from_url(url, "jpg");
                let file = comment_media_filename(peer_id, comment_id, slot, &ext);
                let dest = local_media_path(opts.site, &file);
                match download_media_bounded(client, url, &dest, deadline, timeout).await {
                    Ok(bytes) => out.push(CommentMedia::Photo {
                        file,
                        storage: CommentMediaStorage::Local,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(bytes),
                        web_key: key.clone(),
                    }),
                    Err(BoundedDownloadError::Permanent(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} photo unavailable: {err:#}"
                        );
                        out.push(CommentMedia::Unarchived {
                            label: None,
                            source: Some(CommentMediaSource::Web),
                        });
                    }
                    Err(BoundedDownloadError::Transient(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} photo download failed: {err:#}"
                        );
                        if let Some(prev) = prev_slot.filter(|p| {
                            p.is_archived()
                                && media_file_available(
                                    opts.site,
                                    p,
                                    opts.video_release_base,
                                    opts.media_releases,
                                )
                        }) {
                            out.push(prev.clone());
                        }
                    }
                }
            }
            WebMedia::Sticker { url, key } => {
                if let Some(
                    prev @ CommentMedia::Sticker {
                        source, web_key, ..
                    },
                ) = prev_slot
                {
                    let available = media_file_available(
                        opts.site,
                        prev,
                        opts.video_release_base,
                        opts.media_releases,
                    );
                    if available
                        && (*source == Some(CommentMediaSource::Mtproto)
                            || key.is_none()
                            || web_key == key)
                    {
                        out.push(prev.clone());
                        continue;
                    }
                }
                let ext = ext_from_url(url, "webp");
                let file = comment_media_filename(peer_id, comment_id, slot, &ext);
                let dest = local_media_path(opts.site, &file);
                match download_media_bounded(client, url, &dest, deadline, timeout).await {
                    Ok(bytes) => out.push(CommentMedia::Sticker {
                        file,
                        storage: CommentMediaStorage::Local,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(bytes),
                        web_key: key.clone(),
                    }),
                    Err(BoundedDownloadError::Permanent(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} sticker unavailable: {err:#}"
                        );
                        out.push(CommentMedia::Unarchived {
                            label: None,
                            source: Some(CommentMediaSource::Web),
                        });
                    }
                    Err(BoundedDownloadError::Transient(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} sticker download failed: {err:#}"
                        );
                        if let Some(prev) = prev_slot.filter(|p| {
                            p.is_archived()
                                && media_file_available(
                                    opts.site,
                                    p,
                                    opts.video_release_base,
                                    opts.media_releases,
                                )
                        }) {
                            out.push(prev.clone());
                        }
                    }
                }
            }
            WebMedia::Video { url } => {
                let storage = if opts.video_release_base.is_some() {
                    CommentMediaStorage::Release
                } else {
                    CommentMediaStorage::Local
                };
                if let Some(
                    prev @ CommentMedia::Video {
                        storage: prev_storage,
                        ..
                    },
                ) = prev_slot
                {
                    if *prev_storage == storage
                        && media_file_available(
                            opts.site,
                            prev,
                            opts.video_release_base,
                            opts.media_releases,
                        )
                    {
                        out.push(prev.clone());
                        continue;
                    }
                }
                let ext = ext_from_url(url, "mp4");
                let file = comment_media_filename(peer_id, comment_id, slot, &ext);
                if storage == CommentMediaStorage::Release {
                    if let Some(bytes) = release_file_available(
                        opts.site,
                        &file,
                        opts.video_release_base,
                        opts.media_releases,
                    ) {
                        out.push(CommentMedia::Video {
                            file,
                            storage,
                            source: Some(CommentMediaSource::Web),
                            media_id: None,
                            bytes: Some(bytes),
                        });
                        continue;
                    }
                }
                let dest = match storage {
                    CommentMediaStorage::Release => release_staging_path(opts.site, &file),
                    CommentMediaStorage::Local => local_media_path(opts.site, &file),
                };
                match download_media_bounded(client, url, &dest, deadline, timeout).await {
                    Ok(bytes) => out.push(CommentMedia::Video {
                        file,
                        storage,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(bytes),
                    }),
                    Err(BoundedDownloadError::Permanent(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} video unavailable: {err:#}"
                        );
                        out.push(CommentMedia::Unarchived {
                            label: None,
                            source: Some(CommentMediaSource::Web),
                        });
                    }
                    Err(BoundedDownloadError::Transient(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} video download failed: {err:#}"
                        );
                        if let Some(prev) = prev_slot.filter(|p| {
                            p.is_archived()
                                && media_file_available(
                                    opts.site,
                                    p,
                                    opts.video_release_base,
                                    opts.media_releases,
                                )
                        }) {
                            out.push(prev.clone());
                        }
                    }
                }
            }
            WebMedia::VideoPoster { poster, duration } => {
                if let Some(prev @ CommentMedia::Video { .. }) = prev_slot {
                    if media_file_available(
                        opts.site,
                        prev,
                        opts.video_release_base,
                        opts.media_releases,
                    ) {
                        out.push(prev.clone());
                        continue;
                    }
                }
                if opts.video_release_base.is_some() && want_videos() {
                    if let Some((file, bytes)) =
                        find_released_comment_video(opts.media_releases, peer_id, comment_id, slot)
                    {
                        out.push(CommentMedia::Video {
                            file,
                            storage: CommentMediaStorage::Release,
                            source: Some(CommentMediaSource::Mtproto),
                            media_id: None,
                            bytes: Some(bytes),
                        });
                        continue;
                    }
                }
                if let Some(prev @ CommentMedia::VideoPoster { file: Some(_), .. }) = prev_slot {
                    if media_file_available(
                        opts.site,
                        prev,
                        opts.video_release_base,
                        opts.media_releases,
                    ) {
                        out.push(prev.clone());
                        continue;
                    }
                }
                let file = match poster.as_deref() {
                    Some(poster_url) => {
                        let ext = ext_from_url(poster_url, "jpg");
                        let fname = comment_poster_filename(peer_id, comment_id, slot, &ext);
                        let dest = local_media_path(opts.site, &fname);
                        match download_media_bounded(client, poster_url, &dest, deadline, timeout)
                            .await
                        {
                            Ok(_) => Some(fname),
                            Err(err) => {
                                tracing::warn!(
                                    "discussions (web): comment {comment_id} video poster skipped: {err}"
                                );
                                None
                            }
                        }
                    }
                    None => None,
                };
                out.push(CommentMedia::VideoPoster {
                    file,
                    duration: duration.clone(),
                });
            }
            WebMedia::Audio { url, title } => {
                if let Some(prev @ CommentMedia::Audio { .. }) = prev_slot {
                    if media_file_available(
                        opts.site,
                        prev,
                        opts.video_release_base,
                        opts.media_releases,
                    ) {
                        out.push(prev.clone());
                        continue;
                    }
                }
                let ext = ext_from_url(url, "ogg");
                let file = comment_media_filename(peer_id, comment_id, slot, &ext);
                let dest = local_media_path(opts.site, &file);
                match download_media_bounded(client, url, &dest, deadline, timeout).await {
                    Ok(bytes) => out.push(CommentMedia::Audio {
                        file,
                        storage: CommentMediaStorage::Local,
                        title: title.clone(),
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(bytes),
                    }),
                    Err(BoundedDownloadError::Permanent(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} audio unavailable: {err:#}"
                        );
                        out.push(CommentMedia::Unarchived {
                            label: title.clone(),
                            source: Some(CommentMediaSource::Web),
                        });
                    }
                    Err(BoundedDownloadError::Transient(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} audio download failed: {err:#}"
                        );
                        if let Some(prev) = prev_slot.filter(|p| {
                            p.is_archived()
                                && media_file_available(
                                    opts.site,
                                    p,
                                    opts.video_release_base,
                                    opts.media_releases,
                                )
                        }) {
                            out.push(prev.clone());
                        }
                    }
                }
            }
            WebMedia::Document { url, name } => {
                let archive_ext = tar_xz_ext(name);
                let storage = if opts.video_release_base.is_some() && archive_ext.is_some() {
                    CommentMediaStorage::Release
                } else {
                    CommentMediaStorage::Local
                };
                if let Some(
                    prev @ CommentMedia::Document {
                        storage: prev_storage,
                        ..
                    },
                ) = prev_slot
                {
                    if *prev_storage == storage
                        && media_file_available(
                            opts.site,
                            prev,
                            opts.video_release_base,
                            opts.media_releases,
                        )
                    {
                        out.push(prev.clone());
                        continue;
                    }
                }
                let ext = archive_ext.unwrap_or_else(|| ext_from_url(url, &doc_ext(name)));
                let file = comment_media_filename(peer_id, comment_id, slot, &ext);
                if storage == CommentMediaStorage::Release {
                    if let Some(bytes) = release_file_available(
                        opts.site,
                        &file,
                        opts.video_release_base,
                        opts.media_releases,
                    ) {
                        out.push(CommentMedia::Document {
                            file,
                            name: name.clone(),
                            storage,
                            source: Some(CommentMediaSource::Web),
                            media_id: None,
                            bytes: Some(bytes),
                        });
                        continue;
                    }
                }
                let dest = match storage {
                    CommentMediaStorage::Release => release_staging_path(opts.site, &file),
                    CommentMediaStorage::Local => local_media_path(opts.site, &file),
                };
                match download_media_bounded(client, url, &dest, deadline, timeout).await {
                    Ok(bytes) => out.push(CommentMedia::Document {
                        file,
                        name: name.clone(),
                        storage,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(bytes),
                    }),
                    Err(BoundedDownloadError::Permanent(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} document unavailable: {err:#}"
                        );
                        out.push(CommentMedia::Unarchived {
                            label: Some(name.clone()),
                            source: Some(CommentMediaSource::Web),
                        });
                    }
                    Err(BoundedDownloadError::Transient(err)) => {
                        tracing::warn!(
                            "discussions (web): comment {comment_id} document download failed: {err:#}"
                        );
                        if let Some(prev) = prev_slot.filter(|p| {
                            p.is_archived()
                                && media_file_available(
                                    opts.site,
                                    p,
                                    opts.video_release_base,
                                    opts.media_releases,
                                )
                        }) {
                            out.push(prev.clone());
                        }
                    }
                }
            }
            WebMedia::Unarchived { label } => {
                if let Some(prev) = prev_slot.filter(|p| {
                    p.is_archived()
                        && media_file_available(
                            opts.site,
                            p,
                            opts.video_release_base,
                            opts.media_releases,
                        )
                }) {
                    out.push(prev.clone());
                } else {
                    out.push(CommentMedia::Unarchived {
                        label: label.clone(),
                        source: Some(CommentMediaSource::Web),
                    });
                }
            }
        }
    }
    out
}

/// Extract a single-segment public Telegram username from `https://t.me/<user>`.
fn tme_username(href: &str) -> Option<String> {
    let url = Url::parse(href).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "t.me" | "telegram.me" | "telegram.dog" | "127.0.0.1" | "localhost"
    ) {
        return None;
    }
    let segments: Vec<&str> = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() != 1 {
        return None;
    }
    let user = segments[0];
    if user.len() >= 3
        && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !user.eq_ignore_ascii_case("s")
        && !user.eq_ignore_ascii_case("c")
        && !user.eq_ignore_ascii_case("joinchat")
    {
        Some(user.to_owned())
    } else {
        None
    }
}

/// Normalize Telegram widget comment HTML into the compact allowlisted HTML
/// stored in `.discussions.json` (matching the MTProto comment serializer).
fn serialize_embed_body(element: ElementRef<'_>, out: &mut String) {
    for node in element.children() {
        match node.value() {
            Node::Text(text) => out.push_str(&escape_html(text)),
            Node::Element(_) => {
                let child = ElementRef::wrap(node).unwrap();
                let name = child.value().name();
                if matches!(
                    name,
                    "script"
                        | "style"
                        | "svg"
                        | "math"
                        | "iframe"
                        | "object"
                        | "embed"
                        | "template"
                ) {
                    continue;
                }
                if (name == "i" && has_class(&child, "emoji")) || name == "tg-emoji" {
                    let emoji = child.text().collect::<String>();
                    out.push_str(&escape_html(&emoji));
                    continue;
                }
                if name == "tg-spoiler"
                    || (name == "span" && child.value().attr("class") == Some("tg-spoiler"))
                {
                    out.push_str("<span class='tg-spoiler'>");
                    serialize_embed_body(child, out);
                    out.push_str("</span>");
                    continue;
                }
                if name == "br" {
                    out.push_str("<br>");
                    continue;
                }
                if name == "a" {
                    if let Some(href) = child.value().attr("href").filter(|href| safe_link(href)) {
                        out.push_str(&format!("<a href='{}'>", escape_html(href)));
                        serialize_embed_body(child, out);
                        out.push_str("</a>");
                    } else {
                        serialize_embed_body(child, out);
                    }
                    continue;
                }
                let tag = match name {
                    "b" | "strong" | "i" | "em" | "u" | "s" | "del" | "code" | "pre"
                    | "blockquote" | "p" => Some(name),
                    _ => None,
                };
                if let Some(tag) = tag {
                    out.push_str(&format!("<{tag}>"));
                }
                serialize_embed_body(child, out);
                if let Some(tag) = tag {
                    out.push_str(&format!("</{tag}>"));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Media, Post};
    use chrono::DateTime;
    use wiremock::matchers::{body_string_contains, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn post(id: u64) -> Post {
        Post {
            primary_id: id,
            ids: vec![id],
            channel: "testchan".into(),
            date: DateTime::parse_from_rfc3339("2026-11-01T10:00:00+00:00").unwrap(),
            author: Some("Test".into()),
            forwarded_from: None,
            forwarded_from_id: None,
            reply: None,
            poll: None,
            body_md: format!("Post {id}"),
            tags: vec![],
            comment_tags: vec![],
            media: Vec::<Media>::new(),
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

    fn temp_site(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tg2zola-web-disc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn embed_page(
        api_url: &str,
        peer: &str,
        top_msg_id: i32,
        before_id: Option<i32>,
        comments_html: &str,
    ) -> String {
        let more = before_id
            .map(|id| {
                format!(
                    r#"<div class="tme_messages_more js-messages_more" data-before="{id}">More</div>"#
                )
            })
            .unwrap_or_default();
        let api_escaped = api_url.replace('/', r"\/");
        format!(
            r#"<!doctype html><html><body>
            <div class="tgme_post_discussion js-message_history">{more}{comments_html}</div>
            <form class="tgme_post_discussion_new_message_form js-new_message_form">
              <input type="hidden" name="peer" value="{peer}" />
              <input type="hidden" name="top_msg_id" value="{top_msg_id}" />
              <input type="hidden" name="discussion_hash" value="deadbeef" />
            </form>
            <script>TWidgetAuth.init({{"api_url":"{api_escaped}","unauth":true}});</script>
            </body></html>"#
        )
    }

    fn comment_html_block(
        id: i32,
        author_html: &str,
        reply_to: Option<i32>,
        text_html: &str,
        date: &str,
        extra_media_html: &str,
    ) -> String {
        let reply = reply_to
            .map(|rid| {
                format!(
                    r#"<div class="tgme_widget_message_reply js-reply_to" data-reply-to="{rid}">
                        <div class="tgme_widget_message_author"><span class="tgme_widget_message_author_name">Ignored</span></div>
                        <div class="tgme_widget_message_text js-message_reply_text">Quoted</div>
                    </div>"#
                )
            })
            .unwrap_or_default();
        format!(
            r#"<div class="tgme_widget_message_wrap"><div class="tgme_widget_message" data-peer="c2033173701_hash" data-post-id="{id}">
              <div class="tgme_widget_message_bubble">
                <div class="tgme_widget_message_author accent_color">{author_html}</div>
                {reply}
                <div class="tgme_widget_message_reply_template js-reply_tpl">
                  <div class="tgme_widget_message_author"><span class="tgme_widget_message_author_name">Template</span></div>
                  <div class="tgme_widget_message_text js-message_reply_text">Template text</div>
                </div>
                {extra_media_html}
                <div class="tgme_widget_message_text js-message_text">{text_html}</div>
                <div class="tgme_widget_message_footer js-message_footer">
                  <a class="tgme_widget_message_date" href="https://t.me/testchan/10?comment={id}"><time datetime="{date}">Date</time></a>
                </div>
              </div>
            </div></div>"#
        )
    }

    #[tokio::test]
    async fn fetches_paginated_comments_and_verifies_channel_and_group_owners() {
        let server = MockServer::start().await;
        let base = server.uri();
        let api_url = format!("{base}/api/method?api_hash=abc");

        // Initial page has comments 20 (group admin), 21 (channel), 22 (reader), 23 (deleted)
        // plus a `data-before="20"` cursor pointing to older comment 15 (spoofed reader).
        let page1_comments = format!(
            "{}{}{}{}",
            comment_html_block(
                20,
                &format!(
                    r#"<a class="tgme_widget_message_author_name" href="{base}/testchan_chat"><span class="name">Test Chat</span></a>"#
                ),
                None,
                r#"#game<br/>#warcraft3<i class="emoji"><b>🎮</b></i>"#,
                "2026-11-04T06:06:28+00:00",
                "",
            ),
            comment_html_block(
                21,
                &format!(
                    r#"<a class="tgme_widget_message_author_name" href="{base}/testchan"><span class="name">Test Channel</span></a>"#
                ),
                Some(20),
                r#"<b>Official</b> <tg-spoiler>secret</tg-spoiler> <a href="https://example.test">link</a><a href="javascript:alert(1)">bad</a>"#,
                "2026-11-04T06:07:00+00:00",
                r#"<div class="tgme_widget_message_photo_wrap"></div>"#,
            ),
            comment_html_block(
                22,
                &format!(
                    r#"<a class="tgme_widget_message_author_name" href="{base}/reader_one"><span class="name">Reader</span></a>"#
                ),
                Some(20),
                "Nice #spam",
                "2026-11-04T06:08:00+00:00",
                "",
            ),
            comment_html_block(
                23,
                r#"<span class="tgme_widget_message_author_name"><span class="name"></span></span>"#,
                None,
                "Anonymous deleted user",
                "2026-11-04T06:09:00+00:00",
                "",
            ),
        );
        let older_comment = comment_html_block(
            15,
            &format!(
                r#"<a class="tgme_widget_message_author_name" href="{base}/spoof_user"><span class="name">Spoofer</span></a>"#
            ),
            None,
            "First #not_owner",
            "2026-11-04T06:00:00+00:00",
            "",
        );

        Mock::given(method("GET"))
            .and(path("/testchan/10"))
            .and(query_param("embed", "1"))
            .and(query_param("discussion", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(embed_page(
                &api_url,
                "c2033173701_64215666",
                42,
                Some(20),
                &page1_comments,
            )))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/method"))
            .and(body_string_contains("method=loadComments"))
            .and(body_string_contains("before_id=20"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "comments_html": older_comment
            })))
            .mount(&server)
            .await;

        // Linked discussion group verification: root message 42 auto-forwarded from testchan.
        Mock::given(method("GET"))
            .and(path("/testchan_chat/42"))
            .and(query_param("embed", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(format!(
                r#"<div class="tgme_widget_message" data-post="testchan_chat/42">
                     <div class="tgme_widget_message_bubble">
                       <div class="tgme_widget_message_author">
                         <a class="tgme_widget_message_author_name" href="{base}/testchan">Test Channel</a>
                       </div>
                     </div>
                   </div>"#
            )))
            .expect(1)
            .mount(&server)
            .await;

        // Spoof user fails verification (not a linked discussion root).
        Mock::given(method("GET"))
            .and(path("/spoof_user/42"))
            .and(query_param("embed", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>Not found</html>"))
            .expect(1)
            .mount(&server)
            .await;

        // `reader_one` must NOT trigger a probe once `testchan_chat` is verified for peer 2033173701.
        Mock::given(method("GET"))
            .and(path("/reader_one/42"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;

        let site = temp_site("paginated");
        let client = Client::new();
        sync_with_base(
            &client,
            &[post(10)],
            &site,
            "testchan",
            &base,
            Duration::ZERO,
            10,
            true,
            None,
        )
        .await
        .unwrap();

        let archive = Archive::load(&site, "testchan").unwrap();
        let threads = archive.posts.get(&10).expect("post 10 threads");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].peer_id, 2033173701);
        assert_eq!(threads[0].root_id, 42);
        let comments = &threads[0].comments;
        assert_eq!(comments.len(), 5);
        // Chronological order: 15, 20, 21, 22, 23
        assert_eq!(comments[0].id, 15);
        assert_eq!(comments[0].by_channel, Some(false));
        assert_eq!(comments[1].id, 20);
        assert_eq!(comments[1].author, "Test Chat");
        assert_eq!(comments[1].by_channel, Some(true));
        assert_eq!(comments[1].body_html, "#game<br>#warcraft3🎮");
        assert_eq!(comments[2].id, 21);
        assert_eq!(comments[2].by_channel, Some(true));
        assert_eq!(comments[2].reply_to, Some(20));
        assert!(comments[2].has_media);
        assert!(comments[2]
            .body_html
            .contains("<span class='tg-spoiler'>secret</span>"));
        assert!(comments[2]
            .body_html
            .contains("<a href='https://example.test'>link</a>"));
        assert!(!comments[2].body_html.contains("javascript:"));
        assert_eq!(comments[3].id, 22);
        assert_eq!(comments[3].by_channel, Some(false));
        assert_eq!(comments[4].id, 23);
        assert_eq!(comments[4].author, "Deleted account");
        assert_eq!(comments[4].by_channel, Some(false));

        let _ = std::fs::remove_dir_all(&site);
    }

    #[tokio::test]
    async fn stops_early_when_channel_has_no_discussion_group_and_keeps_cache_on_rate_limit() {
        let server = MockServer::start().await;
        let base = server.uri();

        Mock::given(method("GET"))
            .and(query_param("discussion", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<html><body><div class="tme_no_messages_found">Discussion is not available at the moment.</div></body></html>"#,
            ))
            .expect(MAX_CONSECUTIVE_UNAVAILABLE as u64)
            .mount(&server)
            .await;

        let posts: Vec<Post> = (1..=25).map(post).collect();
        let site = temp_site("unavailable");
        let client = Client::new();
        sync_with_base(
            &client,
            &posts,
            &site,
            "testchan",
            &base,
            Duration::ZERO,
            100,
            true,
            None,
        )
        .await
        .unwrap();
        let archive = Archive::load(&site, "testchan").unwrap();
        assert!(archive.posts.is_empty());
        let _ = std::fs::remove_dir_all(&site);

        // Rate-limit (429) must preserve an existing cached discussion snapshot.
        let server2 = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server2)
            .await;
        let site2 = temp_site("ratelimit");
        let mut seed = Archive::empty("testchan");
        seed.posts.insert(
            10,
            vec![Discussion {
                peer_id: 1,
                root_id: 2,
                post_id: 10,
                comments: vec![Comment {
                    id: 3,
                    author: "Saved".into(),
                    date: "2026-11-01T00:00:00Z".into(),
                    body_html: "Kept".into(),
                    reply_to: None,
                    has_media: false,
                    media: vec![],
                    by_channel: Some(false),
                }],
            }],
        );
        seed.save(&site2).unwrap();
        let err = sync_with_base(
            &client,
            &[post(10)],
            &site2,
            "testchan",
            &server2.uri(),
            Duration::ZERO,
            10,
            true,
            None,
        )
        .await
        .unwrap_err();
        assert!(should_stop(&err));
        let after = Archive::load(&site2, "testchan").unwrap();
        assert_eq!(after.posts, seed.posts);
        let _ = std::fs::remove_dir_all(&site2);
    }

    #[test]
    fn schedule_prioritizes_legacy_threads_then_new_posts_then_descending_rotation() {
        let posts: Vec<Post> = (1..=6).map(post).collect();
        let mut archive = Archive::empty("testchan");
        archive.newest_post_id = Some(4);
        archive.next_post_id = Some(2);
        archive.posts.insert(
            3,
            vec![Discussion {
                peer_id: 1,
                root_id: 2,
                post_id: 3,
                comments: vec![Comment {
                    id: 9,
                    author: "Unknown author".into(),
                    date: "2026-11-01T00:00:00Z".into(),
                    body_html: "#legacy".into(),
                    reply_to: None,
                    has_media: false,
                    media: vec![],
                    by_channel: None,
                }],
            }],
        );
        let empty_inv = BTreeMap::new();
        let site = temp_site("schedule");
        let opts = WebMediaOptions {
            site: &site,
            download_media: true,
            video_release_base: None,
            media_releases: &empty_inv,
        };
        let ids: Vec<(u64, bool)> = build_schedule(&posts, &archive, &opts)
            .into_iter()
            .map(|(p, rot)| (p.primary_id, rot))
            .collect();
        // 3 = legacy first, 6 & 5 = brand-new (>4), then rotation starting <= 2 (2, 1) wrapping to 4.
        assert_eq!(
            ids,
            vec![
                (3, false),
                (6, false),
                (5, false),
                (2, true),
                (1, true),
                (4, true)
            ]
        );
    }

    #[tokio::test]
    async fn archives_comment_media_from_web_embed_and_preserves_mtproto_media() {
        let server = MockServer::start().await;
        let base = server.uri();
        let api_url = format!("{base}/api/method?api_hash=abc");

        // 1: Photo album (2 photos), 2: Video (2 duplicate <video> tags -> 1 Release video),
        // 3: Poster-only video, 4: Voice note, 5: Downloadable PDF, 6: Non-downloadable audio doc,
        // 7: Static sticker, 8: Poll (unarchivable).
        let comments_html = format!(
            "{}{}{}{}{}{}{}{}",
            comment_html_block(
                101,
                r#"<span class="tgme_widget_message_author_name"><span class="name">Alice</span></span>"#,
                None,
                "Album",
                "2026-11-04T06:00:00+00:00",
                &format!(
                    r#"<div class="tgme_widget_message_grouped_wrap">
                         <a class="tgme_widget_message_photo_wrap 111 222_333" style="background-image:url('{base}/cdn/a.jpg')"></a>
                         <a class="tgme_widget_message_photo_wrap 444" style="background-image:url('{base}/cdn/b.png')"></a>
                       </div>"#
                ),
            ),
            comment_html_block(
                102,
                r#"<span class="tgme_widget_message_author_name"><span class="name">Bob</span></span>"#,
                None,
                "Clip",
                "2026-11-04T06:01:00+00:00",
                &format!(
                    r#"<a class="tgme_widget_message_video_player blured" href="https://t.me/testchan/2175?comment=102">
                         <video src="{base}/cdn/clip.mp4?token=abc" class="js-message_video_blured" muted></video>
                         <div class="tgme_widget_message_video_wrap">
                           <video src="{base}/cdn/clip.mp4?token=abc" class="js-message_video"></video>
                         </div>
                       </a>"#
                ),
            ),
            comment_html_block(
                103,
                r#"<span class="tgme_widget_message_author_name"><span class="name">Carol</span></span>"#,
                None,
                "",
                "2026-11-04T06:02:00+00:00",
                &format!(
                    r#"<a class="tgme_widget_message_video_player" href="https://t.me/testchan/2175?comment=103">
                         <i class="tgme_widget_message_video_thumb" style="background-image:url('{base}/cdn/poster.jpg')"></i>
                         <time class="message_video_duration">1:23</time>
                       </a>"#
                ),
            ),
            comment_html_block(
                104,
                r#"<span class="tgme_widget_message_author_name"><span class="name">Dan</span></span>"#,
                None,
                "",
                "2026-11-04T06:03:00+00:00",
                &format!(
                    r#"<div class="tgme_widget_message_voice_player">
                         <audio src="{base}/cdn/voice.ogg"></audio>
                       </div>"#
                ),
            ),
            comment_html_block(
                105,
                r#"<span class="tgme_widget_message_author_name"><span class="name">Eve</span></span>"#,
                None,
                "",
                "2026-11-04T06:04:00+00:00",
                &format!(
                    r#"<a class="tgme_widget_message_document_wrap" href="{base}/cdn/spec.pdf">
                         <div class="tgme_widget_message_document_title">spec.pdf</div>
                       </a>"#
                ),
            ),
            comment_html_block(
                106,
                r#"<span class="tgme_widget_message_author_name"><span class="name">Frank</span></span>"#,
                None,
                "",
                "2026-11-04T06:05:00+00:00",
                r#"<a class="tgme_widget_message_document_wrap" href="https://t.me/testchan/2175?comment=106">
                     <div class="tgme_widget_message_document_icon audio"></div>
                     <div class="tgme_widget_message_document_title">Track Name</div>
                     <div class="tgme_widget_message_document_extra">Band Name</div>
                   </a>"#,
            ),
            comment_html_block(
                107,
                r#"<span class="tgme_widget_message_author_name"><span class="name">Grace</span></span>"#,
                None,
                "",
                "2026-11-04T06:06:00+00:00",
                &format!(
                    r#"<div class="tgme_widget_message_sticker_wrap">
                         <i class="tgme_widget_message_sticker" data-webp="{base}/cdn/st.webp"></i>
                       </div>"#
                ),
            ),
            comment_html_block(
                108,
                r#"<span class="tgme_widget_message_author_name"><span class="name">Heidi</span></span>"#,
                None,
                "",
                "2026-11-04T06:07:00+00:00",
                r#"<div class="tgme_widget_message_poll">Vote</div>"#,
            ),
        );

        Mock::given(method("GET"))
            .and(path("/testchan/2175"))
            .and(query_param("embed", "1"))
            .and(query_param("discussion", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(embed_page(
                &api_url,
                "c2033173701_64215666",
                2629,
                None,
                &comments_html,
            )))
            .mount(&server)
            .await;

        for (p, body) in [
            ("/cdn/a.jpg", "PHOTO-A"),
            ("/cdn/b.png", "PHOTO-B"),
            ("/cdn/clip.mp4", "VIDEO-CLIP"),
            ("/cdn/poster.jpg", "POSTER-JPG"),
            ("/cdn/voice.ogg", "VOICE-OGG"),
            ("/cdn/spec.pdf", "PDF-DATA"),
            ("/cdn/st.webp", "WEBP-STICKER"),
        ] {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .expect(1) // Second sync must hit cache without re-downloading!
                .mount(&server)
                .await;
        }

        let site = temp_site("web-media");
        let client = Client::new();
        let release_base = "https://github.com/o/r/releases/download/media";

        // Run 1: downloads all attachments (video staged for Release, rest local).
        sync_with_base(
            &client,
            &[post(2175)],
            &site,
            "testchan",
            &base,
            Duration::ZERO,
            10,
            true,
            Some(release_base),
        )
        .await
        .unwrap();

        let archive = Archive::load(&site, "testchan").unwrap();
        let comments = &archive.posts[&2175][0].comments;
        assert_eq!(comments.len(), 8);

        // 101: 2-photo album
        assert_eq!(comments[0].media.len(), 2);
        assert!(matches!(
            &comments[0].media[0],
            CommentMedia::Photo { file, web_key, .. }
            if file == "comment-2033173701-101-01.jpg" && web_key.as_deref() == Some("111_222_333")
        ));
        assert!(matches!(
            &comments[0].media[1],
            CommentMedia::Photo { file, .. } if file == "comment-2033173701-101-02.png"
        ));
        assert_eq!(
            std::fs::read(local_media_path(&site, "comment-2033173701-101-01.jpg")).unwrap(),
            b"PHOTO-A"
        );
        assert_eq!(
            std::fs::read(local_media_path(&site, "comment-2033173701-101-02.png")).unwrap(),
            b"PHOTO-B"
        );

        // 102: deduplicated Release video
        assert_eq!(comments[1].media.len(), 1);
        assert!(matches!(
            &comments[1].media[0],
            CommentMedia::Video {
                file,
                storage: CommentMediaStorage::Release,
                bytes: Some(10),
                ..
            } if file == "comment-2033173701-102-01.mp4"
        ));
        assert_eq!(
            std::fs::read(release_staging_path(&site, "comment-2033173701-102-01.mp4")).unwrap(),
            b"VIDEO-CLIP"
        );

        // 103: poster-only video
        assert!(matches!(
            &comments[2].media[..],
            [CommentMedia::VideoPoster { file: Some(f), duration: Some(d) }]
            if f == "comment-2033173701-103-01-poster.jpg" && d == "1:23"
        ));
        assert_eq!(
            std::fs::read(local_media_path(
                &site,
                "comment-2033173701-103-01-poster.jpg"
            ))
            .unwrap(),
            b"POSTER-JPG"
        );

        // 104: voice audio
        assert!(matches!(
            &comments[3].media[..],
            [CommentMedia::Audio { file, .. }] if file == "comment-2033173701-104-01.ogg"
        ));

        // 105: downloadable PDF
        assert!(matches!(
            &comments[4].media[..],
            [CommentMedia::Document { file, name, storage: CommentMediaStorage::Local, .. }]
            if file == "comment-2033173701-105-01.pdf" && name == "spec.pdf"
        ));

        // 106: non-downloadable audio doc retains performer + track title
        assert!(matches!(
            &comments[5].media[..],
            [CommentMedia::Unarchived { label: Some(l), source: Some(CommentMediaSource::Web) }]
            if l == "Band Name — Track Name"
        ));

        // 107: sticker
        assert!(matches!(
            &comments[6].media[..],
            [CommentMedia::Sticker { file, .. }] if file == "comment-2033173701-107-01.webp"
        ));

        // 108: poll -> unarchived
        assert!(matches!(
            &comments[7].media[..],
            [CommentMedia::Unarchived {
                label: None,
                source: Some(CommentMediaSource::Web)
            }]
        ));

        // Seed an MTProto-archived audio on comment 106 (simulating a prior MTProto run)
        // and confirm that Run 2 (web-only) preserves it AND reuses all cached files without re-downloading.
        let mut upgraded = archive.clone();
        std::fs::write(
            local_media_path(&site, "comment-2033173701-106-01.mp3"),
            b"MTPROTO-MP3",
        )
        .unwrap();
        upgraded.posts.get_mut(&2175).unwrap()[0].comments[5].media = vec![CommentMedia::Audio {
            file: "comment-2033173701-106-01.mp3".into(),
            storage: CommentMediaStorage::Local,
            title: Some("Band Name — Track Name".into()),
            source: Some(CommentMediaSource::Mtproto),
            media_id: Some(777),
            bytes: Some(11),
        }];
        upgraded.save(&site).unwrap();

        sync_with_base(
            &client,
            &[post(2175)],
            &site,
            "testchan",
            &base,
            Duration::ZERO,
            10,
            true,
            Some(release_base),
        )
        .await
        .unwrap();

        let after = Archive::load(&site, "testchan").unwrap();
        assert!(matches!(
            &after.posts[&2175][0].comments[5].media[..],
            [CommentMedia::Audio {
                file,
                source: Some(CommentMediaSource::Mtproto),
                ..
            }] if file == "comment-2033173701-106-01.mp3"
        ));

        let _ = std::fs::remove_dir_all(&site);
    }

    #[tokio::test]
    async fn web_poster_reuses_confirmed_release_video_and_no_media_skips_downloads() {
        let server = MockServer::start().await;
        let base = server.uri();
        let api_url = format!("{base}/api/method?api_hash=abc");
        let comments_html = comment_html_block(
            201,
            r#"<span class="tgme_widget_message_author_name"><span class="name">Alice</span></span>"#,
            None,
            "Big video",
            "2026-11-04T06:00:00+00:00",
            &format!(
                r#"<a class="tgme_widget_message_video_player" href="https://t.me/testchan/50?comment=201">
                     <i class="tgme_widget_message_video_thumb" style="background-image:url('{base}/cdn/poster.jpg')"></i>
                     <time class="message_video_duration">2:00</time>
                   </a>"#
            ),
        );
        Mock::given(method("GET"))
            .and(path("/testchan/50"))
            .and(query_param("embed", "1"))
            .and(query_param("discussion", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(embed_page(
                &api_url,
                "c2033173701_64215666",
                99,
                None,
                &comments_html,
            )))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/cdn/poster.jpg"))
            .respond_with(ResponseTemplate::new(200).set_body_string("POSTER"))
            .expect(0) // Must NOT fetch poster when Release video exists OR when download_media=false!
            .mount(&server)
            .await;

        let site = temp_site("web-release-reuse");
        std::fs::create_dir_all(&site).unwrap();
        std::fs::write(
            site.join(".image-releases.remote.tsv"),
            "media\tcomment-2033173701-201-01.mp4\t9876543\n",
        )
        .unwrap();
        let client = Client::new();
        sync_with_base(
            &client,
            &[post(50)],
            &site,
            "testchan",
            &base,
            Duration::ZERO,
            10,
            true,
            Some("https://github.com/o/r/releases/download/media"),
        )
        .await
        .unwrap();
        let archive = Archive::load(&site, "testchan").unwrap();
        assert!(matches!(
            &archive.posts[&50][0].comments[0].media[..],
            [CommentMedia::Video {
                file,
                storage: CommentMediaStorage::Release,
                bytes: Some(9876543),
                ..
            }] if file == "comment-2033173701-201-01.mp4"
        ));

        // `--no-media` skips downloads on a fresh site.
        let site2 = temp_site("web-no-media");
        sync_with_base(
            &client,
            &[post(50)],
            &site2,
            "testchan",
            &base,
            Duration::ZERO,
            10,
            false,
            None,
        )
        .await
        .unwrap();
        let archive2 = Archive::load(&site2, "testchan").unwrap();
        assert!(archive2.posts[&50][0].comments[0].has_media);
        assert!(archive2.posts[&50][0].comments[0].media.is_empty());

        let _ = std::fs::remove_dir_all(&site);
        let _ = std::fs::remove_dir_all(&site2);
    }
}
