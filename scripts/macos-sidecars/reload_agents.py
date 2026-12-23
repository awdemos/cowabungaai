#!/usr/bin/env python3
"""Safely reload LaunchAgents after editing plist files (handles bootout race)."""

import os
import subprocess
import sys
import time
import urllib.request

AGENTS = os.path.expanduser("~/Library/LaunchAgents")


def reload_label(label):
    plist_path = os.path.join(AGENTS, label + ".plist")
    subprocess.run(["launchctl", "bootout", f"gui/501/{label}"], capture_output=True)
    ok = False
    last_err = ""
    for _ in range(20):
        subprocess.run(["launchctl", "enable", f"gui/501/{label}"], capture_output=True)
        r = subprocess.run(
            ["launchctl", "bootstrap", "gui/501", plist_path],
            capture_output=True,
            text=True,
        )
        if r.returncode == 0:
            ok = True
            break
        last_err = r.stderr.strip()
        time.sleep(1.0)
    print(label, "reloaded" if ok else f"FAILED: {last_err}")
    return ok


def wait_http(url, timeout_s=60):
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=4) as r:
                if r.status < 500:
                    return True
        except Exception:
            pass
        time.sleep(2)
    return False


if __name__ == "__main__":
    labels = sys.argv[1:]
    ok = all([reload_label(lbl) for lbl in labels])
    sys.exit(0 if ok else 1)
