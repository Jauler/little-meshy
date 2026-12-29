#!/bin/sh
# Builds the app inside the Android build container. Use ./dev android [debug|release].
set -eu
cd "$(dirname "$0")/.."
build=${1:-debug}
case $build in
    debug) flags=; tasks="testDebugUnitTest assembleDebug" ;;
    # Not signed here, only the release workflow has the key
    release) flags=--release; tasks=assembleRelease ;;
    *) echo "debug or release, not $build" >&2; exit 2 ;;
esac
out=android/app/build/rust
export GRADLE_USER_HOME=$HOME/.gradle

rm -rf $out && mkdir -p $out/jniLibs $out/kotlin
# The same list as abiFilters in app/build.gradle.kts
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 --platform 28 -o $out/jniLibs build --locked $flags -p meshy-android --lib
cargo run --locked -q -p meshy-android --features bindgen --bin uniffi-bindgen -- generate \
    --library "$CARGO_TARGET_DIR/aarch64-linux-android/$build/libmeshy_android.so" \
    --language kotlin --no-format --out-dir $out/kotlin
cd android && ./gradlew --console=plain -q $tasks
