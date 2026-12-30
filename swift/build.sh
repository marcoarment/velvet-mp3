#!/bin/sh
# Builds swift/CFMP3.xcframework for macOS, iOS and the iOS simulator. Needs rustup with the targets below.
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
cp include/fmp3.h "$work/include"
printf 'module CFMP3 {\n    header "fmp3.h"\n    export *\n}\n' > "$work/include/module.modulemap"
lib() { echo "$target/$1/release/libfmp3.a"; }
lipo -create "$(lib aarch64-apple-darwin)" "$(lib x86_64-apple-darwin)" -output "$work/mac/libfmp3.a"
lipo -create "$(lib aarch64-apple-ios-sim)" "$(lib x86_64-apple-ios)" -output "$work/sim/libfmp3.a"
cp "$(lib aarch64-apple-ios)" "$work/ios/libfmp3.a"
rm -rf ../swift/CFMP3.xcframework
xcodebuild -create-xcframework \
    -library "$work/mac/libfmp3.a" -headers "$work/include" \
    -library "$work/ios/libfmp3.a" -headers "$work/include" \
    -library "$work/sim/libfmp3.a" -headers "$work/include" \
    -output ../swift/CFMP3.xcframework
