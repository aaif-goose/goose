# goose-sdk

> **Renamed to [oi-kit](https://pypi.org/project/oi-kit/).** This final
> release still imports as `goose`. To migrate, install `oi-kit` and update
> `import goose` to `import oi_kit`.

Python bindings for the goose Development Kit (GDK).

This package is generated from the Rust `goose-sdk` crate using UniFFI.

## Build a local wheel

From the repository root:

```bash
just --justfile crates/goose-sdk/justfile python-wheel
```

The wheel is written to `crates/goose-sdk/python/dist/`.
