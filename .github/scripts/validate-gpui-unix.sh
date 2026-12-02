#!/usr/bin/env bash
set -euo pipefail
[[ $# == 4 ]] || { echo 'Usage: validate-gpui-unix.sh TARGET APP_FEATURES CORE_FEATURES lint|tests|app' >&2; exit 2; }
target=$1
features=$2
core_features=$3
manifest=apps/desktop/Cargo.toml

test_passed() {
    grep -Fxq "test $2 ... ok" "$1" || { echo "Required test did not pass: $2" >&2; return 1; }
}

check_codec_only() {
    cargo check --locked -p scrap --lib --no-default-features --target "$target"
    cargo tree --locked -p scrap --no-default-features --target "$target" -e normal,build --prefix none
}

case $4 in
    lint)
        cargo fmt --manifest-path "$manifest" -- --check
        if [[ $target != aarch64-apple-darwin ]]; then
            check_codec_only
        fi
        cargo clippy --locked --no-deps --manifest-path "$manifest" --no-default-features --features "$features" --target "$target" --all-targets -- -D warnings
        if [[ $target == aarch64-apple-darwin ]]; then
            quartz_tests=$(cargo test --locked -p scrap --lib --no-default-features --features capture --target "$target" quartz:: -- --nocapture 2>&1) || { printf '%s\n' "$quartz_tests"; exit 1; }
            printf '%s\n' "$quartz_tests"
            grep -Eq '^test result: ok\. 4 passed; 0 failed;' <<< "$quartz_tests" || { echo 'Quartz display and frame tests did not all run' >&2; exit 1; }
        fi
        exit 0
        ;;
    app)
        if [[ $target == aarch64-apple-darwin ]]; then
            check_codec_only
        fi
        cargo build --locked --release --manifest-path "$manifest" --no-default-features --features "$features" --bin handy-desk --target "$target"
        python3 .github/scripts/test-gpui-unix-cli.py "${CARGO_TARGET_DIR:?}/$target/release/handy-desk"
        exit 0
        ;;
    tests) ;;
    *) echo 'Expected lint, tests or app' >&2; exit 2 ;;
esac
test_logs=$(mktemp -d)
trap 'rm -rf -- "$test_logs"' EXIT
desktop_tests="$test_logs/desktop.log"
cargo test --locked --manifest-path "$manifest" --no-default-features --features "$features" --target "$target" 2>&1 | tee "$desktop_tests"
test_passed "$desktop_tests" input::tests::clicks_position_the_host_pointer_without_duplicating_drag_events
test_passed "$desktop_tests" input::tests::scroll_position_matches_pointer_coordinates_and_keeps_delta
cargo test --locked -p native-ui --target "$target"
if [[ $target == x86_64-unknown-linux-gnu ]]; then
    pipewire_tests=$(cargo test --locked -p scrap --lib --no-default-features --features wayland --target "$target" pixel_layout_tests:: 2>&1) || { printf '%s\n' "$pipewire_tests"; exit 1; }
    printf '%s\n' "$pipewire_tests"
    grep -Eq '^test result: ok\. 2 passed; 0 failed;' <<< "$pipewire_tests" || { echo 'PipeWire frame layout regressions did not both run' >&2; exit 1; }
fi

# Reuse Cargo's dynamic library environment when collecting a failure backtrace.
core_command=(cargo test --locked --manifest-path Cargo.toml --lib --no-default-features --features "$core_features" --target "$target")
core_tests="${NATIVE_CORE_TEST_LOG:-"$test_logs/core.log"}"
core_exit=0
RUST_BACKTRACE=1 "${core_command[@]}" 2>&1 | tee "$core_tests" || core_exit=$?
if (( core_exit != 0 )); then
    if [[ $target == x86_64-unknown-linux-gnu ]] && command -v gdb >/dev/null; then
        native_gdb_commands="$test_logs/diagnose.gdb"
        cat > "$native_gdb_commands" <<'GDB'
set disable-randomization off
set print thread-events off
set detach-on-fork on
run
thread apply all bt
quit
GDB
        timeout --preserve-status --kill-after=10s 10m env RUST_BACKTRACE=1 \
            CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="gdb -nx -batch --return-child-result -x $native_gdb_commands --args" \
            "${core_command[@]}" -- --nocapture || true
    fi
    exit "$core_exit"
fi
for test in mixed_modifier_owners_release_only_the_last_owner \
    queued_revocation_disconnect_and_reconnect_have_balanced_edges \
    timeout_and_forced_reset_do_not_leave_stale_owners_or_repeat_commands; do
    test_passed "$core_tests" "server::input_service::modifier_keys::tests::$test"
done
test_passed "$core_tests" management::sunshine_session::tests::admission_caps_pending_connections_and_evicts_only_the_oldest
test_passed "$core_tests" gpui_session::connection::tests::connected_without_video_still_reports_a_failed_address
if [[ $target == x86_64-unknown-linux-gnu ]]; then
    test_passed "$core_tests" platform::linux::pulse_sources::tests::default_input_uses_the_recording_source
fi
decode_tests=$(cargo test --locked -p hardware-video-codecs --lib --target "$target" ffmpeg_ram:: -- --nocapture 2>&1) || { printf '%s\n' "$decode_tests"; exit 1; }
printf '%s\n' "$decode_tests"
grep -Eq '^test result: ok\. 8 passed; 0 failed;' <<< "$decode_tests" || { echo 'Native RAM codec tests did not run all eight tests' >&2; exit 1; }
mux_test=$(cargo test --locked -p hardware-video-codecs --lib --target "$target" mux::tests::writes_and_finalizes_an_mp4_only_once 2>&1) || { printf '%s\n' "$mux_test"; exit 1; }
printf '%s\n' "$mux_test"
grep -Eq '^test result: ok\. 1 passed; 0 failed;' <<< "$mux_test" || { echo 'Native MP4 mux test did not run' >&2; exit 1; }
if [[ $target == aarch64-apple-darwin ]]; then
    test_passed "$core_tests" client::audio_state_tests::playback_sessions_shrink_backlogs_independently
    if [[ ,$core_features, == *,gpui-host,* ]]; then
        test_passed "$core_tests" virtual_display_manager::tests::accepts_a_temporary_custom_display_and_removal
        test_passed "$core_tests" virtual_display_manager::tests::rejects_persistent_or_unbounded_display_operations
    fi
fi
parse_tests=$(cargo test --locked -p enigo --lib --target "$target" dsl::tests::parse_error_display_describes_the_invalid_input 2>&1) || { printf '%s\n' "$parse_tests"; exit 1; }
printf '%s\n' "$parse_tests"
grep -Eq '^test result: ok\. 1 passed; 0 failed;' <<< "$parse_tests" || { echo 'Enigo parse error regression did not run' >&2; exit 1; }
cargo test --locked -p native-management --target "$target"
cargo test --locked -p hbb_common --lib --target "$target" tcp::tests
cargo test --locked -p scrap --lib --target "$target" codec::rate_control::tests::
streaming_tests=$(cargo test --locked -p scrap --lib --target "$target" codec::streaming_tests:: 2>&1) || { printf '%s\n' "$streaming_tests"; exit 1; }
printf '%s\n' "$streaming_tests"
grep -Eq '^test result: ok\. 3 passed; 0 failed;' <<< "$streaming_tests" || { echo 'Software codec streaming regressions did not all run' >&2; exit 1; }
limit_tests=$(cargo test --locked -p scrap --lib --target "$target" codec::bitrate_limit_tests:: 2>&1) || { printf '%s\n' "$limit_tests"; exit 1; }
printf '%s\n' "$limit_tests"
grep -Eq '^test result: ok\. [1-9][0-9]* passed;' <<< "$limit_tests" || { echo 'No passing explicit bitrate tests' >&2; exit 1; }
if [[ $target == x86_64-unknown-linux-gnu ]]; then
    plane_tests=$(cargo test --locked -p scrap --lib --features hwcodec --target "$target" nv12_conversion_tests:: 2>&1) || { printf '%s\n' "$plane_tests"; exit 1; }
    printf '%s\n' "$plane_tests"
    grep -Eq '^test result: ok\. 1 passed; 0 failed;' <<< "$plane_tests" || { echo 'Linux RAM codec conversion regression did not run' >&2; exit 1; }
    compression_tests=$(cargo test --locked -p hbb_common --lib --target "$target" compress::tests:: 2>&1) || { printf '%s\n' "$compression_tests"; exit 1; }
    printf '%s\n' "$compression_tests"
    grep -Eq '^test result: ok\. 3 passed; 0 failed;' <<< "$compression_tests" || { echo 'Compression regressions did not pass all three tests' >&2; exit 1; }
    conversion_tests=$(cargo test --locked -p scrap --lib --target "$target" common::convert::tests:: 2>&1) || { printf '%s\n' "$conversion_tests"; exit 1; }
    printf '%s\n' "$conversion_tests"
    grep -Eq '^test result: ok\. 1 passed; 0 failed;' <<< "$conversion_tests" || { echo 'RGBA conversion regression did not run' >&2; exit 1; }
    # Select only the excluded dependency package while reusing the root lockfile.
    for filter in upload_staging_ swizzle_upload_data; do
        output=$(cargo test --locked --manifest-path vendor/gpui/Cargo.toml -p gpui_wgpu --lib --target "$target" "$filter" 2>&1) || { printf '%s\n' "$output"; exit 1; }
        printf '%s\n' "$output"
        grep -Eq '^test result: ok\. [1-9][0-9]* passed;' <<< "$output" || { echo "No passing upload tests: $filter" >&2; exit 1; }
    done
fi
