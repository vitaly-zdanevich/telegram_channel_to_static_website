+++
title = ""
date = 2026-03-02T11:19:55+00:00
description = "Wow in kitty we can switch to a prev active tab: map ctrl+alt+p gototab -1 Go to prev active tab"

[taxonomies]
days = ["2026-03-02"]
tags = ["kitty"]

[extra]
id = 1308
day = "2026-03-02"
tg_url = "https://t.me/vitaly_zdanevich_chan/1308"
next_id = 1309
next_title = ""
next_body = "#cementery\n#abandone\n#belarus\n#globustut\n#year2005\nSource"
prev_id = 1307
prev_title = ""
prev_body = "#couchsurfing\n#money\n2000$ per year to #AWS"
views = 12
ids = [1308]

[[extra.related]]
path = "@/posts/2026-02-24-1136/index.md"
label = "In #kitty terminal you can use independent clipboard: map ctrl+space copytobuffer a1 map ctrl+shift+space pastefrombuffer a1 # Kitty clipboard - independent from the system one"
date = "2026-02-24"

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

Wow in {{ tag(t="kitty") }} we can switch to a prev active tab:  

```
map ctrl+alt+p goto_tab -1
# Go to prev active tab
```
