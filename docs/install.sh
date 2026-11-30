# SideBot for rootshell. In a rootshell tab (its sh runs a script given with -c,
# not one piped to it; rootshell's shell runs no pipeline of programs either):
#   sh -c "$(curl -fsSL https://github.com/Sideb0t/Sideboot-wasminstall.sh)"
# Puts the newest SideBot in ~/bin/sidebot.wasm (the newest release, or the
# newest test build while no release has one), the sidebot command in
# ~/.rootshellrc, and opens the store in Safari. Run it again to update.
# Open Minis's old install line (wget -qO- <this address> | sh) gets the Open
# Minis build, 1.1.2, from the minis branch's installer.
if [ -d /var/minis ]; then
  sh -c "$(wget -qO- https://raw.githubusercontent.com/barismd/SideBot/minis/docs/install.sh)"
  exit 0
fi
cd ~ || exit 1
# rootshell holds this tab's curl and mkdir while SideBot runs in another tab:
# then only the command is set up.
if [ -f .sidebot/live ] && [ -f bin/sidebot.wasm ]; then
  if bin/sidebot.wasm --join install; then exit 0; fi
fi
[ -d bin ] || mkdir bin
[ -d .sidebot ] || mkdir .sidebot
echo "Downloading SideBot..."
if curl -fsL -o bin/sidebot.new https://github.com/Sideb0t/Sideboot-wasm/releases/latest/download/sidebot.wasm; then
  :
else
  # GitHub lists releases by version, newest first.
  curl -fsSL -o .sidebot/releases.json "https://api.github.com/repos/Sideb0t/Sideboot-wasm/releases?per_page=30" || exit 1
  release=$(grep -o -m 1 'download/v[0-9A-Za-z.-]*/sidebot.wasm' .sidebot/releases.json)
  rm -f .sidebot/releases.json
  if [ -z "$release" ]; then
    echo "No SideBot build was found on GitHub. Try again later."
    exit 1
  fi
  curl -fsSL -o bin/sidebot.new "https://github.com/Sideb0t/Sideboot-wasm/releases/$release" || exit 1
fi
mv -f bin/sidebot.new bin/sidebot.wasm || exit 1
bin/sidebot.wasm install || exit 1
. ./.rootshellrc
sidebot
