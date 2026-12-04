#!/usr/bin/env python3
"""
SideBot iOS 17-26 USB Pairing Helper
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

def encrypt_blob(data: bytes, key: bytes) -> bytes:
    import hashlib, hmac
    out = bytearray(len(data))
    ctr = 0
    pos = 0
    while pos < len(data):
        block = hashlib.sha256(key + ctr.to_bytes(4, "big")).digest()
        n = min(32, len(data) - pos)
        for i in range(n):
            out[pos + i] = data[pos + i] ^ block[i]
        pos += n
        ctr += 1
    tag = hmac.new(key, bytes(out), hashlib.sha256).digest()[:16]
    return tag + bytes(out)

def upload_relay(data: bytes):
    import json, secrets, base64, uuid
    key = secrets.token_bytes(16)
    enc = encrypt_blob(data, key)
    boundary = "----SideBotBoundary" + uuid.uuid4().hex
    body = (
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="file"; filename="sb.bin"\r\n'
        f"Content-Type: application/octet-stream\r\n\r\n"
    ).encode() + enc + f"\r\n--{boundary}--\r\n".encode()
    req = urllib.request.Request(
        "https://tmpfiles.org/api/v1/upload",
        data=body,
        method="POST",
        headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
    )
    with urllib.request.urlopen(req, timeout=20) as resp:
        j = json.loads(resp.read().decode("utf-8"))
    url = j["data"]["url"]  # e.g. https://tmpfiles.org/123456/sb.bin
    fid = url.rstrip("/").split("/")[-2]
    k_b64 = base64.urlsafe_b64encode(key).decode().rstrip("=")
    return f"SB:{fid}:{k_b64}"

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
            with urllib.request.urlopen(req, timeout=6) as resp:
                body = resp.read().decode("utf-8", "replace")
                print("SideBot response:", body)
                print("\nDone! You can unplug the cable and continue in SideBot.")
                return
        except Exception as e:
            print(f"\nDirect Wi-Fi failed ({e}). Trying encrypted relay (for 5G/different network)...")

    try:
        code = upload_relay(data)
        print("\n============================================")
        print("  Enter this code in SideBot on your iPhone:")
        print(f"  {code}")
        print("============================================\n")
    except Exception as e:
        print(f"\nRelay failed ({e}). Upload this file manually in SideBot: {plist_path}")

if __name__ == "__main__":
    main()
