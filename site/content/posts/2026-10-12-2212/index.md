+++
title = ""
date = 2026-10-12T09:06:44+00:00
description = "Status update about my \"media center\" Youta (TUI audio player for Youtube and other sources). [ \"Low-resource (it mean no fan noise) TUI audio player for YouTube (also Music) through yt-dlp, Bandcamp,…"

[taxonomies]
days = ["2026-10-12"]
tags = ["llm", "rust", "codex", "tests", "wikidata", "commons", "internet_archive", "librivox", "evernote", "youtube", "podcast", "antennapod", "lan"]

[extra]
discussions_html = "<section class='discussions' aria-labelledby='comments-heading-2212'><h2 id='comments-heading-2212'>Comments (1)</h2><ol class='discussion-comments'><li id='comment-2033173701-2672'><div class='comment-meta'><span class='comment-author'>Vitaly Zdanevich channel Chat</span> · <a href='https://t.me/vitaly_zdanevich_chan/2212?comment=2672'><time datetime='2026-10-12T11:56:15+00:00'>2026-10-12 11:56 +00:00</time></a></div><div class='comment-body'></div><div class='comment-media'><img loading=\"lazy\" src=\"https://vitaly-zdanevich.github.io/telegram_channel_to_static_website/comment-media/comment-2033173701-2672-01.jpg\"></div></li></ol><p><a href='https://t.me/vitaly_zdanevich_chan/2212?comment=0'>Reply on Telegram</a></p></section>"
id = 2212
day = "2026-10-12"
tg_url = "https://t.me/vitaly_zdanevich_chan/2212"
next_id = 2213
next_title = ""
next_body = "#bump is a #chat and a #map (#googlemap) #app, with outstanding style"
prev_id = 2210
prev_title = ""
prev_body = "#github\n#webdesign\n#art\n#mascot\n#cat"
views = 14
ids = [2212]

[[extra.related]]
path = "@/posts/2026-08-09-2139/index.md"
label = "Youta: моя лекция-демонстрация TUI аудио плеера для Ютуба, ЯндексМузыки, аудиокниг, радио Лёгкий аудио плеер с подписками из разных источников, плейлистами, фингерпринтингом на MusicBrainz, локальными…"
date = "2026-08-09"

[[extra.related]]
path = "@/posts/2026-05-21-1784/index.md"
label = "My new project built with #llm #codex #gpt-5.5 xhigh: #bot for #telegram - to search and listen to #youtube"
date = "2026-05-21"

[[extra.related]]
path = "@/posts/2026-04-30-1729/index.md"
label = "Asked #codex gpt-5.5 xhigh to rewrite #geeknote (#cli of #evernote) to #rust, a few iterations - and I got #reeknote - faster geeknote."
date = "2026-04-30"

[[extra.related]]
path = "@/posts/2026-05-06-1745/index.md"
label = "My another hobby project, made with #llm / #codex: converter of #wikipedia dumps into #man / #roff format, on #rust (because I love performance): for a #terminal, #offline reading. #love it, still…"
date = "2026-05-06"

[[extra.related]]
path = "@/posts/2026-05-25-1785/index.md"
label = "Another #llm victory: repack of the official #evernote client"
date = "2026-05-25"
+++

Status update about my "media center" Youta (TUI audio player for Youtube and other sources). [https://github.com/vitaly-zdanevich/youta]([https://github.com/vitaly-zdanevich/youta](<https://github.com/vitaly-zdanevich/youta> "Low-resource (it mean no fan noise) TUI audio player for YouTube (also Music) through yt-dlp, Bandcamp, Apple Podcasts and RSS, with local… · 14 stars · Languages: Rust 95%, JavaScript 2%, TypeScript 2% · 594 commits · 1 fork · 7 open issues/PRs · MIT · last push 2026-11-28") "Low-resource (it mean no fan noise) TUI audio player for YouTube (also Music) through yt-dlp, Bandcamp, Apple Podcasts and RSS, with local… · 14 stars · Languages: Rust 95%, JavaScript 2%, TypeScript 2% · 594 commits · 1 fork · 7 open issues/PRs · MIT · last push 2026-11-28")  

It was a productive few months about this project that I love. With {{ tag(t="llm") }} - the development is so fast. Its a new language for me - {{ tag(t="rust") }} (because of CPU/RAM), and I mostly do not read the code - but I validate the result as a user, and we (me and {{ tag(t="codex") }}) have {{ tag(t="tests") }}.  

Started as not a big project - just play Youtube, oh ok lets play this website also, and this, and local files - so good file manager was integrated. And now - it has many unusual powerful features, unique for an audio player. {{ tag(t="wikidata") }} integration / [AcoustID](https://acoustid.org/), domain information, even ":" command-mode as in Vim, and ability to add custom buttons (for example, if you want to call **FFmpeg** for a file with predefined set of parameters).  

And improvements, improvements of many details, performance, usability, simplicity. Media center of dream. My friend **Kiryl Tarasenka** added real GUI (based on web tech), great, thanks, just I am more into TUI.  

From Youta - you can also upload to {{ tag(t="commons") }}, {{ tag(t="internet_archive") }} (and play from it and {{ tag(t="librivox") }}), {{ tag(t="evernote") }} - I do not know any other "audio player" with such functions.  

And recently I added something crazy - youta can show a QR for a {{ tag(t="youtube") }} channel - so your phone can fetch all (or after some episode) audios to a {{ tag(t="podcast") }} app (for example {{ tag(t="antennapod") }}), through your {{ tag(t="lan") }}, can you imagine that.  

[https://github.com/vitaly-zdanevich/youta]([https://github.com/vitaly-zdanevich/youta](<https://github.com/vitaly-zdanevich/youta> "Low-resource (it mean no fan noise) TUI audio player for YouTube (also Music) through yt-dlp, Bandcamp, Apple Podcasts and RSS, with local… · 14 stars · Languages: Rust 95%, JavaScript 2%, TypeScript 2% · 594 commits · 1 fork · 7 open issues/PRs · MIT · last push 2026-11-28") "Low-resource (it mean no fan noise) TUI audio player for YouTube (also Music) through yt-dlp, Bandcamp, Apple Podcasts and RSS, with local… · 14 stars · Languages: Rust 95%, JavaScript 2%, TypeScript 2% · 594 commits · 1 fork · 7 open issues/PRs · MIT · last push 2026-11-28")
