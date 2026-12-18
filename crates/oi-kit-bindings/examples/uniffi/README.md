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

## Python OAuth device-code example

Lists oi-kit OAuth providers (GitHub Copilot, Kimi Code) without opening a
browser. Live login is opt-in via `GOOSE_OAUTH_PROVIDER`.

```bash
just --justfile crates/oi-kit-bindings/justfile _generate python
DYLD_LIBRARY_PATH=target/debug LD_LIBRARY_PATH=target/debug \
  uv run --script crates/oi-kit-bindings/examples/uniffi/oauth_device_flow.py
```

The host owns UI and token storage. oi-kit returns verification URL + user code,
then host-driven poll results. For GitHub Copilot, poll success is a GitHub
OAuth token — call `exchange_github_copilot_token` before using it as an API
key. PKCE loopback is listed as a grant and is not implemented in this crate.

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
