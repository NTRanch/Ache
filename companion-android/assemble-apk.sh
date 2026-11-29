#!/usr/bin/env bash
# Assemble the ache companion APK by hand (no Gradle, no containers):
# aapt2 link for the manifest, the cargo-ndk .so stored page-aligned,
# zipalign, apksigner with the estate debug keystore.
# Usage: assemble-apk.sh <abi> <path-to-.so> <out.apk>
set -euo pipefail
ABI="$1"
SO="$2"
OUT="$3"
BT=/opt/android-sdk/build-tools/37.0.0
JAR=/opt/android-sdk/platforms/android-36/android.jar
LANE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$WORK/lib/$ABI"
cp "$SO" "$WORK/lib/$ABI/libache_companion_android.so"

# btleplug's Android backend is half Java: the crate ships its Java
# library (com.nonpolynomial.btleplug + the gedgygedgy rust support
# classes) and expects it in the app dex. Compile + dex it here —
# the library's own packaging step, not a hand-written bridge.
BTLE_JAVA=$(echo ~/.cargo/registry/src/*/btleplug-*/src/droidplug/java/src/main/java)
mkdir -p "$WORK/classes"
find "$BTLE_JAVA" -name '*.java' > "$WORK/sources.txt"
javac -cp "$JAR" -d "$WORK/classes" @"$WORK/sources.txt"
mkdir -p "$WORK/dex"
"$BT/d8" --lib "$JAR" --min-api 26 --output "$WORK/dex" \
    $(find "$WORK/classes" -name '*.class')
cp "$WORK/dex/classes.dex" "$WORK/classes.dex"

"$BT/aapt2" link -o "$WORK/base.apk" -I "$JAR" \
    --manifest "$LANE/AndroidManifest.xml" \
    --min-sdk-version 26 --target-sdk-version 35

(cd "$WORK" && zip -q -0 -r base.apk lib && zip -q base.apk classes.dex)
"$BT/zipalign" -f -p 4 "$WORK/base.apk" "$WORK/aligned.apk"
"$BT/apksigner" sign \
    --ks ~/.android/debug.keystore \
    --ks-pass pass:android --key-pass pass:android \
    --out "$OUT" "$WORK/aligned.apk"
"$BT/apksigner" verify "$OUT"
echo "assembled: $OUT"
