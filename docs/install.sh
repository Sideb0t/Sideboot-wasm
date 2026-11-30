# SideBot for rootshell. In a rootshell tab:
#   sh -c "$(curl -fsSL https://raw.githubusercontent.com/Sideb0t/Sideboot-wasm/main/docs/install.sh)"
# Puts SideBot in ~/bin/sidebot.wasm, sets up the `sidebot` command in
# ~/.rootshellrc, and opens SideBot in Safari. Run it again to update.
cd ~ || exit 1
if [ -f .sidebot/live ] && [ -f bin/sidebot.wasm ]; then
  if bin/sidebot.wasm --join install; then exit 0; fi
fi
[ -d bin ] || mkdir bin
[ -d .sidebot ] || mkdir .sidebot
echo "Downloading SideBot..."
if curl -fsL -o bin/sidebot.new https://github.com/Sideb0t/Sideboot-wasm/releases/latest/download/sidebot.wasm; then
  :
elif curl -fsL -o bin/sidebot.new https://raw.githubusercontent.com/Sideb0t/Sideboot-wasm/main/docs/sidebot.wasm; then
  :
else
  echo "Could not download SideBot from GitHub. Try again later."
  exit 1
fi
mv -f bin/sidebot.new bin/sidebot.wasm || exit 1
bin/sidebot.wasm install || exit 1
. ./.rootshellrc
sidebot
