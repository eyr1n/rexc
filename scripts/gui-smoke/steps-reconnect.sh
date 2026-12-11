t "clear; echo before"; k Return
shot rc-before
sleep 12
shot rc-during
sleep 6
t "echo after"; k Return
shot rc-after
