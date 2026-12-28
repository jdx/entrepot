#!/bin/sh
# Stands in for ssh: runs the command in another session with another home, as
# sshd would. Ending this script doesn't end the command, only its connection.
while [ $# -gt 2 ]; do shift; done
[ "$1" = unreachable ] && {
	echo "ssh: connect to host unreachable: No route to host" >&2; exit 255
}
exec 3<&0
# shellcheck disable=SC2086 # several words, or none
setsid $WRAPPER env -i HOME="$WORKER_HOME" USER=worker PATH="$WORKER_PATH" sh -c "$2" <&3 3<&- &
exec <&- >&- 3<&-
wait $!
