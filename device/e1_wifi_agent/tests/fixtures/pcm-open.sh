#!/bin/sh
if [ "$1" = "--fixture-check" ]; then exit 0; fi
printf '\001\002\003\004\005\006\007\010'
exec /bin/sleep 30
