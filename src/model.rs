//! Core data types shared across the pipeline.

use chrono::{DateTime, FixedOffset};

/// Channel header info scraped once from the first page (for the About page and
/// the site header).
#[derive(Debug, Clone, Default)]
pub struct ChannelInfo {
    pub title: Option<String>,
    pub description_md: Option<String>,
    pub avatar_url: Option<String>,
    /// (value, type) pairs, e.g. ("1.34K", "photos").
    pub counters: Vec<(String, String)>,
}

/// A "forwarded from" attribution. Public sources keep an exact link to the
/// original message; hidden/private sources remain plain display text.
#[derive(Debug, Clone)]
pub struct Forward {
    pub name: String,
    /// Link to the original source (kept as a normal `<a>` in output).
    pub url: Option<String>,
    /// Hover tooltip (`title=`) for the forwarded channel name: channel
    /// description and subscriber count fetched at build time.
    pub title: Option<String>,
}

/// The message a post replies to (from the `t.me/s/` reply preview).
#[derive(Debug, Clone)]
pub struct Reply {
    /// The replied-to message id when it's in this same channel (→ internal link).
    pub to_id: Option<u64>,
    /// The reply link (`t.me/<channel>/<id>`); the fallback when not archived.
    pub url: String,
    /// Author name shown on the reply preview, if any.
    pub author: Option<String>,
    /// The quoted snippet of the replied-to message.
    pub text: String,
}

/// A poll from the `t.me/s/` preview (question + options with vote shares).
#[derive(Debug, Clone)]
pub struct Poll {
    pub question: String,
    pub options: Vec<PollOption>,
    /// Total voters, when shown.
    pub voters: Option<u64>,
    /// Telegram's type label, e.g. "Anonymous Poll" or "Quiz" (the public
    /// preview never reveals a quiz's correct answer, so we only show the kind).
    pub kind: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PollOption {
    pub text: String,
    /// Vote share, 0–100.
    pub percent: u8,
}

/// A single piece of media attached to a message.
#[derive(Debug, Clone)]
pub enum Media {
    /// Photo with a directly downloadable CDN URL. `key` is the stable Telegram
    /// file id (from the markup); the URL itself rotates between scrapes, so the
    /// key is what we use for content-addressed caching.
    Photo { url: String, key: Option<String> },
    /// Video that the public page exposes as a real `<video src=...>` — downloadable.
    Video { url: String },
    /// Video with no downloadable file in the public page. We keep the poster
    /// thumbnail (itself downloadable) and the duration label.
    VideoPoster {
        poster: Option<String>,
        duration: Option<String>,
    },
    /// Voice note or music file (.ogg/.oga/.mp3).
    Audio { url: String, title: Option<String> },
    /// Arbitrary document/attachment with a downloadable URL.
    Document { url: String, filename: String },
    /// A document/attachment whose file the public page doesn't expose.
    DocumentRef {
        /// Displayed attachment name, retained so the reader knows it existed.
        filename: String,
        /// Constituent Telegram message ID from the document link. This is the
        /// stable identity used to restore a Release-backed image in an album.
        #[cfg_attr(not(feature = "mtproto"), allow(dead_code))]
        message_id: Option<u64>,
    },
    /// Sticker rendered as an image (webp).
    Sticker { url: String, key: Option<String> },
    /// A voice note / audio file fetched via the optional MTProto backend and
    /// already on local disk at `path` (the web preview never exposes these).
    /// Copied into the bundle by the normal media step. Only constructed with
    /// the `mtproto` feature.
    #[cfg_attr(not(feature = "mtproto"), allow(dead_code))]
    LocalAudio {
        path: std::path::PathBuf,
        /// Original filename (`Document::name()`) for the saved file; `None`
        /// (tagged music with no filename) → positional name.
        name: Option<String>,
        /// Label shown above the player — full (untruncated) audio title, with
        /// performer if present.
        title: Option<String>,
    },
    /// An original-quality photo fetched via MTProto, replacing a web [`Media::Photo`].
    /// `key` keeps the web photo's content-addressed bundle filename.
    #[cfg_attr(not(feature = "mtproto"), allow(dead_code))]
    LocalPhoto {
        path: std::path::PathBuf,
        key: Option<String>,
    },
    /// An original-quality Telegram image already stored in a GitHub Release.
    /// The absolute URL keeps the original outside the Pages and Git history
    /// limits while rendering it inline like any other photo.
    #[cfg_attr(not(feature = "mtproto"), allow(dead_code))]
    ReleasePhoto { url: String },
    /// A full video fetched via MTProto, replacing a web [`Media::VideoPoster`] —
    /// the large/long videos `t.me/s/` exposes only as a poster + duration, with
    /// no downloadable file. Copied into the bundle by the normal media step.
    /// Only constructed with the `mtproto` feature (opt-in `MTPROTO_VIDEOS=1`).
    #[cfg_attr(not(feature = "mtproto"), allow(dead_code))]
    LocalVideo { path: std::path::PathBuf },
    /// A full video already confirmed in the repository's `media` GitHub
    /// Release, replacing a web [`Media::VideoPoster`] without re-downloading
    /// or re-uploading it (and surviving runs where MTProto is skipped).
    ReleaseVideo {
        url: String,
        filename: String,
        bytes: u64,
    },
    /// Any attachment (pdf, zip, rar, …) fetched via MTProto, replacing a web
    /// [`Media::DocumentRef`] the public page couldn't download. Copied into the
    /// bundle and shown as a download link. Only constructed with the `mtproto`
    /// feature (on by default; disable with `MTPROTO_FILES=false`).
    #[cfg_attr(not(feature = "mtproto"), allow(dead_code))]
    LocalDocument {
        path: std::path::PathBuf,
        /// Original attachment filename (`Document::name()`).
        name: String,
    },
}

/// One raw Telegram message as scraped from `t.me/s/<channel>`.
#[derive(Debug, Clone)]
pub struct RawMessage {
    /// Every Telegram message id represented by this web-preview bubble. Albums
    /// can expose several `/channel/<id>?single` attachment links while keeping
    /// only the first id in `data-post`.
    pub ids: Vec<u64>,
    pub id: u64,
    pub channel: String,
    pub date: DateTime<FixedOffset>,
    pub author: Option<String>,
    pub forwarded_from: Option<Forward>,
    /// The message this one replies to, if the preview shows a reply.
    pub reply: Option<Reply>,
    /// A poll, if the message is one.
    pub poll: Option<Poll>,
    /// Message text already converted to Markdown.
    pub body_md: String,
    /// Hashtags lifted out of the text (without the leading `#`).
    pub tags: Vec<String>,
    /// External links found in the text (used for YouTube detection).
    pub links: Vec<String>,
    pub media: Vec<Media>,
    pub views: Option<u64>,
    /// Whether the message was edited. Drives media re-download so replaced
    /// images/videos are captured instead of served stale from cache.
    pub edited: bool,
}

/// One blog post = one or more messages that were posted together
/// (albums, or a burst of messages forwarded at the same instant).
#[derive(Debug, Clone)]
pub struct Post {
    pub primary_id: u64,
    pub ids: Vec<u64>,
    #[allow(dead_code)]
    pub channel: String,
    pub date: DateTime<FixedOffset>,
    pub author: Option<String>,
    pub forwarded_from: Option<Forward>,
    /// Constituent Telegram message id that supplied `forwarded_from`, so
    /// MTProto resolves the forwarded message's source link even when an
    /// earlier non-forwarded lead message (e.g. a tags-only caption) is
    /// `primary_id`.
    #[cfg_attr(not(feature = "mtproto"), allow(dead_code))]
    pub forwarded_from_id: Option<u64>,
    /// The message this post replies to (rendered as a quoted backlink).
    pub reply: Option<Reply>,
    /// A poll attached to the post (rendered as static result bars).
    pub poll: Option<Poll>,
    pub body_md: String,
    pub tags: Vec<String>,
    /// Tags promoted from channel/admin discussion comments (also included in
    /// `tags`), rendered as clickable `#tag` links in the post body.
    pub comment_tags: Vec<String>,
    pub media: Vec<Media>,
    pub views: Option<u64>,
    /// True if any constituent message was edited (forces media re-download).
    pub edited: bool,
    /// Per-emoji reaction counts `(emoji, count)`, richest first. Only populated
    /// by the MTProto backend — the `t.me/s/` web preview never exposes reactions.
    pub reactions: Vec<(String, u64)>,
    /// Aggregated external links (not serialized; used for YouTube detection).
    pub links: Vec<String>,
    /// YouTube video id, if any link in the post points at YouTube.
    pub youtube: Option<String>,
    /// Apple Podcasts embed URL, if any link points at podcasts.apple.com.
    pub apple_podcast: Option<String>,
    /// Yandex Music iframe embed URL, if any link points at a music.yandex track.
    pub yandex_music: Option<String>,
    /// Canonical Instagram post URL, if any link points at an instagram post/reel.
    pub instagram: Option<String>,
    /// Spotify embed URL, if any link points at open.spotify.com (opt-in embed).
    pub spotify: Option<String>,
    /// Canonical Pinterest pin URL, if any link points at a pinterest pin.
    pub pinterest: Option<String>,
    /// YouTube link not embeddable (oEmbed non-200) — keep the local media / link
    /// out instead of a dead embed. Default false (assume embeddable).
    pub youtube_dead: bool,
    /// A non-embeddable YouTube video that still plays on youtube.com (its
    /// thumbnail exists) — embedding is merely disabled, so we can link out to it
    /// rather than drop it. Only meaningful with `youtube_dead`. Default false.
    pub youtube_watchable: bool,
    /// Apple Podcasts podcast confirmed removed (iTunes lookup `resultCount` 0) —
    /// keep the local audio instead of a dead embed. Default false.
    pub apple_dead: bool,
    /// Yandex Music track removed/unavailable (API `available` not true) — keep
    /// the local audio instead of a dead embed. Default false.
    pub yandex_dead: bool,
    /// Instagram post not confirmed live (no og:title via the crawler UA) — keep
    /// the local video instead of a dead embed. Default false.
    pub instagram_dead: bool,
    /// Spotify track/album removed (oEmbed 404) — show the link, not a dead embed.
    pub spotify_dead: bool,
    /// Pinterest pin removed (oEmbed 400/404) — show the link, not a dead embed.
    pub pinterest_dead: bool,
    /// Pinterest oEmbed positively confirmed the pin is live. Only this state
    /// may replace an attached photo; transient failures keep the local copy.
    pub pinterest_live: bool,
    /// Genius song id (resolved by fetching a linked genius.com page), for the
    /// lyrics widget when the post carries no lyrics of its own.
    pub genius_song_id: Option<String>,
    /// Bandcamp EmbeddedPlayer URL (resolved by fetching a linked album/track
    /// page), replacing the plain link with the player. Default on.
    pub bandcamp: Option<String>,
    /// A VK music playlist/album URL linked in the post, for the opt-in VK
    /// playlist widget (login/region-gated; a fallback link always shows).
    pub vk_playlist: Option<String>,
    /// Related posts (opt-in), ranked by shared-tag count: `(slug, label, date)`
    /// for each, rendered as an internal-link list under the post. Dates use the
    /// ISO `YYYY-MM-DD` form for link tooltips.
    pub related: Vec<(String, String, String)>,
    /// Rendered Wikidata statement tables (raw HTML, spoiler-wrapped if enabled)
    /// for each `wikidata.org/wiki/Q…` link in the post — appended after the body.
    pub wikidata_html: Vec<String>,
}
