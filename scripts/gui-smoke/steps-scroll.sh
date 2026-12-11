t "clear; seq 1 200"; k Return
sleep 1
xdotool mousemove 400 400
for i in 1 2 3 4 5 6; do xdotool click 4; sleep 0.15; done
shot scroll-up
t "x"
shot scroll-typed
k BackSpace
t "seq 1 300 | less"; k Return
sleep 1
xdotool mousemove 400 400
for i in 1 2 3; do xdotool click 5; sleep 0.2; done
shot scroll-less
k q
