#!/bin/sh
# E1_LOCAL_AGENT_SUPERVISOR_TLS_V1
# Only the installer creates this script in a validated, private service directory.
set -u
umask 077
service_dir="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)" || exit 1
name=${service_dir##*/}
suffix=${name#.e1-local-agent-}
[ "$suffix" != "$name" ] && [ "${#suffix}" -eq 16 ] || exit 1
case "$suffix" in *[!0-9a-f]*) exit 1 ;; esac
agent="$service_dir/e1-wifi-agent"
database=/userdata/databases/E1-DATA.db
recording_root=/mnt/sdcard
[ -x "$agent" ] && [ -f "$service_dir/token" ] || exit 1
[ -f "$service_dir/server-cert.der" ] && [ -f "$service_dir/server-key.der" ] || exit 1
[ -f "$service_dir/enabled" ] || exit 0

# Kernel lock survives stale PID files and never signals a process by stale PID.
# The lock file itself is intentionally retained; never unlink a flock inode.
exec 9>"$service_dir/supervisor.lock" || exit 1
/usr/bin/flock -n 9 || exit 0
printf '%s\n' "$$" >"$service_dir/supervisor.pid"
child=
finish() {
    trap - EXIT HUP INT TERM
    if [ -n "$child" ]; then
        # This is our unreaped direct child, never a PID read from a file.
        kill -TERM "$child" 2>/dev/null || :
        wait "$child" 2>/dev/null || :
        if [ "$(cat "$service_dir/agent.pid" 2>/dev/null)" = "$child" ]; then
            rm -f "$service_dir/agent.pid"
        fi
    fi
    if [ "$(cat "$service_dir/supervisor.pid" 2>/dev/null)" = "$$" ]; then
        rm -f "$service_dir/supervisor.pid"
    fi
    exec 9>&-
}
trap finish EXIT
trap 'exit 0' HUP INT TERM
while [ -f "$service_dir/enabled" ]; do
    if [ ! -f "$database" ] || [ ! -d "$recording_root" ]; then
        sleep 2
        continue
    fi
    "$agent" --bind 0.0.0.0:47437 --interface wlan0 --lifecycle persistent \
        --token-file "$service_dir/token" --database "$database" \
        --recording-root "$recording_root" --arecord /usr/bin/arecord \
        --mic-device plughw:2,0 --transport tls \
        --tls-cert "$service_dir/server-cert.der" --tls-key "$service_dir/server-key.der" &
    child=$!
    printf '%s\n' "$child" >"$service_dir/agent.pid"
    wait "$child" || :
    if [ "$(cat "$service_dir/agent.pid" 2>/dev/null)" = "$child" ]; then
        rm -f "$service_dir/agent.pid"
    fi
    child=
    [ -f "$service_dir/enabled" ] || break
    sleep 2
done
