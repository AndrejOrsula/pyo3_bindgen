#!/bin/sh
set -eu

if [ "${1-}" != "--inner" ]; then
    exec /usr/bin/unshare --user --map-root-user --mount --fork --propagation private \
        /bin/sh /sandbox-worker.sh --inner "$@"
fi
shift

/usr/bin/mount -t tmpfs -o size=67108864,nosuid,nodev,noexec tmpfs /tmp
/usr/bin/mount --rbind / /sandbox-root
/usr/bin/mount --bind /proc /sandbox-root/proc
/usr/bin/mount -o remount,bind,ro /sandbox-root/proc
/usr/bin/mount -o remount,bind,ro /sandbox-root
exec /usr/sbin/chroot /sandbox-root /usr/sbin/capsh --drop=all --caps= --shell=/bin/sh -- -c 'exec "$@"' sandbox-worker "$@"
