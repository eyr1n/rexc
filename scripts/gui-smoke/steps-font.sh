t "clear; echo \$(tput cols)x\$(tput lines)"; k Return
k ctrl+equal; k ctrl+equal; k ctrl+equal; k ctrl+equal
sleep 1
t "echo \$(tput cols)x\$(tput lines) 日本語"; k Return
shot font-big
k ctrl+0
k ctrl+minus; k ctrl+minus
sleep 1
t "echo \$(tput cols)x\$(tput lines)"; k Return
shot font-small
k ctrl+0
