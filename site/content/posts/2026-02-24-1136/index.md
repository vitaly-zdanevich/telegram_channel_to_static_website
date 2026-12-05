+++
title = ""
date = 2026-02-24T08:35:44+00:00
description = "In kitty terminal you can use independent clipboard: map ctrl+space copytobuffer a1 map ctrl+shift+space pastefrombuffer a1 Kitty clipboard - independent from the system one"

[taxonomies]
days = ["2026-02-24"]
tags = ["kitty"]

[extra]
id = 1136
day = "2026-02-24"
tg_url = "https://t.me/vitaly_zdanevich_chan/1136"
next_id = 1137
next_title = ""
next_body = "#ai"
prev_id = 1127
prev_title = ""
prev_body = "Internet Archive ceramic archivists\n“Brewster Kahle, founder of the Internet Archive, went to China and was impressed with the Xian warriors. After he got back, he decided to hire Nuala Creed to start making sculptures representing individuals who had dedicated at least three years of service to the [Internet] Archive. Nuala has made 100 to date [2014]. They are on display in the Great Room of the Internet Archive"
views = 11
ids = [1136]

[[extra.related]]
path = "@/posts/2026-03-02-1308/index.md"
label = "Wow in #kitty we can switch to a prev active tab: map ctrl+alt+p gototab -1 # Go to prev active tab"
date = "2026-03-02"

[[extra.related]]
path = "@/posts/2025-10-21-713/index.md"
label = "In #kitty terminal you can always highlight something, for example \"error\" in any case: map f2 togglemarker itext 1 error mark1foreground black mark1background red Reload the config with Ctrl-Shift-F5…"
date = "2025-10-21"

[[extra.related]]
path = "@/posts/2026-06-12-1821/index.md"
label = "Make #tree clickable, tested in #kitty Replace to #eza eza --tree --hyperlink With this .config/kitty/open-actions.conf protocol file ext cpp,cc,cxx,c++,hpp,hh,hxx,h++,c,h,java fragmentmatches [0-9]+…"
date = "2026-06-12"

[[extra.related]]
path = "@/posts/2026-06-13-1823/index.md"
label = "#shell #productivity #love my mg alias - clickable #grep in #kitty - opens file and line in Vim: # Grep, click to link - open in Vim, exact line mg() { kitty +kitten hyperlinkedgrep --smart-case -C 9…"
date = "2026-06-13"
+++

In {{ tag(t="kitty") }} terminal you can use independent clipboard:  

```
map ctrl+space copy_to_buffer a1
map ctrl+shift+space paste_from_buffer a1
# Kitty clipboard - independent from the system one
```
