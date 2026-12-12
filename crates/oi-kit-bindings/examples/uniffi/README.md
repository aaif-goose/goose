# UniFFI examples

These examples exercise the in-process oi-kit UniFFI bindings from Python and Kotlin.

## Prerequisites

```bash
source bin/activate-hermit
```

The Python example uses the declarative DeepSeek provider:

```bash
export DEEPSEEK_API_KEY=...
```

The Kotlin/JVM Maven smoke test uses the native OpenAI provider:

```bash
export OPENAI_API_KEY=...
```

## Generate bindings

Regenerate the Python bindings before running the Python example:

```bash
just --justfile crates/oi-kit-bindings/justfile _generate python
```

This writes generated bindings and the debug native library under `crates/oi-kit-bindings/generated/`.

## Python provider example

```bash
DYLD_LIBRARY_PATH=target/debug LD_LIBRARY_PATH=target/debug \
  uv run --script crates/oi-kit-bindings/examples/uniffi/provider.py
```

## Kotlin/JVM Maven smoke test

Build the local Maven artifact and run the downstream smoke test app:

```bash
just --justfile crates/oi-kit-bindings/justfile maven-package
cd crates/oi-kit-bindings/examples/uniffi/kotlin
gradle --no-daemon run
```

Or run the same flow through the oi-kit-bindings justfile:

```bash
just --justfile crates/oi-kit-bindings/justfile kotlin
```

The Kotlin example consumes the local Maven artifact `org.oi-kit:oi-kit` from `mavenLocal()` and imports the generated package namespace `org.oi_kit`.

On newer JDKs, the example enables native access with `--enable-native-access=ALL-UNNAMED` because oi-kit uses JNA to load the bundled native library.

## Android arm64 bindings

Install Android NDK r27 or newer and set `ANDROID_NDK_HOME` to its installation directory. From the repository root, run:

```bash
rustup target add aarch64-linux-android
just --justfile crates/oi-kit-bindings/justfile android-bindings
```

The build targets Android API 26. It stages the generated Kotlin sources in `target/android-bindings/kotlin` and the native library in `target/android-bindings/jniLibs/arm64-v8a`. Add those as source directories of an Android module, together with JNA as an Android AAR (`net.java.dev.jna:jna:5.18.1@aar`) and Kotlin coroutines (`org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2`). `examples/uniffi/android` is a module set up this way.

To check that Kotlin can call into the library on a device, connect an arm64 phone or start an arm64 emulator, set `ANDROID_HOME`, and run:

```bash
just --justfile crates/oi-kit-bindings/justfile android-smoke
```
