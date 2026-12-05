+++
title = ""
date = 2026-06-12T17:21:22+00:00
description = "Make tree clickable, tested in kitty Replace to eza eza --tree --hyperlink With this .config/kitty/open-actions.conf protocol file ext cpp,cc,cxx,c++,hpp,hh,hxx,h++,c,h,java fragmentmatches [0-9]+…"

[taxonomies]
days = ["2026-06-12"]
tags = ["tree", "kitty", "eza"]

[extra]
id = 1821
day = "2026-06-12"
tg_url = "https://t.me/vitaly_zdanevich_chan/1821"
og_image = "https://github.com/vitaly-zdanevich/telegram_channel_to_static_website/releases/download/images-1500/telegram-image-1821-5287622628992557020.jpg"
next_id = 1822
next_title = ""
next_body = "#tbc\n#money\nThis is why we have #crypto?"
prev_id = 1819
prev_title = ""
prev_body = "My another #userstyle: for #gemini, before and after"
views = 20
ids = [1821]

[[extra.related]]
path = "@/posts/2026-03-02-1308/index.md"
label = "Wow in #kitty we can switch to a prev active tab: map ctrl+alt+p gototab -1 # Go to prev active tab"
date = "2026-03-02"

[[extra.related]]
path = "@/posts/2026-02-24-1136/index.md"
label = "In #kitty terminal you can use independent clipboard: map ctrl+space copytobuffer a1 map ctrl+shift+space pastefrombuffer a1 # Kitty clipboard - independent from the system one"
date = "2026-02-24"

[[extra.related]]
path = "@/posts/2025-10-21-713/index.md"
label = "In #kitty terminal you can always highlight something, for example \"error\" in any case: map f2 togglemarker itext 1 error mark1foreground black mark1background red Reload the config with Ctrl-Shift-F5…"
date = "2025-10-21"

[[extra.related]]
path = "@/posts/2026-06-13-1823/index.md"
label = "#shell #productivity #love my mg alias - clickable #grep in #kitty - opens file and line in Vim: # Grep, click to link - open in Vim, exact line mg() { kitty +kitten hyperlinkedgrep --smart-case -C 9…"
date = "2026-06-13"

[[extra.related]]
path = "@/posts/2025-09-21-679/index.md"
label = "#film #thefountain #darrenaronofsky #hospital #tree"
date = "2025-09-21"
+++

Make {{ tag(t="tree") }} clickable, tested in {{ tag(t="kitty") }}  

Replace to {{ tag(t="eza") }}  

```
eza --tree --hyperlink
```

With this `.config/kitty/open-actions.conf`  

```
protocol file
ext cpp,cc,cxx,c++,hpp,hh,hxx,h++,c,h,java
fragment_matches [0-9]+
action launch --type=os-window -- vim +$FRAGMENT -- $FILE_PATH

protocol file
ext cpp,cc,cxx,c++,hpp,hh,hxx,h++,c,h,java
action launch --type=os-window -- vim -- $FILE_PATH

protocol file
mime text/*
fragment_matches [0-9]+
action launch --type=overlay -- vim +$FRAGMENT -- $FILE_PATH

protocol file
mime text/*
action launch --type=overlay -- vim -- $FILE_PATH

protocol file
mime image/*
action launch --type=overlay kitten icat --hold -- $FILE_PATH
```

{{ img(src="https://github.com/vitaly-zdanevich/telegram_channel_to_static_website/releases/download/images-1500/telegram-image-1821-5287622628992557020.jpg") }}
