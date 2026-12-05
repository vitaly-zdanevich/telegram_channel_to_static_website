+++
title = ""
date = 2026-05-28T10:29:00+00:00
description = "remapped unused button on my laptop to git push, i3 command: bindsym XF86Launch1 exec --no-startup-id xdotool type \"git push\" && xdotool key Return How get to know the button code: on gentoo you need…"

[taxonomies]
days = ["2026-05-28"]
tags = ["remapped", "git", "push", "i3", "gentoo"]

[extra]
id = 1800
day = "2026-05-28"
tg_url = "https://t.me/vitaly_zdanevich_chan/1800"
next_id = 1802
next_title = ""
next_body = "With #llm I added 1920x1200 to #armiesofexigo #game\nAnd increased the #camera range."
prev_id = 1799
prev_title = ""
prev_body = "#28мая2026 (чт) 21:00–01:00 — айтишная посиделка в Still Young Bar 🍻\n#безоплаты\n🎤 Доклад:\n«Мой второй Telegram bot: возвращает аудио с поиска по YouTube, с комментариями»\nРазберём, как устроен Telegram-бот, который:\n— ищет видео на YouTube\n— достаёт аудио\n— видит комментарии к видео\n— и вообще как это всё собиралось 👀\n👨‍💻 Ведущий:\nVitaly Zdanevich — @vitalyzdanevich\n🔗 Ссылка на проект:\n🤔 Хочешь тоже выступить со своим мини-докладом, проектом или идеей?\nУ нас всё неформально: большой экран, айтишники, разговоры и пивас.\nДокладчику — 🍺 в подарок.\n➡️ Расписание\n🍻 21:00 — сбор\n🧑‍🏫 21:30–23:00 — доклад и обсуждение\n🕺 После — разговоры о высоком / нетворкинг / караоке до последнего айтишника\n📍 Still Young Bar\nул. Генерала Мазниашвили, 48\n⏰ 21:00 — до последнего айтиш\n💬 Все вопросы — можно в личку: @AMVavilov"
views = 63
ids = [1800]

[[extra.related]]
path = "@/posts/2026-01-22-931/index.md"
label = "I am on #gentoo because it compiles for my CPU (-march=native and other flags - not generic x64, but I did not measure the performance numbers), and another point - USE flags and the ability to apply…"
date = "2026-01-22"

[[extra.related]]
path = "@/posts/2025-05-27-542/index.md"
label = "#git"
date = "2025-05-27"

[[extra.related]]
path = "@/posts/2026-01-13-876/index.md"
label = "#macOS: to install #git I need 25 GB"
date = "2026-01-13"

[[extra.related]]
path = "@/posts/2025-06-27-591/index.md"
label = "#git #gitgraph"
date = "2025-06-27"

[[extra.related]]
path = "@/posts/2025-05-14-529/index.md"
label = "I avoid mentioning that I run gentoo But when I have to, I try to explain that customizing things down to the source code couldn't be any closer to the true™ spirit of linux if you tried, and it's a…"
date = "2025-05-14"
+++

{{ tag(t="remapped") }} unused button on my laptop to {{ tag(t="git") }} {{ tag(t="push") }}, {{ tag(t="i3") }} command:  

`bindsym XF86Launch1 exec --no-startup-id xdotool type "git push" && xdotool key Return`  

How get to know the button code: on {{ tag(t="gentoo") }} you need **x11-misc/xdotool**, run from root and press your any button. Here `XF86Launch1` is the button name.
