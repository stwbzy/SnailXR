#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ANDROID_DIR="$REPO_ROOT/apps/snail-quest/android"
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android}"
export ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-$ANDROID_HOME}"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-/opt/android-ndk}"

VARIANT="debug"
HEADSET="quest"
INSTALL_IP=""
PROBES=0
PACKAGE="io.github.stwbzy.snailxr"
CONTROL_PORT="39451"
REALTIME_PORT="39452"

while [ "$#" -gt 0 ]; do
    case "$1" in
        --release)
            VARIANT="release"
            shift
            ;;
        --probes)
            PROBES=1
            shift
            ;;
        --headset)
            HEADSET="${2:-}"
            case "$HEADSET" in
                quest|pico|openxr|vive|androidxr|yvr|generic) ;;
                steamframe)
                    # Steam Frame runs APKs inside Valve's Lepton Android OpenXR
                    # container, which expects the clean Khronos OpenXR manifest.
                    HEADSET="generic"
                    ;;
                *)
                    echo "--headset requires quest, pico, openxr, vive, androidxr, yvr, generic, or steamframe" >&2
                    exit 2
                    ;;
            esac
            shift 2
            ;;
        --install)
            INSTALL_IP="${2:-}"
            if [ -z "$INSTALL_IP" ]; then
                echo "--install requires <pc-lan-ip>" >&2
                exit 2
            fi
            shift 2
            if [ "${1:-}" != "" ] && [[ ! "$1" =~ ^-- ]]; then
                CONTROL_PORT="$1"
                shift
            fi
            if [ "${1:-}" != "" ] && [[ ! "$1" =~ ^-- ]]; then
                REALTIME_PORT="$1"
                shift
            fi
            ;;
        --help|-h)
            cat <<'EOF'
Usage: tools/build_quest_apk.sh [--release] [--headset quest|pico|openxr|vive|androidxr|yvr|generic|steamframe] [--probes] [--install <pc-lan-ip> [control-port] [realtime-port]]
  Builds apps/snail-quest APK (libsnail_quest.so for arm64-v8a + Khronos OpenXR loader).
  --release   Build Rust in --release mode (with --install uses debuggable wrapper so adb run-as writes config).
  --headset   Headset manifest target (default: quest). Non-Quest targets merge src/<headset>/AndroidManifest.xml
              and copy the result to app/build/outputs/apk/snailxr-<headset>.apk (or snailxr-openxr-experimental.apk):
                quest       Meta Quest 2 / Pro / 3 / 3S (primary target)
                pico        PICO Neo3 / 4 / 4 Pro / 4 Ultra / Project Swan (experimental, PICO Motion Trackers)
                openxr      Unified experimental APK for Android XR (Galaxy XR), HTC Vive Focus/XR Elite/Vision,
                            Play For Dream MR / YVR 2, Valve Steam Frame (via Lepton), and generic OpenXR HMDs
                vive        Standalone manifest only for HTC Vive Focus 3 / XR Elite / Focus Vision
                androidxr   Standalone manifest only for Samsung Galaxy XR & Android XR headsets
                yvr         Standalone manifest only for Play For Dream MR / YVR 2
                generic     Clean Khronos OpenXR Android manifest (alias: steamframe)
              See apps/snail-quest/README.md, «Other headsets (experimental APKs)».
  --install   Installs via adb, writes files/snailxr_settings.conf (version=1, video=pcvr-avc-sbs,
              optics=headset), removes the legacy snailxr_m6_endpoints.conf (it would take priority)
              and restarts the app.
  --probes    With --install, adds debug=probes (M8 MediaCodec startup probes).
EOF
            exit 0
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

GRADLE_BIN="${GRADLE_BIN:-$(command -v gradle || true)}"
if [ -z "$GRADLE_BIN" ]; then
    GRADLE_BIN="$(find "$HOME/.gradle/wrapper/dists" -type f -path '*/bin/gradle' 2>/dev/null | sort | tail -n 1 || true)"
fi
if [ -z "$GRADLE_BIN" ] || [ ! -x "$GRADLE_BIN" ]; then
    echo "Could not find gradle binary; install gradle or set GRADLE_BIN" >&2
    exit 1
fi
if [ ! -d "$ANDROID_HOME/platforms" ]; then
    echo "ANDROID_HOME ($ANDROID_HOME) has no platforms directory" >&2
    exit 1
fi

cd "$ANDROID_DIR"
if [ "$VARIANT" = "release" ] && [ -n "$INSTALL_IP" ]; then
    "$GRADLE_BIN" assembleDebug -PrustRelease "-Pheadset=$HEADSET"
    APK_PATH="$ANDROID_DIR/app/build/outputs/apk/debug/app-debug.apk"
elif [ "$VARIANT" = "release" ]; then
    RELEASE_DIR="$ANDROID_DIR/app/build/outputs/apk/release"
    # Sin restos de una compilación anterior: así se sabe si esta salió firmada
    # (variables SNAILXR_KEYSTORE_*, ver app/build.gradle) o sin firmar.
    rm -f "$RELEASE_DIR"/app-release.apk "$RELEASE_DIR"/app-release-unsigned.apk "$RELEASE_DIR"/app-release-debugsigned.apk
    "$GRADLE_BIN" assembleRelease "-Pheadset=$HEADSET"
    APK_PATH="$RELEASE_DIR/app-release.apk"
    [ -f "$APK_PATH" ] || APK_PATH="$RELEASE_DIR/app-release-unsigned.apk"
    if [[ "$APK_PATH" == *-unsigned.apk ]]; then
        APKSIGNER_BIN="$(find "$ANDROID_HOME/build-tools" -maxdepth 2 -type f -name apksigner 2>/dev/null | sort -V | tail -n 1 || true)"
        if [ -n "$APKSIGNER_BIN" ] && [ -f "$HOME/.android/debug.keystore" ]; then
            SIGNED_APK="$RELEASE_DIR/app-release-debugsigned.apk"
            cp -f "$APK_PATH" "$SIGNED_APK"
            "$APKSIGNER_BIN" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android --key-pass pass:android "$SIGNED_APK"
            APK_PATH="$SIGNED_APK"
        fi
    fi
else
    "$GRADLE_BIN" assembleDebug "-Pheadset=$HEADSET"
    APK_PATH="$ANDROID_DIR/app/build/outputs/apk/debug/app-debug.apk"
fi

if [ "$HEADSET" != "quest" ]; then
    # Non-Quest builds share Gradle's output names: copy to an unmistakable filename.
    if [ "$HEADSET" = "openxr" ]; then
        NAMED_APK="$ANDROID_DIR/app/build/outputs/apk/snailxr-openxr-experimental.apk"
    else
        NAMED_APK="$ANDROID_DIR/app/build/outputs/apk/snailxr-${HEADSET}.apk"
    fi
    cp -f "$APK_PATH" "$NAMED_APK"
    APK_PATH="$NAMED_APK"
fi

echo "Built APK for $HEADSET: $APK_PATH"

if [ -n "$INSTALL_IP" ]; then
    adb install -r "$APK_PATH"
    CONF_CONTENT="version=1\ncontrol=${INSTALL_IP}:${CONTROL_PORT}\nrealtime=${INSTALL_IP}:${REALTIME_PORT}\nvideo=pcvr-avc-sbs\noptics=headset\n"
    if [ "$PROBES" = "1" ]; then
        CONF_CONTENT="${CONF_CONTENT}debug=probes\n"
    fi
    adb shell "run-as $PACKAGE sh -c 'mkdir -p files && rm -f files/snailxr_m6_endpoints.conf && printf \"$CONF_CONTENT\" > files/snailxr_settings.conf && cat files/snailxr_settings.conf'"
    adb shell am force-stop "$PACKAGE"
    adb shell monkey -p "$PACKAGE" 1 >/dev/null
    echo "Installed and launched $PACKAGE pointing at ${INSTALL_IP}:${CONTROL_PORT}/${REALTIME_PORT}"
fi
