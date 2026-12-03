# Aurion icons

`generate.py` draws the icons (pure Python, no dependencies). To regenerate:

```sh
cd crates/app/icons
python3 generate.py .
for sz in 32 128; do sips -z $sz $sz icon-1024.png --out ${sz}x${sz}.png; done
sips -z 256 256 icon-1024.png --out 128x128@2x.png
cp 128x128.png icon.png
mkdir -p /tmp/Aurion.iconset
for sz in 16 32 128 256 512; do
  sips -z $sz $sz icon-1024.png --out /tmp/Aurion.iconset/icon_${sz}x${sz}.png
  sips -z $((sz*2)) $((sz*2)) icon-1024.png --out /tmp/Aurion.iconset/icon_${sz}x${sz}@2x.png
done
iconutil -c icns /tmp/Aurion.iconset -o icon.icns
for sz in 16 32 48 256; do sips -z $sz $sz icon-1024.png --out /tmp/ico-$sz.png; done
python3 make_ico.py icon.ico /tmp/ico-16.png /tmp/ico-32.png /tmp/ico-48.png /tmp/ico-256.png
rm icon-1024.png
```

`tray.png` is a black-on-transparent template image; macOS tints it for light and dark menu bars.
