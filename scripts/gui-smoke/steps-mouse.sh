t "clear; echo hello world foo"; k Return
sleep 0.5
xdotool mousemove 10 69 mousedown 1; sleep 0.2
xdotool mousemove 60 69; sleep 0.2
xdotool mousemove 118 69; sleep 0.3
shot sel-drag
xdotool mouseup 1; sleep 0.3
k ctrl+shift+c
t "echo [";  k ctrl+shift+v; t "]"; k Return
xdotool mousemove 139 69 click --repeat 2 --delay 80 1; sleep 0.3
k ctrl+shift+c
t "echo ["; k ctrl+shift+v; t "]"; k Return
shot sel-word
t "clear; printf '\\033[?1000h\\033[?1006h'; stty -echo -icanon; cat -v"; k Return
sleep 1
xdotool mousemove 64 140 click 1; sleep 0.5
xdotool click 4; sleep 0.3; xdotool click 5; sleep 0.5
xdotool keydown shift mousemove 64 140 click 1 keyup shift; sleep 0.3
shot mouse-report
k ctrl+c
t "printf '\\033[?1000l\\033[?1006l'; stty sane; clear"; k Return
