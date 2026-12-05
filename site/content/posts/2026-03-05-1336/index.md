+++
title = ""
date = 2026-03-05T07:18:20+00:00
description = "...one of my bash aliases: to count files here: c() { ls -1 | wc -l count files here history -d \"$(history 1 | awk '{print $1}')\" delete from history }"

[taxonomies]
days = ["2026-03-05"]
tags = ["bash"]

[extra]
id = 1336
day = "2026-03-05"
tg_url = "https://t.me/vitaly_zdanevich_chan/1336"
next_id = 1337
next_title = ""
next_body = "#nest\n#cementery\n#belarus\n#globustut\n#year2005\nSource"
prev_id = 1335
prev_title = ""
prev_body = "I use #bash history Ctrl-R a lot, also with #fzf and other helpers, and have bash aliases, that are just one letter, and I do not want to pollute my bash #history with it, so I found the solution - the bash function/alias that delete itself from the history, for example:\ns() {\ngit status\nhistory -d \"$(history 1 | awk '{print $1}')\"\n# delete from history\n}"
views = 10
ids = [1336]

[[extra.related]]
path = "@/posts/2026-06-24-1864/index.md"
label = "And another #bash #alias: # Better word movement: treat aaabbbccc as ONE word # Ctrl + Left → move left by \"word\" (including underscores) # Ctrl + Right → move right by \"word\" (including underscores)…"
date = "2026-06-24"

[[extra.related]]
path = "@/posts/2026-06-24-1863/index.md"
label = "My new #bash #alias bind '\"ej\": \"!#:$ e^\"' # Alt J repeats prev word # This is useful when, for example, you want to rename a file, # for example - to adjust it file extension. /.inputrc syntax is…"
date = "2026-06-24"

[[extra.related]]
path = "@/posts/2026-03-05-1334/index.md"
label = "#bash I love #cli, scripts, and sometimes I want my script to accept an argument that is the same as the folder name. How to pass that current folder name to the script? upload.py file.pdf --category…"
date = "2026-03-05"

[[extra.related]]
path = "@/posts/2026-02-10-1103/index.md"
label = "My new #bash alias: one function to go to the next folder (like from 2025 to 2026, from aaa to bbb) and the second one to #cd to prev: cdn() { local cur next cur=\"$(basename \"$PWD\")\" next=\"$( find ..…"
date = "2026-02-10"

[[extra.related]]
path = "@/posts/2026-03-05-1335/index.md"
label = "I use #bash history Ctrl-R a lot, also with #fzf and other helpers, and have bash aliases, that are just one letter, and I do not want to pollute my bash #history with it, so I found the solution -…"
date = "2026-03-05"
+++

...one of my {{ tag(t="bash") }} aliases: to count files here:  

```
c() {
       ls -1 | wc -l
       # count files here

       history -d "$(history 1 | awk '{print $1}')"
       # delete from history
}
```
