#!/usr/bin/env node
// Every writer of this package's build output goes through here: `build` (generate + compile),
// `build:ts` (compile only) and `generate` (src/generated only). Each takes the build lock and
// removes the desktop freshness stamp before writing anything. See build-guard.cjs.
//
// Usage: node scripts/build.cjs <generate|tsc>...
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

// Windows needs a shell to resolve .cmd shims; the commands and arguments here are fixed.
const steps = {
  generate: ["tsx", ["generate-schema.ts"]],
  tsc: ["tsc", []],
};
const requested = process.argv.slice(2);
if (!requested.length || requested.some((step) => !steps[step])) {
  console.error(`Usage: build.cjs <${Object.keys(steps).join("|")}>...`);
  process.exit(2);
}

acquireLock();
dropStamp();
// Anything this process starts that also goes through here already has the lock.
process.env[HELD_ENV] = "1";

(async () => {
  for (const step of requested) {
    const [command, args] = steps[step];
    const generatedBefore = step === "tsc" ? hashGenerated() : null;
    const result = await runLocked(command, args, {
      shell: process.platform === "win32",
    });
    if (result.status !== 0) process.exit(result.status ?? 1);
    if (generatedBefore !== null && hashGenerated() !== generatedBefore) {
      console.error(
        "src/generated changed while tsc was compiling it, so dist may not match it. " +
          "Re-run the build once nothing else is writing there.",
      );
      process.exit(1);
    }
  }
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
