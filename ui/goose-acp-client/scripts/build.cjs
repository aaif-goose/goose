#!/usr/bin/env node
// Every writer of this package's build output goes through here: `build` (generate + compile),
// `build:ts` (compile only) and `generate` (src/generated only). Each takes the build lock and
// removes the desktop freshness stamp before writing anything. See build-guard.cjs.
//
// Usage: node scripts/build.cjs <generate|tsc>...
// ui/desktop/scripts/build-goose-acp-client.js, which holds the lock itself, calls runSteps().
const crypto = require("crypto");
const fs = require("fs");
const path = require("path");
const {
  acquireLock,
  dropStamp,
  runLocked,
  HELD_ENV,
} = require("./build-guard.cjs");

const generatedDir = path.join(__dirname, "..", "src", "generated");

// The desktop freshness hash leaves src/generated out (it is output of `generate`), so it cannot
// see a write there between generation and compilation: a `git checkout`, a formatter, or a
// generator run outside the lock. Hash it around tsc instead and fail if it moved, so that build
// leaves no stamp.
function hashGenerated() {
  const hash = crypto.createHash("sha256");
  let names = [];
  try {
    names = fs.readdirSync(generatedDir).sort();
  } catch {
    return "missing";
  }
  for (const name of names) {
    const file = path.join(generatedDir, name);
    if (!fs.statSync(file).isFile()) continue;
    const bytes = fs.readFileSync(file);
    hash.update(`${name.length}:${name}${bytes.length}:`);
    hash.update(bytes);
  }
  return hash.digest("hex");
}

// Each step is node running the tool's own entry point, never a shell or a package-manager shim.
// The lock records the process it starts, so that process has to be the one that writes: with
// cmd.exe -> pnpm -> tsc on Windows, a killed wrapper would leave the compiler running with
// nothing in the lock to say so. Resolved when run, relative to this package.
const packageRoot = path.join(__dirname, "..");
const steps = {
  generate: () => ["--import", "tsx", "generate-schema.ts"],
  tsc: () => [require.resolve("typescript/bin/tsc")],
};

/** Run the named steps in order under the lock, which the caller has taken. Exits on failure. */
async function runSteps(requested) {
  for (const step of requested) {
    const generatedBefore = step === "tsc" ? hashGenerated() : null;
    const result = await runLocked(steps[step](), { cwd: packageRoot });
    if (result.status !== 0) process.exit(result.status ?? 1);
    if (generatedBefore !== null && hashGenerated() !== generatedBefore) {
      console.error(
        "src/generated changed while tsc was compiling it, so dist may not match it. " +
          "Re-run the build once nothing else is writing there.",
      );
      process.exit(1);
    }
  }
}

module.exports = { runSteps };

if (require.main === module) {
  const requested = process.argv.slice(2);
  if (!requested.length || requested.some((step) => !steps[step])) {
    console.error(`Usage: build.cjs <${Object.keys(steps).join("|")}>...`);
    process.exit(2);
  }

  acquireLock();
  dropStamp();
  // Anything this process starts that also goes through here already has the lock.
  process.env[HELD_ENV] = "1";

  runSteps(requested).catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
