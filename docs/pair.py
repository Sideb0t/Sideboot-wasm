#!/usr/bin/env python3
"""
SideBot iOS 17-18 USB Pairing Helper
Creates a lockdown pairing over USB and pushes it directly to SideBot over Wi-Fi.
Usage:
  python3 pair.py http://<IPHONE_IP>:<PORT>/miniapp-pairing-push
"""
import os
import sys
import glob
import time
import shutil
import platform
import subprocess
import urllib.request

TARGET = sys.argv[1].strip() if len(sys.argv) > 1 else ""

def ensure_pm3():
    if shutil.which("pymobiledevice3"):
        return ["pymobiledevice3"]
    try:
        subprocess.check_call([sys.executable, "-m", "pymobiledevice3", "--help"],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return [sys.executable, "-m", "pymobiledevice3"]
    except Exception:
        print("Installing pymobiledevice3...")
        subprocess.check_call([sys.executable, "-m", "pip", "install", "-U", "pymobiledevice3"])
        return [sys.executable, "-m", "pymobiledevice3"]

def lockdown_dirs():
    sys_name = platform.system()
    if sys_name == "Darwin":
        return ["/var/db/lockdown"]
    if sys_name == "Windows":
        pd = os.environ.get("ProgramData", r"C:\ProgramData")
        return [os.path.join(pd, "Apple", "Lockdown")]
    return ["/var/lib/lockdown"]

def find_newest_plist():
    candidates = []
    for d in lockdown_dirs():
        if os.path.isdir(d):
            for p in glob.glob(os.path.join(d, "*.plist")):
                name = os.path.basename(p).lower()
                if name in ("systemconfiguration.plist",):
                    continue
                candidates.append((os.path.getmtime(p), p))
    candidates.sort(reverse=True)
    return candidates[0][1] if candidates else None

def main():
    pm3 = ensure_pm3()
    print("\n1. Connect your iPhone via USB and unlock it.")
    print("2. Tap 'Trust' if prompted on iPhone and enter your passcode.\n")
    try:
        subprocess.check_call(pm3 + ["lockdown", "pair"])
    except subprocess.CalledProcessError:
        print("\nPairing failed. Make sure iPhone is unlocked, cable is connected, and tap 'Trust'.")
        sys.exit(1)

    plist_path = find_newest_plist()
    if not plist_path:
        print("\nCould not find lockdown .plist automatically.")
        sys.exit(1)

    with open(plist_path, "rb") as f:
        data = f.read()

    desktop = os.path.join(os.path.expanduser("~"), "Desktop")
    if os.path.isdir(desktop):
        backup = os.path.join(desktop, "SideBot-Pairing.plist")
        try:
            with open(backup, "wb") as out:
                out.write(data)
            print(f"Saved backup: {backup}")
        except Exception:
            pass

    if TARGET:
        print(f"Sending pairing to SideBot ({TARGET})...")
        req = urllib.request.Request(TARGET, data=data, method="POST",
                                     headers={"Content-Type": "application/x-plist"})
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                body = resp.read().decode("utf-8", "replace")
                print("SideBot response:", body)
                print("\nDone! You can unplug the cable and continue in SideBot.")
        except Exception as e:
            print(f"\nCould not reach SideBot over Wi-Fi ({e}).")
            print(f"Upload this file manually in SideBot: {plist_path}")
    else:
        print(f"\nPairing file ready: {plist_path}")

if __name__ == "__main__":
    main()
