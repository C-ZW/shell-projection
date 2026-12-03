#!/usr/bin/env python3
"""Raw-mode console helper for scripts/test-serial-qemu.cjs.

Usage: serial-qemu-console.py <pty> <timeout-seconds> <bootlog-path> <inventory-commands-comma-separated>

Opens the QEMU serial pty in RAW mode (no echo, no line discipline: otherwise the
host-side tty echoes guest output back into the guest and loops), polls with a
carriage return until the OpenWrt shell prompt appears, runs a `command -v`
inventory, prints one JSON document on stdout and closes the pty on exit.
Works unchanged on macOS and Linux (only the python3 standard library).
"""
import json
import os
import sys
import termios
import time
import tty

PROMPT = b"root@OpenWrt"


def main():
    path, timeout, bootlog, commands = sys.argv[1], float(sys.argv[2]), sys.argv[3], sys.argv[4].split(",")
    fd = os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    # TCSANOW: the default TCSAFLUSH waits for pending output to drain, and once
    # hung for minutes in tcsetattr on a fresh QEMU pty under heavy host load.
    tty.setraw(fd, termios.TCSANOW)
    log = bytearray()

    def pump(seconds):
        end = time.time() + seconds
        while time.time() < end:
            try:
                chunk = os.read(fd, 65536)
                if chunk:
                    log.extend(chunk)
                    continue
            except BlockingIOError:
                pass
            except OSError:
                pass
            time.sleep(0.05)

    started = time.time()
    booted = False
    # Do not type while the kernel/preinit is still running: Enter keystrokes sent that early
    # (during the failsafe window) can leave procd's console waiting forever. Stay read-only
    # until the "press Enter" banner (or the prompt) shows up, then send CR until the prompt appears.
    # If nothing arrives for 15 s, fall back to sending CR anyway.
    last_output = time.time()
    typing = False
    while time.time() - started < timeout:
        before = len(log)
        pump(1.0)
        if len(log) != before:
            last_output = time.time()
        tail = bytes(log[-400:])
        if PROMPT in tail:
            booted = True
            break
        if b"press Enter" in bytes(log) or time.time() - last_output > 15:
            typing = True
        if typing:
            os.write(fd, b"\r")
    boot_seconds = round(time.time() - started, 1)
    with open(bootlog, "wb") as handle:
        handle.write(bytes(log))

    inventory = {}
    if booted:
        pump(0.5)
        del log[:]
        script = "for c in %s; do if command -v $c >/dev/null 2>&1; then echo INV:$c:yes; else echo INV:$c:no; fi; done; echo INVDONE_$((20+2))" % " ".join(commands)
        os.write(fd, script.encode() + b"\r")
        end = time.time() + 30
        while time.time() < end and b"INVDONE_22" not in bytes(log):
            pump(0.3)
        for line in bytes(log).decode("utf-8", "replace").splitlines():
            line = line.strip()
            if line.startswith("INV:"):
                _, name, state = line.split(":", 2)
                inventory[name] = state == "yes"
    os.close(fd)
    print(json.dumps({"booted": booted, "bootSeconds": boot_seconds, "inventory": inventory}))


main()
