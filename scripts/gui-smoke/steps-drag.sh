# Drag a tab. The tab bar shows from two tabs. Never opens the session menu.
k ctrl+shift+t
sleep 2
shot drag-before
xdotool mousemove 240 72 mousedown 1; sleep 0.3
xdotool mousemove 260 90; sleep 0.2
xdotool mousemove 300 200; sleep 0.3
xdotool mousemove 320 300; sleep 0.5
shot drag-during
xdotool mouseup 1; sleep 2
xdotool mousemove 600 500
shot drag-after
