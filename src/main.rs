//! tg2zola — back up a public Telegram channel into a self-contained Zola site.
//!
//! Pipeline: scrape `t.me/s/<channel>` → group messages into posts → download
//! media into a cache → regenerate every Zola page bundle. The generated site
//! references only archived local or GitHub Release media and embeds — never
//! Telegram — so it survives the channel being removed.

mod aboutme;
mod bandcamp;
mod config;
mod dedup;
mod discussion_render;
mod discussions;
mod enex;
mod export_media;
mod genius;
mod group;
mod html2md;
mod i18n;
mod integrity;
mod linktitles;
mod liveness;
mod media;
mod model;
#[cfg(feature = "mtproto")]
mod mtproto;
mod offline;
mod pagespeed;
mod parse;
mod podcast;
mod pwa;
mod render;
mod scrape;
mod singlefile;
mod site;
mod sqlite;
mod web_discussions;
mod wikidata;

#[cfg(test)]
mod e2e_tests;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;
use tracing::info;

use config::{FileConfig, Search, Settings};

#[derive(Parser, Debug)]
#[command(
    name = "tg2zola",
    version,
    about = "Back up a public Telegram channel into a self-contained Zola static website",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(flatten)]
    generate: GenerateArgs,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Rewrite a built site (the Zola `public/` directory) into relative links
    /// so it opens directly via file:// with no web server.
    Offline {
        /// The built site directory, e.g. site/public
        dir: PathBuf,
    },
    /// Write `asset-manifest.json` (the service-worker precache list) for a built
    /// site. Run after `zola build` when `--offline` was used.
    Pwa {
        /// The built site directory, e.g. site/public
        dir: PathBuf,
    },
    /// Fold a built site into one self-contained HTML file (CSS inlined, local
    /// images/media embedded as data: URIs). Build the site with base_url="/"
    /// first. Best for small/text archives: base64 makes each inlined image ~33%
    /// bigger, so a media-heavy site becomes a huge file.
    SingleFile {
        /// The built site directory, e.g. site/public
        dir: PathBuf,
        /// Output HTML file (default: single-file.html in the current directory)
        #[arg(default_value = "single-file.html")]
        output: PathBuf,
    },
    /// One-time MTProto login: create a reusable user session. Writes
    /// `tg2zola.session` and prints a base64 `TG_SESSION` for a CI secret.
    /// Needs `TG_API_ID` / `TG_API_HASH` in the environment.
    #[cfg(feature = "mtproto")]
    Login,
}

/// Scrape + regenerate the Zola site (the default action when no subcommand).
#[derive(Args, Debug)]
struct GenerateArgs {
    /// Optional TOML config file (CLI flags override its values).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Public channel username, e.g. `durov` (without @).
    #[arg(long)]
    channel: Option<String>,

    /// Output Zola site directory.
    #[arg(long)]
    site: Option<PathBuf>,

    /// Theme name (a directory under site/themes/) to use instead of the
    /// built-in templates. Usually set by CI from the THEME_REPO variable.
    #[arg(long)]
    theme: Option<String>,

    /// Site title (defaults to the channel name).
    #[arg(long)]
    title: Option<String>,

    /// Site description.
    #[arg(long)]
    description: Option<String>,

    /// Zola base_url written into config.toml.
    #[arg(long)]
    base_url: Option<String>,

    /// Repository URL shown on the About page (defaults to the tg2zola repo).
    #[arg(long)]
    repo_url: Option<String>,

    /// Custom HTML for the About page body (overrides the default channel/repo
    /// links). In CI this comes from the ABOUT repository variable.
    #[arg(long)]
    about: Option<String>,

    /// Show the per-post tag footer (off by default — tags are clickable in the
    /// post body anyway).
    #[arg(long)]
    tags_footer: bool,

    /// Disable the Next/Prev post navigation buttons.
    #[arg(long)]
    no_next_prev: bool,

    /// Disable the "View on Telegram" link on posts.
    #[arg(long)]
    no_telegram_link: bool,

    /// Disable RSS feed generation (on by default).
    #[arg(long)]
    no_rss: bool,

    /// Mastodon handle (`@user@instance`) for the `fediverse:creator` byline on
    /// link previews and a `rel="me"` profile-verification link.
    #[arg(long)]
    fediverse_creator: Option<String>,

    /// Header search box engine: google | duckduckgo | yandex | bing (scoped to
    /// this site). Adds a tiny inline Enter handler; omit for no search box.
    #[arg(long)]
    search_engine: Option<String>,

    /// Custom search URL prefix; the typed query is appended on Enter. Overrides
    /// --search-engine (e.g. for a self-hosted or unlisted engine).
    #[arg(long)]
    search_url: Option<String>,

    /// Footer content (plain text, Markdown or HTML). In CI set the FOOTER
    /// variable. Empty = no footer.
    #[arg(long)]
    footer: Option<String>,

    /// Static host for the About-page size limit: `github` | `gitlab` | `none`.
    /// Auto-detected from the base URL (github.io / gitlab.io) when unset.
    #[arg(long)]
    pages_host: Option<String>,

    /// strftime format for displayed dates (default `%Y %B %d`, e.g.
    /// "2025 October 28"; use `%Y` for year only).
    #[arg(long)]
    date_format: Option<String>,

    /// UI language for the site chrome (Newer/Older/Tags/About/…): one of
    /// en/be/uk/ru/de/fr/zh/ja/pl/es/ko/ka (default `en`). In CI set LANGUAGE.
    #[arg(long)]
    language: Option<String>,

    /// Derive a post title from its first sentence. Default off: each post is
    /// shown by a clickable #id on its date/views line instead of a title.
    #[arg(long)]
    derive_titles: bool,

    /// With --derive-titles, also remove that first sentence from the body so it
    /// isn't shown twice.
    #[arg(long)]
    strip_title: bool,

    /// Underline links (default: no underline).
    #[arg(long)]
    link_underline: bool,

    /// Don't draw a horizontal rule from each full-post date to the viewport's
    /// left edge (default: draw the rule).
    #[arg(long)]
    no_post_header_line: bool,

    /// Enable the CSS click-to-load YouTube facade (default: direct iframe).
    #[arg(long)]
    youtube_facade: bool,

    /// Show multi-image posts as a swipeable carousel instead of a vertical
    /// stack (opt-in; the swipe is CSS scroll-snap, arrows/dots need JavaScript).
    #[arg(long)]
    carousel: bool,

    /// Ship a small script that posts the page height to a host page so the site
    /// auto-resizes when embedded in a cross-origin iframe (opt-in).
    #[arg(long)]
    embed: bool,

    /// Hide the header navigation links (tags/calendar/about/custom), leaving
    /// only the search box (opt-in).
    #[arg(long)]
    hide_nav: bool,

    /// Keep (download + show) attached media — video and audio — even when the
    /// post also links YouTube / Apple Podcasts (default: the embed replaces it).
    #[arg(long)]
    keep_media: bool,

    /// Don't resolve genius.com links (skip fetching their pages for a YouTube
    /// video / lyrics widget).
    #[arg(long)]
    no_genius: bool,

    /// Replace a Spotify link with the Spotify player (opt-in; note it plays a
    /// ~30s preview for non-Premium listeners).
    #[arg(long)]
    spotify: bool,

    /// Embed a live Instagram post in place of an attached video (opt-in; the
    /// widget needs JavaScript and loads from instagram.com).
    #[arg(long)]
    instagram: bool,

    /// Don't replace a Pinterest pin link with the embedded pin (default: embed).
    #[arg(long)]
    no_pinterest: bool,

    /// Keep the sole attached photo beside a confirmed-live Pinterest widget
    /// (default: the widget replaces that duplicate image).
    #[arg(long)]
    pinterest_keep_image: bool,

    /// Don't replace a Bandcamp album/track link with the Bandcamp player
    /// (default: fetch the page and embed the player).
    #[arg(long)]
    no_bandcamp: bool,

    /// Replace a VK music playlist link with the VK playlist widget (opt-in).
    /// Note: VK music playback needs a logged-in VK session and is blocked in
    /// some regions; a fallback "Open on VK" link is always shown.
    #[arg(long)]
    vk: bool,

    /// Don't append a "Related" list to each post (default: append the posts
    /// that share the most tags with it).
    #[arg(long)]
    no_related: bool,

    /// Don't merge identical media across posts into a shared /media/ store
    /// (default: dedup so the published site serves one copy of a reposted file).
    #[arg(long)]
    no_dedup: bool,

    /// Check every outbound link and log the dead ones (404/410) — a diagnostic
    /// for the CI log; it doesn't change the site.
    #[arg(long)]
    dead_links: bool,

    /// Also export the whole archive to a SQLite database at this path — posts,
    /// tags, links, reactions and every media file as a BLOB (for preservation /
    /// analytics).
    #[arg(long)]
    sqlite: Option<PathBuf>,

    /// Also export the archive as an Evernote ENEX file at this path — one note
    /// per post, media attached as base64 resources.
    #[arg(long)]
    enex: Option<PathBuf>,

    /// Add a Pinterest "Save" hover button to the site's own images so visitors
    /// can pin them to their boards (opt-in; needs JavaScript).
    #[arg(long)]
    pinterest_save: bool,

    /// Don't fetch Google Lighthouse scores (default: fetch them for the About
    /// page + shields.io badge endpoints, when base_url is an http(s) URL).
    #[arg(long)]
    no_pagespeed: bool,

    /// Don't make the site an installable PWA (default: emit a web app manifest
    /// + a service worker so it can be installed / hides the address bar).
    #[arg(long)]
    no_pwa: bool,

    /// Offline mode: the service worker precaches the whole archive (on any
    /// non-cellular connection) so the site works fully offline (opt-in; needs
    /// JavaScript). Run `tg2zola pwa <public>` after `zola build` for the list.
    #[arg(long)]
    offline: bool,

    /// Don't offload videos, .tar.xz attachments, and original MTProto images to
    /// GitHub Releases (default: keep them outside the Pages 1 GB quota).
    #[arg(long)]
    no_video_releases: bool,

    /// Skip external-embed liveness checks. Unverified Pinterest pins keep their
    /// local photo instead of replacing it.
    #[arg(long)]
    no_liveness: bool,

    /// Don't show per-emoji reaction counts (they're fetched by the MTProto
    /// backend when it runs; the web preview never exposes reactions).
    #[arg(long)]
    no_reactions: bool,

    /// Don't fetch or render public channel-post discussions, or promote
    /// channel-owner comment hashtags to post tags (default on).
    #[arg(long)]
    no_discussions: bool,

    /// Don't enrich the About page from an about.me link in the channel
    /// description (default: pull its social links + a contact button).
    #[arg(long)]
    no_about_me: bool,

    /// Also copy the about.me bio text onto the About page (default: skip it;
    /// only the social links, photo and contact button are used).
    #[arg(long)]
    aboutme_bio: bool,

    /// Show both the Telegram channel avatar and the about.me photo (default:
    /// when an about.me photo is present, the channel avatar is dropped).
    #[arg(long)]
    aboutme_both_images: bool,

    /// Wikidata item id (e.g. `Q42`) to render as a statements table on the
    /// About page. Also, any `wikidata.org/wiki/Q…` link in a post gets its own
    /// table appended (this flag only controls the About-page entity).
    #[arg(long)]
    wikidata: Option<String>,

    /// Collapse in-post Wikidata tables behind a click-to-expand emoji (the
    /// About-page table is always shown expanded).
    #[arg(long)]
    wikidata_spoiler: bool,

    /// Don't add build-time hover tooltips to supported knowledge/media links
    /// and GitHub repositories (default: add them).
    #[arg(long)]
    no_link_titles: bool,

    /// Don't generate the audio podcast feed (/podcast.xml from `#audio`-tagged
    /// posts that have audio). Cover from the about.me photo, else a post tagged
    /// `podcast_description`; that post's text (or the channel description) is the
    /// podcast description.
    #[arg(long)]
    no_podcast: bool,

    /// Don't generate the video podcast feed (/video-podcast.xml from posts that
    /// have video file(s); no tag required).
    #[arg(long)]
    no_video_podcast: bool,

    /// Comma-separated tags to surface as `#tag` links in the top nav.
    #[arg(long)]
    tags_to_pages: Option<String>,

    /// Extra pages as Markdown, each section starting with a `# Title` heading
    /// (becomes a page + nav entry). In CI this comes from the PAGES variable.
    #[arg(long)]
    pages: Option<String>,

    /// Full posts per page on the home feed (default 20).
    #[arg(long)]
    posts_per_page: Option<usize>,

    /// Max post-title and related-label length in characters before truncation (default 200).
    /// When a title is truncated its full first sentence is kept in the body.
    #[arg(long)]
    title_max_len: Option<usize>,

    /// Dark-mode background color (any CSS color). Default #000000.
    #[arg(long)]
    background_dark_color: Option<String>,

    /// Light-mode background color (any CSS color). Default #ffffff.
    #[arg(long)]
    background_light_color: Option<String>,

    /// Extra CSS appended to the built-in stylesheet.
    #[arg(long)]
    css: Option<String>,

    /// Body font-family CSS — a local/system font stack, e.g. "Georgia, serif".
    #[arg(long)]
    font: Option<String>,

    /// A Google Fonts family to load and use for the body text, e.g. "Inter".
    /// Loads it from fonts.googleapis.com (an external request).
    #[arg(long)]
    google_font: Option<String>,

    /// Google Analytics measurement ID (e.g. "G-XXXXXXX") — injects gtag.js.
    #[arg(long)]
    google_analytics: Option<String>,

    /// Yandex Metrica counter ID (a number) — injects the Metrica tag.
    #[arg(long)]
    yandex_metrica: Option<String>,

    /// Stop after N pages (~20 messages each). Omit to fetch the whole history.
    #[arg(long)]
    max_pages: Option<usize>,

    /// Delay between page fetches, milliseconds.
    #[arg(long)]
    page_delay_ms: Option<u64>,

    /// Concurrent media downloads.
    #[arg(long)]
    concurrency: Option<usize>,

    /// Merge consecutive same-author messages within this many seconds into one
    /// post (handles bursts of forwarded messages).
    #[arg(long)]
    group_window_secs: Option<i64>,

    /// Skip downloading media (text-only run, useful for quick tests).
    #[arg(long)]
    no_media: bool,

    /// Create config.toml + templates if missing (idempotent).
    #[arg(long)]
    init_site: bool,

    /// Log level: error|warn|info|debug|trace (or set RUST_LOG).
    #[arg(long, default_value = "info")]
    log: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Commands::Offline { dir }) => {
            init_tracing("info");
            offline::relativize(&dir)
        }
        Some(Commands::Pwa { dir }) => {
            init_tracing("info");
            let n = pwa::write_asset_manifest(&dir)?;
            info!("pwa: wrote asset-manifest.json with {n} URL(s) to precache");
            Ok(())
        }
        Some(Commands::SingleFile { dir, output }) => {
            init_tracing("info");
            singlefile::build(&dir, &output)
        }
        #[cfg(feature = "mtproto")]
        Some(Commands::Login) => {
            init_tracing("info");
            mtproto::login().await
        }
        None => {
            let g = cli.generate;
            init_tracing(&g.log);
            let file_config = match &g.config {
                Some(p) => FileConfig::load(p)?,
                None => FileConfig::default(),
            };
            let settings = resolve(&g, file_config)?;
            run(settings, g.init_site).await
        }
    }
}

fn resolve(g: &GenerateArgs, fc: FileConfig) -> Result<Settings> {
    let channel = g
        .channel
        .clone()
        .or(fc.channel)
        .context("channel is required (pass --channel or set channel = \"...\" in --config)")?;
    let channel = channel.trim().trim_start_matches('@').to_string();
    anyhow::ensure!(!channel.is_empty(), "channel must not be empty");

    let base_url = g
        .base_url
        .clone()
        .or(fc.base_url)
        .unwrap_or_else(|| "/".to_string());

    let raw_language = g.language.clone().or(fc.language).unwrap_or_default();
    let language_base = raw_language
        .trim()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !language_base.is_empty() && !i18n::SUPPORTED.contains(&language_base.as_str()) {
        tracing::warn!(
            "unsupported language {:?}; using English (supported: {})",
            raw_language,
            i18n::SUPPORTED.join(", ")
        );
    }
    let language = i18n::normalize(&raw_language).to_string();

    Ok(Settings {
        title: g
            .title
            .clone()
            .or(fc.title)
            .unwrap_or_else(|| channel.clone()),
        description: g.description.clone().or(fc.description).unwrap_or_default(),
        base_url: base_url.clone(),
        repo_url: g.repo_url.clone().or(fc.repo_url).unwrap_or_else(|| {
            "https://github.com/vitaly-zdanevich/telegram_channel_to_static_website".to_string()
        }),
        about: g
            .about
            .clone()
            .or(fc.about)
            .filter(|s| !s.trim().is_empty()),
        tags_footer: g.tags_footer || fc.tags_footer.unwrap_or(false),
        next_prev: if g.no_next_prev {
            false
        } else {
            fc.next_prev.unwrap_or(true)
        },
        telegram_link: if g.no_telegram_link {
            false
        } else {
            fc.telegram_link.unwrap_or(true)
        },
        rss: if g.no_rss {
            false
        } else {
            fc.rss.unwrap_or(true)
        },
        fediverse_creator: g
            .fediverse_creator
            .clone()
            .or(fc.fediverse_creator)
            .filter(|s| !s.trim().is_empty()),
        pages: g
            .pages
            .clone()
            .or(fc.pages)
            .filter(|s| !s.trim().is_empty()),
        posts_per_page: g
            .posts_per_page
            .or(fc.posts_per_page)
            .filter(|&n| n > 0)
            .unwrap_or(20),
        title_max_len: g
            .title_max_len
            .or(fc.title_max_len)
            .filter(|&n| n > 0)
            .unwrap_or(200),
        search: resolve_search(
            g.search_engine.clone().or(fc.search_engine),
            g.search_url.clone().or(fc.search_url),
            &base_url,
        ),
        footer: g
            .footer
            .clone()
            .or(fc.footer)
            .filter(|s| !s.trim().is_empty()),
        pages_host: g
            .pages_host
            .clone()
            .or(fc.pages_host)
            .filter(|s| !s.trim().is_empty()),
        date_format: g
            .date_format
            .clone()
            .or(fc.date_format)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "%Y %B %d".to_string()),
        language,
        derive_titles: g.derive_titles || fc.derive_titles.unwrap_or(false),
        strip_title: g.strip_title || fc.strip_title.unwrap_or(false),
        link_underline: g.link_underline || fc.link_underline.unwrap_or(false),
        post_header_line: if g.no_post_header_line {
            false
        } else {
            fc.post_header_line.unwrap_or(true)
        },
        youtube_facade: g.youtube_facade || fc.youtube_facade.unwrap_or(false),
        carousel: g.carousel || fc.carousel.unwrap_or(false),
        embed: g.embed || fc.embed.unwrap_or(false),
        hide_nav: g.hide_nav || fc.hide_nav.unwrap_or(false),
        // Default flips by environment: on CI (GitHub Actions / GitLab) prefer
        // embeds over downloads to fit the static-host budget; on a local machine
        // download everything for a complete backup. An explicit --keep-media or
        // a config `keep_media` value still wins.
        keep_media: g.keep_media || fc.keep_media.unwrap_or_else(|| !running_in_ci()),
        genius: if g.no_genius {
            false
        } else {
            fc.genius.unwrap_or(true)
        },
        spotify: g.spotify || fc.spotify.unwrap_or(false),
        instagram: g.instagram || fc.instagram.unwrap_or(false),
        pinterest: if g.no_pinterest {
            false
        } else {
            fc.pinterest.unwrap_or(true)
        },
        pinterest_keep_image: g.pinterest_keep_image || fc.pinterest_keep_image.unwrap_or(false),
        bandcamp: if g.no_bandcamp {
            false
        } else {
            fc.bandcamp.unwrap_or(true)
        },
        vk: g.vk || fc.vk.unwrap_or(false),
        related: if g.no_related {
            false
        } else {
            fc.related.unwrap_or(true)
        },
        dedup: if g.no_dedup {
            false
        } else {
            fc.dedup.unwrap_or(true)
        },
        dead_links: g.dead_links || fc.dead_links.unwrap_or(false),
        sqlite: g
            .sqlite
            .clone()
            .or_else(|| fc.sqlite.clone().map(PathBuf::from)),
        enex: g
            .enex
            .clone()
            .or_else(|| fc.enex.clone().map(PathBuf::from)),
        pinterest_save: g.pinterest_save || fc.pinterest_save.unwrap_or(false),
        pagespeed: if g.no_pagespeed {
            false
        } else {
            fc.pagespeed.unwrap_or(true)
        },
        pwa: if g.no_pwa {
            false
        } else {
            fc.pwa.unwrap_or(true)
        },
        offline: g.offline || fc.offline.unwrap_or(false),
        video_releases: if g.no_video_releases {
            false
        } else {
            fc.video_releases.unwrap_or(true)
        },
        liveness: if g.no_liveness {
            false
        } else {
            fc.liveness.unwrap_or(true)
        },
        reactions: if g.no_reactions {
            false
        } else {
            fc.reactions.unwrap_or(true)
        },
        discussions: discussions_enabled(
            g.no_discussions,
            std::env::var("DISCUSSIONS").ok().as_deref(),
            fc.discussions,
        ),
        about_me: if g.no_about_me {
            false
        } else {
            fc.about_me.unwrap_or(true)
        },
        aboutme_bio: g.aboutme_bio || fc.aboutme_bio.unwrap_or(false),
        aboutme_both_images: g.aboutme_both_images || fc.aboutme_both_images.unwrap_or(false),
        wikidata: g.wikidata.clone().or(fc.wikidata.clone()),
        wikidata_spoiler: g.wikidata_spoiler || fc.wikidata_spoiler.unwrap_or(false),
        link_titles: if g.no_link_titles {
            false
        } else {
            fc.link_titles.unwrap_or(true)
        },
        podcast: if g.no_podcast {
            false
        } else {
            fc.podcast.unwrap_or(true)
        },
        video_podcast: if g.no_video_podcast {
            false
        } else {
            fc.video_podcast.unwrap_or(true)
        },
        tags_to_pages: g
            .tags_to_pages
            .clone()
            .or(fc.tags_to_pages)
            .filter(|s| !s.trim().is_empty()),
        background_dark: g
            .background_dark_color
            .clone()
            .or(fc.background_dark)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "#000000".to_string()),
        background_light: g
            .background_light_color
            .clone()
            .or(fc.background_light)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "#ffffff".to_string()),
        css: g.css.clone().or(fc.css).filter(|s| !s.trim().is_empty()),
        font: g.font.clone().or(fc.font).filter(|s| !s.trim().is_empty()),
        google_font: g
            .google_font
            .clone()
            .or(fc.google_font)
            .filter(|s| !s.trim().is_empty()),
        google_analytics: g
            .google_analytics
            .clone()
            .or(fc.google_analytics)
            .filter(|s| !s.trim().is_empty()),
        yandex_metrica: g
            .yandex_metrica
            .clone()
            .or(fc.yandex_metrica)
            .filter(|s| !s.trim().is_empty()),
        site: g
            .site
            .clone()
            .or(fc.site)
            .unwrap_or_else(|| PathBuf::from("site")),
        theme: g
            .theme
            .clone()
            .or(fc.theme)
            .filter(|t| !t.trim().is_empty()),
        max_pages: g.max_pages.or(fc.max_pages),
        page_delay_ms: g.page_delay_ms.or(fc.page_delay_ms).unwrap_or(600),
        concurrency: g.concurrency.or(fc.concurrency).unwrap_or(4).max(1),
        group_window_secs: g.group_window_secs.or(fc.group_window_secs).unwrap_or(1),
        download_media: if g.no_media {
            false
        } else {
            fc.download_media.unwrap_or(true)
        },
        channel,
    })
}

/// CLI opt-out wins, then a recognized environment value, then TOML/default.
/// Empty Actions variables must not override explicit file configuration.
fn discussions_enabled(cli_disabled: bool, env: Option<&str>, file: Option<bool>) -> bool {
    if cli_disabled {
        return false;
    }
    match env
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("false" | "0" | "no" | "off") => false,
        Some("true" | "1" | "yes" | "on") => true,
        _ => file.unwrap_or(true),
    }
}

/// Resolve the header search box. A custom URL wins (Enter handler appends the
/// query). Otherwise the engine name (default `elasticlunr` — Zola's built-in
/// client-side full-text index, self-contained but JS) selects a built-in:
/// `google` is a JS-free form, the other web engines get an Enter handler with
/// `site:<host>` folded into the query, `none`/`off` disables it.
fn resolve_search(engine: Option<String>, custom: Option<String>, base_url: &str) -> Search {
    if let Some(u) = custom
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Search::Custom { url: u };
    }
    let host = host_of(base_url);
    // `site:<host>` filter, URL-encoded, so non-Google results stay on this site.
    let scope = host
        .as_ref()
        .map(|h| format!("site%3A{h}%20"))
        .unwrap_or_default();
    let engine = engine
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "elasticlunr".to_string());
    match engine.as_str() {
        "none" | "off" | "no" | "false" => Search::None,
        "google" | "g" => Search::Google { site: host },
        "duckduckgo" | "duckduck" | "duck" | "ddg" => Search::Custom {
            url: format!("https://duckduckgo.com/?q={scope}"),
        },
        "yandex" | "ya" => Search::Custom {
            url: format!("https://yandex.com/search/?text={scope}"),
        },
        "bing" | "bind" => Search::Custom {
            url: format!("https://www.bing.com/search?q={scope}"),
        },
        "elasticlunr" | "lunr" | "local" => Search::Elasticlunr,
        other => {
            tracing::warn!("unknown search engine '{other}' — disabling the search box");
            Search::None
        }
    }
}

/// True on a CI runner (GitHub Actions, GitLab CI, or a generic `CI=true`). There
/// the `keep_media` default flips to space-saving — a live YouTube/Instagram link
/// replaces the attached video instead of downloading it, to fit the ~1 GB
/// static-host budget. Off CI (a local machine) the default is to download
/// everything for a complete backup.
fn running_in_ci() -> bool {
    ["GITHUB_ACTIONS", "GITLAB_CI", "CI"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| matches!(v.trim(), "true" | "1" | "yes")))
}

/// Host of a base URL (`https://host/path` → `host`); None for "/" (offline
/// builds), where domain-scoped search doesn't apply.
fn host_of(base_url: &str) -> Option<String> {
    let s = base_url.trim();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    let host = s.split('/').next().unwrap_or("").trim();
    (!host.is_empty() && host.contains('.')).then(|| host.to_string())
}

async fn run(mut s: Settings, init_site: bool) -> Result<()> {
    let started = std::time::Instant::now();
    let client = http_client()?;

    info!(
        "running {} — media: {}",
        if running_in_ci() { "in CI" } else { "locally" },
        if s.keep_media {
            "downloading all media (full backup)"
        } else {
            "embedding live YouTube/Instagram to save space"
        },
    );
    info!("scraping https://t.me/s/{}", s.channel);
    let scraper = scrape::Scraper::new(client.clone(), s.channel.clone(), s.page_delay_ms);
    let (messages, mut channel_info) = scraper.fetch_all(s.max_pages).await?;
    anyhow::ensure!(
        !messages.is_empty(),
        "no messages found — is '{}' a public channel with the web preview enabled?",
        s.channel
    );
    info!("fetched {} messages", messages.len());

    // Use the channel's display name as the blog title unless one was set.
    if s.title == s.channel {
        if let Some(t) = channel_info.as_ref().and_then(|i| i.title.as_deref()) {
            s.title = t.to_string();
        }
    }

    let posts = group::group(messages, s.group_window_secs);
    info!("grouped into {} posts", posts.len());

    // PAGE-marked posts become standalone pages (in the nav), not feed posts.
    let (page_posts, mut posts): (Vec<_>, Vec<_>) = posts.into_iter().partition(render::is_page);
    if !page_posts.is_empty() {
        info!("{} PAGE post(s) → pages", page_posts.len());
    }

    // Resolve genius.com links into the YouTube video they reference (+ song id)
    // *before* the liveness check below, so a genius-resolved video is verified
    // for embeddability too — not just direct YouTube links.
    if s.genius {
        genius::enrich(&client, &mut posts, s.concurrency).await;
    }

    // Resolve Bandcamp album/track links to their embeddable player (page fetch).
    if s.bandcamp {
        bandcamp::enrich(&client, &mut posts, s.concurrency).await;
    }

    // VK music playlist links → the opt-in VK widget (pure URL parse, no fetch).
    if s.vk {
        for p in &mut posts {
            p.vk_playlist = media::vk_playlist_url(&p.links);
        }
    }

    // Check YouTube links for liveness so a *removed* video keeps its local
    // media instead of being replaced by a dead embed (before the MTProto
    // audio-skip + render, which both consult it).
    if s.liveness {
        liveness::check_youtube(&client, &mut posts, s.concurrency).await;
        liveness::check_apple(&client, &mut posts, s.concurrency).await;
        liveness::check_yandex(&client, &mut posts, s.concurrency).await;
        if s.instagram {
            liveness::check_instagram(&client, &mut posts, &s.base_url).await;
        }
        if s.spotify {
            liveness::check_spotify(&client, &mut posts, s.concurrency).await;
        }
        if s.pinterest {
            liveness::check_pinterest(&client, &mut posts, s.concurrency).await;
        }
    }

    // Opt-in diagnostic: log outbound links that are gone (404/410) to the CI log.
    if s.dead_links {
        liveness::report_dead_links(&client, &posts, s.concurrency).await;
    }

    // Optional MTProto backend: pull audio/voice and original-quality photos the
    // web preview omits. Runs before the empty-post filter so an audio-only post
    // survives. No-op without the feature or credentials.
    #[cfg(feature = "mtproto")]
    let (mtproto_used, mtproto_discussions_synced) = {
        let outcome = mtproto::maybe_enrich(&mut posts, &s).await;
        (outcome.used, outcome.discussions_synced)
    };
    #[cfg(not(feature = "mtproto"))]
    let (mtproto_used, mtproto_discussions_synced) = (false, false);

    // Reuse already-confirmed `media` Release videos for any remaining
    // poster-only videos (when MTProto is unconfigured, skipped, or stopped
    // early on an image backfill cap).
    let reused_videos = media::reuse_released_videos(&mut posts, &s);
    if reused_videos > 0 {
        info!("reused {reused_videos} video(s) from GitHub Releases");
    }

    // Drop posts with nothing worth showing (e.g. a lone non-downloadable file).
    let before = posts.len();
    posts.retain(|p| !render::is_empty_post(p));
    if before != posts.len() {
        info!("skipped {} empty post(s)", before - posts.len());
    }

    // Public discussion snapshots: when MTProto didn't sync discussions, fetch
    // them via Telegram's public discussion web embed (`?embed=1&discussion=1`).
    // Disabled discussions neither fetch, load, promote tags, nor render text.
    let mut discussions = if s.discussions {
        if !mtproto_discussions_synced {
            if let Err(error) = web_discussions::sync(&client, &posts, &s).await {
                tracing::warn!("discussions (web): sync skipped: {error:#}");
            }
        }
        discussions::Archive::load(&s.site, &s.channel).unwrap_or_else(|error| {
            tracing::warn!("discussion snapshot unavailable: {error:#}");
            discussions::Archive::empty(&s.channel)
        })
    } else {
        discussions::Archive::empty(&s.channel)
    };
    let live_post_ids: std::collections::HashSet<u64> =
        posts.iter().map(|p| p.primary_id).collect();
    discussions
        .posts
        .retain(|post_id, _| live_post_ids.contains(post_id));
    match discussions::prune_media(&s.site, &discussions) {
        Ok(0) => {}
        Ok(n) => info!("discussions: pruned {n} stale comment media file(s)"),
        Err(error) => tracing::warn!("discussions: could not prune stale comment media: {error:#}"),
    }

    // Promote hashtags authored by the channel / discussion-group admin in
    // comments into post tags before related-post ranking, tag counts,
    // calendar metadata, scaffolding, and post rendering.
    if s.discussions {
        discussions::promote_owner_tags(&mut posts, &discussions);
    }

    // Related posts (opt-in): rank each post's neighbours by shared-tag overlap.
    if s.related {
        let related = render::compute_related(&posts, 5, s.title_max_len);
        for (p, r) in posts.iter_mut().zip(related) {
            p.related = r;
        }
    }

    // Build-time hover tooltips for supported knowledge/media links and GitHub
    // repository metadata (the Actions token raises GitHub's API rate limit).
    if s.link_titles {
        linktitles::enrich(&client, &mut posts, s.concurrency).await;
    }

    // Wikidata: render a statements table for every wikidata.org item linked in a
    // post (and the About-page entity). Each entity is fetched once via the public
    // API (no key); the result is static HTML that also works offline.
    let mut about_wikidata_html: Option<String> = None;
    {
        use futures::StreamExt;
        let mut qids: std::collections::BTreeSet<String> = posts
            .iter()
            .flat_map(|p| media::wikidata_qids(&p.links))
            .collect();
        if let Some(q) = &s.wikidata {
            qids.insert(q.trim().to_ascii_uppercase());
        }
        if !qids.is_empty() {
            info!("wikidata: resolving {} entit(ies)", qids.len());
            let fetched: Vec<(String, Option<wikidata::Table>)> =
                futures::stream::iter(qids.into_iter().map(|q| async {
                    let t = wikidata::fetch(&client, &q, &s.language).await;
                    (q, t)
                }))
                .buffer_unordered(s.concurrency.max(1))
                .collect()
                .await;
            let tables: std::collections::HashMap<String, wikidata::Table> = fetched
                .into_iter()
                .filter_map(|(q, t)| t.map(|t| (q, t)))
                .collect();
            let about = i18n::about(&s.language);
            for p in &mut posts {
                for q in media::wikidata_qids(&p.links) {
                    if let Some(t) = tables.get(&q) {
                        let html = t.to_html(about.wd_property, about.wd_value);
                        p.wikidata_html.push(if s.wikidata_spoiler {
                            wikidata::spoiler(&html)
                        } else {
                            html
                        });
                    }
                }
            }
            if let Some(q) = &s.wikidata {
                if let Some(t) = tables.get(&q.trim().to_ascii_uppercase()) {
                    about_wikidata_html = Some(t.to_html(about.wd_property, about.wd_value));
                }
            }
        }
    }

    // Auto-tag posts that have a playable (downloadable) video with #video,
    // unless the author already tagged it.
    for p in &mut posts {
        let has_video = p.media.iter().any(|m| {
            matches!(
                m,
                model::Media::Video { .. }
                    | model::Media::LocalVideo { .. }
                    | model::Media::ReleaseVideo { .. }
            )
        });
        if has_video && !p.tags.iter().any(|t| t == "video") {
            p.tags.push("video".to_string());
        }
    }

    let tag_counts = count_tags(&posts);
    let page_tag_titles = site::pagination_titles(
        posts
            .iter()
            .map(|p| (p.date.date_naive(), p.tags.as_slice())),
        s.posts_per_page,
        &s.language,
    );

    // Download the channel avatar (for the header) before scaffolding so the
    // config can reference it.
    if s.download_media {
        if let Some(url) = channel_info.as_ref().and_then(|i| i.avatar_url.as_deref()) {
            let job = media::Job {
                url: url.to_string(),
                dest: s.site.join("static/channel-avatar.jpg"),
                force: false,
                local: None,
            };
            media::download_all(&client, &[job], 1).await?;
        }
    }

    let rewriter = render::LinkRewriter::new(&s.channel, &posts);

    // Localized UI strings for rendered post bodies (e.g. the "not archived"
    // attachment note). Template chrome is localized via config.extra.i18n.
    let ui = i18n::ui(&s.language);
    // GitHub Releases base URL for offloaded videos and .tar.xz attachments —
    // original MTProto images derive their sharded URLs during enrichment.
    let video_release_base = media::video_release_base(&s);
    if let Some(base) = &video_release_base {
        info!("large assets offloaded to GitHub Releases: {base}/…");
    }
    let render_opts = render::RenderOpts {
        ui: &ui,
        title_max: s.title_max_len,
        derive_titles: s.derive_titles,
        strip_title: s.strip_title,
        keep_media: s.keep_media,
        spotify: s.spotify,
        instagram: s.instagram,
        pinterest: s.pinterest,
        pinterest_keep_image: s.pinterest_keep_image,
        video_releases: video_release_base.as_deref(),
        carousel: s.carousel,
    };

    // Render PAGE posts first so their nav entries are ready for scaffolding.
    let rendered_pages: Vec<render::RenderedPost> = page_posts
        .iter()
        .map(|p| render::render_post(p, &rewriter, true, None, None, &render_opts))
        .collect();
    let page_nav: Vec<(String, String)> = rendered_pages
        .iter()
        .map(|r| (r.title.clone(), r.slug.clone()))
        .collect();

    // Per-day post count + tags (ascending by day) drive the /day/<date>/ pages
    // and the calendar (cell size by count, the day's tags in the hover title).
    let mut by_day: std::collections::BTreeMap<
        String,
        (usize, std::collections::BTreeSet<String>),
    > = std::collections::BTreeMap::new();
    for p in &posts {
        let e = by_day
            .entry(p.date.format("%Y-%m-%d").to_string())
            .or_default();
        e.0 += 1;
        for t in &p.tags {
            e.1.insert(t.clone());
        }
    }
    let days: Vec<site::DayMeta> = by_day
        .into_iter()
        .map(|(day, (count, tags))| site::DayMeta {
            day,
            count,
            tags: tags.into_iter().collect(),
        })
        .collect();

    // Telegram's header has no "audios" counter, so add one from the audio media
    // we actually archived (voice/music, incl. MTProto).
    if let Some(info) = channel_info.as_mut() {
        let audios = posts
            .iter()
            .flat_map(|p| &p.media)
            .filter(|m| is_audio_media(m))
            .count();
        if audios > 0 {
            info.counters.push((audios.to_string(), "audios".into()));
        }
    }

    if init_site {
        site::scaffold(
            &s,
            channel_info.as_ref(),
            &tag_counts,
            &page_nav,
            &days,
            &page_tag_titles,
        )?;
    }

    let media_releases = video_release_base
        .as_deref()
        .map(|_| media::load_media_release_inventory(&s.site))
        .unwrap_or_default();
    let discussion_ctx = discussion_render::RenderContext {
        base_url: &s.base_url,
        site: Some(&s.site),
        video_release_base: video_release_base.as_deref(),
        media_releases: &media_releases,
    };
    // Posts are id-ascending; neighbour id+title drive the Next/Prev nav.
    let titles: Vec<String> = posts
        .iter()
        .map(|p| render::post_title(p, s.title_max_len, s.derive_titles))
        .collect();
    // Full plain-text of each post, for the Newer/Older hover tooltip.
    let previews: Vec<String> = posts.iter().map(render::post_preview).collect();
    let rendered: Vec<render::RenderedPost> = posts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let newer = posts.get(i + 1).map(|q| {
                (
                    q.primary_id,
                    titles[i + 1].as_str(),
                    previews[i + 1].as_str(),
                )
            });
            let older = i.checked_sub(1).map(|j| {
                (
                    posts[j].primary_id,
                    titles[j].as_str(),
                    previews[j].as_str(),
                )
            });
            let mut rendered = render::render_post(p, &rewriter, false, newer, older, &render_opts);
            if let Some(threads) = discussions.posts.get(&p.primary_id) {
                discussion_render::attach(
                    &mut rendered,
                    p.primary_id,
                    &s.channel,
                    threads,
                    &ui,
                    &discussion_ctx,
                );
            }
            rendered
        })
        .collect();

    // Write bundles (dirs + index.md) and prune removed posts / stale files
    // first, so downloads land in existing dirs and reuse already-cached files.
    site::write_site(&s, &rendered)?;
    site::write_pages(&s, &rendered_pages)?;

    if s.download_media {
        // Files flagged for GitHub Releases are staged outside the published
        // tree (the CI step uploads them); everything else lands in its bundle.
        let staging = s.site.join(".video-releases");
        let job_for = |dir: std::path::PathBuf| {
            let staging = staging.clone();
            move |d: &render::Download| media::Job {
                url: d.url.clone(),
                dest: if d.release {
                    staging.join(&d.filename)
                } else {
                    dir.join(&d.filename)
                },
                force: d.force,
                local: d.local.clone(),
            }
        };
        let posts_dir = s.site.join("content/posts");
        let pages_dir = s.site.join("content/pages");
        let mut jobs: Vec<media::Job> = rendered
            .iter()
            .flat_map(|r| r.downloads.iter().map(job_for(posts_dir.join(&r.slug))))
            .collect();
        jobs.extend(
            rendered_pages
                .iter()
                .flat_map(|r| r.downloads.iter().map(job_for(pages_dir.join(&r.slug)))),
        );
        info!("{} media references across posts/pages", jobs.len());
        media::download_all(&client, &jobs, s.concurrency).await?;
        integrity::require_release_media(&s.site, rendered.iter().chain(&rendered_pages))?;

        // Portable exports are the only consumers that materialize already-
        // published Release assets. Ordinary builds keep those URLs external.
        if s.sqlite.is_some() || s.enex.is_some() {
            let export_files = export_media::prepare(
                &client,
                &posts,
                &rendered,
                &s.site,
                video_release_base.as_deref(),
                s.concurrency,
            )
            .await?;
            if let Some(db) = &s.sqlite {
                if let Err(e) = sqlite::export(&posts, &export_files, db) {
                    tracing::warn!("sqlite: export failed: {e:#}");
                }
            }
            if let Some(path) = &s.enex {
                if let Err(e) = enex::export(&posts, &export_files, path) {
                    tracing::warn!("enex: export failed: {e:#}");
                }
            }
        }

        // Deduplicate identical media across bundles into a shared store, so the
        // published site serves one copy of a reposted file. Runs before the size
        // report so the About page reflects the deduped footprint.
        if s.dedup {
            match dedup::run(&s.site, &s.base_url) {
                Ok(st) if st.files_removed > 0 => info!(
                    "dedup: merged {} duplicate file(s) across {} group(s), saved {}",
                    st.files_removed,
                    st.groups,
                    site::human_size(st.bytes_saved)
                ),
                Ok(_) => {}
                Err(e) => info!("dedup: skipped ({e})"),
            }
        }
    } else {
        info!("--no-media: skipping downloads");
    }

    // Record the on-disk footprint (total + per-kind + share of the host limit)
    // on the About page, after downloads so it's the real size.
    let breakdown = site::size_breakdown(&[&s.site.join("content"), &s.site.join("static")]);
    let limit = site::pages_limit(&s.base_url, s.pages_host.as_deref()).map(|l| l.bytes);
    let biggest = site::largest_files(&[&s.site.join("content"), &s.site.join("static")], 10);
    // Post text keyed by slug → the hover tooltip on each largest-file link.
    let preview_by_slug: std::collections::HashMap<String, String> = posts
        .iter()
        .map(|p| (render::slug_for(p), render::post_preview(p)))
        .collect();
    // Assets offloaded to GitHub Releases live outside the published tree and
    // don't count against the Pages quota. Original images are normally absent
    // from this run's staging tree, so their persisted manifest supplies size.
    let release_staging = site::size_breakdown(&[&s.site.join(".video-releases")]).total();
    #[cfg(feature = "mtproto")]
    let released_images = mtproto::released_image_bytes(&s.site);
    #[cfg(not(feature = "mtproto"))]
    let released_images = 0;
    let reused_release_videos: u64 = {
        let staging = s.site.join(".video-releases");
        let mut seen = std::collections::HashSet::new();
        rendered
            .iter()
            .chain(&rendered_pages)
            .flat_map(|r| r.release_videos.iter().chain(&r.discussion_release_media))
            .filter(|rv| seen.insert(rv.filename.as_str()) && !staging.join(&rv.filename).is_file())
            .map(|rv| rv.bytes)
            .sum()
    };
    let local_release_bytes = release_staging
        .saturating_add(released_images)
        .saturating_add(reused_release_videos);
    let reported_release_bytes = std::env::var("RELEASES_SIZE_BYTES").ok();
    let releases = release_size_bytes(
        reported_release_bytes.as_deref(),
        local_release_bytes,
        release_staging_adjustment(&s.site),
    );
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();
    let ci_url = ci_job_url();
    site::set_about_size(
        &s.site,
        &breakdown,
        limit,
        started.elapsed(),
        &i18n::about(&s.language),
        &site::LargestFiles {
            files: &biggest,
            previews: &preview_by_slug,
        },
        mtproto_used,
        &now,
        ci_url.as_deref(),
        releases,
        &s.repo_url,
    );

    // Optional Google Lighthouse scores for the deployed site → About page +
    // shields.io badge endpoints under static/. Best-effort; it measures the
    // currently-live deploy, so scores lag a run behind. The placeholder is
    // always cleared, so a disabled/failed fetch never shows literal text.
    let pagespeed_scores = if s.pagespeed && s.base_url.starts_with("http") {
        info!("PageSpeed: fetching Lighthouse scores for {}", s.base_url);
        pagespeed::fetch(&client, &s.base_url).await
    } else {
        None
    };
    if let Some(sc) = &pagespeed_scores {
        let summary = sc
            .entries()
            .iter()
            .map(|(n, v)| format!("{n} {v}"))
            .collect::<Vec<_>>()
            .join(", ");
        info!("PageSpeed (mobile): {summary}");
        if let Err(e) = site::write_pagespeed_badges(&s.site, sc) {
            tracing::warn!("PageSpeed: writing badge endpoints failed: {e:#}");
        }
    }
    // Link the scores to the full PageSpeed Insights report (mobile + desktop).
    let psi_report = s.base_url.starts_with("http").then(|| {
        let enc =
            percent_encoding::utf8_percent_encode(&s.base_url, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        format!("https://pagespeed.web.dev/analysis?url={enc}")
    });
    site::set_about_pagespeed(
        &s.site,
        pagespeed_scores,
        &i18n::about(&s.language),
        psi_report.as_deref(),
    );

    // Enrich the About page from an about.me link in the channel description
    // (bio + social links + a contact button). Best-effort; clears the placeholder
    // when disabled / absent / unreachable.
    let about_me = match s.about_me.then(|| {
        channel_info
            .as_ref()
            .and_then(|i| i.description_md.as_deref())
            .and_then(aboutme::url_in)
    }) {
        Some(Some(url)) => {
            info!("about.me: enriching the About page from {url}");
            aboutme::fetch(&client, &url).await
        }
        _ => None,
    };
    // Download the full profile photo into the bundle (base-aware static path).
    let about_me_photo = match about_me.as_ref().and_then(|a| a.image.as_deref()) {
        Some(img) if s.download_media => {
            let file = format!("aboutme.{}", media::ext_from_url(img, "jpg"));
            let job = media::Job {
                url: img.to_string(),
                dest: s.site.join("static").join(&file),
                force: false,
                local: None,
            };
            media::download_all(&client, &[job], 1)
                .await
                .ok()
                .map(|()| file)
        }
        _ => None,
    };
    site::set_about_me(
        &s.site,
        about_me.as_ref(),
        about_me_photo.as_deref(),
        s.aboutme_bio,
        s.aboutme_both_images,
    );
    site::set_about_wikidata(&s.site, about_wikidata_html.as_deref());

    // Podcast feeds (iTunes RSS): audio (#audio-tagged) and video. Both need
    // absolute URLs, so they're skipped for a relative base_url. The feed is
    // written whenever its toggle is on — even with 0 episodes, so the <link>
    // advertised in the page head is never dead.
    if (s.podcast || s.video_podcast) && s.base_url.starts_with("http") {
        let cover = about_me
            .as_ref()
            .and_then(|a| a.image.clone())
            .or_else(|| podcast_cover(&posts, &rendered, &s.base_url))
            .unwrap_or_default();
        let description = posts
            .iter()
            .find(|p| p.tags.iter().any(|t| t == "podcast_description"))
            .map(render::post_text_plain)
            .filter(|d| !d.is_empty())
            .or_else(|| channel_info.as_ref().and_then(|i| i.description_md.clone()))
            .unwrap_or_default();
        let base_title = channel_info
            .as_ref()
            .and_then(|i| i.title.clone())
            .unwrap_or_else(|| s.title.clone());
        let channel = |suffix: &str| podcast::Channel {
            author: base_title.clone(),
            title: format!("{base_title}{suffix}"),
            description: description.clone(),
            link: s.base_url.clone(),
            cover: cover.clone(),
            language: s.language.clone(),
            category: "Personal Journals".into(),
        };
        let write =
            |file: &str, ch: &podcast::Channel, eps: &[podcast::Episode]| match std::fs::write(
                s.site.join("static").join(file),
                podcast::feed(ch, eps),
            ) {
                Ok(()) => info!("podcast: wrote {file} with {} episode(s)", eps.len()),
                Err(e) => tracing::warn!("podcast: writing {file} failed: {e}"),
            };
        if s.podcast {
            let eps = podcast_episodes(&posts, &rendered, &s);
            write("podcast.xml", &channel(""), &eps);
        }
        if s.video_podcast {
            let eps = video_episodes(&posts, &rendered, &s, video_release_base.as_deref());
            write("video-podcast.xml", &channel(" (video)"), &eps);
        }
    }

    // Total on-disk footprint + per-kind breakdown (also shown on the About page).
    info!(
        "total size: {} — images {}, videos {}, audio {}, text {}, other {}",
        site::human_size(breakdown.total()),
        site::human_size(breakdown.images),
        site::human_size(breakdown.videos),
        site::human_size(breakdown.audio),
        site::human_size(breakdown.text),
        site::human_size(breakdown.other),
    );

    // Show the 10 biggest files (descending) — what's eating the hosting budget.
    // Each is a file:// link to the post's built page so it opens in a browser
    // (the HTML exists after `zola build`), with the owning post's full text
    // printed beneath it so the log alone says what the file is.
    if !biggest.is_empty() {
        let site_abs = std::fs::canonicalize(&s.site).unwrap_or_else(|_| s.site.clone());
        let text_by_slug: std::collections::HashMap<String, String> = posts
            .iter()
            .map(|p| (render::slug_for(p), render::post_text_plain(p)))
            .collect();
        info!("10 largest files:");
        for (p, sz) in &biggest {
            let rel = p.strip_prefix(&s.site).unwrap_or(p);
            info!(
                "  {:>9}  {}",
                site::human_size(*sz),
                largest_link(&site_abs, rel)
            );
            if let Some(text) = largest_slug(rel).and_then(|slug| text_by_slug.get(slug)) {
                if !text.is_empty() {
                    let indented = text
                        .lines()
                        .map(|l| format!("             {l}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    info!("{indented}");
                }
            }
        }
    }

    // Integrity: every local media file the pages reference must exist on disk.
    let integ = integrity::check(&s.site);
    if integ.missing.is_empty() {
        info!(
            "integrity: all {} referenced media file(s) present",
            integ.checked
        );
    } else {
        for (post, rf) in &integ.missing {
            tracing::warn!("integrity: {post} references missing media '{rf}'");
        }
        tracing::warn!(
            "integrity: {} of {} referenced media file(s) missing",
            integ.missing.len(),
            integ.checked
        );
    }

    info!("done — Zola site at {}", s.site.display());
    info!("build it with:  zola --root {} build", s.site.display());
    Ok(())
}

/// URL of the CI job that produced this build, if running in a recognized CI, so
/// the About page's "last updated" line can link to the build log. GitLab
/// exposes the job URL directly; GitHub Actions assembles it from the run id.
fn ci_job_url() -> Option<String> {
    if let Ok(url) = std::env::var("CI_JOB_URL") {
        if !url.is_empty() {
            return Some(url);
        }
    }
    let server = std::env::var("GITHUB_SERVER_URL")
        .ok()
        .filter(|v| !v.is_empty())?;
    let repo = std::env::var("GITHUB_REPOSITORY")
        .ok()
        .filter(|v| !v.is_empty())?;
    let run = std::env::var("GITHUB_RUN_ID")
        .ok()
        .filter(|v| !v.is_empty())?;
    Some(format!("{server}/{repo}/actions/runs/{run}"))
}

/// Prefer the complete GitHub Releases byte total supplied by automation.
///
/// Local generation cannot enumerate already-uploaded assets, so a missing or
/// malformed `RELEASES_SIZE_BYTES` falls back to the bytes available from the
/// current staging tree and persisted image manifest. For a valid remote total,
/// `(added, removed)` makes the About page reflect assets uploaded later in this
/// same run. Zero is valid; surrounding whitespace is ignored.
fn release_size_bytes(
    reported: Option<&str>,
    local_fallback: u64,
    (added, removed): (u64, u64),
) -> u64 {
    reported
        .and_then(|bytes| bytes.trim().parse::<u64>().ok())
        .map(|remote| remote.saturating_sub(removed).saturating_add(added))
        .unwrap_or(local_fallback)
}

/// Telegram message ID encoded in an immutable original-image asset name.
fn release_image_message_id(asset: &str) -> Option<u64> {
    asset
        .strip_prefix("telegram-image-")?
        .split_once('-')?
        .0
        .parse()
        .ok()
}

/// Bytes added to and removed from the pre-generation Release inventory by the
/// current staging trees. Exact tag/name/size matches are already included in
/// `RELEASES_SIZE_BYTES`; a same-name size change replaces the old remote asset,
/// and an immutable image replacement supersedes every older asset for its
/// Telegram message.
fn release_staging_adjustment(site: &std::path::Path) -> (u64, u64) {
    let inventory = std::fs::read_to_string(site.join(".image-releases.remote.tsv"))
        .ok()
        .map(|raw| {
            raw.lines()
                .filter_map(|line| {
                    let mut fields = line.split('\t');
                    let tag = fields.next()?;
                    let asset = fields.next()?;
                    let bytes = fields.next()?.parse::<u64>().ok()?;
                    (fields.next().is_none() && !tag.is_empty() && !asset.is_empty())
                        .then(|| ((tag.to_string(), asset.to_string()), bytes))
                })
                .collect::<std::collections::HashMap<_, _>>()
        })
        .unwrap_or_default();
    let mut adjustment = (0u64, 0u64);
    let mut removed_inventory = std::collections::HashSet::new();
    let mut account = |tag: &str, path: &std::path::Path| {
        let Some(asset) = path.file_name().and_then(|name| name.to_str()) else {
            return;
        };
        let Ok(metadata) = path.metadata() else {
            return;
        };
        if !metadata.is_file() {
            return;
        }
        let local = metadata.len();
        let inventory_key = (tag.to_string(), asset.to_string());
        match inventory.get(&inventory_key) {
            Some(remote) if *remote == local => {}
            Some(remote) => {
                adjustment.0 = adjustment.0.saturating_add(local);
                adjustment.1 = adjustment.1.saturating_add(*remote);
                removed_inventory.insert(inventory_key);
            }
            None => adjustment.0 = adjustment.0.saturating_add(local),
        };
        let Some(message_id) = tag
            .starts_with("images-")
            .then(|| release_image_message_id(asset))
            .flatten()
        else {
            return;
        };
        for ((remote_tag, remote_asset), remote_bytes) in &inventory {
            let remote_key = (remote_tag.clone(), remote_asset.clone());
            if remote_tag == tag
                && remote_asset != asset
                && release_image_message_id(remote_asset) == Some(message_id)
                && removed_inventory.insert(remote_key)
            {
                adjustment.1 = adjustment.1.saturating_add(*remote_bytes);
            }
        }
    };

    if let Ok(entries) = std::fs::read_dir(site.join(".video-releases")) {
        for entry in entries.flatten() {
            account("media", &entry.path());
        }
    }
    if let Ok(tags) = std::fs::read_dir(site.join(".image-releases")) {
        for tag in tags.flatten() {
            let Ok(file_type) = tag.file_type() else {
                continue;
            };
            let Some(tag_name) = tag.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !file_type.is_dir() || !tag_name.starts_with("images-") {
                continue;
            }
            if let Ok(entries) = std::fs::read_dir(tag.path()) {
                for entry in entries.flatten() {
                    account(&tag_name, &entry.path());
                }
            }
        }
    }
    adjustment
}

/// Whether a media item is audio (voice/music), for the "audios" channel counter.
fn is_audio_media(m: &model::Media) -> bool {
    use model::Media::*;
    match m {
        Audio { .. } | LocalAudio { .. } => true,
        Document { filename, .. } | DocumentRef { filename, .. } => {
            media::is_probably_audio_doc(filename)
        }
        _ => false,
    }
}

/// Count how many posts use each tag, sorted by count (descending), then name.
fn count_tags(posts: &[model::Post]) -> Vec<(String, usize)> {
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for p in posts {
        for t in &p.tags {
            *counts.entry(t.as_str()).or_insert(0) += 1;
        }
    }
    let mut v: Vec<(String, usize)> = counts
        .into_iter()
        .map(|(k, n)| (k.to_string(), n))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// A `file://` link to the built page that owns a bundle file, so the
/// largest-files log is clickable. A post bundle `content/posts/<date>-<id>/…`
/// maps to `public/posts/<id>/index.html`; anything else links to the file.
fn largest_link(site_abs: &std::path::Path, rel: &std::path::Path) -> String {
    let comps: Vec<&str> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    if comps.len() >= 3 && comps[0] == "content" && comps[1] == "posts" {
        if let Some(id) = comps[2].rsplit('-').next() {
            let html = site_abs.join("public/posts").join(id).join("index.html");
            return format!("file://{}", html.display());
        }
    }
    format!("file://{}", site_abs.join(rel).display())
}

/// The post slug owning a bundle file (`content/posts/<slug>/…`), if any — used
/// to look up the post's text for the largest-files log.
fn largest_slug(rel: &std::path::Path) -> Option<&str> {
    let comps: Vec<&str> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    if comps.len() >= 3 && comps[0] == "content" && comps[1] == "posts" {
        Some(comps[2])
    } else {
        None
    }
}

/// Ensure a base URL ends with `/` so `posts/…` appends cleanly.
fn ensure_slash(base: &str) -> String {
    if base.ends_with('/') {
        base.to_string()
    } else {
        format!("{base}/")
    }
}

fn is_audio_file(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        ".mp3", ".ogg", ".oga", ".m4a", ".opus", ".wav", ".flac", ".aac",
    ]
    .iter()
    .any(|e| n.ends_with(e))
}

fn is_video_file(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [".mp4", ".webm", ".mov", ".m4v", ".mkv"]
        .iter()
        .any(|e| n.ends_with(e))
}

fn video_mime(name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    if n.ends_with(".webm") {
        "video/webm"
    } else if n.ends_with(".mov") {
        "video/quicktime"
    } else if n.ends_with(".mkv") {
        "video/x-matroska"
    } else {
        "video/mp4"
    }
}

fn video_slot_key(filename: &str) -> usize {
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    let slot = stem.rsplit_once('-').map_or(stem, |(_, slot)| slot);
    slot.parse::<usize>().unwrap_or(usize::MAX)
}

/// Video podcast episodes: one per video file across the posts (no tag filter).
/// A file offloaded to GitHub Releases points at its release URL, otherwise at
/// its bundle URL.
fn video_episodes(
    posts: &[model::Post],
    rendered: &[render::RenderedPost],
    s: &config::Settings,
    release_base: Option<&str>,
) -> Vec<podcast::Episode> {
    let base = ensure_slash(&s.base_url);
    let mut out = Vec::new();
    for (post, r) in posts.iter().zip(rendered) {
        let id = post.primary_id;
        let mut videos: Vec<(usize, usize, String, &str, u64)> = Vec::new();
        for d in r.downloads.iter().filter(|d| is_video_file(&d.filename)) {
            let (url, path) = match (d.release, release_base) {
                (true, Some(rb)) => (
                    format!("{}/{}", rb.trim_end_matches('/'), d.filename),
                    s.site.join(".video-releases").join(&d.filename),
                ),
                _ => (
                    format!("{base}posts/{id}/{}", d.filename),
                    s.site.join("content/posts").join(&r.slug).join(&d.filename),
                ),
            };
            let length = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let order = videos.len();
            videos.push((
                video_slot_key(&d.filename),
                order,
                url,
                d.filename.as_str(),
                length,
            ));
        }
        for rv in r
            .release_videos
            .iter()
            .filter(|rv| is_video_file(&rv.filename))
        {
            let order = videos.len();
            videos.push((
                video_slot_key(&rv.filename),
                order,
                rv.url.clone(),
                rv.filename.as_str(),
                rv.bytes,
            ));
        }
        videos.sort_by_key(|(slot, order, _, _, _)| (*slot, *order));
        let derived = render::post_title(post, s.title_max_len, true);
        let base_title = if derived.is_empty() {
            format!("#{id}")
        } else {
            derived
        };
        for (i, (_, _, url, filename, length)) in videos.iter().enumerate() {
            let title = if videos.len() > 1 {
                format!("{base_title} ({})", i + 1)
            } else {
                base_title.clone()
            };
            out.push(podcast::Episode {
                title,
                description: render::post_text_plain(post),
                url: url.clone(),
                mime: video_mime(filename).to_string(),
                length: *length,
                date: post.date,
                guid: format!("{base}posts/{id}/#v{i}"),
            });
        }
    }
    out
}

fn audio_mime(name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    if n.ends_with(".mp3") {
        "audio/mpeg"
    } else if n.ends_with(".m4a") || n.ends_with(".aac") {
        "audio/mp4"
    } else if n.ends_with(".wav") {
        "audio/wav"
    } else if n.ends_with(".flac") {
        "audio/flac"
    } else {
        "audio/ogg"
    }
}

/// The channel's audio posts as podcast episodes (base_url-aware enclosure URLs +
/// on-disk file size). With `podcast_tagged`, only posts tagged `podcast` qualify.
fn podcast_episodes(
    posts: &[model::Post],
    rendered: &[render::RenderedPost],
    s: &config::Settings,
) -> Vec<podcast::Episode> {
    let base = ensure_slash(&s.base_url);
    posts
        .iter()
        .zip(rendered)
        .filter_map(|(post, r)| {
            if !post.tags.iter().any(|t| t == "audio") {
                return None;
            }
            let audio = r.downloads.iter().find(|d| is_audio_file(&d.filename))?;
            let id = post.primary_id;
            let path = s
                .site
                .join("content/posts")
                .join(&r.slug)
                .join(&audio.filename);
            let length = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let derived = render::post_title(post, s.title_max_len, true);
            let title = if derived.is_empty() {
                format!("#{id}")
            } else {
                derived
            };
            Some(podcast::Episode {
                title,
                description: render::post_text_plain(post),
                url: format!("{base}posts/{id}/{}", audio.filename),
                mime: audio_mime(&audio.filename).to_string(),
                length,
                date: post.date,
                guid: format!("{base}posts/{id}/"),
            })
        })
        .collect()
}

/// Cover URL from the first image of a post tagged `podcast_description`, if any.
fn podcast_cover(
    posts: &[model::Post],
    rendered: &[render::RenderedPost],
    base_url: &str,
) -> Option<String> {
    let base = ensure_slash(base_url);
    posts.iter().zip(rendered).find_map(|(post, r)| {
        if !post.tags.iter().any(|t| t == "podcast_description") {
            return None;
        }
        let image = r.og_image.as_deref()?;
        Some(podcast_cover_url(&base, post.primary_id, image))
    })
}

/// Resolve the renderer-selected cover without rewriting absolute Release URLs.
fn podcast_cover_url(base_url: &str, post_id: u64, image: &str) -> String {
    if image.starts_with("http://") || image.starts_with("https://") {
        image.to_string()
    } else {
        format!("{}posts/{post_id}/{image}", ensure_slash(base_url))
    }
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/120.0 Safari/537.36",
        )
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .context("building HTTP client")
}

fn init_tracing(level: &str) {
    use tracing_subscriber::{fmt, EnvFilter};
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("tg2zola={level},info")));
    fmt()
        .with_env_filter(filter)
        .with_target(false)
        .without_time()
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_size_prefers_valid_reported_total_and_falls_back_on_invalid_values() {
        let fallback = 688 * 1024 * 1024;

        assert_eq!(
            release_size_bytes(Some("13319277426"), fallback, (23, 2)),
            13_319_277_447
        );
        assert_eq!(release_size_bytes(Some(" 0 "), fallback, (23, 2)), 23);
        for reported in [None, Some(""), Some("unknown"), Some("-1"), Some("1.5")] {
            assert_eq!(
                release_size_bytes(reported, fallback, (23, 2)),
                fallback,
                "unexpected override for {reported:?}"
            );
        }
    }

    #[test]
    fn release_staging_adjustment_counts_only_new_or_replaced_assets() {
        let dir = std::env::temp_dir().join(format!(
            "tg2zola-release-staging-adjustment-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".video-releases")).unwrap();
        std::fs::create_dir_all(dir.join(".image-releases/images-1000")).unwrap();
        std::fs::write(dir.join(".video-releases/same.mp4"), b"same").unwrap();
        std::fs::write(dir.join(".video-releases/replaced.mp4"), b"newer").unwrap();
        std::fs::write(dir.join(".video-releases/new.mp4"), b"new-new").unwrap();
        std::fs::write(dir.join(".image-releases/images-1000/same.jpg"), b"img").unwrap();
        std::fs::write(
            dir.join(".image-releases/images-1000/telegram-image-1367-222.jpg"),
            b"new-image!!",
        )
        .unwrap();
        std::fs::write(
            dir.join(".image-releases.remote.tsv"),
            "media\tsame.mp4\t4\nmedia\treplaced.mp4\t2\nimages-1000\tsame.jpg\t3\nimages-1000\ttelegram-image-1367-111.jpg\t13\nmalformed\n",
        )
        .unwrap();

        assert_eq!(release_staging_adjustment(&dir), (23, 15));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Rendition suffixes keep the message identity used by Release accounting.
    #[test]
    fn release_image_message_id_accepts_legacy_and_rendition_asset_names() {
        for asset in [
            "telegram-image-2210-42.jpg",
            "telegram-image-2210-42-y-875x552-47861.jpg",
            "telegram-image-2210-42-w-2560x1440-120000.jpg",
        ] {
            assert_eq!(release_image_message_id(asset), Some(2210), "{asset}");
        }
        for asset in ["other-2210-42.jpg", "telegram-image-invalid-42.jpg"] {
            assert_eq!(release_image_message_id(asset), None, "{asset}");
        }
    }

    /// A new rendition replaces older assets even when its byte count is equal.
    #[test]
    fn release_staging_adjustment_replaces_same_size_photo_renditions() {
        let dir = std::env::temp_dir().join(format!(
            "tg2zola-release-rendition-adjustment-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".image-releases/images-2000")).unwrap();
        std::fs::write(
            dir.join(".image-releases/images-2000/telegram-image-2210-42-y-875x552-11.jpg"),
            b"new-image!!",
        )
        .unwrap();
        std::fs::write(
            dir.join(".image-releases.remote.tsv"),
            concat!(
                "images-2000\ttelegram-image-2210-42.jpg\t11\n",
                "images-2000\ttelegram-image-2210-42-x-800x505-11.jpg\t11\n",
                "images-2000\ttelegram-image-2211-43-y-1200x800-7.jpg\t7\n",
            ),
        )
        .unwrap();

        assert_eq!(release_staging_adjustment(&dir), (11, 22));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn podcast_cover_keeps_release_url_and_resolves_bundle_image() {
        let release =
            "https://github.com/o/r/releases/download/images-1000/telegram-image-1367-99.jpg";
        assert_eq!(
            podcast_cover_url("https://site.example/blog/", 1367, release),
            release
        );
        assert_eq!(
            podcast_cover_url("https://site.example/blog", 1367, "photo.jpg"),
            "https://site.example/blog/posts/1367/photo.jpg"
        );
    }

    #[test]
    fn post_header_line_defaults_on_and_accepts_both_opt_outs() {
        let defaults = Cli::try_parse_from(["tg2zola", "--channel", "x"]).unwrap();
        assert!(
            resolve(&defaults.generate, FileConfig::default())
                .unwrap()
                .post_header_line
        );

        let file_config: FileConfig =
            toml::from_str("post_header_line = false").expect("valid test config");
        assert!(
            !resolve(&defaults.generate, file_config)
                .unwrap()
                .post_header_line
        );

        let cli_opt_out =
            Cli::try_parse_from(["tg2zola", "--channel", "x", "--no-post-header-line"]).unwrap();
        let file_config: FileConfig =
            toml::from_str("post_header_line = true").expect("valid test config");
        assert!(
            !resolve(&cli_opt_out.generate, file_config)
                .unwrap()
                .post_header_line
        );
    }

    /// Discussion opt-outs work independently of the optional MTProto feature.
    #[test]
    fn discussions_default_on_and_support_cli_env_and_file_settings() {
        assert!(discussions_enabled(false, None, None));
        for value in ["false", "0", "NO", " off "] {
            assert!(!discussions_enabled(false, Some(value), Some(true)));
        }
        assert!(!discussions_enabled(false, Some(""), Some(false)));
        assert!(discussions_enabled(false, Some("true"), Some(false)));
        assert!(!discussions_enabled(true, Some("true"), Some(true)));
        let cli = Cli::try_parse_from(["tg2zola", "--channel", "x", "--no-discussions"]).unwrap();
        let config: FileConfig = toml::from_str("discussions = true").unwrap();
        assert!(!resolve(&cli.generate, config).unwrap().discussions);
    }

    #[test]
    fn search_default_is_elasticlunr() {
        // No engine and no custom URL → the self-contained default.
        assert!(matches!(
            resolve_search(None, None, "/"),
            Search::Elasticlunr
        ));
        for name in ["elasticlunr", "lunr", "local"] {
            assert!(
                matches!(
                    resolve_search(Some(name.into()), None, "/"),
                    Search::Elasticlunr
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn search_engines_and_overrides() {
        // Google keeps the host for its `site:` filter.
        match resolve_search(Some("google".into()), None, "https://ex.github.io/") {
            Search::Google { site } => assert_eq!(site.as_deref(), Some("ex.github.io")),
            other => panic!("expected Google, got {other:?}"),
        }
        // A custom URL wins over any engine name.
        match resolve_search(Some("google".into()), Some("https://s/?q=".into()), "/") {
            Search::Custom { url } => assert_eq!(url, "https://s/?q="),
            other => panic!("expected Custom, got {other:?}"),
        }
        // Named web engines resolve to a Custom URL.
        assert!(matches!(
            resolve_search(Some("duckduckgo".into()), None, "/"),
            Search::Custom { .. }
        ));
        // Explicit off, and any unknown engine, disable the box.
        assert!(matches!(
            resolve_search(Some("none".into()), None, "/"),
            Search::None
        ));
        assert!(matches!(
            resolve_search(Some("nonsense".into()), None, "/"),
            Search::None
        ));
    }

    #[test]
    fn host_extraction() {
        assert_eq!(
            host_of("https://user.github.io/repo/").as_deref(),
            Some("user.github.io")
        );
        assert_eq!(
            host_of("http://example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(host_of("/"), None); // relative (offline build)
        assert_eq!(host_of("nothost"), None); // no dot → not a host
    }

    #[test]
    fn video_episodes_includes_reused_release_videos_in_slot_order() {
        use chrono::TimeZone;
        let dir =
            std::env::temp_dir().join(format!("tg2zola-video-episodes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".video-releases")).unwrap();
        std::fs::write(dir.join(".video-releases/2295-02.mp4"), b"123456").unwrap();

        let cli = Cli::try_parse_from([
            "tg2zola",
            "--channel",
            "x",
            "--site",
            dir.to_str().unwrap(),
            "--base-url",
            "https://example.github.io/site/",
        ])
        .unwrap();
        let s = resolve(&cli.generate, FileConfig::default()).unwrap();
        let release_base = "https://github.com/o/r/releases/download/media";

        let post = model::Post {
            primary_id: 2295,
            ids: vec![2295],
            channel: "x".into(),
            date: chrono::FixedOffset::east_opt(0)
                .unwrap()
                .timestamp_opt(1_700_000_000, 0)
                .unwrap(),
            author: None,
            forwarded_from: None,
            forwarded_from_id: None,
            reply: None,
            poll: None,
            body_md: "Video post".into(),
            tags: vec!["video".into()],
            comment_tags: vec![],
            media: vec![],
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
        };
        let rendered = render::RenderedPost {
            slug: "2026-11-22-2295".into(),
            title: String::new(),
            index_md: String::new(),
            og_image: None,
            downloads: vec![render::Download {
                url: "https://cdn/v2.mp4".into(),
                filename: "2295-02.mp4".into(),
                force: false,
                local: None,
                release: true,
            }],
            release_videos: vec![render::ReleaseVideo {
                url: format!("{release_base}/2295-01.mov"),
                filename: "2295-01.mov".into(),
                bytes: 18_459_966,
            }],
            discussion_release_media: vec![],
        };

        let eps = video_episodes(&[post], &[rendered], &s, Some(release_base));
        assert_eq!(eps.len(), 2);
        assert_eq!(eps[0].url, format!("{release_base}/2295-01.mov"));
        assert_eq!(eps[0].mime, "video/quicktime");
        assert_eq!(eps[0].length, 18_459_966);
        assert_eq!(eps[0].guid, "https://example.github.io/site/posts/2295/#v0");
        assert_eq!(eps[1].url, format!("{release_base}/2295-02.mp4"));
        assert_eq!(eps[1].mime, "video/mp4");
        assert_eq!(eps[1].length, 6);
        assert_eq!(eps[1].guid, "https://example.github.io/site/posts/2295/#v1");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
