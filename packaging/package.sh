#!/bin/sh
# Puts the built programs into a package: packaging/package.sh <folder of the programs> <name of the machine>
# Needs THIRD-PARTY.html from cargo-about.
set -eu
from=$1 machine=$2
cd "$(dirname "$0")/.."
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
rm -rf dist/work && mkdir -p dist/work
cat crates/remote/panel/vendor/LICENSE > dist/work/xterm.js-LICENSE

if [ "$(uname)" = Darwin ]; then
    app=dist/work/Rustro.app
    mkdir -p $app/Contents/MacOS $app/Contents/Resources dist/work/Rustro.iconset
    cp "$from/rustro-app" "$from/rustro" $app/Contents/MacOS/
    sed "s/@VERSION@/$version/" packaging/Info.plist > $app/Contents/Info.plist
    for size in 16 32 128 256 512; do
        sips -z $size $size packaging/icon.png --out dist/work/Rustro.iconset/icon_${size}x$size.png >/dev/null
        sips -z $((size * 2)) $((size * 2)) packaging/icon.png --out dist/work/Rustro.iconset/icon_${size}x$size@2x.png >/dev/null
    done
    iconutil -c icns dist/work/Rustro.iconset -o $app/Contents/Resources/Rustro.icns
    cp LICENSE THIRD-PARTY.html dist/work/xterm.js-LICENSE $app/Contents/Resources/
    codesign --force --sign - $app/Contents/MacOS/rustro
    codesign --force --sign - $app
    codesign --verify --strict $app
    ditto -c -k --keepParent $app "dist/Rustro-$version-macos-$machine.zip"
else
    name=rustro-$version-linux-$machine
    mkdir "dist/work/$name"
    cp "$from/rustro-app" "$from/rustro" LICENSE THIRD-PARTY.html dist/work/xterm.js-LICENSE packaging/icon.png "dist/work/$name/"
    tar -C dist/work -czf "dist/$name.tar.gz" "$name"
fi
rm -rf dist/work
ls -l dist
