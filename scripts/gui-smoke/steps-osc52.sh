# A program copies with OSC 52; Ctrl+Shift+V pastes it back.
sleep 1
t "printf '\033]52;c;%s\a' \$(printf hello-osc52 | base64); echo sent"; k Return
sleep 1
k ctrl+shift+v
shot osc52-pasted
k ctrl+c
