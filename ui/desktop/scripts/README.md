# Goosey

Put `goosey` in your $PATH if you want to launch via:

```
goosey .
```

This will open goose GUI from any path you specify

# Unregister Deeplink Protocols (macos only)

`unregister-deeplink-protocols.js` is a script to unregister the deeplink protocol used by goose like `goose://`.
This is handy when you want to test deeplinks with the development version of Goose.

# Usage

To unregister the deeplink protocols, run the following command in your terminal:
Then launch Goose again and your deeplinks should work from the latest launched goose application as it is registered on startup.

```bash
node scripts/unregister-deeplink-protocols.js
```

# Building the Goose ACP client

`build-goose-acp-client.js` builds `@aaif/goose-acp-client` (`ui/goose-acp-client`).
Both `postinstall` and `start-gui` call it. It skips unchanged builds by hashing the
ACP schemas, generator, handwritten sources, TypeScript configuration, package
manifest, and workspace lockfile. Generated sources are build outputs and are excluded.

A failed build or an input change during the build leaves no stamp, so the next
launch rebuilds. An unreadable or non-object stamp counts as a miss. The stamp lives in
`ui/goose-acp-client/node_modules/.cache`. A missing `dist/index.js`, or any other output
that a `src` file compiles to (`.js` or `.d.ts`), also triggers a build.

Builds are serialized with a lock in the same directory, held from the freshness check
until the stamp is written. The ACP package's own `build`, `build:ts` and `generate` (and so
`prepack` and the Justfile's `build-acp-client` and `generate-acp-types`) take the same lock and
remove the stamp before writing `src/generated` or `dist`, so building or generating directly
cannot leave an old stamp vouching for new output. Run the generator through `pnpm run generate`,
not `tsx generate-schema.ts`, so it takes the lock. The package's `format` script leaves
`src/generated` alone. Writers that cannot take the lock (a `git checkout`, an editor) are caught
instead: the build hashes `src/generated` before and after `tsc` and fails without a stamp if it
changed.

The lock records the process group of each command its holder starts (on Windows, the direct
child). Each command is `node` running the tool's own entry point (`tsc`, or `tsx` through
`--import`), never a shell or pnpm, so on Windows the recorded child is the compiler itself. A
waiter treats the lock as held while the holder or any process in those groups is alive, so a
compiler that outlives a killed wrapper keeps the lock until it exits. The holder forwards
SIGINT, SIGTERM, SIGHUP and SIGQUIT to those groups, and does not stamp while any of them is still
running. If a child cannot be recorded in the lock, it is stopped and the build fails.

`package`, `make`, and `scripts/build-windows.ps1` always force a rebuild. The input
list is maintained manually, so packaging must not rely on it to detect every change.
A forced build fails if its inputs change while it runs.

To force a development rebuild:

```bash
pnpm run build-goose-acp-client:force
```

`GOOSE_ACP_CLIENT_FORCE_BUILD=1` has the same effect. Use either option if generated
sources or files in `dist` were edited or partially deleted.

# Vite directories

`node_modules/.vite` is Vite's dependency cache and survives client builds.
`vite.renderer.config.mts` excludes `@aaif/goose-acp-client` from `optimizeDeps`, so
Vite reads the client build directly.

The package-root `.vite` directory contains Electron Forge's build output. The Vite
plugin clears it in its `preStart` and `prePackage` hooks, so a separate cleanup step
is unnecessary.
