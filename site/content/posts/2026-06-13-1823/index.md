+++
title = ""
date = 2026-06-13T14:59:53+00:00
description = "shell productivity love my mg alias - clickable grep in kitty - opens file and line in Vim: Grep, click to link - open in Vim, exact line mg() { kitty +kitten hyperlinkedgrep --smart-case -C 9 \"$@\" }…"

[taxonomies]
days = ["2026-06-13"]
tags = ["shell", "productivity", "love", "grep", "kitty"]

[extra]
id = 1823
day = "2026-06-13"
tg_url = "https://t.me/vitaly_zdanevich_chan/1823"
next_id = 1824
next_title = ""
next_body = "#wikipedia\n#armenian\n#ruwiki\n#language\n#table"
prev_id = 1822
prev_title = ""
prev_body = "#tbc\n#money\nThis is why we have #crypto?"
views = 21
ids = [1823]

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
path = "@/posts/2026-10-13-2227/index.md"
label = "#toy #craft #love Source Elly Vishnevsky www.vishnya.etsy.com www.vishnya.com"
date = "2026-10-13"

[[extra.related]]
path = "@/posts/2026-09-16-2149/index.md"
label = "#aivideo #future #love By arikuschnir, source"
date = "2026-09-16"
+++

{{ tag(t="shell") }}  
{{ tag(t="productivity") }}  
{{ tag(t="love") }} my `mg` alias - clickable {{ tag(t="grep") }} in {{ tag(t="kitty") }} - opens file and line in Vim:  

```
# Grep, click to link - open in Vim, exact line
mg() {
  kitty +kitten hyperlinked_grep --smart-case -C 9 "$@"
}
```

`-C 9` is the context - to have a few lines before and after.  

For this, also you need to have in `~/.config/kitty/open-actions.conf`:  

```
protocol file
fragment_matches [0-9]+
action launch --type=overlay -- vim +$FRAGMENT -- $FILE_PATH
```

<https://sw.kovidgoyal.net/kitty/kittens/hyperlinked_grep/>
