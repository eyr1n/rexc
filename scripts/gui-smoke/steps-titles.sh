# Tabs show the title programs set, unless renamed. Tab UI only.
t "printf '\\033]0;claude: fix tabs\\007'"; k Return
sleep 1
k ctrl+shift+t
sleep 1
t "printf '\\033]2;antigravity\\007'"; k Return
sleep 1
shot titles
k ctrl+shift+r
sleep 1
t "mine"; k Return
sleep 1
t "printf '\\033]2;ignored\\007'"; k Return
sleep 1
shot titles-renamed
