# How BariStore works

BariStore does on one iPhone or iPad what sideloading tools do from a computer: it pairs with the device, signs
apps with your Apple ID and installs them. It is one program of about 4 MB, written in Rust and built for
WebAssembly. What it offers: [README](../README.md#what-it-does).

- [The pieces](#the-pieces)
- [The store page](#the-store-page)
- [Reaching the device: LocalDevVPN](#reaching-the-device-localdevvpn)
- [Pairing](#pairing)
- [A session with the device](#a-session-with-the-device)
- [Apple ID and certificates](#apple-id-and-certificates)
- [Installing an app](#installing-an-app)
- [Refreshing](#refreshing)
- [Sources, updates and other apps](#sources-updates-and-other-apps)
- [JIT](#jit)
- [Where things are kept](#where-things-are-kept)
- [Safe by design](#safe-by-design)
- [Free Apple ID limits](#free-apple-id-limits)
- [Build](#build)

## The pieces

| Piece | What it is | What BariStore uses it for |
|---|---|---|
| [rootshell](https://apps.apple.com/app/id6755794662) | A terminal app on the App Store | Runs BariStore and lends it network sockets, files, notifications and Safari |
| [LocalDevVPN](https://apps.apple.com/app/id6755608044) | A VPN that never leaves the device | Lets BariStore reach the device's own developer services |
| Safari | | Shows the store page BariStore serves |
| Apple's servers | Sign-in and developer services, as Xcode uses them | Certificates, App IDs and profiles for your apps |
| An anisette server | Device-identity data Apple's sign-in asks for | Signing in with your Apple ID |

rootshell runs WebAssembly programs (WASI) in a hidden web view, one thread each. Every call a program makes, to
open a socket, receive bytes or read a file, goes from the web view to rootshell's Swift code (Network.framework,
FileManager) and back, and the program waits for the answer. There is no `poll` and there are no threads, so
BariStore has its own small async runtime (`src/rt`): its tasks take turns on the one thread, it waits on one
socket at a time with a receive time limit, and long work (signing, hashing, reading an IPA) stops every 50 ms to
let the page's requests through. A receive brings 32 KB at most and a write takes 256 KB at most (rootshell's answer
slot), so BariStore reads and writes files in pieces of that size.

## The store page

`baristore` starts BariStore in a rootshell tab. BariStore listens on a port of `127.0.0.1` and serves the store,
a single web page (`ui/index.html`), at an address with a random key. It asks rootshell to open that address in
Safari (rootshell › Settings › Terminal › Open Links from Programs), and prints it as a link too.

- The page asks BariStore for its state about once a second and sends what you tap as actions. Long work runs as
  the one task at a time; the page shows its steps and asks its questions (a code, a choice) in sheets.
- rootshell's accept waits until a connection comes, which would stop the whole program. So BariStore knocks on its
  own port, a few times a second: it connects to itself with a word only this run knows, and the waiting
  connections come before its knock.
- Safari only shows the page; BariStore does the work. With rootshell's Location Diary Mode on (and rootshell
  allowed your location), rootshell keeps BariStore running while you are in Safari or Settings; without it iOS
  stops rootshell seconds later and closes its connections. BariStore notices such a stop afterwards (a wait with a
  limit that ended far past it) and says so in its tab, on the page and with a task that failed meanwhile. So that it does not run for nothing, BariStore quits after
  3 minutes without a tap on the page, an upload or a task, and **⏻** on the page quits it at once.
- Typed again (or a Shortcut) while BariStore runs, `baristore` only opens the running store's page. A file
  `~/.baristore/live` says one runs; its `running` file says where.
- `baristore refresh` does Refresh all in the tab, without the page (or asks the running store to).

## Reaching the device: LocalDevVPN

An app cannot talk to its own device's developer services directly: they listen on the device's network side.
LocalDevVPN is a VPN that sends nothing anywhere: every packet for `10.7.0.1` comes straight back to the device with
source and destination swapped. So a connection to `10.7.0.1` reaches the device's own services as if from another
computer on the network.

Setup's first step checks this with a datagram sent from a port of its own to that same port at `10.7.0.1`:
through LocalDevVPN it comes back, without it nothing does. Wi-Fi is checked too (from `ifconfig`, which
`baristore` saves just before it starts): on mobile data the VPN answers, but the device's services do not.

## Pairing

A computer pairs with a device once; afterwards it proves who it is with the keys from that pairing.
iOS lists **Pair with …** in Settings › Privacy & Security › Developer Mode for a host that announces itself on the
local network.

1. BariStore announces itself as a pairable host (`_remotepairing-pairable-host._tcp`) by sending the mDNS records
   itself, with the device's Wi-Fi address. rootshell has Apple's multicast entitlement, so a program it runs may.
   This announcement is also what makes Developer Mode appear in Settings on a device that never showed it.
2. You tap **Pair with BariStore** and enter the passcode. iOS connects to BariStore and asks for a code.
3. BariStore makes a 6-digit code, sends it as a notification (Terminal Notifications) and shows it on the page.
   You type it; both sides run SRP pair-setup with it, so the code itself never crosses the network.
4. Both sides exchange long-term Ed25519 keys. BariStore keeps the pairing record: its keys, the device's key,
   UDID and name.

## A session with the device

Each time BariStore needs the device (install, refresh, the app list, JIT), it opens a session:

1. **Pair-verify** with the RemotePairing service (usually port 49152 at `10.7.0.1`; other ports are looked for
   when it is not there): both sides prove their pairing keys and agree on a fresh X25519 secret.
2. **The tunnel:** the device opens a listener; BariStore connects and speaks TLS 1.2 with that secret as its
   pre-shared key, then the CDTunnel handshake. Inside the tunnel travel raw IPv6 packets.
3. **TCP inside the tunnel:** BariStore has its own small TCP stack (`src/device/tcp.rs`) to open connections to
   the device's services through those packets.
4. **RemoteServiceDiscovery:** over RemoteXPC (XPC messages over HTTP/2) the device lists its services and their
   ports.
5. **Services**, each a connection through the tunnel:
   - AFC: files, such as the IPA to install, sent to `/PublicStaging`.
   - installation_proxy: installs an IPA, lists the apps on the device.
   - misagent: installs provisioning profiles (refresh).
   - house_arrest: an app's own folder (pairing files for other tools).
   - lockdown: whether Developer Mode is on.
   - CoreDevice's app service, debugserver and cryptexd: JIT.

A session stays open while BariStore runs and is checked before it is used again.

## Apple ID and certificates

- **Sign-in** happens with Apple's GrandSlam service, as Apple's own apps sign in: an SRP proof made from your
  password, so the password itself is never sent, then the two-factor code (sent to your devices, or a text or
  call to a trusted number). Apple also asks for anisette data, an identity of the "computer" signing in, which
  an anisette server makes from a random identifier. It never sees your Apple ID.
- **Developer services**, the free provisioning Xcode uses: BariStore registers the device, gets a development
  certificate (the key is made on the device and never leaves it), registers App IDs and app groups, and gets
  provisioning profiles.
- A free Apple ID has room for one development certificate. To use BariStore on a second device with the same
  Apple ID, the certificate is exported there and imported here (Options › Apple ID › Certificates).

## Installing an app

1. **The IPA:** downloaded from its source, or added from Files (uploaded from Safari to BariStore), and kept in
   `~/.baristore/ipas`.
2. **Apple, once per task:** the certificate, the device registration, the team's App IDs and the device's apps,
   asked at the same time.
3. **Reading:** the IPA stays in its file. BariStore reads its zip directory and each file once: it keeps the
   Info.plists and the binaries' headers, and hashes the rest.
4. **App IDs and profiles:** one App ID per app and per extension (your Apple ID's team appended), reused when it
   exists, new when not; app groups and Increased Memory Limit when needed; then a profile for each.
5. **Signing,** deepest bundle first, because a bundle seals the bundles inside it:
   - each identifier and Info.plist is updated, and the profile embedded;
   - each binary is read from the IPA, its 16 KB pages hashed, and a code signature added: a CodeDirectory with
     those hashes, the requirements, the entitlements and a CMS signature made with your certificate's key;
   - each bundle's `_CodeSignature/CodeResources` lists the hash of every file in it.

   A binary goes straight from the original IPA into the signed one as it is signed, so even a very big app
   needs little memory.
6. **Packing:** the new and changed files are compressed into `~/.baristore/signed.ipa`; the others are copied
   over as they were, still compressed.
7. **Installing:** AFC uploads the signed IPA, 1 MiB at a time, and installation_proxy installs it. An app that
   was installed before is installed over itself, so its data stays.
8. **Afterwards:** SideStore, AltStore and StikDebug get the pairing file in their folder (house_arrest), and
   LiveContainer gets the certificate for its JIT-less mode.

## Refreshing

A free Apple ID's profiles last 7 days. **Refresh all** (or `baristore refresh`):

- An app on the device, signed with the certificate BariStore still has, only needs new profiles. Apple makes them
  and misagent installs them: nothing is downloaded, signed or uploaded, and it takes seconds.
- An app whose App ID expired (App IDs last 7 days too), or that is signed with another certificate, is signed and
  installed again over itself, from the IPA BariStore kept (downloaded again if it was cleared). Its data stays.
- Apps deleted on the device are forgotten, so no refresh brings them back.

## Sources, updates and other apps

- **Sources** are AltStore-format JSON files. BariStore's own picks (AltStore, SideStore, LiveContainer) come from
  their GitHub releases. Icons and screenshots are made small and kept on the device.
- **Updates** compare each installed app with its source and its beta track. BariStore updates itself from its
  GitHub releases, checked against their SHA-256.
- **LiveContainer:** an app is handed over with `livecontainer://` links that LiveContainer opens (an IPA from
  Files is served once to it from BariStore's port).

## JIT

1. The Developer Disk Image is installed as a cryptex (iOS 26.4 and later): BariStore downloads it, Apple's
   signing server personalises it for the device, and cryptexd installs it.
2. CoreDevice's app service launches the app.
3. debugserver attaches. Apps that ask for JIT pages the iOS 26 way are served until they detach; others are
   detached at once.

## Where things are kept

Everything stays in rootshell's own folder, in `~/.baristore`, which the Files app does not show: the pairing
record, the Apple session, the signing key and certificate, the list of installed apps and their App IDs, the
sources, the settings, the kept IPAs and the picture cache. BariStore itself is `~/bin/baristore.wasm`; the
`baristore` command is a function in `~/.rootshellrc`.

## Safe by design

- **Your password never leaves your device** and is never saved: Apple's sign-in turns it into a one-time proof on
  the device.
- **There is no BariStore server.** No accounts, no analytics. BariStore talks only to Apple, an anisette server,
  GitHub (for its own updates and its picks) and the sources you add.
- **The anisette server never sees your Apple ID.** It only supplies device-identity data from a random identifier.
  Options › Anisette server lets you pick one or add your own.
- **Your keys stay with you.** The pairing record, session and signing key never leave the device.
- **The page answers only on the device**, under an address with a random key that other apps cannot guess, and
  only to requests for `127.0.0.1`.

## Free Apple ID limits

Apple's, not BariStore's: apps last **7 days** (Refresh all renews them), **3** apps at a time (BariStore does not
count; LiveContainer runs many apps inside one), **10** App IDs per 7 days (each app extension needs one; "Remove
extensions" saves them). A paid developer account has none of these limits, and BariStore notices it.

## Build

You need [Rust](https://rustup.rs) with the WebAssembly target, and Node.js 22 for the tests in rootshell's
runtime:

```sh
rustup target add wasm32-wasip1
cargo build --release --target wasm32-wasip1
```

That makes `target/wasm32-wasip1/release/baristore.wasm`. To try it on a device, put it in rootshell's
`~/bin/baristore.wasm` (where the install line puts it) and type `baristore`.

Tests run twice: natively, and as WebAssembly in rootshell's own runtime. `scripts/rootshell.mjs` runs a program
the way rootshell does, with rootshell's own worker script (downloaded once from its repository) and
stand-ins for its Swift side. Tests that start other
programs (openssl) or threads, which a WebAssembly program cannot, run only natively:

```sh
cargo test
CARGO_TARGET_WASM32_WASIP1_RUNNER="node scripts/rootshell.mjs" cargo test --target wasm32-wasip1 -- \
  --test-threads=1 --skip openssl --skip csr_verifies --skip opens_ours --skip usable_p12 \
  --skip signature_in_one_pass --skip redirects_chunks --skip a_lost_connection --skip shares_a_file \
  --skip signs_and_packs --skip a_big_upload
```

GitHub Actions (`.github/workflows/release.yml`) runs both and publishes `baristore.wasm` and its SHA-256 as a
release for every version. Design notes and what has been verified on a device: [AGENTS.md](../AGENTS.md).
Third-party notices: [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md).
