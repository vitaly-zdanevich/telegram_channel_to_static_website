//! Safe HTML for cached Telegram discussion snapshots, rendered on individual
//! post pages and full-post views (home feed, full tag views, and day views).

use crate::discussions::{
    escape_html as esc, local_media_path, release_file_available, safe_link, safe_media_filename,
    visible_comments, CommentMedia, CommentMediaStorage, Discussion,
};
use crate::i18n::Ui;
use crate::render::{ReleaseVideo, RenderedPost};
use scraper::{ElementRef, Html, Node};
use std::collections::BTreeMap;
use std::path::Path;

/// Site and Release configuration needed to resolve archived comment media URLs
/// and verify backing files before emitting HTML tags.
pub struct RenderContext<'a> {
    pub base_url: &'a str,
    /// When `Some`, verify local/Release files exist before emitting media tags;
    /// missing files fall back to the Telegram attachment link.
    pub site: Option<&'a Path>,
    pub video_release_base: Option<&'a str>,
    pub media_releases: &'a BTreeMap<String, u64>,
}

/// Attach a discussion snapshot to a generated post's extra front matter.
///
/// Tags-only comments authored by the channel or linked discussion-group admin
/// are omitted once their hashtags are promoted to post tags. If no visible
/// comments remain, the post front matter is left unchanged.
pub fn attach(
    rendered: &mut RenderedPost,
    post_primary_id: u64,
    channel: &str,
    threads: &[Discussion],
    ui: &Ui,
    ctx: &RenderContext<'_>,
) {
    let visible_threads: Vec<(&Discussion, Vec<&crate::discussions::Comment>)> = threads
        .iter()
        .filter_map(|thread| {
            let visible = visible_comments(thread);
            (!visible.is_empty()).then_some((thread, visible))
        })
        .collect();
    if visible_threads.is_empty() {
        return;
    }
    let count: usize = visible_threads
        .iter()
        .map(|(_, comments)| comments.len())
        .sum();
    let heading_id = format!("comments-heading-{post_primary_id}");
    let mut html = format!(
        "<section class='discussions' aria-labelledby='{heading_id}'><h2 id='{heading_id}'>{} ({count})</h2>",
        esc(ui.comments)
    );
    for (thread, comments) in visible_threads {
        let base = format!("https://t.me/{}/{}", esc(channel), thread.post_id);
        html.push_str("<ol class='discussion-comments'>");
        for comment in &comments {
            let id = format!("comment-{}-{}", thread.peer_id, comment.id);
            let link = format!("{base}?comment={}", comment.id);
            let date = chrono::DateTime::parse_from_rfc3339(&comment.date)
                .map(|date| date.format("%Y-%m-%d %H:%M %:z").to_string())
                .unwrap_or_else(|_| comment.date.clone());
            html.push_str(&format!("<li id='{id}'><div class='comment-meta'><span class='comment-author'>{}</span> · <a href='{link}'><time datetime='{}'>{}</time></a></div>", esc(&comment.author), esc(&comment.date), esc(&date)));
            if let Some(parent) = comment.reply_to.filter(|parent| *parent != thread.root_id) {
                let href = if comments.iter().any(|visible| visible.id == parent) {
                    format!("#comment-{}-{parent}", thread.peer_id)
                } else {
                    format!("{base}?comment={parent}")
                };
                html.push_str(&format!(
                    "<a class='comment-parent' href='{href}'>{} #{parent}</a>",
                    esc(ui.reply_to_comment)
                ));
            }
            html.push_str("<div class='comment-body'>");
            sanitize_children(
                Html::parse_fragment(&comment.body_html).root_element(),
                &mut html,
            );
            html.push_str("</div>");
            if !comment.media.is_empty() {
                html.push_str("<div class='comment-media'>");
                for item in &comment.media {
                    render_comment_media(
                        item,
                        &link,
                        ui,
                        ctx,
                        &mut html,
                        &mut rendered.discussion_release_media,
                    );
                }
                html.push_str("</div>");
            } else if comment.has_media {
                push_unarchived_attachment(&mut html, &link, None, ui);
            }
            html.push_str("</li>");
        }
        html.push_str(&format!(
            "</ol><p><a href='{base}?comment=0'>{}</a></p>",
            esc(ui.reply_on_telegram)
        ));
    }
    html.push_str("</section>");
    // Put the string immediately under [extra], before any nested related
    // tables. Zola does not interpret front-matter values as shortcodes/Tera.
    // Force one physical line: TOML's pretty serializer may emit multiline
    // strings containing a literal +++ line, which closes Zola front matter.
    let field = format!(
        "\n[extra]\ndiscussions_html = {}\n",
        crate::render::toml_str(&html)
    );
    rendered.index_md = rendered.index_md.replacen("\n[extra]\n", &field, 1);
}

fn push_unarchived_attachment(out: &mut String, link: &str, label: Option<&str>, ui: &Ui) {
    match label.map(str::trim).filter(|l| !l.is_empty()) {
        Some(label) => out.push_str(&format!(
            "<p class='comment-attachment'><a href='{link}'>📎 {} ({})</a></p>",
            esc(label),
            esc(ui.not_archived)
        )),
        None => out.push_str(&format!(
            "<p class='comment-attachment'><a href='{link}'>{} ({})</a></p>",
            esc(ui.attachment),
            esc(ui.not_archived)
        )),
    }
}

fn resolve_media_url(
    item: &CommentMedia,
    ctx: &RenderContext<'_>,
) -> Option<(String, Option<ReleaseVideo>)> {
    let file = item.file()?;
    let storage = item.storage()?;
    if !safe_media_filename(file) {
        return None;
    }
    match storage {
        CommentMediaStorage::Local => {
            if let Some(site) = ctx.site {
                let ok = local_media_path(site, file)
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
                if !ok {
                    return None;
                }
            }
            let url = format!(
                "{}/comment-media/{file}",
                ctx.base_url.trim_end_matches('/')
            );
            Some((url, None))
        }
        CommentMediaStorage::Release => {
            let base = ctx.video_release_base?;
            let bytes = match ctx.site {
                Some(site) => release_file_available(site, file, Some(base), ctx.media_releases)?,
                None => item.bytes().unwrap_or(0),
            };
            let url = format!("{}/{file}", base.trim_end_matches('/'));
            Some((
                url.clone(),
                Some(ReleaseVideo {
                    url,
                    filename: file.to_owned(),
                    bytes,
                }),
            ))
        }
    }
}

fn render_comment_media(
    item: &CommentMedia,
    link: &str,
    ui: &Ui,
    ctx: &RenderContext<'_>,
    out: &mut String,
    release_media: &mut Vec<ReleaseVideo>,
) {
    match item {
        CommentMedia::Photo { .. } => {
            if let Some((url, rel)) = resolve_media_url(item, ctx) {
                if let Some(rel) = rel {
                    release_media.push(rel);
                }
                out.push_str(&format!("<img loading=\"lazy\" src=\"{}\">", esc(&url)));
            } else {
                push_unarchived_attachment(out, link, None, ui);
            }
        }
        CommentMedia::Sticker { .. } => {
            if let Some((url, rel)) = resolve_media_url(item, ctx) {
                if let Some(rel) = rel {
                    release_media.push(rel);
                }
                out.push_str(&format!(
                    "<img class=\"comment-sticker\" loading=\"lazy\" src=\"{}\">",
                    esc(&url)
                ));
            } else {
                push_unarchived_attachment(out, link, None, ui);
            }
        }
        CommentMedia::Video { .. } => {
            if let Some((url, rel)) = resolve_media_url(item, ctx) {
                if let Some(rel) = rel {
                    release_media.push(rel);
                }
                out.push_str(&format!(
                    "<video controls preload=\"metadata\" src=\"{}\"></video>",
                    esc(&url)
                ));
            } else {
                push_unarchived_attachment(out, link, None, ui);
            }
        }
        CommentMedia::VideoPoster { file, duration } => {
            if file.is_some() {
                if let Some((url, _)) = resolve_media_url(item, ctx) {
                    out.push_str(&format!("<img loading=\"lazy\" src=\"{}\">", esc(&url)));
                }
            }
            let label = match duration.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
                Some(dur) => format!("▶ {} — {dur}", ui.video),
                None => format!("▶ {}", ui.video),
            };
            out.push_str(&format!(
                "<p class='comment-attachment'><a href='{link}'>{} ({})</a></p>",
                esc(&label),
                esc(ui.not_archived)
            ));
        }
        CommentMedia::Audio { title, .. } => {
            if let Some((url, rel)) = resolve_media_url(item, ctx) {
                if let Some(rel) = rel {
                    release_media.push(rel);
                }
                if let Some(t) = title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                    out.push_str(&format!("<p class='comment-media-title'>{}</p>", esc(t)));
                }
                out.push_str(&format!("<audio controls src=\"{}\"></audio>", esc(&url)));
            } else {
                push_unarchived_attachment(out, link, title.as_deref(), ui);
            }
        }
        CommentMedia::Document { name, .. } => {
            let trimmed = name.trim();
            let display = if trimmed.is_empty() { "file" } else { trimmed };
            if let Some((url, rel)) = resolve_media_url(item, ctx) {
                if let Some(rel) = rel {
                    release_media.push(rel);
                }
                out.push_str(&format!(
                    "<p class='comment-attachment'><a href=\"{}\" download=\"{}\">📎 {}</a></p>",
                    esc(&url),
                    esc(display),
                    esc(display)
                ));
            } else {
                push_unarchived_attachment(out, link, (!trimmed.is_empty()).then_some(trimmed), ui);
            }
        }
        CommentMedia::Unarchived { label, .. } => {
            push_unarchived_attachment(out, link, label.as_deref(), ui);
        }
    }
}

/// Serialize a tiny HTML allowlist from an HTML5 parse tree. Neither cached
/// markup nor Telegram entity attributes are trusted to be safe HTML.
fn sanitize_children(element: ElementRef<'_>, out: &mut String) {
    for node in element.children() {
        match node.value() {
            Node::Text(text) => out.push_str(&esc(text)),
            Node::Element(_) => {
                let element = ElementRef::wrap(node).unwrap();
                let name = element.value().name();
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
                let tag = match name {
                    "b" | "strong" | "i" | "em" | "u" | "s" | "del" | "code" | "pre"
                    | "blockquote" | "p" | "details" | "summary" => Some(name),
                    "br" => {
                        out.push_str("<br>");
                        continue;
                    }
                    "span" if element.value().attr("class") == Some("tg-spoiler") => {
                        out.push_str("<details class='comment-spoiler'><summary>…</summary>");
                        sanitize_children(element, out);
                        out.push_str("</details>");
                        continue;
                    }
                    "a" => {
                        if let Some(href) =
                            element.value().attr("href").filter(|href| safe_link(href))
                        {
                            out.push_str(&format!("<a href='{}' rel='nofollow ugc'>", esc(href)));
                            sanitize_children(element, out);
                            out.push_str("</a>");
                            continue;
                        }
                        None
                    }
                    _ => None,
                };
                if let Some(tag) = tag {
                    out.push_str(&format!("<{tag}>"));
                }
                sanitize_children(element, out);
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
    use crate::discussions::{Comment, CommentMediaSource, COMMENT_MEDIA_DIR};
    use scraper::{Html, Selector};

    fn empty_inventory() -> BTreeMap<String, u64> {
        BTreeMap::new()
    }

    fn root_ctx(inv: &BTreeMap<String, u64>) -> RenderContext<'_> {
        RenderContext {
            base_url: "/",
            site: None,
            video_release_base: None,
            media_releases: inv,
        }
    }

    /// Include a nested extra table to guard against putting HTML under related.
    fn rendered() -> RenderedPost {
        RenderedPost {
            slug: "2026-12-31-1".into(),
            title: "Post".into(),
            index_md: "+++\ntitle = 'Post'\n[extra]\nid = 1\n[[extra.related]]\nlabel = 'Other'\n+++\n\nOriginal body\n".into(),
            og_image: None,
            downloads: vec![],
            release_videos: vec![],
            discussion_release_media: vec![],
        }
    }

    /// Comments exercise arbitrary names, formatting, replies, and attachments.
    fn thread() -> Discussion {
        Discussion {
            peer_id: 77,
            root_id: 10,
            post_id: 1,
            comments: vec![
                Comment {
                    id: 11,
                    author: "Аўтар <img src=x onerror=alert(1)>".into(),
                    date: "2026-12-31T12:34:00+00:00".into(),
                    body_html:
                        "<b>First</b>\n<pre>    code()</pre><span class='tg-spoiler'>secret</span>"
                            .into(),
                    reply_to: None,
                    has_media: false,
                    media: vec![],
                    by_channel: Some(false),
                },
                Comment {
                    id: 12,
                    author: "Bob".into(),
                    date: "2026-12-31T12:35:00+00:00".into(),
                    body_html: "Reply".into(),
                    reply_to: Some(11),
                    has_media: true,
                    media: vec![],
                    by_channel: Some(false),
                },
            ],
        }
    }

    /// Parse the resulting TOML just as Zola does, separately from its body.
    fn extra_html(post: &RenderedPost) -> String {
        let (front, body) = post
            .index_md
            .strip_prefix("+++\n")
            .unwrap()
            .split_once("\n+++\n")
            .unwrap();
        assert_eq!(body, "\nOriginal body\n");
        let front: toml::Value = toml::from_str(front).unwrap();
        assert_eq!(
            front["extra"]["related"][0]["label"].as_str(),
            Some("Other")
        );
        front["extra"]["discussions_html"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn attaches_comments_as_extra_without_changing_the_body() {
        let mut post = rendered();
        let inv = empty_inventory();
        attach(
            &mut post,
            1,
            "testchan",
            &[thread()],
            &crate::i18n::ui("en"),
            &root_ctx(&inv),
        );
        let html = extra_html(&post);
        let document = Html::parse_fragment(&html);
        let comments = Selector::parse(".discussion-comments > li").unwrap();
        assert_eq!(document.select(&comments).count(), 2);
        assert!(html.contains("id='comments-heading-1'"));
        assert!(html.contains("aria-labelledby='comments-heading-1'"));
        assert!(html.contains("href='#comment-77-11'"));
        assert!(html.contains("https://t.me/testchan/1?comment=12"));
        assert!(html.contains("2026-12-31T12:34:00+00:00"));
        assert!(html.contains("2026-12-31 12:34 +00:00"));
        assert!(html.contains("Reply on Telegram"));
        assert!(html.contains("Attachment (not archived)"));
        assert!(document
            .select(&Selector::parse("img").unwrap())
            .next()
            .is_none());
        assert!(document
            .root_element()
            .text()
            .collect::<String>()
            .contains("Аўтар <img src=x onerror=alert(1)>"));
    }

    #[test]
    fn no_snapshot_or_empty_thread_leaves_post_unchanged() {
        let mut post = rendered();
        let original = post.index_md.clone();
        let inv = empty_inventory();
        attach(
            &mut post,
            1,
            "testchan",
            &[],
            &crate::i18n::ui("en"),
            &root_ctx(&inv),
        );
        assert_eq!(post.index_md, original);

        let empty_thread = Discussion {
            peer_id: 77,
            root_id: 10,
            post_id: 1,
            comments: vec![],
        };
        attach(
            &mut post,
            1,
            "testchan",
            &[empty_thread],
            &crate::i18n::ui("en"),
            &root_ctx(&inv),
        );
        assert_eq!(post.index_md, original);
    }

    #[test]
    fn hides_tags_only_owner_comments_and_preserves_other_comments() {
        let mut post = rendered();
        let original = post.index_md.clone();
        let inv = empty_inventory();
        let tags_only_thread = Discussion {
            peer_id: 77,
            root_id: 10,
            post_id: 1,
            comments: vec![Comment {
                id: 11,
                author: "Channel Chat".into(),
                date: "2026-12-31T12:34:00+00:00".into(),
                body_html: "#game<br>#nfs".into(),
                reply_to: None,
                has_media: false,
                media: vec![],
                by_channel: Some(true),
            }],
        };
        // When the only comment is a hidden tags-only owner comment, omit section completely.
        attach(
            &mut post,
            1,
            "testchan",
            &[tags_only_thread],
            &crate::i18n::ui("en"),
            &root_ctx(&inv),
        );
        assert_eq!(post.index_md, original);

        // Mixed thread: hide owner tags-only comment (11), keep reply (12) falling back
        // to Telegram URL, and keep non-owner tags-only comment (13) + owner prose+tags (14).
        let mixed = Discussion {
            peer_id: 77,
            root_id: 10,
            post_id: 1,
            comments: vec![
                Comment {
                    id: 11,
                    author: "Channel Chat".into(),
                    date: "2026-12-31T12:34:00+00:00".into(),
                    body_html: "#game #nfs".into(),
                    reply_to: None,
                    has_media: false,
                    media: vec![],
                    by_channel: Some(true),
                },
                Comment {
                    id: 12,
                    author: "Bob".into(),
                    date: "2026-12-31T12:35:00+00:00".into(),
                    body_html: "Reply to hidden tags comment".into(),
                    reply_to: Some(11),
                    has_media: false,
                    media: vec![],
                    by_channel: Some(false),
                },
                Comment {
                    id: 13,
                    author: "Reader".into(),
                    date: "2026-12-31T12:36:00+00:00".into(),
                    body_html: "#reader_tag".into(),
                    reply_to: None,
                    has_media: false,
                    media: vec![],
                    by_channel: Some(false),
                },
                Comment {
                    id: 14,
                    author: "Channel Chat".into(),
                    date: "2026-12-31T12:37:00+00:00".into(),
                    body_html: "Note #music".into(),
                    reply_to: None,
                    has_media: false,
                    media: vec![],
                    by_channel: Some(true),
                },
            ],
        };
        attach(
            &mut post,
            1,
            "testchan",
            &[mixed],
            &crate::i18n::ui("en"),
            &root_ctx(&inv),
        );
        let html = extra_html(&post);
        let document = Html::parse_fragment(&html);
        let items: Vec<_> = document
            .select(&Selector::parse(".discussion-comments > li").unwrap())
            .collect();
        assert_eq!(items.len(), 3);
        assert!(html.contains("Comments (3)"));
        assert!(!html.contains("comment-77-11"));
        assert!(html.contains("href='https://t.me/testchan/1?comment=11'"));
        assert!(html.contains("#reader_tag"));
        assert!(html.contains("Note #music"));
    }

    /// DEL is forbidden literally in TOML, even though Telegram text can carry
    /// arbitrary control characters. Keep it inside one escaped basic string.
    #[test]
    fn control_characters_cannot_break_comment_front_matter() {
        let mut thread = thread();
        thread.comments[0].body_html = "control:\u{7f}".into();
        let mut post = rendered();
        let inv = empty_inventory();
        attach(
            &mut post,
            1,
            "testchan",
            &[thread],
            &crate::i18n::ui("en"),
            &root_ctx(&inv),
        );
        assert!(extra_html(&post).contains("control:\u{7f}"));
    }

    #[test]
    fn untrusted_markup_and_template_delimiters_are_inert() {
        let mut thread = thread();
        thread.comments[0].body_html = concat!(
            "<script>alert(1)</script><style>body{display:none}</style>",
            "<svg><script>alert(2)</script></svg><iframe srcdoc='<script>alert(3)</script>'></iframe>",
            "<a href='java&#x73;cript:alert(1)' onclick='alert(2)'>bad</a>",
            "<a href='data:text/html,boom'>data</a><img src=x onerror=alert(1)>",
            "<a href='https://example.test/?a=1&amp;b=2' onmouseover='bad()'>safe</a>",
            "<b onclick='bad()'>bold</b><i>italic</i><u>underline</u><s>strike</s>",
            "<code>&lt;script&gt;</code><blockquote>quote</blockquote>",
            "{{ video(src=\"evil\") }} {% if true %}literal{% endif %}\n+++\n[extra]\n"
        ).into();
        let mut post = rendered();
        let inv = empty_inventory();
        attach(
            &mut post,
            1,
            "testchan",
            &[thread],
            &crate::i18n::ui("en"),
            &root_ctx(&inv),
        );
        let html = extra_html(&post);
        let document = Html::parse_fragment(&html);
        assert!(document
            .select(
                &Selector::parse("script, style, svg, iframe, img, [onclick], [onmouseover]")
                    .unwrap()
            )
            .next()
            .is_none());
        for link in document.select(&Selector::parse("a[href]").unwrap()) {
            assert!(!["javascript:", "data:"].iter().any(|scheme| link
                .value()
                .attr("href")
                .unwrap()
                .starts_with(scheme)));
        }
        assert!(html.contains("{{ video(src=&quot;evil&quot;) }}"));
        assert!(html.contains("{% if true %}literal{% endif %}"));
        assert!(html.contains("<b>bold</b>"));
        assert!(html.contains("<blockquote>quote</blockquote>"));
        assert!(html.contains("href='https://example.test/?a=1&amp;b=2'"));
    }

    #[test]
    fn renders_archived_comment_media_and_falls_back_when_missing_or_unsafe() {
        let site = std::env::temp_dir().join(format!("tg2zola-disc-render-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&site);
        let media_dir = site.join(COMMENT_MEDIA_DIR);
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::write(media_dir.join("comment-77-20-01.jpg"), b"photo").unwrap();
        std::fs::write(media_dir.join("comment-77-20-02.webp"), b"sticker").unwrap();
        std::fs::write(media_dir.join("comment-77-20-03.mp3"), b"audio").unwrap();
        std::fs::write(media_dir.join("comment-77-20-04.pdf"), b"pdf").unwrap();
        std::fs::write(media_dir.join("comment-77-20-05-poster.jpg"), b"poster").unwrap();

        let inv = BTreeMap::from([("comment-77-20-06.mp4".to_string(), 4096u64)]);
        let ctx = RenderContext {
            base_url: "https://example.test/project/",
            site: Some(&site),
            video_release_base: Some("https://github.com/o/r/releases/download/media"),
            media_releases: &inv,
        };

        let media_thread = Discussion {
            peer_id: 77,
            root_id: 10,
            post_id: 1,
            comments: vec![Comment {
                id: 20,
                author: "Alice".into(),
                date: "2026-12-31T12:34:00+00:00".into(),
                body_html: "Check these".into(),
                reply_to: Some(10),
                has_media: true,
                media: vec![
                    CommentMedia::Photo {
                        file: "comment-77-20-01.jpg".into(),
                        storage: CommentMediaStorage::Local,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(5),
                        web_key: None,
                    },
                    CommentMedia::Sticker {
                        file: "comment-77-20-02.webp".into(),
                        storage: CommentMediaStorage::Local,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(7),
                        web_key: None,
                    },
                    CommentMedia::Audio {
                        file: "comment-77-20-03.mp3".into(),
                        storage: CommentMediaStorage::Local,
                        title: Some("Artist <script>x</script> — Track".into()),
                        source: Some(CommentMediaSource::Mtproto),
                        media_id: Some(1),
                        bytes: Some(5),
                    },
                    CommentMedia::Document {
                        file: "comment-77-20-04.pdf".into(),
                        name: "report \"quote\".pdf".into(),
                        storage: CommentMediaStorage::Local,
                        source: Some(CommentMediaSource::Mtproto),
                        media_id: Some(2),
                        bytes: Some(3),
                    },
                    CommentMedia::VideoPoster {
                        file: Some("comment-77-20-05-poster.jpg".into()),
                        duration: Some("0:22".into()),
                    },
                    CommentMedia::Video {
                        file: "comment-77-20-06.mp4".into(),
                        storage: CommentMediaStorage::Release,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(4096),
                    },
                    // Missing local file -> safe fallback to Telegram link.
                    CommentMedia::Photo {
                        file: "comment-77-20-99.jpg".into(),
                        storage: CommentMediaStorage::Local,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(5),
                        web_key: None,
                    },
                    // Unsafe traversal filename -> rejected & falls back safely.
                    CommentMedia::Photo {
                        file: "../secret.jpg".into(),
                        storage: CommentMediaStorage::Local,
                        source: Some(CommentMediaSource::Web),
                        media_id: None,
                        bytes: Some(5),
                        web_key: None,
                    },
                    // Explicit unarchived document with label.
                    CommentMedia::Unarchived {
                        label: Some("big.bin".into()),
                        source: Some(CommentMediaSource::Web),
                    },
                ],
                by_channel: Some(false),
            }],
        };

        let mut post = rendered();
        attach(
            &mut post,
            1,
            "testchan",
            &[media_thread],
            &crate::i18n::ui("en"),
            &ctx,
        );
        let html = extra_html(&post);
        assert!(html
            .contains("src=\"https://example.test/project/comment-media/comment-77-20-01.jpg\""));
        assert!(html.contains("class=\"comment-sticker\" loading=\"lazy\" src=\"https://example.test/project/comment-media/comment-77-20-02.webp\""));
        assert!(html
            .contains("src=\"https://example.test/project/comment-media/comment-77-20-03.mp3\""));
        assert!(html.contains("Artist &lt;script&gt;x&lt;/script&gt; — Track"));
        assert!(html
            .contains("href=\"https://example.test/project/comment-media/comment-77-20-04.pdf\""));
        assert!(html.contains("download=\"report &quot;quote&quot;.pdf\""));
        assert!(html.contains(
            "src=\"https://example.test/project/comment-media/comment-77-20-05-poster.jpg\""
        ));
        assert!(html.contains("▶ video — 0:22 (not archived)"));
        assert!(html.contains(
            "src=\"https://github.com/o/r/releases/download/media/comment-77-20-06.mp4\""
        ));
        assert!(html.contains("📎 big.bin (not archived)"));
        assert!(!html.contains("comment-77-20-99.jpg"));
        assert!(!html.contains("../secret.jpg"));
        assert_eq!(post.discussion_release_media.len(), 1);
        assert_eq!(
            post.discussion_release_media[0].filename,
            "comment-77-20-06.mp4"
        );
        assert_eq!(post.discussion_release_media[0].bytes, 4096);

        let _ = std::fs::remove_dir_all(&site);
    }
}
