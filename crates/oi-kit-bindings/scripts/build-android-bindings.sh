#!/usr/bin/env bash
set -euo pipefail

ndk_home="${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to the Android NDK installation}"
target=aarch64-linux-android
api=26
target_dir="${CARGO_TARGET_DIR:-$PWD/target}"
output_dir="$target_dir/android-bindings"

case "$(uname -s)" in
  Darwin) host_tag=darwin-x86_64 ;;
  Linux) host_tag=linux-x86_64 ;;
  *) echo 'Android bindings builds support macOS and Linux hosts' >&2; exit 1 ;;
esac

toolchain="$ndk_home/toolchains/llvm/prebuilt/$host_tag/bin"
compiler="$toolchain/$target$api-clang"
if [[ ! -x "$compiler" ]]; then
  echo "Android NDK compiler not found: $compiler" >&2
  exit 1
fi

if ! grep -Fxq "$target" <<< "$(rustup target list --installed)"; then
  echo "Install the Rust standard library with: rustup target add $target" >&2
  exit 1
fi

CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$compiler" \
CC_aarch64_linux_android="$compiler" \
AR_aarch64_linux_android="$toolchain/llvm-ar" \
  cargo rustc --locked --target-dir "$target_dir" --target "$target" \
    -p oi-kit-bindings --features uniffi --lib --crate-type cdylib \
    -- -C link-arg=-Wl,-z,max-page-size=16384

native_lib="$target_dir/$target/debug/liboi_kit_bindings.so"
rm -rf "$output_dir"
mkdir -p "$output_dir/kotlin" "$output_dir/jniLibs/arm64-v8a"

cargo run --locked --target-dir "$target_dir" -p oi-kit-bindings --features uniffi \
  --bin oi-kit-uniffi-bindgen -- generate --library "$native_lib" \
  --config crates/oi-kit-bindings/uniffi.toml --language kotlin --no-format \
  --out-dir "$output_dir/kotlin"

# NativeLibraryLoader unpacks a desktop library from the jar; on Android JNA loads from jniLibs.
rsync -a --exclude NativeLibraryLoader.kt \
  crates/oi-kit-bindings/maven/src/support/kotlin/ "$output_dir/kotlin/"

"$toolchain/llvm-strip" -o "$output_dir/jniLibs/arm64-v8a/liboi_kit_bindings.so" "$native_lib"
echo "Android bindings: $output_dir"
