#!/bin/sh
# Builds the app inside the Android build container. Use ./dev android.
set -eu
cd "$(dirname "$0")/.."
out=android/app/build/rust
export GRADLE_USER_HOME=$HOME/.gradle

rm -rf $out && mkdir -p $out/jniLibs $out/kotlin
cargo ndk -t arm64-v8a -t x86_64 --platform 28 -o $out/jniLibs build --locked -p meshy-android --lib
cargo run --locked -q -p meshy-android --features bindgen --bin uniffi-bindgen -- generate \
    --library "$CARGO_TARGET_DIR/aarch64-linux-android/debug/libmeshy_android.so" \
    --language kotlin --no-format --out-dir $out/kotlin
cd android && ./gradlew --console=plain -q ${@:-testDebugUnitTest assembleDebug}
