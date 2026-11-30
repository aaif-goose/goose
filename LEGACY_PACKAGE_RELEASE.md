# Final releases under the old package names

Release from this branch only; do not merge it into `main` or push a `gdk-v*` tag. The old tag workflow would also publish to Maven Central, which is not part of this release. This branch is based on `gdk-v0.1.0-alpha.14` and retains the old APIs, dependencies, and Python import. Existing releases stay available.

## crates.io

From a clean checkout of this branch, with a crates.io credential authorized for all eight old crate names:

```sh
scripts/publish-legacy-packages.sh crates
# After reviewing the dry run, publish in dependency order:
scripts/publish-legacy-packages.sh crates --publish
```

Verify that all eight `0.1.0-alpha.15` releases are visible and that each crate page shows its migration notice. Do not yank the older versions.

## PyPI

Build the `goose-sdk` `0.1.0a15` wheel set for macOS ARM64 and x86-64, Linux x86-64 (manylinux), and Windows x86-64. Use the existing build-only Python wheels workflow on this branch or equivalent build hosts; a local build on one machine does not cover the full matrix. Verify the wheel tags match the bundled native binaries, install each wheel into a clean environment, and call a native binding such as `goose.openai_default_model()`.

Collect only the verified `0.1.0a15` wheels into a fresh directory. With Twine installed, check the wheel set, then publish using a token scoped to `goose-sdk`:

```sh
scripts/publish-legacy-packages.sh pypi /path/to/wheels
scripts/publish-legacy-packages.sh pypi /path/to/wheels --publish
```

The script checks platform tags and package metadata; it does not replace the per-platform native smoke tests. Confirm the new release and the migration notice on PyPI, then archive the project in its settings. Do not delete or yank the previous wheels.
