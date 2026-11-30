# SideBot for rootshell. In a rootshell tab:
#   sh -c "$(curl -fsSL https://raw.githubusercontent.com/Sideb0t/Sideboot-wasm/main/docs/install.sh)"
cd ~ || exit 1
[ -d bin ] || mkdir bin
[ -d .sidebot ] || mkdir .sidebot
echo "Downloading SideBot..."
TS=$(date +%s)
if curl -fsL -o bin/sidebot.new "https://raw.githubusercontent.com/Sideb0t/Sideboot-wasm/main/docs/sidebot.wasm?t=$TS"; then
  :
elif curl -fsL -o bin/sidebot.new "https://github.com/Sideb0t/Sideboot-wasm/releases/latest/download/sidebot.wasm"; then
  :
else
  echo "Could not download SideBot from GitHub. Try again later."
  exit 1
fi
mv -f bin/sidebot.new bin/sidebot.wasm || exit 1
bin/sidebot.wasm install || exit 1
. ./.rootshellrc
if [ -f .sidebot/live ]; then
  echo "Updated! Press ⏻ in the old SideBot tab or Ctrl+C in rootshell, then run: sidebot"
else
  sidebot
fi
