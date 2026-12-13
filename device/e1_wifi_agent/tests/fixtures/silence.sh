#!/bin/sh
# Two 20 ms blocks of synthetic mono 16 kHz silence and a trailing byte.
/bin/dd if=/dev/zero bs=640 count=2 2>/dev/null
printf '\001'
