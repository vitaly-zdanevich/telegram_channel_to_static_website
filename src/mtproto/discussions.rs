//! Bounded snapshots of public channel-post comment threads. Never joins a
//! discussion group, marks messages read, or traverses unrelated group history.

use anyhow::{bail, Context, Result};
use grammers_client::grammers_tl_types as tl;
use grammers_client::types::{Media as TlMedia, Message, Peer, PeerMap};
use grammers_client::Client;
use grammers_session::defs::{PeerId, PeerRef};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::Path;
use std::time::Duration;

use crate::config::Settings;
use crate::discussions::{
    comment_media_filename, escape_html, local_media_path, media_file_available, previous_comments,
    release_file_available, release_staging_path, safe_link, thread_needs_refresh, Archive,
    Comment, CommentMedia, CommentMediaSource, CommentMediaStorage, Discussion,
};
use crate::media::{
    load_media_release_inventory, tar_xz_ext, video_release_base, want_videos,
    MAX_LOCAL_COMMENT_BYTES,
};
use crate::model::Post;

/// One reply comment plus its live Telegram media handle for archiving.
struct FetchedComment {
    comment: Comment,
    media: Option<TlMedia>,
}

/// One fetched thread before comment media files are archived.
struct FetchedDiscussion {
    peer_id: i64,
    root_id: i32,
    post_id: u64,
    comments: Vec<FetchedComment>,
}

/// One reply page with the oldest raw message ID, including service messages.
struct ReplyPage {
    comments: Vec<FetchedComment>,
    oldest_id: Option<i32>,
}

/// Collect a complete thread before replacing any previously saved snapshot.
async fn collect_comments<F, Fut>(mut fetch: F) -> Result<Vec<FetchedComment>>
where
    F: FnMut(i32) -> Fut,
    Fut: Future<Output = Result<ReplyPage>>,
{
    let mut comments = BTreeMap::new();
    let mut offset = 0;
    loop {
        let page = fetch(offset).await?;
        let Some(oldest) = page.oldest_id else {
            anyhow::ensure!(page.comments.is_empty(), "reply page has no cursor");
            break;
        };
        anyhow::ensure!(
            oldest > 0 && (offset == 0 || oldest < offset),
            "reply pagination did not advance"
        );
        for fetched in page.comments {
            anyhow::ensure!(
                fetched.comment.id > 0 && (offset == 0 || fetched.comment.id < offset),
                "reply page overlaps its cursor"
            );
            comments.insert(fetched.comment.id, fetched);
        }
        offset = oldest;
    }
    Ok(comments.into_values().collect())
}

/// Render only recognized formatting, with UTF-16 offsets checked at boundaries.
fn comment_html(text: &str, entities: &[tl::enums::MessageEntity]) -> String {
    use tl::enums::MessageEntity as E;
    let mut boundaries = BTreeMap::from([(0i32, 0usize)]);
    let mut units = 0i32;
    for (byte, ch) in text.char_indices() {
        units += ch.len_utf16() as i32;
        boundaries.insert(units, byte + ch.len_utf8());
    }
    let mut spans = Vec::new();
    for entity in entities {
        let (offset, length, tag, target) = match entity {
            E::Bold(e) => (e.offset, e.length, "b", None),
            E::Italic(e) => (e.offset, e.length, "i", None),
            E::Underline(e) => (e.offset, e.length, "u", None),
            E::Strike(e) => (e.offset, e.length, "s", None),
            E::Code(e) => (e.offset, e.length, "code", None),
            E::Pre(e) => (e.offset, e.length, "pre", None),
            E::Blockquote(e) => (e.offset, e.length, "blockquote", None),
            E::Spoiler(e) => (e.offset, e.length, "details", None),
            E::TextUrl(e) => (e.offset, e.length, "a", Some(e.url.as_str())),
            E::Url(e) => (e.offset, e.length, "a", None),
            _ => continue,
        };
        let Some(end_units) = offset.checked_add(length) else {
            continue;
        };
        let (Some(&start), Some(&end)) = (boundaries.get(&offset), boundaries.get(&end_units))
        else {
            continue;
        };
        if start >= end {
            continue;
        }
        let open = if tag == "a" {
            let url = target.unwrap_or(&text[start..end]);
            if !safe_link(url) {
                continue;
            }
            format!("<a href='{}'>", escape_html(url))
        } else if tag == "details" {
            "<details><summary>…</summary>".to_string()
        } else {
            format!("<{tag}>")
        };
        spans.push(Span {
            start,
            end,
            open,
            close: format!("</{tag}>"),
        });
    }
    spans.sort_by_key(|span| (span.start, std::cmp::Reverse(span.end)));
    let mut accepted: Vec<Span> = Vec::new();
    let mut stack: Vec<(usize, bool)> = Vec::new();
    for span in spans {
        while stack.last().is_some_and(|(end, _)| *end <= span.start) {
            stack.pop();
        }
        // Ignore malformed crossing entities, nested anchors and pathological
        // depth. They must never turn Telegram text into invalid active HTML.
        let anchor = span.close == "</a>";
        if stack.len() >= 64
            || stack.last().is_some_and(|(end, _)| span.end > *end)
            || (anchor && stack.iter().any(|(_, link)| *link))
        {
            continue;
        }
        stack.push((span.end, anchor));
        accepted.push(span);
    }
    let mut html = String::new();
    render_spans(text, &accepted, 0, text.len(), &mut html);
    html
}

/// Checked byte ranges for an HTML entity; nested ranges are rendered recursively.
struct Span {
    start: usize,
    end: usize,
    open: String,
    close: String,
}

/// Escape all literal slices, including those inside pre/code/link entities.
fn render_spans(text: &str, spans: &[Span], start: usize, end: usize, html: &mut String) {
    let mut cursor = start;
    let mut i = 0;
    while let Some(span) = spans.get(i) {
        html.push_str(&escape_html(&text[cursor..span.start]));
        html.push_str(&span.open);
        let mut next = i + 1;
        while spans.get(next).is_some_and(|child| child.start < span.end) {
            next += 1;
        }
        render_spans(text, &spans[i + 1..next], span.start, span.end, html);
        html.push_str(&span.close);
        cursor = span.end;
        i = next;
    }
    html.push_str(&escape_html(&text[cursor..end]));
}

/// A successful empty snapshot removes comments; a failed fetch changes nothing.
fn apply_snapshot(
    archive: &mut Archive,
    post_id: u64,
    result: Result<Vec<Discussion>>,
) -> Result<()> {
    // Advance on failure too: one inaccessible/rate-limited thread must not
    // permanently prevent the next build from checking older posts.
    archive.next_post_id = Some(post_id.saturating_add(1));
    let threads = result?;
    if threads.is_empty() {
        archive.posts.remove(&post_id);
    } else {
        archive.posts.insert(post_id, threads);
    }
    Ok(())
}

const DISCUSSION_SYNC_BUDGET: Duration = Duration::from_secs(180);
const DISCUSSION_METADATA_TIMEOUT: Duration = Duration::from_secs(15);
const DISCUSSION_POST_TIMEOUT: Duration = Duration::from_secs(30);
const DISCUSSION_MEDIA_TIMEOUT: Duration = Duration::from_secs(60);

/// Timeouts may have interrupted grammers' automatic flood-wait sleep; stop
/// issuing further discussion requests in this sync pass.
fn should_stop_requests(error: &anyhow::Error) -> bool {
    error.is::<tokio::time::error::Elapsed>()
        || matches!(error.downcast_ref::<grammers_mtsender::InvocationError>(),
            Some(grammers_mtsender::InvocationError::Rpc(error)) if error.code == 420)
}

/// True when enough of the sync budget remains for a request's full timeout
/// window, preventing the global deadline from cutting off an in-flight
/// `FLOOD_WAIT` retry mid-sleep.
fn has_request_budget(
    now: tokio::time::Instant,
    deadline: tokio::time::Instant,
    required: Duration,
) -> bool {
    deadline.saturating_duration_since(now) >= required
}

/// Fetch comments independently of the image backfill and preserve good snapshots.
pub(super) async fn sync(client: &Client, peer: &Peer, posts: &[Post], s: &Settings) -> Result<()> {
    // A user session's access to an arbitrary group is not permission to publish
    // it. Only resolve discussion roots attached to this public broadcast channel.
    anyhow::ensure!(
        matches!(peer, Peer::Channel(_)) && peer.username().is_some(),
        "discussions require a public broadcast channel"
    );
    let mut archive = Archive::load(&s.site, &s.channel)?;
    let original = archive.clone();
    let live: BTreeSet<_> = posts.iter().map(|post| post.primary_id).collect();
    archive.posts.retain(|post, _| live.contains(post));
    let release_base = video_release_base(s);
    let media_releases = release_base
        .as_deref()
        .map(|_| load_media_release_inventory(&s.site))
        .unwrap_or_default();
    let media_opts = MtprotoMediaOptions {
        site: &s.site,
        download_media: s.download_media,
        want_photos: super::want_photos(),
        want_videos: want_videos(),
        want_files: super::want_files(),
        video_release_base: release_base.as_deref(),
        media_releases: &media_releases,
    };
    let mut ascending: Vec<_> = posts.iter().collect();
    ascending.sort_by_key(|post| post.primary_id);
    if let Some(next) = archive.next_post_id {
        let pivot = ascending.partition_point(|post| post.primary_id < next);
        ascending.rotate_left(pivot);
    }
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    let mut ordered: Vec<(&Post, bool)> = Vec::with_capacity(posts.len());
    // 1. Upgrade legacy cached threads (missing `by_channel`, legacy `has_media`,
    //    missing files, or web-only unarchived/poster media) first, newest first.
    let mut descending: Vec<_> = posts.iter().collect();
    descending.sort_by_key(|post| std::cmp::Reverse(post.primary_id));
    for &post in &descending {
        if archive.posts.get(&post.primary_id).is_some_and(|threads| {
            thread_needs_refresh(
                threads,
                media_opts.site,
                media_opts.download_media,
                true,
                media_opts.want_videos,
                media_opts.video_release_base,
                media_opts.media_releases,
            )
        }) && seen.insert(post.primary_id)
        {
            ordered.push((post, false));
        }
    }
    // 2. Check newly published posts ahead of older backlog rotation.
    if let Some(newest) = archive.newest_post_id {
        for &post in &descending {
            if post.primary_id > newest && seen.insert(post.primary_id) {
                ordered.push((post, false));
            }
        }
    }
    // 3. Rotating pass across the full archive.
    for post in ascending {
        if seen.insert(post.primary_id) {
            ordered.push((post, true));
        }
    }
    let peer_ref: PeerRef = peer.into();
    let channel_name = peer.name().map(str::trim).filter(|name| !name.is_empty());
    let deadline = tokio::time::Instant::now() + DISCUSSION_SYNC_BUDGET;
    let mut attempted = 0;
    let mut completed = 0;
    let mut stopped = None;
    'chunks: for chunk in ordered.chunks(100) {
        if attempted >= 100 || tokio::time::Instant::now() >= deadline {
            break;
        }
        let ids: BTreeSet<i32> = chunk
            .iter()
            .flat_map(|(post, _)| &post.ids)
            .filter_map(|id| i32::try_from(*id).ok())
            .collect();
        let ids: Vec<_> = ids.into_iter().collect();
        let mut metadata = BTreeMap::new();
        for batch in ids.chunks(100) {
            let now = tokio::time::Instant::now();
            if !has_request_budget(now, deadline, DISCUSSION_METADATA_TIMEOUT) {
                break 'chunks;
            }
            let request = async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                client.get_messages_by_id(peer_ref, batch).await
            };
            let until = now + DISCUSSION_METADATA_TIMEOUT;
            let result = tokio::time::timeout_at(until, request)
                .await
                .context("discussion metadata fetch timed out")
                .and_then(|result| result.map_err(anyhow::Error::from));
            match result {
                Ok(messages) => metadata.extend(batch.iter().copied().zip(messages)),
                Err(error) => {
                    tracing::warn!("MTProto: stopped discussion metadata fetch; saved snapshots retained: {error:#}");
                    stopped = Some(error);
                    break 'chunks;
                }
            }
        }
        for &(post, in_rotation) in chunk {
            if attempted >= 100 {
                break 'chunks;
            }
            let has_thread = post.ids.iter().any(|id| {
                i32::try_from(*id)
                    .ok()
                    .and_then(|id| metadata.get(&id))
                    .and_then(Option::as_ref)
                    .is_some_and(|message| discussion_group(message).is_some())
            });
            let now = tokio::time::Instant::now();
            if has_thread {
                if !has_request_budget(now, deadline, DISCUSSION_POST_TIMEOUT) {
                    break 'chunks;
                }
                attempted += 1;
            } else if now >= deadline {
                break 'chunks;
            }
            let until = now + DISCUSSION_POST_TIMEOUT;
            let fetched = tokio::time::timeout_at(
                until,
                fetch_post(client, peer_ref, channel_name, post, &metadata),
            )
            .await
            .context("discussion fetch timed out")
            .and_then(|result| result);
            let mut media_rate_limited = None;
            let result = match fetched {
                Ok(threads) => {
                    let previous = previous_comments(&archive, post.primary_id);
                    let (archived, stop_err) =
                        archive_post_media(client, threads, &previous, &media_opts, deadline).await;
                    media_rate_limited = stop_err;
                    Ok(archived)
                }
                Err(error) => Err(error),
            };
            let saved_next = archive.next_post_id;
            let apply_res = apply_snapshot(&mut archive, post.primary_id, result);
            if !in_rotation {
                archive.next_post_id = saved_next;
            }
            archive.newest_post_id = Some(
                archive
                    .newest_post_id
                    .map_or(post.primary_id, |current| current.max(post.primary_id)),
            );
            if let Err(error) = apply_res {
                tracing::warn!(
                    "MTProto: discussion {} kept previous snapshot: {error:#}",
                    post.primary_id
                );
                if should_stop_requests(&error) {
                    stopped = Some(error);
                    break 'chunks;
                }
            } else {
                completed += 1;
                if let Some(error) = media_rate_limited {
                    tracing::warn!(
                        "MTProto: stopped discussion media sync after rate limit; saved snapshots retained: {error:#}"
                    );
                    stopped = Some(error);
                    break 'chunks;
                }
            }
        }
    }
    if completed == ordered.len() {
        archive.next_post_id = None;
    }
    let saved = if archive != original {
        archive.save(&s.site)
    } else {
        Ok(())
    };
    if let Some(error) = stopped {
        // Preserve the Telegram error type even if saving fails: otherwise
        // the caller could mistake a flood wait for an ordinary cache failure.
        if let Err(save_error) = saved {
            tracing::warn!("MTProto: could not save completed discussions: {save_error:#}");
        }
        return Err(error);
    }
    saved?;
    tracing::info!(
        "MTProto: checked {completed} post discussion snapshots ({attempted} discussion fetches)"
    );
    Ok(())
}

/// Extract channel-comment group metadata only when the post has comments
/// (not ordinary in-channel replies and not zero-comment threads).
fn discussion_group(message: &Message) -> Option<i64> {
    let tl::enums::Message::Message(message) = &message.raw else {
        return None;
    };
    let tl::enums::MessageReplies::Replies(replies) = message.replies.as_ref()?;
    (replies.comments && replies.replies > 0)
        .then_some(replies.channel_id)
        .flatten()
}

/// Telegram returns the auto-forwarded root last. Validate its group and sender,
/// not its forward provenance: a channel may itself have forwarded the post
/// from elsewhere. The API request establishes the source-post association.
/// See <https://core.telegram.org/api/discussion#channel-comments>.
fn discussion_root(
    messages: &[tl::enums::Message],
    group: i64,
    channel: PeerId,
) -> Result<&tl::types::Message> {
    let Some(tl::enums::Message::Message(root)) = messages.last() else {
        bail!("discussion root is unavailable");
    };
    anyhow::ensure!(
        root.peer_id == tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: group }),
        "discussion root belongs to another group"
    );
    anyhow::ensure!(
        root.from_id
            .as_ref()
            .is_some_and(|sender| PeerId::from(sender.clone()) == channel),
        "discussion root belongs to another channel"
    );
    anyhow::ensure!(root.id > 0, "invalid discussion root ID");
    Ok(root)
}

/// Resolve display author and whether a discussion-group comment was authored
/// by the broadcast channel or linked discussion-group admin.
fn resolve_comment_author(
    sender_id: Option<PeerId>,
    sender_peer: Option<&Peer>,
    post_author: Option<&str>,
    channel_id: PeerId,
    group_id: PeerId,
    channel_name: Option<&str>,
    group_name: Option<&str>,
) -> (String, bool) {
    let by_channel =
        sender_id.is_none() || sender_id == Some(channel_id) || sender_id == Some(group_id);
    let trimmed_post_author = post_author.map(str::trim).filter(|s| !s.is_empty());
    let author = if sender_id.is_none() {
        // Anonymous discussion-group admin: Telegram omits `from_id`.
        trimmed_post_author
            .or(group_name)
            .or(channel_name)
            .unwrap_or("Channel")
            .to_string()
    } else {
        match sender_peer {
            Some(Peer::User(user)) => {
                let name = user.full_name();
                if name.is_empty() {
                    "Deleted account".into()
                } else {
                    name
                }
            }
            Some(peer) => peer
                .name()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    (sender_id == Some(channel_id))
                        .then_some(channel_name)
                        .flatten()
                })
                .or_else(|| {
                    (sender_id == Some(group_id))
                        .then_some(group_name)
                        .flatten()
                })
                .unwrap_or("Unknown author")
                .to_string(),
            None => trimmed_post_author
                .or_else(|| {
                    (sender_id == Some(channel_id))
                        .then_some(channel_name)
                        .flatten()
                })
                .or_else(|| {
                    (sender_id == Some(group_id))
                        .then_some(group_name)
                        .flatten()
                })
                .unwrap_or("Unknown author")
                .to_string(),
        }
    };
    (author, by_channel)
}

/// Fetch all distinct album roots atomically for one generated post.
async fn fetch_post(
    client: &Client,
    peer: PeerRef,
    channel_name: Option<&str>,
    post: &Post,
    metadata: &BTreeMap<i32, Option<Message>>,
) -> Result<Vec<FetchedDiscussion>> {
    let mut threads = BTreeMap::new();
    for id in &post.ids {
        let id = i32::try_from(*id).context("invalid channel message ID")?;
        let message = metadata
            .get(&id)
            .and_then(Option::as_ref)
            .context("missing channel message metadata")?;
        anyhow::ensure!(
            matches!(message.raw, tl::enums::Message::Message(_)),
            "channel message is unavailable"
        );
        let Some(group) = discussion_group(message) else {
            continue;
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        let tl::enums::messages::DiscussionMessage::Message(discussion) = client
            .invoke(&tl::functions::messages::GetDiscussionMessage {
                peer: peer.into(),
                msg_id: id,
            })
            .await?;
        let root = discussion_root(&discussion.messages, group, peer.id)?;
        let key = (group, root.id);
        if threads.contains_key(&key) {
            continue;
        }
        let peers = PeerMap::new(discussion.users.clone(), discussion.chats.clone());
        let group_peer_obj = peers
            .get(PeerId::channel(group))
            .context("missing discussion group access")?;
        let group_name = group_peer_obj
            .name()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let group_peer: PeerRef = group_peer_obj.into();
        let root_id = root.id;
        let comments = collect_comments(|offset| {
            fetch_page(
                client,
                group_peer,
                peer.id,
                channel_name,
                group_name.as_deref(),
                root_id,
                offset,
            )
        })
        .await?;
        if comments.is_empty() {
            continue;
        }
        threads.insert(
            key,
            FetchedDiscussion {
                peer_id: group,
                root_id,
                post_id: id as u64,
                comments,
            },
        );
    }
    Ok(threads.into_values().collect())
}

/// One raw API page, filtered to this exact group/thread with no side effects.
async fn fetch_page(
    client: &Client,
    peer: PeerRef,
    channel_id: PeerId,
    channel_name: Option<&str>,
    group_name: Option<&str>,
    root: i32,
    offset: i32,
) -> Result<ReplyPage> {
    tokio::time::sleep(Duration::from_millis(150)).await;
    let result = client
        .invoke(&tl::functions::messages::GetReplies {
            peer: peer.into(),
            msg_id: root,
            offset_id: offset,
            offset_date: 0,
            add_offset: 0,
            limit: 100,
            max_id: 0,
            min_id: 0,
            hash: 0,
        })
        .await?;
    let (messages, users, chats) = match result {
        tl::enums::messages::Messages::Messages(result) => {
            (result.messages, result.users, result.chats)
        }
        tl::enums::messages::Messages::Slice(result) => {
            (result.messages, result.users, result.chats)
        }
        tl::enums::messages::Messages::ChannelMessages(result) => {
            (result.messages, result.users, result.chats)
        }
        tl::enums::messages::Messages::NotModified(_) => bail!("unexpected unchanged reply page"),
    };
    let peers = PeerMap::new(users, chats);
    let mut comments = Vec::new();
    let mut oldest_id: Option<i32> = None;
    for raw in messages {
        let message = Message::from_raw(client, raw, Some(peer), &peers);
        oldest_id = Some(oldest_id.map_or(message.id(), |old| old.min(message.id())));
        let tl::enums::Message::Message(raw) = &message.raw else {
            continue;
        };
        if raw.id == root {
            continue;
        }
        anyhow::ensure!(
            message.peer_id() == peer.id,
            "reply belongs to another group"
        );
        let Some(tl::enums::MessageReplyHeader::Header(reply)) = &raw.reply_to else {
            bail!("comment has no thread identity");
        };
        anyhow::ensure!(
            reply.reply_to_top_id.or(reply.reply_to_msg_id) == Some(root),
            "reply belongs to another thread"
        );
        let sender_id = raw
            .from_id
            .as_ref()
            .map(|sender| PeerId::from(sender.clone()));
        let (author, by_channel) = resolve_comment_author(
            sender_id,
            message.sender(),
            raw.post_author.as_deref(),
            channel_id,
            peer.id,
            channel_name,
            group_name,
        );
        let has_media = raw.media.as_ref().is_some_and(|media| {
            !matches!(
                media,
                tl::enums::MessageMedia::Empty | tl::enums::MessageMedia::WebPage(_)
            )
        });
        let media = has_media.then(|| message.media()).flatten();
        comments.push(FetchedComment {
            comment: Comment {
                id: raw.id,
                author,
                date: message.date().to_rfc3339(),
                body_html: comment_html(&raw.message, raw.entities.as_deref().unwrap_or(&[])),
                reply_to: reply.reply_to_msg_id,
                has_media,
                media: Vec::new(),
                by_channel: Some(by_channel),
            },
            media,
        });
    }
    Ok(ReplyPage {
        comments,
        oldest_id,
    })
}

struct MtprotoMediaOptions<'a> {
    site: &'a Path,
    download_media: bool,
    want_photos: bool,
    want_videos: bool,
    want_files: bool,
    video_release_base: Option<&'a str>,
    media_releases: &'a BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PlannedDocKind {
    Audio { title: Option<String> },
    Video,
    Sticker,
    Document { name: String },
}

enum MtprotoMediaPlan {
    Reuse(CommentMedia),
    DownloadImage {
        file: String,
        storage: CommentMediaStorage,
        media_id: i64,
        declared_bytes: i64,
        download: super::ImageDownload,
    },
    DownloadDocument {
        kind: PlannedDocKind,
        file: String,
        storage: CommentMediaStorage,
        media_id: i64,
        declared_bytes: i64,
    },
    Unarchived {
        label: Option<String>,
    },
}

fn size_allowed_for(storage: CommentMediaStorage, bytes: i64) -> bool {
    match storage {
        CommentMediaStorage::Release => super::release_image_size_allowed(bytes),
        CommentMediaStorage::Local => super::local_file_size_allowed(bytes),
    }
}

fn previous_valid_archived(
    previous: Option<&Comment>,
    opts: &MtprotoMediaOptions<'_>,
) -> Option<Vec<CommentMedia>> {
    let prev = previous?;
    let valid = prev.media.iter().any(CommentMedia::is_archived)
        && prev.media.iter().all(|item| {
            !item.is_archived()
                || media_file_available(
                    opts.site,
                    item,
                    opts.video_release_base,
                    opts.media_releases,
                )
        });
    valid.then(|| prev.media.clone())
}

fn previous_matches_mtproto(
    previous: Option<&Comment>,
    opts: &MtprotoMediaOptions<'_>,
    expected_file: &str,
    expected_storage: CommentMediaStorage,
    expected_media_id: i64,
    declared_bytes: i64,
) -> Option<CommentMedia> {
    let prev = previous?;
    prev.media
        .iter()
        .find(|item| {
            let item_media_id = match item {
                CommentMedia::Photo { media_id, .. }
                | CommentMedia::Sticker { media_id, .. }
                | CommentMedia::Video { media_id, .. }
                | CommentMedia::Audio { media_id, .. }
                | CommentMedia::Document { media_id, .. } => *media_id,
                _ => None,
            };
            item.file() == Some(expected_file)
                && item.storage() == Some(expected_storage)
                && item.source() == Some(CommentMediaSource::Mtproto)
                && item_media_id == Some(expected_media_id)
                && (declared_bytes <= 0 || item.bytes() == Some(declared_bytes as u64))
                && media_file_available(
                    opts.site,
                    item,
                    opts.video_release_base,
                    opts.media_releases,
                )
        })
        .cloned()
}

fn confirmed_release_bytes(
    opts: &MtprotoMediaOptions<'_>,
    file: &str,
    declared_bytes: i64,
) -> Option<u64> {
    let expected = u64::try_from(declared_bytes).ok().filter(|&b| b > 0)?;
    let remote = release_file_available(
        opts.site,
        file,
        opts.video_release_base,
        opts.media_releases,
    )?;
    (remote == expected).then_some(remote)
}

fn plan_mtproto_comment_media(
    peer_id: i64,
    comment_id: i32,
    media: &TlMedia,
    previous: Option<&Comment>,
    opts: &MtprotoMediaOptions<'_>,
) -> MtprotoMediaPlan {
    match media {
        TlMedia::Photo(photo) => {
            if !opts.want_photos {
                if let Some(prev) = previous_valid_archived(previous, opts)
                    .and_then(|mut v| (v.len() == 1).then(|| v.remove(0)))
                {
                    return MtprotoMediaPlan::Reuse(prev);
                }
                return MtprotoMediaPlan::Unarchived { label: None };
            }
            let Ok(download) = super::image_download(media) else {
                return MtprotoMediaPlan::Unarchived { label: None };
            };
            let storage = if opts.video_release_base.is_some()
                && download.declared_bytes >= MAX_LOCAL_COMMENT_BYTES
            {
                CommentMediaStorage::Release
            } else {
                CommentMediaStorage::Local
            };
            if !size_allowed_for(storage, download.declared_bytes) {
                return MtprotoMediaPlan::Unarchived { label: None };
            }
            let file = comment_media_filename(peer_id, comment_id, 1, "jpg");
            if let Some(reused) = previous_matches_mtproto(
                previous,
                opts,
                &file,
                storage,
                photo.id(),
                download.declared_bytes,
            ) {
                return MtprotoMediaPlan::Reuse(reused);
            }
            if storage == CommentMediaStorage::Release {
                if let Some(bytes) = confirmed_release_bytes(opts, &file, download.declared_bytes) {
                    return MtprotoMediaPlan::Reuse(CommentMedia::Photo {
                        file,
                        storage,
                        source: Some(CommentMediaSource::Mtproto),
                        media_id: Some(photo.id()),
                        bytes: Some(bytes),
                        web_key: None,
                    });
                }
            }
            MtprotoMediaPlan::DownloadImage {
                file,
                storage,
                media_id: photo.id(),
                declared_bytes: download.declared_bytes,
                download,
            }
        }
        TlMedia::Document(doc) => {
            let mime = doc.mime_type().unwrap_or("");
            let size = doc.size();
            let raw_name = doc.name().trim();
            if mime.starts_with("audio/") {
                let title = super::audio_label(doc.audio_title(), doc.performer())
                    .or_else(|| (!raw_name.is_empty()).then(|| raw_name.to_owned()));
                let storage =
                    if opts.video_release_base.is_some() && size >= MAX_LOCAL_COMMENT_BYTES {
                        CommentMediaStorage::Release
                    } else {
                        CommentMediaStorage::Local
                    };
                if !size_allowed_for(storage, size) {
                    return MtprotoMediaPlan::Unarchived { label: title };
                }
                let file = comment_media_filename(peer_id, comment_id, 1, super::audio_ext(mime));
                if let Some(reused) =
                    previous_matches_mtproto(previous, opts, &file, storage, doc.id(), size)
                {
                    return MtprotoMediaPlan::Reuse(reused);
                }
                if storage == CommentMediaStorage::Release {
                    if let Some(bytes) = confirmed_release_bytes(opts, &file, size) {
                        return MtprotoMediaPlan::Reuse(CommentMedia::Audio {
                            file,
                            storage,
                            title,
                            source: Some(CommentMediaSource::Mtproto),
                            media_id: Some(doc.id()),
                            bytes: Some(bytes),
                        });
                    }
                }
                MtprotoMediaPlan::DownloadDocument {
                    kind: PlannedDocKind::Audio { title },
                    file,
                    storage,
                    media_id: doc.id(),
                    declared_bytes: size,
                }
            } else if mime.starts_with("video/") {
                if !opts.want_videos {
                    if let Some(prev) = previous_valid_archived(previous, opts)
                        .and_then(|mut v| (v.len() == 1).then(|| v.remove(0)))
                    {
                        return MtprotoMediaPlan::Reuse(prev);
                    }
                    return MtprotoMediaPlan::Unarchived { label: None };
                }
                let storage = if opts.video_release_base.is_some() {
                    CommentMediaStorage::Release
                } else {
                    CommentMediaStorage::Local
                };
                if !size_allowed_for(storage, size) {
                    return MtprotoMediaPlan::Unarchived { label: None };
                }
                let file = comment_media_filename(peer_id, comment_id, 1, super::video_ext(mime));
                if let Some(reused) =
                    previous_matches_mtproto(previous, opts, &file, storage, doc.id(), size)
                {
                    return MtprotoMediaPlan::Reuse(reused);
                }
                if storage == CommentMediaStorage::Release {
                    if let Some(bytes) = confirmed_release_bytes(opts, &file, size) {
                        return MtprotoMediaPlan::Reuse(CommentMedia::Video {
                            file,
                            storage,
                            source: Some(CommentMediaSource::Mtproto),
                            media_id: Some(doc.id()),
                            bytes: Some(bytes),
                        });
                    }
                }
                MtprotoMediaPlan::DownloadDocument {
                    kind: PlannedDocKind::Video,
                    file,
                    storage,
                    media_id: doc.id(),
                    declared_bytes: size,
                }
            } else if let Some(ext) = opts
                .want_photos
                .then(|| super::image_document_ext(mime, raw_name))
                .flatten()
            {
                let label = (!raw_name.is_empty()).then(|| raw_name.to_owned());
                let storage =
                    if opts.video_release_base.is_some() && size >= MAX_LOCAL_COMMENT_BYTES {
                        CommentMediaStorage::Release
                    } else {
                        CommentMediaStorage::Local
                    };
                if !size_allowed_for(storage, size) {
                    return MtprotoMediaPlan::Unarchived { label };
                }
                let Ok(download) = super::image_download(media) else {
                    return MtprotoMediaPlan::Unarchived { label };
                };
                let file = comment_media_filename(peer_id, comment_id, 1, ext);
                if let Some(reused) =
                    previous_matches_mtproto(previous, opts, &file, storage, doc.id(), size)
                {
                    return MtprotoMediaPlan::Reuse(reused);
                }
                if storage == CommentMediaStorage::Release {
                    if let Some(bytes) = confirmed_release_bytes(opts, &file, size) {
                        return MtprotoMediaPlan::Reuse(CommentMedia::Photo {
                            file,
                            storage,
                            source: Some(CommentMediaSource::Mtproto),
                            media_id: Some(doc.id()),
                            bytes: Some(bytes),
                            web_key: None,
                        });
                    }
                }
                MtprotoMediaPlan::DownloadImage {
                    file,
                    storage,
                    media_id: doc.id(),
                    declared_bytes: size,
                    download,
                }
            } else {
                let label = (!raw_name.is_empty()).then(|| raw_name.to_owned());
                if !opts.want_files {
                    if let Some(prev) = previous_valid_archived(previous, opts)
                        .and_then(|mut v| (v.len() == 1).then(|| v.remove(0)))
                    {
                        return MtprotoMediaPlan::Reuse(prev);
                    }
                    return MtprotoMediaPlan::Unarchived { label };
                }
                let name = label.clone().unwrap_or_else(|| "file".to_owned());
                let archive_ext = tar_xz_ext(&name);
                let storage = if opts.video_release_base.is_some()
                    && (archive_ext.is_some() || size >= MAX_LOCAL_COMMENT_BYTES)
                {
                    CommentMediaStorage::Release
                } else {
                    CommentMediaStorage::Local
                };
                if !size_allowed_for(storage, size) {
                    return MtprotoMediaPlan::Unarchived { label: Some(name) };
                }
                let ext = archive_ext.unwrap_or_else(|| super::file_ext(&name));
                let file = comment_media_filename(peer_id, comment_id, 1, &ext);
                if let Some(reused) =
                    previous_matches_mtproto(previous, opts, &file, storage, doc.id(), size)
                {
                    return MtprotoMediaPlan::Reuse(reused);
                }
                if storage == CommentMediaStorage::Release {
                    if let Some(bytes) = confirmed_release_bytes(opts, &file, size) {
                        return MtprotoMediaPlan::Reuse(CommentMedia::Document {
                            file,
                            name,
                            storage,
                            source: Some(CommentMediaSource::Mtproto),
                            media_id: Some(doc.id()),
                            bytes: Some(bytes),
                        });
                    }
                }
                MtprotoMediaPlan::DownloadDocument {
                    kind: PlannedDocKind::Document { name },
                    file,
                    storage,
                    media_id: doc.id(),
                    declared_bytes: size,
                }
            }
        }
        TlMedia::Sticker(sticker) => {
            let doc = &sticker.document;
            let mime = doc.mime_type().unwrap_or("");
            let size = doc.size();
            if mime.starts_with("image/") {
                if !size_allowed_for(CommentMediaStorage::Local, size) {
                    return MtprotoMediaPlan::Unarchived { label: None };
                }
                let ext = super::image_document_ext(mime, doc.name()).unwrap_or("webp");
                let file = comment_media_filename(peer_id, comment_id, 1, ext);
                if let Some(reused) = previous_matches_mtproto(
                    previous,
                    opts,
                    &file,
                    CommentMediaStorage::Local,
                    doc.id(),
                    size,
                ) {
                    return MtprotoMediaPlan::Reuse(reused);
                }
                MtprotoMediaPlan::DownloadDocument {
                    kind: PlannedDocKind::Sticker,
                    file,
                    storage: CommentMediaStorage::Local,
                    media_id: doc.id(),
                    declared_bytes: size,
                }
            } else if mime.starts_with("video/") {
                if !opts.want_videos {
                    if let Some(prev) = previous_valid_archived(previous, opts)
                        .and_then(|mut v| (v.len() == 1).then(|| v.remove(0)))
                    {
                        return MtprotoMediaPlan::Reuse(prev);
                    }
                    return MtprotoMediaPlan::Unarchived { label: None };
                }
                let storage = if opts.video_release_base.is_some() {
                    CommentMediaStorage::Release
                } else {
                    CommentMediaStorage::Local
                };
                if !size_allowed_for(storage, size) {
                    return MtprotoMediaPlan::Unarchived { label: None };
                }
                let file = comment_media_filename(peer_id, comment_id, 1, super::video_ext(mime));
                if let Some(reused) =
                    previous_matches_mtproto(previous, opts, &file, storage, doc.id(), size)
                {
                    return MtprotoMediaPlan::Reuse(reused);
                }
                if storage == CommentMediaStorage::Release {
                    if let Some(bytes) = confirmed_release_bytes(opts, &file, size) {
                        return MtprotoMediaPlan::Reuse(CommentMedia::Video {
                            file,
                            storage,
                            source: Some(CommentMediaSource::Mtproto),
                            media_id: Some(doc.id()),
                            bytes: Some(bytes),
                        });
                    }
                }
                MtprotoMediaPlan::DownloadDocument {
                    kind: PlannedDocKind::Video,
                    file,
                    storage,
                    media_id: doc.id(),
                    declared_bytes: size,
                }
            } else {
                MtprotoMediaPlan::Unarchived { label: None }
            }
        }
        _ => MtprotoMediaPlan::Unarchived { label: None },
    }
}

fn destination_for(site: &Path, storage: CommentMediaStorage, file: &str) -> std::path::PathBuf {
    match storage {
        CommentMediaStorage::Local => local_media_path(site, file),
        CommentMediaStorage::Release => release_staging_path(site, file),
    }
}

async fn download_comment_document(
    client: &Client,
    media: &TlMedia,
    dest: &Path,
    declared_bytes: i64,
    comment_id: i32,
    until: tokio::time::Instant,
) -> Result<u64> {
    if let Ok(meta) = tokio::fs::metadata(dest).await {
        let len = meta.len();
        if meta.is_file() && len > 0 && (declared_bytes <= 0 || len == declared_bytes as u64) {
            return Ok(len);
        }
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let ext = dest.extension().and_then(|e| e.to_str()).unwrap_or("media");
    let part = dest.with_extension(format!("{ext}.part"));
    let _ = tokio::fs::remove_file(&part).await;
    let res = tokio::time::timeout_at(until, client.download_media(media, &part))
        .await
        .context("comment media download timed out")
        .and_then(|r| r.map_err(anyhow::Error::from));
    if let Err(error) = res {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(error);
    }
    let bytes = tokio::fs::metadata(&part).await?.len();
    if bytes == 0 || (declared_bytes > 0 && bytes != declared_bytes as u64) {
        let _ = tokio::fs::remove_file(&part).await;
        bail!("comment {comment_id}: downloaded {bytes} media bytes, expected {declared_bytes}");
    }
    tokio::fs::rename(&part, dest)
        .await
        .with_context(|| format!("finishing comment {comment_id} media"))?;
    Ok(bytes)
}

async fn archive_post_media(
    client: &Client,
    threads: Vec<FetchedDiscussion>,
    previous: &BTreeMap<(i64, i32), Comment>,
    opts: &MtprotoMediaOptions<'_>,
    deadline: tokio::time::Instant,
) -> (Vec<Discussion>, Option<anyhow::Error>) {
    let mut out = Vec::with_capacity(threads.len());
    let mut rate_limit_error: Option<anyhow::Error> = None;

    for thread in threads {
        let mut comments = Vec::with_capacity(thread.comments.len());
        for fetched in thread.comments {
            let mut comment = fetched.comment;
            if comment.has_media {
                let prev = previous.get(&(thread.peer_id, comment.id));
                if !opts.download_media {
                    if let Some(saved) = prev.filter(|p| !p.media.is_empty()) {
                        comment.media = saved.media.clone();
                    }
                } else if let Some(tl_media) = fetched.media.as_ref() {
                    let plan = plan_mtproto_comment_media(
                        thread.peer_id,
                        comment.id,
                        tl_media,
                        prev,
                        opts,
                    );
                    match plan {
                        MtprotoMediaPlan::Reuse(item) => comment.media.push(item),
                        MtprotoMediaPlan::Unarchived { label } => {
                            comment.media.push(CommentMedia::Unarchived {
                                label,
                                source: Some(CommentMediaSource::Mtproto),
                            });
                        }
                        MtprotoMediaPlan::DownloadImage {
                            file,
                            storage,
                            media_id,
                            declared_bytes,
                            download,
                        } => {
                            if rate_limit_error.is_some() || tokio::time::Instant::now() >= deadline
                            {
                                if let Some(saved) = previous_valid_archived(prev, opts) {
                                    comment.media = saved;
                                }
                            } else {
                                let dest = destination_for(opts.site, storage, &file);
                                let until = deadline
                                    .min(tokio::time::Instant::now() + DISCUSSION_MEDIA_TIMEOUT);
                                let dl_res = async {
                                    if let Some(parent) = dest.parent() {
                                        tokio::fs::create_dir_all(parent).await?;
                                    }
                                    tokio::time::timeout_at(
                                        until,
                                        super::download_image_to_cache(
                                            client, &download, &dest, comment.id,
                                        ),
                                    )
                                    .await
                                    .context("comment image download timed out")
                                    .and_then(|r| r)?;
                                    let len = tokio::fs::metadata(&dest).await?.len();
                                    anyhow::ensure!(
                                        len > 0
                                            && (declared_bytes <= 0
                                                || len == declared_bytes as u64),
                                        "comment {}: invalid image bytes {len}",
                                        comment.id
                                    );
                                    Ok::<u64, anyhow::Error>(len)
                                }
                                .await;
                                match dl_res {
                                    Ok(bytes) => comment.media.push(CommentMedia::Photo {
                                        file,
                                        storage,
                                        source: Some(CommentMediaSource::Mtproto),
                                        media_id: Some(media_id),
                                        bytes: Some(bytes),
                                        web_key: None,
                                    }),
                                    Err(err) => {
                                        tracing::warn!(
                                            "MTProto: comment {} image skipped: {err:#}",
                                            comment.id
                                        );
                                        if let Some(saved) = previous_valid_archived(prev, opts) {
                                            comment.media = saved;
                                        }
                                        if is_flood_wait(&err) {
                                            rate_limit_error = Some(err);
                                        }
                                    }
                                }
                            }
                        }
                        MtprotoMediaPlan::DownloadDocument {
                            kind,
                            file,
                            storage,
                            media_id,
                            declared_bytes,
                        } => {
                            if rate_limit_error.is_some() || tokio::time::Instant::now() >= deadline
                            {
                                if let Some(saved) = previous_valid_archived(prev, opts) {
                                    comment.media = saved;
                                }
                            } else {
                                let dest = destination_for(opts.site, storage, &file);
                                let until = deadline
                                    .min(tokio::time::Instant::now() + DISCUSSION_MEDIA_TIMEOUT);
                                match download_comment_document(
                                    client,
                                    tl_media,
                                    &dest,
                                    declared_bytes,
                                    comment.id,
                                    until,
                                )
                                .await
                                {
                                    Ok(bytes) => {
                                        let item = match kind {
                                            PlannedDocKind::Audio { title } => {
                                                CommentMedia::Audio {
                                                    file,
                                                    storage,
                                                    title,
                                                    source: Some(CommentMediaSource::Mtproto),
                                                    media_id: Some(media_id),
                                                    bytes: Some(bytes),
                                                }
                                            }
                                            PlannedDocKind::Video => CommentMedia::Video {
                                                file,
                                                storage,
                                                source: Some(CommentMediaSource::Mtproto),
                                                media_id: Some(media_id),
                                                bytes: Some(bytes),
                                            },
                                            PlannedDocKind::Sticker => CommentMedia::Sticker {
                                                file,
                                                storage,
                                                source: Some(CommentMediaSource::Mtproto),
                                                media_id: Some(media_id),
                                                bytes: Some(bytes),
                                                web_key: None,
                                            },
                                            PlannedDocKind::Document { name } => {
                                                CommentMedia::Document {
                                                    file,
                                                    name,
                                                    storage,
                                                    source: Some(CommentMediaSource::Mtproto),
                                                    media_id: Some(media_id),
                                                    bytes: Some(bytes),
                                                }
                                            }
                                        };
                                        comment.media.push(item);
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            "MTProto: comment {} media skipped: {err:#}",
                                            comment.id
                                        );
                                        if let Some(saved) = previous_valid_archived(prev, opts) {
                                            comment.media = saved;
                                        }
                                        if is_flood_wait(&err) {
                                            rate_limit_error = Some(err);
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    comment.media.push(CommentMedia::Unarchived {
                        label: None,
                        source: Some(CommentMediaSource::Mtproto),
                    });
                }
            }
            comments.push(comment);
        }
        out.push(Discussion {
            peer_id: thread.peer_id,
            root_id: thread.root_id,
            post_id: thread.post_id,
            comments,
        });
    }
    (out, rate_limit_error)
}

fn is_flood_wait(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<grammers_mtsender::InvocationError>(),
            Some(grammers_mtsender::InvocationError::Rpc(rpc)) if rpc.code == 420
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic errors test policy without a session or live Telegram traffic.
    #[tokio::test]
    async fn rate_limits_and_timeouts_stop_requests_but_bad_threads_do_not() {
        let rpc = |code, name: &str| {
            anyhow::Error::from(grammers_mtsender::InvocationError::Rpc(
                grammers_mtsender::RpcError::from(tl::types::RpcError {
                    error_code: code,
                    error_message: name.into(),
                }),
            ))
            .context("fetching discussion")
        };
        assert!(should_stop_requests(&rpc(420, "FLOOD_WAIT_120")));
        assert!(!should_stop_requests(&rpc(400, "MSG_ID_INVALID")));
        let timeout = tokio::time::timeout(Duration::ZERO, std::future::pending::<()>())
            .await
            .unwrap_err();
        assert!(should_stop_requests(
            &anyhow::Error::from(timeout).context("fetching discussion")
        ));

        let mut archive = Archive::empty("channel");
        let saved = vec![Discussion {
            peer_id: 200,
            root_id: 10,
            post_id: 42,
            comments: vec![comment(11, "saved")],
        }];
        archive.posts.insert(42, saved.clone());
        let failure =
            apply_snapshot(&mut archive, 42, Err(rpc(420, "FLOOD_WAIT_120"))).unwrap_err();
        assert!(should_stop_requests(&failure));
        assert_eq!(archive.next_post_id, Some(43));
        assert_eq!(archive.posts.get(&42), Some(&saved));
    }

    /// Service-only pages still advance the cursor; they are not empty threads.
    #[tokio::test]
    async fn pagination_continues_past_a_service_only_page() {
        let result = collect_comments(|offset| {
            std::future::ready(Ok(match offset {
                0 => page(Vec::new(), Some(20)),
                20 => page(vec![comment(11, "older")], Some(11)),
                11 => page(Vec::new(), None),
                _ => panic!("unexpected offset"),
            }))
        })
        .await
        .unwrap();
        let comments: Vec<Comment> = result.into_iter().map(|f| f.comment).collect();
        assert_eq!(comments, vec![comment(11, "older")]);
    }

    /// Raw channel/group fixture without any Telegram account or client session.
    fn root_message(id: i32, group: i64, sender: i64) -> tl::types::Message {
        tl::types::Message {
            out: false,
            mentioned: false,
            media_unread: false,
            silent: false,
            post: false,
            from_scheduled: false,
            legacy: false,
            edit_hide: false,
            pinned: false,
            noforwards: false,
            invert_media: false,
            offline: false,
            video_processing_pending: false,
            paid_suggested_post_stars: false,
            paid_suggested_post_ton: false,
            id,
            from_id: Some(tl::types::PeerChannel { channel_id: sender }.into()),
            from_boosts_applied: None,
            peer_id: tl::types::PeerChannel { channel_id: group }.into(),
            saved_peer_id: None,
            fwd_from: None,
            via_bot_id: None,
            via_business_bot_id: None,
            reply_to: None,
            date: 0,
            message: "Root".into(),
            media: None,
            reply_markup: None,
            entities: None,
            views: None,
            forwards: None,
            replies: None,
            edit_date: None,
            post_author: None,
            grouped_id: None,
            reactions: None,
            restriction_reason: None,
            ttl_period: None,
            quick_reply_shortcut_id: None,
            effect: None,
            factcheck: None,
            report_delivery_until_date: None,
            paid_message_stars: None,
            suggested_post: None,
        }
    }

    /// Forward provenance can belong to another channel even though the linked
    /// public channel is the sender of the automatically forwarded root.
    #[test]
    fn discussion_root_accepts_original_forward_from_another_channel() {
        let mut root = root_message(10, 200, 100);
        root.fwd_from = Some(
            tl::types::MessageFwdHeader {
                imported: false,
                saved_out: false,
                from_id: Some(tl::types::PeerChannel { channel_id: 300 }.into()),
                from_name: None,
                date: 0,
                channel_post: Some(999),
                post_author: None,
                saved_from_peer: None,
                saved_from_msg_id: None,
                saved_from_id: None,
                saved_from_name: None,
                saved_date: None,
                psa_type: None,
            }
            .into(),
        );
        let messages = [root_message(11, 200, 400).into(), root.clone().into()];
        assert_eq!(
            discussion_root(&messages, 200, PeerId::channel(100)).unwrap(),
            &root
        );
    }

    /// Only the final API message is the root; do not search newer comments for
    /// a plausible replacement when the root's identity is invalid.
    #[test]
    fn discussion_root_rejects_other_groups_senders_and_missing_roots() {
        let channel = PeerId::channel(100);
        for wrong in [root_message(10, 201, 100), root_message(10, 200, 101)] {
            let messages = [root_message(11, 200, 100).into(), wrong.into()];
            assert!(discussion_root(&messages, 200, channel).is_err());
        }
        assert!(discussion_root(&[], 200, channel).is_err());
        let unavailable = [tl::types::MessageEmpty {
            id: 10,
            peer_id: None,
        }
        .into()];
        assert!(discussion_root(&unavailable, 200, channel).is_err());
        let root = root_message(10, 200, 100);
        assert_eq!(
            discussion_root(&[root.clone().into()], 200, channel).unwrap(),
            &root
        );
    }

    /// A text-only comment fixture, independent of real accounts and Telegram.
    fn comment(id: i32, body: &str) -> Comment {
        Comment {
            id,
            author: "Alice".into(),
            date: "2026-10-12T10:00:00Z".into(),
            body_html: body.into(),
            reply_to: None,
            has_media: false,
            media: vec![],
            by_channel: Some(false),
        }
    }

    #[test]
    fn resolve_comment_author_identifies_channel_and_anonymous_admins() {
        let channel = PeerId::channel(100);
        let group = PeerId::channel(200);
        let other_channel = PeerId::channel(300);
        let user = PeerId::user(400);

        // Anonymous discussion-group admin (`from_id == None`) uses post_author or group name.
        assert_eq!(
            resolve_comment_author(
                None,
                None,
                None,
                channel,
                group,
                Some("My Channel"),
                Some("My Channel Chat"),
            ),
            ("My Channel Chat".into(), true)
        );
        assert_eq!(
            resolve_comment_author(
                None,
                None,
                Some("Vitaly"),
                channel,
                group,
                Some("My Channel"),
                Some("My Channel Chat"),
            ),
            ("Vitaly".into(), true)
        );
        // Posted as the broadcast channel itself.
        assert_eq!(
            resolve_comment_author(
                Some(channel),
                None,
                None,
                channel,
                group,
                Some("My Channel"),
                Some("My Channel Chat"),
            ),
            ("My Channel".into(), true)
        );
        // Posted as the linked discussion group.
        assert_eq!(
            resolve_comment_author(
                Some(group),
                None,
                None,
                channel,
                group,
                Some("My Channel"),
                Some("My Channel Chat"),
            ),
            ("My Channel Chat".into(), true)
        );
        // Third-party Send-As channel and regular user are NOT channel admins.
        assert_eq!(
            resolve_comment_author(
                Some(other_channel),
                None,
                None,
                channel,
                group,
                Some("My Channel"),
                Some("My Channel Chat"),
            ),
            ("Unknown author".into(), false)
        );
        assert_eq!(
            resolve_comment_author(
                Some(user),
                None,
                None,
                channel,
                group,
                Some("My Channel"),
                Some("My Channel Chat"),
            ),
            ("Unknown author".into(), false)
        );
    }

    /// Mock pages retain old raw message IDs even when no visible comment exists.
    fn page(comments: Vec<Comment>, oldest_id: Option<i32>) -> ReplyPage {
        ReplyPage {
            comments: comments
                .into_iter()
                .map(|comment| FetchedComment {
                    comment,
                    media: None,
                })
                .collect(),
            oldest_id,
        }
    }

    #[tokio::test]
    async fn pagination_fetches_all_pages_in_chronological_order() {
        let mut calls = Vec::new();
        let result = collect_comments(|offset| {
            calls.push(offset);
            std::future::ready(Ok(match offset {
                0 => page(vec![comment(13, "last"), comment(12, "middle")], Some(12)),
                12 => page(vec![comment(11, "first")], Some(11)),
                11 => page(Vec::new(), None),
                _ => panic!("unexpected offset"),
            }))
        })
        .await
        .unwrap();
        assert_eq!(calls, [0, 12, 11]);
        assert_eq!(
            result.iter().map(|c| c.comment.id).collect::<Vec<_>>(),
            [11, 12, 13]
        );
    }

    #[tokio::test]
    async fn incomplete_pagination_never_replaces_the_saved_discussion() {
        let mut archive = Archive::empty("channel");
        let old = vec![Discussion {
            peer_id: 200,
            root_id: 10,
            post_id: 42,
            comments: vec![comment(11, "saved")],
        }];
        archive.posts.insert(42, old.clone());
        let result = collect_comments(|offset| {
            std::future::ready(if offset == 0 {
                Ok(page(vec![comment(12, "partial")], Some(12)))
            } else {
                Err(anyhow::anyhow!("mock timeout"))
            })
        })
        .await
        .map(|comments| {
            vec![Discussion {
                peer_id: 200,
                root_id: 10,
                post_id: 42,
                comments: comments.into_iter().map(|f| f.comment).collect(),
            }]
        });
        assert!(apply_snapshot(&mut archive, 42, result).is_err());
        assert_eq!(archive.posts.get(&42), Some(&old));
    }

    #[tokio::test]
    async fn pagination_rejects_a_nonadvancing_server_cursor() {
        let result =
            collect_comments(|_| std::future::ready(Ok(page(vec![comment(12, "same")], Some(12)))))
                .await;
        assert!(result.is_err());
    }

    #[test]
    fn complete_snapshots_replace_edits_and_deletions_and_clear_zero_comments() {
        let mut archive = Archive::empty("channel");
        archive.posts.insert(
            42,
            vec![Discussion {
                peer_id: 200,
                root_id: 10,
                post_id: 42,
                comments: vec![comment(11, "old"), comment(12, "deleted")],
            }],
        );
        let edited = vec![Discussion {
            peer_id: 200,
            root_id: 10,
            post_id: 42,
            comments: vec![comment(11, "edited")],
        }];
        apply_snapshot(&mut archive, 42, Ok(edited.clone())).unwrap();
        assert_eq!(archive.posts.get(&42), Some(&edited));
        apply_snapshot(&mut archive, 42, Ok(Vec::new())).unwrap();
        assert!(!archive.posts.contains_key(&42));
    }

    #[test]
    fn literal_comment_html_is_escaped_and_utf16_formatting_keeps_emoji() {
        assert_eq!(
            comment_html("<script>&'\"\n", &[]),
            "&lt;script&gt;&amp;&#39;&quot;\n"
        );
        let entities = vec![tl::types::MessageEntityBold {
            offset: 2,
            length: 4,
        }
        .into()];
        assert_eq!(
            comment_html("😀bold <b>", &entities),
            "😀<b>bold</b> &lt;b&gt;"
        );
        let invalid = vec![tl::types::MessageEntityBold {
            offset: 1,
            length: 3,
        }
        .into()];
        assert_eq!(comment_html("😀bold", &invalid), "😀bold");
    }

    #[test]
    fn comment_links_escape_attributes_and_disallow_active_url_schemes() {
        let link = |url: &str| {
            vec![tl::types::MessageEntityTextUrl {
                offset: 0,
                length: 4,
                url: url.into(),
            }
            .into()]
        };
        assert_eq!(comment_html("link", &link("javascript:alert(1)")), "link");
        assert_eq!(
            comment_html("link", &link("https://example.test/?q='&x=1")),
            "<a href='https://example.test/?q=&#39;&amp;x=1'>link</a>"
        );
    }

    #[test]
    fn nested_and_crossing_entities_never_produce_misnested_html() {
        let nested = vec![
            tl::types::MessageEntityBold {
                offset: 0,
                length: 4,
            }
            .into(),
            tl::types::MessageEntityItalic {
                offset: 1,
                length: 2,
            }
            .into(),
        ];
        assert_eq!(comment_html("abcd", &nested), "<b>a<i>bc</i>d</b>");
        let crossing = vec![
            tl::types::MessageEntityBold {
                offset: 0,
                length: 3,
            }
            .into(),
            tl::types::MessageEntityItalic {
                offset: 1,
                length: 3,
            }
            .into(),
        ];
        assert_eq!(comment_html("abcd", &crossing), "<b>abc</b>d");
    }

    #[test]
    fn request_budget_stops_before_deadline_can_truncate_a_timeout() {
        let now = tokio::time::Instant::now();
        let required = DISCUSSION_POST_TIMEOUT;
        assert!(has_request_budget(
            now,
            now + required + Duration::from_secs(1),
            required
        ));
        assert!(has_request_budget(now, now + required, required));
        assert!(!has_request_budget(
            now,
            now + required - Duration::from_secs(1),
            required
        ));
        assert!(!has_request_budget(
            now + Duration::from_secs(5),
            now,
            required
        ));
    }

    fn synthetic_photo(id: i64, size: i32) -> TlMedia {
        TlMedia::Photo(grammers_client::types::Photo::from_raw(
            tl::types::Photo {
                has_stickers: false,
                id,
                access_hash: 1,
                file_reference: vec![1],
                date: 0,
                sizes: vec![tl::types::PhotoSize {
                    r#type: "y".into(),
                    w: 1280,
                    h: 800,
                    size,
                }
                .into()],
                video_sizes: None,
                dc_id: 2,
            }
            .into(),
        ))
    }

    fn synthetic_doc(
        id: i64,
        mime: &str,
        size: i64,
        attrs: Vec<tl::enums::DocumentAttribute>,
    ) -> TlMedia {
        let raw = tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: false,
            round: false,
            voice: false,
            document: Some(
                tl::types::Document {
                    id,
                    access_hash: 1,
                    file_reference: vec![1],
                    date: 0,
                    mime_type: mime.into(),
                    size,
                    thumbs: None,
                    video_thumbs: None,
                    dc_id: 2,
                    attributes: attrs,
                }
                .into(),
            ),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        };
        TlMedia::from_raw(tl::enums::MessageMedia::Document(raw)).unwrap()
    }

    #[test]
    fn mtproto_media_planner_classifies_offloads_and_reuses_cached_or_released_assets() {
        let site =
            std::env::temp_dir().join(format!("tg2zola-mtproto-disc-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&site);
        std::fs::create_dir_all(site.join(crate::discussions::COMMENT_MEDIA_DIR)).unwrap();

        let release_base = Some("https://github.com/o/r/releases/download/media");
        let inv = BTreeMap::from([("comment-200-2630-01.mp4".to_string(), 123_456u64)]);
        let opts = MtprotoMediaOptions {
            site: &site,
            download_media: true,
            want_photos: true,
            want_videos: true,
            want_files: true,
            video_release_base: release_base,
            media_releases: &inv,
        };

        // Video matching confirmed Release asset size -> Reuse without downloading!
        let video_match = synthetic_doc(501, "video/mp4", 123_456, vec![]);
        assert!(matches!(
            plan_mtproto_comment_media(200, 2630, &video_match, None, &opts),
            MtprotoMediaPlan::Reuse(CommentMedia::Video {
                file,
                storage: CommentMediaStorage::Release,
                source: Some(CommentMediaSource::Mtproto),
                media_id: Some(501),
                bytes: Some(123_456),
            }) if file == "comment-200-2630-01.mp4"
        ));

        // Video with mismatched byte size -> re-download into Release staging!
        let video_changed = synthetic_doc(501, "video/mp4", 999_999, vec![]);
        assert!(matches!(
            plan_mtproto_comment_media(200, 2630, &video_changed, None, &opts),
            MtprotoMediaPlan::DownloadDocument {
                kind: PlannedDocKind::Video,
                file,
                storage: CommentMediaStorage::Release,
                media_id: 501,
                declared_bytes: 999_999,
            } if file == "comment-200-2630-01.mp4"
        ));

        // Photo -> DownloadImage locally; once present + matching previous record -> Reuse!
        let photo = synthetic_photo(701, 4200);
        assert!(matches!(
            plan_mtproto_comment_media(200, 10, &photo, None, &opts),
            MtprotoMediaPlan::DownloadImage {
                file,
                storage: CommentMediaStorage::Local,
                media_id: 701,
                declared_bytes: 4200,
                ..
            } if file == "comment-200-10-01.jpg"
        ));
        std::fs::write(
            local_media_path(&site, "comment-200-10-01.jpg"),
            vec![1u8; 4200],
        )
        .unwrap();
        let prev_photo = Comment {
            id: 10,
            author: "A".into(),
            date: "2026-10-12T10:00:00Z".into(),
            body_html: String::new(),
            reply_to: None,
            has_media: true,
            media: vec![CommentMedia::Photo {
                file: "comment-200-10-01.jpg".into(),
                storage: CommentMediaStorage::Local,
                source: Some(CommentMediaSource::Mtproto),
                media_id: Some(701),
                bytes: Some(4200),
                web_key: None,
            }],
            by_channel: Some(false),
        };
        assert!(matches!(
            plan_mtproto_comment_media(200, 10, &photo, Some(&prev_photo), &opts),
            MtprotoMediaPlan::Reuse(CommentMedia::Photo { .. })
        ));

        // Audio with title + performer -> Local Audio; large (>=50 MiB) audio -> Release Audio.
        let audio = synthetic_doc(
            702,
            "audio/mpeg",
            5_000,
            vec![tl::types::DocumentAttributeAudio {
                voice: false,
                duration: 180,
                title: Some("русский язык".into()),
                performer: Some("тема креста".into()),
                waveform: None,
            }
            .into()],
        );
        assert!(matches!(
            plan_mtproto_comment_media(200, 718, &audio, None, &opts),
            MtprotoMediaPlan::DownloadDocument {
                kind: PlannedDocKind::Audio { title: Some(t) },
                file,
                storage: CommentMediaStorage::Local,
                ..
            } if file == "comment-200-718-01.mp3" && t == "тема креста — русский язык"
        ));
        let big_audio = synthetic_doc(703, "audio/mpeg", MAX_LOCAL_COMMENT_BYTES, vec![]);
        assert!(matches!(
            plan_mtproto_comment_media(200, 719, &big_audio, None, &opts),
            MtprotoMediaPlan::DownloadDocument {
                kind: PlannedDocKind::Audio { .. },
                storage: CommentMediaStorage::Release,
                ..
            }
        ));

        // `.tar.xz` document -> Release; normal PDF -> Local; >2 GiB -> Unarchived.
        let tar = synthetic_doc(
            704,
            "application/x-xz",
            1024,
            vec![tl::types::DocumentAttributeFilename {
                file_name: "dump.tar.xz".into(),
            }
            .into()],
        );
        assert!(matches!(
            plan_mtproto_comment_media(200, 20, &tar, None, &opts),
            MtprotoMediaPlan::DownloadDocument {
                kind: PlannedDocKind::Document { name },
                file,
                storage: CommentMediaStorage::Release,
                ..
            } if file == "comment-200-20-01.tar.xz" && name == "dump.tar.xz"
        ));
        let huge = synthetic_doc(
            705,
            "application/octet-stream",
            2 * 1024 * 1024 * 1024,
            vec![tl::types::DocumentAttributeFilename {
                file_name: "huge.bin".into(),
            }
            .into()],
        );
        assert!(matches!(
            plan_mtproto_comment_media(200, 21, &huge, None, &opts),
            MtprotoMediaPlan::Unarchived { label: Some(l) } if l == "huge.bin"
        ));

        // Static webp sticker -> Sticker; animated TGS sticker -> Unarchived.
        let sticker_attr = tl::types::DocumentAttributeSticker {
            mask: false,
            alt: "😀".into(),
            stickerset: tl::enums::InputStickerSet::Empty,
            mask_coords: None,
        }
        .into();
        let webp_sticker = synthetic_doc(706, "image/webp", 2048, vec![sticker_attr]);
        assert!(matches!(
            plan_mtproto_comment_media(200, 22, &webp_sticker, None, &opts),
            MtprotoMediaPlan::DownloadDocument {
                kind: PlannedDocKind::Sticker,
                file,
                storage: CommentMediaStorage::Local,
                ..
            } if file == "comment-200-22-01.webp"
        ));
        let tgs_sticker = synthetic_doc(
            707,
            "application/x-tgsticker",
            2048,
            vec![
                tl::types::DocumentAttributeSticker {
                    mask: false,
                    alt: "😀".into(),
                    stickerset: tl::enums::InputStickerSet::Empty,
                    mask_coords: None,
                }
                .into(),
                tl::enums::DocumentAttribute::Animated,
            ],
        );
        assert!(matches!(
            plan_mtproto_comment_media(200, 23, &tgs_sticker, None, &opts),
            MtprotoMediaPlan::Unarchived { label: None }
        ));

        // Image document (pasted screenshot) -> DownloadImage.
        let png_doc = synthetic_doc(
            708,
            "image/png",
            8192,
            vec![tl::types::DocumentAttributeFilename {
                file_name: "shot.png".into(),
            }
            .into()],
        );
        assert!(matches!(
            plan_mtproto_comment_media(200, 24, &png_doc, None, &opts),
            MtprotoMediaPlan::DownloadImage {
                file,
                storage: CommentMediaStorage::Local,
                media_id: 708,
                declared_bytes: 8192,
                ..
            } if file == "comment-200-24-01.png"
        ));

        // Opt-outs turn uncached items into Unarchived.
        let disabled_opts = MtprotoMediaOptions {
            want_photos: false,
            want_videos: false,
            want_files: false,
            ..opts
        };
        assert!(matches!(
            plan_mtproto_comment_media(200, 2630, &video_changed, None, &disabled_opts),
            MtprotoMediaPlan::Unarchived { label: None }
        ));
        assert!(matches!(
            plan_mtproto_comment_media(200, 25, &photo, None, &disabled_opts),
            MtprotoMediaPlan::Unarchived { label: None }
        ));

        let _ = std::fs::remove_dir_all(&site);
    }
}
