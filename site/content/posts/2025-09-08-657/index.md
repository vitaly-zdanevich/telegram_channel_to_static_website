+++
title = ""
date = 2025-09-08T10:25:01+00:00
description = "golang utf8 const s = \"สวัสดี\" fmt.Println(\"Len:\", len(s)) // Len: 18"

[taxonomies]
days = ["2025-09-08"]
tags = ["golang", "utf8"]

[extra]
discussions_html = "<section class='discussions' aria-labelledby='comments-heading-657'><h2 id='comments-heading-657'>Comments (1)</h2><ol class='discussion-comments'><li id='comment-2033173701-839'><div class='comment-meta'><span class='comment-author'>Mrtko</span> · <a href='https://t.me/vitaly_zdanevich_chan/657?comment=839'><time datetime='2025-12-17T01:38:25+00:00'>2025-12-17 01:38 +00:00</time></a></div><div class='comment-body'>О, рассчёт длины это прикольно! Захотелось попробовать</div></li></ol><p><a href='https://t.me/vitaly_zdanevich_chan/657?comment=0'>Reply on Telegram</a></p></section>"
id = 657
day = "2025-09-08"
tg_url = "https://t.me/vitaly_zdanevich_chan/657"
og_image = "https://github.com/vitaly-zdanevich/telegram_channel_to_static_website/releases/download/images-0500/telegram-image-657-5330235726836661165.jpg"
next_id = 658
next_title = ""
next_body = "В Кутаиси продолжается проект «Mural Fest» 🎨\nВ муниципалитете активно проходит роспись стен. Проект реализуется с 2023 года по инициативе Службы культуры, спорта, образования и молодежи при поддержке мэрии города.\nЗа это время уже расписано более 15 стен при участии известных художников.\n➡️ В этом году, в рамках фестиваля, ставшего уже традицией, были оформлены ещё 4 стены. Муралы органично вписываются в архитектурную среду и туристические маршруты, охватывая:\n➡️элементы фольклора,\n➡️литературные мотивы,\n➡️стилизованный флоральный арт и\n➡️натюрморт.\n👉 Цель проекта — разнообразить визуальный облик города и укрепить культурную атмосферу."
prev_id = 656
prev_title = ""
prev_body = "#iran\n#tehran\n#photo\nSource"
views = 31
ids = [657]

[[extra.related]]
path = "@/posts/2026-10-09-2201/index.md"
label = "#golang What will be printed? package main import ( \"fmt\" ) func main() { foo := 1 defer fmt.Println(foo) Up(&foo) defer fmt.Println(foo) } func Up(bar int) { bar = bar + 1 } Answer: 2 1 And now -…"
date = "2026-10-09"

[[extra.related]]
path = "@/posts/2026-10-09-2199/index.md"
label = "#golang #race package main import \"fmt\" func main() { var done bool var msg string go func() { msg = \"hello\" done = true }() for !done { } fmt.Println(msg) } Can you imagine - sometimes will be…"
date = "2026-10-09"

[[extra.related]]
path = "@/posts/2026-09-19-2164/index.md"
label = "#webdesign #mascot #golang From"
date = "2026-09-19"

[[extra.related]]
path = "@/posts/2026-05-03-1732/index.md"
label = "#gentoo #golang #bootstrap"
date = "2026-05-03"
+++

{{ tag(t="golang") }}  
{{ tag(t="utf8") }}  

```
const s = "สวัสดี"
fmt.Println("Len:", len(s)) // Len: 18
```

<https://gobyexample.com/strings-and-runes>  

<https://go.dev/blog/strings>  

<https://www.joelonsoftware.com/2003/10/08/the-absolute-minimum-every-software-developer-absolutely-positively-must-know-about-unicode-and-character-sets-no-excuses1>

{{ img(src="https://github.com/vitaly-zdanevich/telegram_channel_to_static_website/releases/download/images-0500/telegram-image-657-5330235726836661165.jpg") }}

😁 1
