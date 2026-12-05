+++
title = ""
date = 2025-10-21T19:54:18+00:00
description = "In kitty terminal you can always highlight something, for example \"error\" in any case: map f2 togglemarker itext 1 error mark1foreground black mark1background red Reload the config with Ctrl-Shift-F5…"

[taxonomies]
days = ["2025-10-21"]
tags = ["kitty"]

[extra]
id = 713
day = "2025-10-21"
tg_url = "https://t.me/vitaly_zdanevich_chan/713"
next_id = 714
next_title = ""
next_body = "#consciousness\nSource"
prev_id = 712
prev_title = ""
prev_body = "#webdesign, 2696 game reviews on\nWorking from 2001\n4.26k subscribers on YouTube\n#games"
views = 30
ids = [713]

[[extra.related]]
path = "@/posts/2026-03-02-1308/index.md"
label = "Wow in #kitty we can switch to a prev active tab: map ctrl+alt+p gototab -1 # Go to prev active tab"
date = "2026-03-02"

[[extra.related]]
path = "@/posts/2026-02-24-1136/index.md"
label = "In #kitty terminal you can use independent clipboard: map ctrl+space copytobuffer a1 map ctrl+shift+space pastefrombuffer a1 # Kitty clipboard - independent from the system one"
date = "2026-02-24"

[[extra.related]]
path = "@/posts/2026-06-12-1821/index.md"
label = "Make #tree clickable, tested in #kitty Replace to #eza eza --tree --hyperlink With this .config/kitty/open-actions.conf protocol file ext cpp,cc,cxx,c++,hpp,hh,hxx,h++,c,h,java fragmentmatches [0-9]+…"
date = "2026-06-12"

[[extra.related]]
path = "@/posts/2026-06-13-1823/index.md"
label = "#shell #productivity #love my mg alias - clickable #grep in #kitty - opens file and line in Vim: # Grep, click to link - open in Vim, exact line mg() { kitty +kitten hyperlinkedgrep --smart-case -C 9…"
date = "2026-06-13"
+++

In {{ tag(t="kitty") }} [terminal](https://en.wikipedia.org/wiki/Kitty_(terminal_emulator)) you can always highlight something, for example "error" in any case:  

```
map f2 toggle_marker itext 1 error

mark1_foreground black

mark1_background red
```

Reload the config with `Ctrl-Shift-F5`  

Press F2 to toggle the highlight.
