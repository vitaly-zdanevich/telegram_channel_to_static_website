//! Last complete snapshots of public channel-post discussions. This small JSON
//! file lives outside the published tree but inside the `blog` branch backup;
//! older successfully committed text remains in Git when a snapshot changes.

use anyhow::{Context, Result};
use scraper::{ElementRef, Html, Node};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::model::Post;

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

/// Text and reply metadata only; attachments stay linked to Telegram for now.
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
pub fn is_legacy_thread(threads: &[Discussion]) -> bool {
    threads
        .iter()
        .any(|thread| thread.comments.iter().any(|c| c.by_channel.is_none()))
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
}
