#!/usr/bin/env bash
# Actual application capture only: no fixtures, service enrollment, or rendered substitutes.
set -euo pipefail
APK=$(realpath "${1:?APK path required}")
OUT=$(realpath -m "${2:?Evidence directory required}")
SDK=${ANDROID_HOME:?Android SDK required}
ADB="$SDK/platform-tools/adb"
EMULATOR="$SDK/emulator/emulator"
APP=org.sarmg.handydesk.preview
ACTIVITY=org.sarmg.nativeclient.smoke.SmokeActivity
SYSTEM_IMAGE=${ANDROID_SYSTEM_IMAGE:-system-images;android-35;google_apis;x86_64}
SERIAL=emulator-5554
mkdir -p "$OUT"
ANDROID_AVD_HOME=$(mktemp -d "${RUNNER_TEMP:-/tmp}/android-avd.XXXXXXXX")
export ANDROID_AVD_HOME
emulator_pid=

run_adb() {
  local seconds=$1
  shift
  timeout --kill-after=3s "${seconds}s" "$ADB" -s "$SERIAL" "$@"
}

finish() {
  result=$?
  run_adb 15 logcat -d > "$OUT/logcat.txt" 2>&1 || true
  run_adb 10 shell dumpsys activity activities > "$OUT/activities.txt" 2>&1 || true
  run_adb 10 shell dumpsys window windows > "$OUT/windows.txt" 2>&1 || true
  printf 'script_exit=%s\nvisual_review=required\n' "$result" > "$OUT/RESULT.txt"
  run_adb 5 emu kill >/dev/null 2>&1 || true
  if [[ -n "$emulator_pid" ]]; then
    kill -KILL "$emulator_pid" 2>/dev/null || true
    wait "$emulator_pid" || true
  fi
  if [[ "$result" != 0 && -f "$OUT/emulator.txt" ]]; then
    tail -n 30 "$OUT/emulator.txt" >&2
  fi
  rm -rf -- "$ANDROID_AVD_HOME"
  exit "$result"
}
trap finish EXIT
{
  printf 'source_commit=%s\nsource_run=%s\nsource_artifact=%s\nsource_zip_sha256=%s\n' \
    "$SOURCE_SHA" "$SOURCE_RUN" "$SOURCE_ARTIFACT" "$SOURCE_ZIP_SHA256"
  printf 'capture=actual-Android-emulator-screen\nexecution=ARM64-APK-via-native-bridge-on-x86_64\n'
  printf 'system_image=%s\ngpu=swiftshader\n' "$SYSTEM_IMAGE"
  printf 'service_enrollment=none\nhost_fixtures=none\nphysical_device=false\n'
  sha256sum "$APK"
  uname -a
  timeout --kill-after=3s 20s "$EMULATOR" -version
} > "$OUT/ENVIRONMENT.txt" 2>&1
printf 'no\n' | timeout --kill-after=3s 60s "$SDK/cmdline-tools/latest/bin/avdmanager" create avd \
  --force --name native-ui-capture --package "$SYSTEM_IMAGE" --device pixel_5 \
  --path "$ANDROID_AVD_HOME/native-ui-capture.avd"
timeout --kill-after=3s 20s "$EMULATOR" -list-avds > "$OUT/avds.txt"
grep -Fxq native-ui-capture "$OUT/avds.txt" || { echo 'The SDK tools did not create the expected AVD' >&2; exit 1; }
timeout --kill-after=3s 20s "$ADB" start-server
"$EMULATOR" -avd native-ui-capture -port 5554 -no-window -no-audio \
  -no-boot-anim -no-snapshot -wipe-data -gpu swiftshader -accel on \
  > "$OUT/emulator.txt" 2>&1 &
emulator_pid=$!
booted=false
boot_deadline=$((SECONDS + 360))
echo 'Waiting for Android to boot'
while (( SECONDS < boot_deadline )); do
  kill -0 "$emulator_pid" || { echo 'Emulator exited before boot' >&2; exit 1; }
  if ready=$(run_adb 4 shell getprop sys.boot_completed 2>/dev/null | tr -d '\r') && [[ "$ready" == 1 ]]; then
    booted=true
    break
  fi
  sleep 3
done
[[ "$booted" == true ]] || { echo 'Emulator did not finish booting within six minutes' >&2; exit 1; }
run_adb 15 shell getprop > "$OUT/device-properties.txt"
abis=$(run_adb 10 shell getprop ro.product.cpu.abilist | tr -d '\r')
bridge=$(run_adb 10 shell getprop ro.dalvik.vm.native.bridge | tr -d '\r')
[[ ",$abis," == *,arm64-v8a,* ]] || { echo "System image cannot execute ARM64 APK: $abis" >&2; exit 1; }
[[ -n "$bridge" && "$bridge" != 0 ]] || { echo 'No active ARM native bridge; cannot claim ARM64 execution' >&2; exit 1; }
printf 'reported_abis=%s\nnative_bridge=%s\n' "$abis" "$bridge" >> "$OUT/ENVIRONMENT.txt"
run_adb 10 shell input keyevent KEYCODE_WAKEUP
run_adb 10 shell wm dismiss-keyguard
run_adb 120 install --abi arm64-v8a "$APK" | tee "$OUT/install.txt"
run_adb 15 shell dumpsys package "$APP" > "$OUT/package.txt"
grep -q 'primaryCpuAbi=arm64-v8a' "$OUT/package.txt"
run_adb 15 logcat -c
run_adb 90 shell am start -W -n "$APP/$ACTIVITY" | tee "$OUT/launch.txt"
grep -q 'Status: ok' "$OUT/launch.txt"
elapsed=0
for delay in 5 10 15; do
  sleep "$delay"
  elapsed=$((elapsed + delay))
  pid=$(run_adb 10 shell pidof "$APP" | tr -d '\r')
  [[ "$pid" =~ ^[0-9]+$ ]] || { echo 'Application is not running' >&2; exit 1; }
  run_adb 15 shell dumpsys activity activities > "$OUT/activity-${elapsed}s.txt"
  grep -E 'mResumedActivity|topResumedActivity' "$OUT/activity-${elapsed}s.txt" | grep -F "$APP/"
  run_adb 15 logcat -d --pid="$pid" > "$OUT/app-${elapsed}s-logcat.txt"
  if grep -Eiq 'FATAL EXCEPTION|Fatal signal|panicked at|Cannot start the management preview|Could not open the management preview|no suitable adapter' "$OUT/app-${elapsed}s-logcat.txt"; then
    echo 'Native application reported a startup/render failure' >&2
    exit 1
  fi
  run_adb 30 exec-out screencap -p > "$OUT/android-home-${elapsed}s.png"
  python3 - "$OUT/android-home-${elapsed}s.png" <<'PY'
import struct, sys
with open(sys.argv[1], 'rb') as f:
    header = f.read(24)
assert header[:8] == b'\x89PNG\r\n\x1a\n' and header[12:16] == b'IHDR', 'Invalid screenshot PNG'
width, height = struct.unpack('>II', header[16:24])
assert width >= 300 and height >= 300, 'Screenshot is too small'
print(f'Actual emulator screenshot: {width}x{height}; visual inspection still required')
PY
done
printf 'capture_result=application-running-screenshots-captured\n' >> "$OUT/ENVIRONMENT.txt"
