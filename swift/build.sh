#!/bin/sh
# Builds swift/CVelvetMP3.xcframework for macOS, iOS and the iOS simulator. Needs rustup with the targets below.
# Only for work on the encoder: a package user gets the released framework. To use this one, set VELVET_LOCAL=1.
set -e
cd "$(dirname "$0")/../capi"
export MACOSX_DEPLOYMENT_TARGET=12.0 IPHONEOS_DEPLOYMENT_TARGET=15.0
target=${CARGO_TARGET_DIR:-target}
for t in aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios; do
    cargo build --release --target $t
done
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/include" "$work/mac" "$work/ios" "$work/sim"
cp include/velvetmp3.h "$work/include"
printf 'module CVelvetMP3 {\n    header "velvetmp3.h"\n    export *\n}\n' > "$work/include/module.modulemap"
lib() { echo "$target/$1/release/libvelvetmp3.a"; }
lipo -create "$(lib aarch64-apple-darwin)" "$(lib x86_64-apple-darwin)" -output "$work/mac/libvelvetmp3.a"
lipo -create "$(lib aarch64-apple-ios-sim)" "$(lib x86_64-apple-ios)" -output "$work/sim/libvelvetmp3.a"
cp "$(lib aarch64-apple-ios)" "$work/ios/libvelvetmp3.a"
# Debug information of Rust's library would be most of the download.
strip -S "$work"/*/libvelvetmp3.a 2>/dev/null
rm -rf ../swift/CVelvetMP3.xcframework
xcodebuild -create-xcframework \
    -library "$work/mac/libvelvetmp3.a" -headers "$work/include" \
    -library "$work/ios/libvelvetmp3.a" -headers "$work/include" \
    -library "$work/sim/libvelvetmp3.a" -headers "$work/include" \
    -output ../swift/CVelvetMP3.xcframework
