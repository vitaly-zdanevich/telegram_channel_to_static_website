//! Group raw messages into blog posts.
//!
//! Telegram albums already arrive as a single message bubble (one `data-post`
//! with several media), so those are handled for free by the parser. The
//! remaining case is a *burst*: messages posted together (forwarding several at
//! once, or an album plus a same-instant caption). We fold a message into the
//! previous post when it's a continuation — consecutive within `window_secs`, or
//! posted at the very same instant (albums share a timestamp but not adjacent
//! IDs) — unless both carry their own hashtags, since distinct tag sets mean
//! distinct posts. A tags-only post (no prose, media, poll, reply, links, or
//! forward header of its own) is an explicit exception: it folds with all
//! immediately following reposts that share its timestamp, even when those
//! reposts carry their own hashtags.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::media;
use crate::model::{Media, Post, RawMessage};

static TAG_SC: Lazy<Regex> = Lazy::new(|| Regex::new(r#"\{\{\s*tag\(t="[^"]+"\)\s*\}\}"#).unwrap());

pub fn group(mut msgs: Vec<RawMessage>, window_secs: i64) -> Vec<Post> {
    msgs.sort_by_key(|m| m.id);
    let mut posts: Vec<Post> = Vec::new();
    let mut tags_lead = false;

    for m in msgs {
        // A message that is only a sticker is merged into the previous post.
        let sticker_only = m.body_md.trim().is_empty()
            && !m.media.is_empty()
            && m.media.iter().all(|x| matches!(x, Media::Sticker { .. }));
        // Distinct tag sets mean distinct posts, so two messages that each carry
        // their own hashtags are never merged. Otherwise a continuation — a
        // consecutive message within the burst window, or one posted at the very
        // same instant (an album and its caption share a timestamp but not
        // adjacent IDs) — is folded into the previous post.
        // A "the rest didn't fit in the podcast above" follow-up carrying a
        // YouTube link folds into the previous post when that post has attached
        // audio, so the video embed replaces the (skipped) audio there.
        let marker_followup = CONTINUATION_MARKERS.iter().any(|mk| m.body_md.contains(mk))
            && m.links.iter().any(|l| media::youtube_id(l).is_some());
        let is_repost = m.forwarded_from.is_some();
        let merge = posts.last().is_some_and(|last| {
            let last_id = last.ids.last().copied().unwrap_or(last.primary_id);
            let m_first_id = m.ids.first().copied().unwrap_or(m.id);
            let secs = (m.date - last.date).num_seconds();
            let consecutive = m_first_id == last_id + 1;
            let together = (consecutive && secs.abs() <= window_secs) || secs == 0;
            let both_tagged = !last.tags.is_empty() && !m.tags.is_empty();
            // A tags-only post acts as a tag header for all immediately
            // following reposts with the same timestamp, even when those
            // reposts carry their own hashtags.
            let tags_only_repost =
                tags_lead && is_repost && last.author == m.author && m.date == last.date;
            // A "#podcast" announcement immediately followed by the episode's
            // attached audio folds into one post.
            let podcast_audio = last.tags.iter().any(|t| t == "podcast") && has_audio(&m.media);
            (together && last.author == m.author && !both_tagged)
                || tags_only_repost
                || sticker_only
                || (marker_followup && has_audio(&last.media))
                || podcast_audio
        });

        if merge {
            let last = posts.last_mut().unwrap();
            last.ids.extend(m.ids);
            last.ids.sort_unstable();
            last.ids.dedup();
            if last.forwarded_from.is_none() && m.forwarded_from.is_some() {
                last.forwarded_from = m.forwarded_from;
                last.forwarded_from_id = Some(m.id);
            }
            if last.reply.is_none() {
                last.reply = m.reply;
            }
            if last.poll.is_none() {
                last.poll = m.poll;
            }
            if !m.body_md.trim().is_empty() {
                if !last.body_md.trim().is_empty() {
                    last.body_md.push_str("\n\n");
                }
                last.body_md.push_str(&m.body_md);
            }
            for t in m.tags {
                if !last.tags.contains(&t) {
                    last.tags.push(t);
                }
            }
            last.media.extend(m.media);
            last.views = last.views.max(m.views);
            last.edited |= m.edited;
            last.links.extend(m.links);
            if last.youtube.is_none() {
                last.youtube = media::youtube_from(&last.links);
            }
            if last.apple_podcast.is_none() {
                last.apple_podcast = media::apple_podcast_from(&last.links);
            }
            if last.yandex_music.is_none() {
                last.yandex_music = media::yandex_music_from(&last.links);
            }
            if last.instagram.is_none() {
                last.instagram = media::instagram_from(&last.links);
            }
            if last.spotify.is_none() {
                last.spotify = media::spotify_from(&last.links);
            }
            if last.pinterest.is_none() {
                last.pinterest = media::pinterest_from(&last.links);
            }
            tags_lead &= is_repost;
        } else {
            tags_lead = is_tags_only_lead(&m);
            posts.push(to_post(m));
        }
    }

    posts
}

/// True when `m` is a standalone, non-forwarded message whose entire content is
/// hashtags (no prose, media, poll, reply, or external links).
fn is_tags_only_lead(m: &RawMessage) -> bool {
    m.forwarded_from.is_none()
        && m.media.is_empty()
        && m.poll.is_none()
        && m.reply.is_none()
        && m.links.is_empty()
        && !m.tags.is_empty()
        && body_has_tags_only(&m.body_md)
}

/// True when `body_md` consists solely of hashtag shortcodes (plus whitespace,
/// commas, or inline formatting wrappers around them) and no prose/other markup.
fn body_has_tags_only(body_md: &str) -> bool {
    if !TAG_SC.is_match(body_md) {
        return false;
    }
    let stripped = TAG_SC.replace_all(body_md, "");
    // `html2md` escapes literal `*`, `_`, `\`, `` ` ``, `[`, `]` with a
    // backslash, so any `\` indicates literal text rather than formatting.
    if stripped.contains('\\') {
        return false;
    }
    let stripped = stripped
        .replace("<u>", "")
        .replace("</u>", "")
        .replace("<span class=\"spoiler\">", "")
        .replace("</span>", "")
        .replace("~~", "");
    stripped
        .chars()
        .all(|c| c.is_whitespace() || matches!(c, '*' | ','))
}

fn to_post(m: RawMessage) -> Post {
    let youtube = media::youtube_from(&m.links);
    let apple_podcast = media::apple_podcast_from(&m.links);
    let yandex_music = media::yandex_music_from(&m.links);
    let instagram = media::instagram_from(&m.links);
    let spotify = media::spotify_from(&m.links);
    let pinterest = media::pinterest_from(&m.links);
    let forwarded_from_id = m.forwarded_from.as_ref().map(|_| m.id);
    Post {
        primary_id: m.id,
        ids: m.ids,
        channel: m.channel,
        date: m.date,
        author: m.author,
        forwarded_from: m.forwarded_from,
        forwarded_from_id,
        reply: m.reply,
        poll: m.poll,
        body_md: m.body_md,
        tags: m.tags,
        comment_tags: Vec::new(),
        media: m.media,
        views: m.views,
        edited: m.edited,
        reactions: Vec::new(),
        links: m.links,
        youtube,
        apple_podcast,
        yandex_music,
        instagram,
        spotify,
        pinterest,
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
        related: Vec::new(),
        wikidata_html: Vec::new(),
    }
}

/// Follow-up messages whose text folds into the previous (audio/podcast) post.
/// Hardcoded on purpose — this "the rest didn't fit above" + link pattern recurs
/// across podcast channels, so the link's embed can replace the audio there.
const CONTINUATION_MARKERS: &[&str] = &["Не влазит в сообщение с подкастом выше."];

fn has_audio(items: &[Media]) -> bool {
    items.iter().any(|m| match m {
        Media::Audio { .. } => true,
        Media::Document { filename, .. } | Media::DocumentRef { filename, .. } => {
            media::is_probably_audio_doc(filename)
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn msg(id: u64, tags: &[&str], body: &str) -> RawMessage {
        RawMessage {
            ids: vec![id],
            id,
            channel: "c".into(),
            // Same instant for all, so only the tag rule decides merging.
            date: chrono::FixedOffset::east_opt(0)
                .unwrap()
                .timestamp_opt(1_700_000_000, 0)
                .unwrap(),
            author: Some("c".into()),
            forwarded_from: None,
            reply: None,
            poll: None,
            body_md: body.into(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
            links: vec![],
            media: vec![],
            views: None,
            edited: false,
        }
    }

    #[test]
    fn tagged_messages_stay_separate() {
        // Two same-instant consecutive posts, each with its own tags → 2 posts.
        let posts = group(
            vec![
                msg(1413, &["webdesign", "shopify"], "a"),
                msg(1414, &["anime", "japan"], "b"),
            ],
            1,
        );
        assert_eq!(posts.len(), 2, "tagged posts must not merge");
        assert_eq!(posts[1].tags, vec!["anime", "japan"]);
    }

    #[test]
    fn tagless_continuation_merges() {
        // A captionless follow-up (no tags of its own) folds into the post.
        let posts = group(vec![msg(10, &["trip"], "caption"), msg(11, &[], "")], 1);
        assert_eq!(posts.len(), 1, "tagless continuation should merge");
        assert_eq!(posts[0].ids, vec![10, 11]);
    }

    #[test]
    fn podcast_marker_followup_merges_despite_tags() {
        // The hardcoded "didn't fit above" + YouTube follow-up folds into the
        // previous audio post even though both carry their own tags.
        let mut audio = msg(500, &["podcast"], "Episode 5");
        audio.media = vec![Media::DocumentRef {
            filename: "ep5.mp3".into(),
            message_id: Some(500),
        }];
        let mut follow = msg(
            501,
            &["video"],
            "Не влазит в сообщение с подкастом выше. https://youtu.be/abc123",
        );
        follow.links = vec!["https://youtu.be/abc123".into()];
        let posts = group(vec![audio, follow], 1);
        assert_eq!(posts.len(), 1, "marker follow-up should merge");
        assert_eq!(posts[0].ids, vec![500, 501]);
        assert_eq!(posts[0].youtube.as_deref(), Some("abc123"));
    }

    #[test]
    fn podcast_tag_then_audio_merges_despite_tags() {
        // A #podcast announcement folds together with the next post's audio,
        // even when that audio post carries its own tags.
        let ann = msg(300, &["podcast"], "New episode announcement");
        let mut audio = msg(301, &["health"], "Episode");
        audio.media = vec![Media::DocumentRef {
            filename: "Georgy Gorgiladze: from illness to a Guinness record".into(),
            message_id: Some(301),
        }];
        let posts = group(vec![ann, audio], 1);
        assert_eq!(posts.len(), 1, "#podcast then audio should merge");
        assert_eq!(posts[0].ids, vec![300, 301]);
        assert!(posts[0].tags.contains(&"podcast".to_string()));
    }

    #[test]
    fn same_instant_album_and_caption_merge() {
        // An album (no tags) and a same-instant post with a non-adjacent ID (the
        // album consumed the IDs between) still unite; the tags carry over.
        let posts = group(
            vec![
                msg(1787, &[], "album"),
                msg(1797, &["crypto", "wallet"], "caption"),
            ],
            1,
        );
        assert_eq!(posts.len(), 1, "same-instant posts should unite");
        assert_eq!(posts[0].ids, vec![1787, 1797]);
        assert_eq!(posts[0].tags, vec!["crypto", "wallet"]);
    }

    #[test]
    fn preserves_all_ids_from_one_album_wrapper() {
        let mut album = msg(2061, &["scan"], "album");
        album.ids = vec![2061, 2062, 2063, 2064, 2065];
        let posts = group(vec![album], 1);
        assert_eq!(posts[0].primary_id, 2061);
        assert_eq!(posts[0].ids, vec![2061, 2062, 2063, 2064, 2065]);
    }

    fn at_offset(mut m: RawMessage, offset_secs: i64) -> RawMessage {
        m.date = chrono::FixedOffset::east_opt(0)
            .unwrap()
            .timestamp_opt(1_700_000_000 + offset_secs, 0)
            .unwrap();
        m
    }

    fn tags_only_msg(id: u64, tags: &[&str], offset_secs: i64) -> RawMessage {
        let body = tags
            .iter()
            .map(|t| format!(r#"{{{{ tag(t="{t}") }}}}"#))
            .collect::<Vec<_>>()
            .join("  \n");
        at_offset(msg(id, tags, &body), offset_secs)
    }

    fn repost(
        id: u64,
        tags: &[&str],
        body: &str,
        source: &str,
        url: Option<&str>,
        offset_secs: i64,
    ) -> RawMessage {
        let mut m = at_offset(msg(id, tags, body), offset_secs);
        m.forwarded_from = Some(crate::model::Forward {
            name: source.into(),
            url: url.map(String::from),
            title: None,
        });
        m
    }

    fn photo(url: &str) -> Media {
        Media::Photo {
            url: url.into(),
            key: None,
        }
    }

    #[test]
    fn tags_only_post_merges_with_next_tagged_repost() {
        let lead = tags_only_msg(2301, &["animal", "rat"], 0);
        let mut fwd = repost(
            2302,
            &["нагенерыши"],
            "**\"ПРОХОДИ, ПРИСАЖИВАЙСЯ\"**  \n{{ tag(t=\"нагенерыши\") }}",
            "нейрофуррятина",
            Some("https://t.me/neurofurry/1112"),
            0,
        );
        fwd.media.push(photo("https://cdn.tg/rat.jpg"));

        let posts = group(vec![lead, fwd], 1);
        assert_eq!(posts.len(), 1, "tags-only lead + repost must merge");
        let p = &posts[0];
        assert_eq!(p.primary_id, 2301);
        assert_eq!(p.ids, vec![2301, 2302]);
        assert_eq!(p.tags, vec!["animal", "rat", "нагенерыши"]);
        assert_eq!(p.forwarded_from_id, Some(2302));
        let ff = p.forwarded_from.as_ref().expect("forwarded_from preserved");
        assert_eq!(ff.name, "нейрофуррятина");
        assert_eq!(ff.url.as_deref(), Some("https://t.me/neurofurry/1112"));
        assert_eq!(p.media.len(), 1);
        assert!(p.body_md.contains(r#"{{ tag(t="animal") }}"#));
        assert!(p.body_md.contains("ПРОХОДИ, ПРИСАЖИВАЙСЯ"));
    }

    #[test]
    fn tags_only_post_merges_all_same_timestamp_reposts_and_not_later_ones() {
        let lead = tags_only_msg(100, &["animal", "rat"], 0);
        let mut fwd1 = repost(
            101,
            &["tag1"],
            r#"first {{ tag(t="tag1") }}"#,
            "Channel A",
            None,
            0,
        );
        fwd1.media.push(photo("https://cdn.tg/1.jpg"));
        let mut fwd2 = repost(102, &[], "second without tags", "Channel A", None, 0);
        fwd2.media.push(photo("https://cdn.tg/2.jpg"));
        let mut fwd3 = repost(
            103,
            &["tag3"],
            r#"third {{ tag(t="tag3") }}"#,
            "Channel A",
            None,
            0,
        );
        fwd3.media.push(photo("https://cdn.tg/3.jpg"));
        let mut later = repost(
            104,
            &["other"],
            r#"unrelated {{ tag(t="other") }}"#,
            "Channel B",
            None,
            1,
        );
        later.media.push(photo("https://cdn.tg/4.jpg"));

        let posts = group(vec![lead, fwd1, fwd2, fwd3, later], 1);
        assert_eq!(
            posts.len(),
            2,
            "all same-timestamp reposts merge; later repost stays separate"
        );
        assert_eq!(posts[0].primary_id, 100);
        assert_eq!(posts[0].ids, vec![100, 101, 102, 103]);
        assert_eq!(posts[0].tags, vec!["animal", "rat", "tag1", "tag3"]);
        assert_eq!(posts[0].media.len(), 3);
        assert_eq!(posts[0].forwarded_from_id, Some(101));
        assert_eq!(posts[1].primary_id, 104);
        assert_eq!(posts[1].ids, vec![104]);
        assert_eq!(posts[1].tags, vec!["other"]);
    }

    #[test]
    fn tags_only_post_does_not_merge_repost_with_different_timestamp() {
        // Even a consecutive repost posted 1 second later stays separate when
        // both carry tags.
        let lead = tags_only_msg(322, &["girl"], 0);
        let later = repost(
            323,
            &["other"],
            r#"later {{ tag(t="other") }}"#,
            "Chan",
            None,
            1,
        );
        let posts = group(vec![lead, later], 1);
        assert_eq!(
            posts.len(),
            2,
            "repost with a different timestamp must not merge"
        );
    }

    #[test]
    fn tags_only_post_does_not_merge_non_repost_tagged_message() {
        let lead = tags_only_msg(200, &["animal"], 0);
        let own = msg(201, &["other"], r#"my own post {{ tag(t="other") }}"#);
        let posts = group(vec![lead, own], 1);
        assert_eq!(posts.len(), 2, "non-repost tagged post must stay separate");
    }

    #[test]
    fn tags_only_post_closed_by_non_repost_continuation_does_not_swallow_later_repost() {
        let lead = tags_only_msg(200, &["animal"], 0);
        let mut own_photo = msg(201, &[], "");
        own_photo.media.push(photo("https://cdn.tg/own.jpg"));
        let fwd = repost(
            202,
            &["other"],
            r#"repost {{ tag(t="other") }}"#,
            "Chan",
            None,
            0,
        );

        let posts = group(vec![lead, own_photo, fwd], 1);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].ids, vec![200, 201]);
        assert!(posts[0].forwarded_from.is_none());
        assert_eq!(posts[1].ids, vec![202]);
    }

    #[test]
    fn non_bare_tagged_posts_do_not_merge_next_tagged_repost() {
        // 1) Tags-only caption with media (e.g. a photo post) is not a bare lead.
        let mut with_media = tags_only_msg(10, &["photo"], 0);
        with_media.media.push(photo("https://cdn.tg/a.jpg"));
        let fwd = repost(
            11,
            &["other"],
            r#"repost {{ tag(t="other") }}"#,
            "Chan",
            None,
            0,
        );
        assert_eq!(group(vec![with_media, fwd.clone()], 1).len(), 2);

        // 2) Tags + prose is not a tags-only lead.
        let with_prose = msg(10, &["animal"], r#"{{ tag(t="animal") }} look at this"#);
        assert_eq!(group(vec![with_prose, fwd.clone()], 1).len(), 2);

        // 3) Forwarded tags-only message is not a channel-owned tag header.
        let mut fwd_lead = tags_only_msg(10, &["src"], 0);
        fwd_lead.forwarded_from = Some(crate::model::Forward {
            name: "Other".into(),
            url: None,
            title: None,
        });
        assert_eq!(group(vec![fwd_lead, fwd.clone()], 1).len(), 2);

        // 4) Tags-only reply is not a lead for a following repost.
        let mut reply_lead = tags_only_msg(10, &["reply"], 0);
        reply_lead.reply = Some(crate::model::Reply {
            to_id: Some(5),
            url: "https://t.me/c/5".into(),
            author: None,
            text: "earlier".into(),
        });
        assert_eq!(group(vec![reply_lead, fwd.clone()], 1).len(), 2);

        // 5) Tags-only post with a poll is not a bare lead.
        let mut poll_lead = tags_only_msg(10, &["poll"], 0);
        poll_lead.poll = Some(crate::model::Poll {
            question: "Q?".into(),
            options: vec![crate::model::PollOption {
                text: "Yes".into(),
                percent: 100,
            }],
            voters: Some(1),
            kind: None,
        });
        assert_eq!(group(vec![poll_lead, fwd], 1).len(), 2);
    }

    #[test]
    fn tags_only_post_merges_forwarded_album_and_same_timestamp_repost() {
        let lead = tags_only_msg(400, &["scan"], 0);
        let mut album = repost(
            401,
            &["src"],
            r#"album {{ tag(t="src") }}"#,
            "Archive",
            None,
            0,
        );
        album.ids = vec![401, 402, 403];
        album.media.push(photo("https://cdn.tg/a.jpg"));
        album.media.push(photo("https://cdn.tg/b.jpg"));
        let follow = repost(
            404,
            &["src2"],
            r#"more {{ tag(t="src2") }}"#,
            "Archive",
            None,
            0,
        );

        let posts = group(vec![lead, album, follow], 1);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].ids, vec![400, 401, 402, 403, 404]);
        assert_eq!(posts[0].tags, vec!["scan", "src", "src2"]);
        assert_eq!(posts[0].media.len(), 2);
    }

    #[test]
    fn tags_only_post_merges_forwarded_poll_preserving_poll_and_forward() {
        let lead = tags_only_msg(500, &["opinion"], 0);
        let mut fwd_poll = repost(501, &[], "", "Polls", Some("https://t.me/polls/9"), 0);
        fwd_poll.poll = Some(crate::model::Poll {
            question: "Best?".into(),
            options: vec![crate::model::PollOption {
                text: "A".into(),
                percent: 100,
            }],
            voters: Some(10),
            kind: Some("Anonymous Poll".into()),
        });

        let posts = group(vec![lead, fwd_poll], 1);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].ids, vec![500, 501]);
        assert!(posts[0].poll.is_some());
        assert_eq!(
            posts[0].forwarded_from.as_ref().map(|f| f.name.as_str()),
            Some("Polls")
        );
        assert_eq!(posts[0].forwarded_from_id, Some(501));
    }

    #[test]
    fn body_has_tags_only_recognizes_formatting_and_rejects_prose() {
        assert!(body_has_tags_only(r#"{{ tag(t="animal") }}"#));
        assert!(body_has_tags_only(
            "{{ tag(t=\"animal\") }}  \n{{ tag(t=\"rat\") }}"
        ));
        assert!(body_has_tags_only(
            r#"**{{ tag(t="animal") }}**, *{{ tag(t="rat") }}*"#
        ));
        assert!(body_has_tags_only(
            r#"<u>{{ tag(t="animal") }}</u> ~~{{ tag(t="rat") }}~~"#
        ));
        assert!(body_has_tags_only(
            r#"<span class="spoiler">{{ tag(t="animal") }}</span>"#
        ));

        assert!(!body_has_tags_only(""));
        assert!(!body_has_tags_only("   \n  "));
        assert!(!body_has_tags_only(r#"{{ tag(t="animal") }} hello"#));
        assert!(!body_has_tags_only(r#"{{ tag(t="animal") }} 🐀"#));
        assert!(!body_has_tags_only(r#"{{ tag(t="animal") }}?"#));
        assert!(!body_has_tags_only(r#"{{ tag(t="animal") }} \*"#));
        assert!(!body_has_tags_only(r#"{{ tag(t="animal") }} ~"#));
        assert!(!body_has_tags_only(r#"> {{ tag(t="animal") }}"#));
        assert!(!body_has_tags_only("```\n{{ tag(t=\"animal\") }}\n```"));
    }

    #[test]
    fn parsed_html_tags_only_post_merges_with_repost_leaving_media_post_separate() {
        let html = r#"
            <div class="tgme_widget_message_wrap">
              <div class="tgme_widget_message js-widget_message" data-post="chan/2300">
                <a class="tgme_widget_message_owner_name">My Channel</a>
                <a class="tgme_widget_message_forwarded_from_name" href="https://t.me/neurofurry/1117">нейрофуррятина</a>
                <a class="tgme_widget_message_photo_wrap" href="https://t.me/chan/2300" style="background-image:url('https://cdn.tg/2300.jpg')"></a>
                <div class="tgme_widget_message_text"><a href="?q=%23%D0%BD%D0%B0%D0%B3%D0%B5%D0%BD%D0%B5%D1%80%D1%8B%D1%88%D0%B8">#нагенерыши</a></div>
                <div class="tgme_widget_message_date"><time datetime="2026-11-28T22:03:37+00:00"></time></div>
              </div>
            </div>
            <div class="tgme_widget_message_wrap">
              <div class="tgme_widget_message js-widget_message" data-post="chan/2301">
                <a class="tgme_widget_message_owner_name">My Channel</a>
                <div class="tgme_widget_message_text"><a href="?q=%23animal">#animal</a><br/><a href="?q=%23rat">#rat</a></div>
                <div class="tgme_widget_message_date"><time datetime="2026-11-28T22:04:24+00:00"></time></div>
              </div>
            </div>
            <div class="tgme_widget_message_wrap">
              <div class="tgme_widget_message js-widget_message" data-post="chan/2302">
                <a class="tgme_widget_message_owner_name">My Channel</a>
                <a class="tgme_widget_message_forwarded_from_name" href="https://t.me/neurofurry/1112">нейрофуррятина</a>
                <a class="tgme_widget_message_photo_wrap" href="https://t.me/chan/2302" style="background-image:url('https://cdn.tg/2302.jpg')"></a>
                <div class="tgme_widget_message_text"><b>&quot;ПРОХОДИ, ПРИСАЖИВАЙСЯ&quot;</b><br/><a href="?q=%23%D0%BD%D0%B0%D0%B3%D0%B5%D0%BD%D0%B5%D1%80%D1%8B%D1%88%D0%B8">#нагенерыши</a></div>
                <div class="tgme_widget_message_date"><time datetime="2026-11-28T22:04:24+00:00"></time></div>
              </div>
            </div>
        "#;
        let (msgs, _) = crate::parse::parse_page(html, "chan").unwrap();
        let posts = group(msgs, 1);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].primary_id, 2300);
        assert_eq!(posts[0].ids, vec![2300]);
        assert_eq!(posts[1].primary_id, 2301);
        assert_eq!(posts[1].ids, vec![2301, 2302]);
        assert_eq!(posts[1].tags, vec!["animal", "rat", "нагенерыши"]);
        assert_eq!(posts[1].media.len(), 1);
        assert_eq!(
            posts[1]
                .forwarded_from
                .as_ref()
                .and_then(|f| f.url.as_deref()),
            Some("https://t.me/neurofurry/1112")
        );
    }
}
