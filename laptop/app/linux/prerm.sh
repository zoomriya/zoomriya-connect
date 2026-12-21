#!/bin/sh
# Before ZOOMRIYA Connect is removed, not when it is upgraded (deb: "remove";
# rpm: 0): for every user who used it, the box forgets that laptop and the
# app's data is deleted (`zoomriya --uninstall`).
case "$1" in
remove | 0) ;;
*) exit 0 ;;
esac
pkill -x zoomriya 2>/dev/null
getent passwd | while IFS=: read -r user _ _ _ _ home _; do
    [ -d "$home/.local/share/com.zoomriya.laptop" ] || continue
    runuser -u "$user" -- env HOME="$home" timeout 60 /usr/bin/zoomriya --uninstall >/dev/null 2>&1
done
exit 0
