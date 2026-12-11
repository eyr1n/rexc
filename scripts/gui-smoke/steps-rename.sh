# Rename tabs by key and from the tab's right-click menu. Only tab UI is
# used; the session menu stays closed. A second tab brings up the tab bar.
k ctrl+shift+t
sleep 1
k ctrl+Page_Up
k ctrl+shift+r
sleep 1.5
t "build log"
shot rename-dialog
k Return
sleep 2
xdotool mousemove 240 77 click 3; sleep 1
shot rename-menu
xdotool mousemove 290 100; sleep 0.3
xdotool mousemove 300 104; sleep 0.5
xdotool mousedown 1; sleep 0.15; xdotool mouseup 1
sleep 1.5
shot rename-dialog2
t "editor"
k Return
sleep 2
shot rename-done
