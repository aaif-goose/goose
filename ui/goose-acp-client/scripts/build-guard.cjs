/**
 * Shared by this package's `build`, `build:ts` and `generate`, and by
 * ui/desktop/scripts/build-goose-acp-client.js, which keeps a freshness stamp for this package's
 * dist. Two things keep that stamp honest:
 *
 *  - one writer at a time (an on-disk lock), so a stamp can never be written while another build is
 *    still writing src/generated or dist;
 *  - every writer removes the stamp before it writes anything, so a build that bypasses the desktop
 *    script (`build`, `prepack`, the Justfile) cannot leave an old stamp vouching for new output.
 *
 * The lock is held until every process the holder started has exited, not just the holder. The
 * holder runs its commands through runLocked(), which on POSIX starts each one in a new process
 * group and records that group in the lock. A waiter treats the lock as live while the holder or
 * any process in a recorded group is alive, so a compiler that outlives a killed wrapper keeps the
 * lock until it can no longer write. Windows has no process groups to signal, so there the direct
 * child is recorded instead. That child must be the process that writes, so runLocked starts node
 * itself on a tool's entry point and never a shell or package-manager shim (cmd.exe -> pnpm -> tsc
 * would leave the compiler outliving the pid in the lock).
 */
const fs = require("fs");
const path = require("path");
const { spawn } = require("child_process");

const cacheDir = path.join(__dirname, "..", "node_modules", ".cache");
const stampPath = path.join(cacheDir, "desktop-build-stamp.json");
const lockDir = path.join(cacheDir, "build.lock");
const staleMutex = path.join(cacheDir, "build.lock.stale");
const ownerFile = path.join(lockDir, "owner.json");
// Set by a lock holder for its children, which then run inside its recorded process groups.
const HELD_ENV = "GOOSE_ACP_CLIENT_BUILD_LOCK_HELD";

const WAIT_MS = 10 * 60 * 1000;
const POLL_MS = 200;
// How long a clean exit waits for stragglers in its groups (such as esbuild's service process)
// before leaving the lock to stale recovery.
const RELEASE_GRACE_MS = 2000;
const useGroups = process.platform !== "win32";

// Our own record, set only while this process holds the lock.
let owner = null;
const running = new Set();

function sleep(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

function signalAlive(target) {
  try {
    process.kill(target, 0);
    return true;
  } catch (error) {
    return error.code === "EPERM";
  }
}

// The fields of a /proc/<pid>/stat line after the command name, from state on: [state, ppid,
// pgrp, ...]. The name is in parentheses and can itself contain spaces and parentheses.
function statFields(line) {
  return line.slice(line.lastIndexOf(")") + 2).split(" ");
}

const exited = (fields) => fields[0] === "Z" || fields[0] === "X";

// A zombie still answers a signal probe but can no longer write, and under a PID 1 that does not
// reap orphans (some containers) it never goes away. So on Linux a probed pid or group counts only
// if it has a member that is not a zombie. Where /proc cannot be read, the probe stands.
function notZombie(target) {
  if (process.platform !== "linux") return true;
  const fieldsOf = (pid) =>
    statFields(fs.readFileSync(`/proc/${pid}/stat`, "utf8"));
  try {
    if (target > 0) return !exited(fieldsOf(target));
    const pids = fs.readdirSync("/proc").filter((entry) => /^\d+$/.test(entry));
    if (!pids.length) return true;
    return pids.some((pid) => {
      try {
        const fields = fieldsOf(pid);
        return Number(fields[2]) === -target && !exited(fields);
      } catch {
        return false; // Exited since the listing.
      }
    });
  } catch {
    return true;
  }
}

const alive = (target) => signalAlive(target) && notZombie(target);

// Processes that could still write: the holder, every process in its groups, its direct children.
function liveMembers(record) {
  const live = [];
  if (Number.isInteger(record.pid) && alive(record.pid))
    live.push(`pid ${record.pid}`);
  for (const group of record.groups ?? []) {
    if (Number.isInteger(group) && alive(-group))
      live.push(`process group ${group}`);
  }
  for (const child of record.children ?? []) {
    if (Number.isInteger(child) && alive(child)) live.push(`pid ${child}`);
  }
  return live;
}

function ownerAlive() {
  let record = null;
  try {
    record = JSON.parse(fs.readFileSync(ownerFile, "utf8"));
  } catch {
    // Missing: the owner has made the directory but not yet written its record.
  }
  if (!record || typeof record !== "object") {
    // Only call a lock without a readable record abandoned once old.
    try {
      return Date.now() - fs.statSync(lockDir).mtimeMs < 30_000;
    } catch {
      return false;
    }
  }
  return liveMembers(record).length > 0;
}

// Written whole and renamed into place, so a waiter never reads a half-written record. On Windows
// the rename can fail for a moment while antivirus or a waiter has owner.json open, so retry those.
function writeOwner() {
  const tmp = `${ownerFile}.${process.pid}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(owner));
  const deadline = Date.now() + 2000;
  for (;;) {
    try {
      fs.renameSync(tmp, ownerFile);
      return;
    } catch (error) {
      const transient = ["EPERM", "EACCES", "EBUSY"].includes(error.code);
      if (!transient || Date.now() > deadline) {
        fs.rmSync(tmp, { force: true });
        throw error;
      }
      sleep(50);
    }
  }
}

// Remove a lock whose owner looks dead. Several waiters can see the same dead owner at once, and
// removing the lock in place would let a slow one delete the lock a faster one has just taken. So
// stale removal is itself serialized: while the stale lock is still in place nobody else can mkdir
// it, and only the holder of this mutex touches it, so the owner re-checked under the mutex is the
// owner that gets removed.
function removeStale() {
  try {
    fs.mkdirSync(staleMutex);
  } catch (error) {
    if (error.code !== "EEXIST") throw error;
    // A remover that died mid-removal leaves the mutex behind; the work under it takes microseconds.
    try {
      if (Date.now() - fs.statSync(staleMutex).mtimeMs > 10_000) {
        fs.rmSync(staleMutex, { recursive: true, force: true });
      }
    } catch {
      // Gone already.
    }
    return;
  }
  try {
    // The lock must still exist: if it was already removed and retaken, "no owner" would read as dead.
    if (fs.existsSync(lockDir) && !ownerAlive()) {
      fs.rmSync(lockDir, { recursive: true, force: true });
    }
  } finally {
    fs.rmSync(staleMutex, { recursive: true, force: true });
  }
}

/**
 * Wait briefly for everything this holder started to exit. Returns the processes still alive, or
 * an empty list once none can write any more. Not holding the lock (a child of a holder) returns
 * empty: the holder does the waiting.
 */
function waitForChildren() {
  if (!owner) return [];
  const others = { ...owner, pid: null };
  const deadline = Date.now() + RELEASE_GRACE_MS;
  let live = liveMembers(others);
  while (live.length && Date.now() < deadline) {
    sleep(50);
    live = liveMembers(others);
  }
  return live;
}

// Runs on exit. A process we started that is still alive may still write, so in that case the lock
// stays, and waiters reclaim it through removeStale() once those processes are gone.
function release() {
  if (!owner) return;
  const live = waitForChildren();
  if (live.length) {
    console.error(
      `goose ACP client build lock kept until ${live.join(", ")} exits (${lockDir})`,
    );
    return;
  }
  fs.rmSync(lockDir, { recursive: true, force: true });
}

// Forward a signal to everything we started, which on POSIX is no longer in the terminal's
// foreground group. That is every recorded group, not just the children still running, since a
// group outlives its leader while any member is alive. Exit once nothing is running; otherwise
// runLocked's caller exits when its child stops.
function forward(signal) {
  const targets = useGroups
    ? (owner?.groups ?? []).map((group) => () => process.kill(-group, signal))
    : [...running].map((child) => () => child.kill(signal));
  for (const send of targets) {
    try {
      send();
    } catch {
      // Already gone.
    }
  }
  if (!running.size) process.exit(1);
}

/** Take the build lock and release it when this process exits. No-op if the parent holds it. */
function acquireLock() {
  if (process.env[HELD_ENV] === "1") return;
  fs.mkdirSync(cacheDir, { recursive: true });
  const deadline = Date.now() + WAIT_MS;
  for (let announced = false; ;) {
    try {
      fs.mkdirSync(lockDir);
      break;
    } catch (error) {
      if (error.code !== "EEXIST") throw error;
    }
    if (!ownerAlive()) {
      removeStale();
      continue;
    }
    if (Date.now() > deadline) {
      throw new Error(
        `Timed out waiting for another goose ACP client build (lock: ${lockDir})`,
      );
    }
    if (!announced) {
      console.log("Waiting for another goose ACP client build to finish ...");
      announced = true;
    }
    sleep(POLL_MS);
  }
  owner = { pid: process.pid, groups: [], children: [] };
  writeOwner();
  process.on("exit", release);
  const signals = ["SIGINT", "SIGTERM", "SIGHUP"];
  if (useGroups) signals.push("SIGQUIT");
  for (const signal of signals) process.on(signal, () => forward(signal));
}

/**
 * Run `node <args>`, which writes build output, and resolve with { status, signal } when it exits.
 * The lock holder starts it in its own process group and records it before it can write; a
 * child of the holder runs it normally, inside a group the holder has already recorded.
 */
function runLocked(args, options = {}) {
  return new Promise((resolve, reject) => {
    const ownGroup = owner !== null && useGroups;
    const child = spawn(process.execPath, args, {
      // A new group has no terminal to read from, and nothing here reads stdin.
      stdio: ["ignore", "inherit", "inherit"],
      ...options,
      detached: ownGroup,
    });
    let recordError = null;
    child.once("error", (error) => {
      running.delete(child);
      reject(error);
    });
    if (child.pid === undefined) return;
    // Track the child before recording it, so a failed record still leaves it waited for.
    running.add(child);
    child.once("exit", (status, signal) => {
      running.delete(child);
      if (recordError) reject(recordError);
      else resolve({ status, signal });
    });
    if (owner) {
      (ownGroup ? owner.groups : owner.children).push(child.pid);
      try {
        writeOwner();
      } catch (error) {
        // Waiters cannot see this child, so it must not write: stop it and fail once it has exited.
        recordError = error;
        try {
          if (ownGroup) process.kill(-child.pid, "SIGKILL");
          else child.kill("SIGKILL");
        } catch {
          // Already gone.
        }
      }
    }
  });
}

function dropStamp() {
  fs.rmSync(stampPath, { force: true });
}

module.exports = {
  acquireLock,
  dropStamp,
  runLocked,
  waitForChildren,
  stampPath,
  HELD_ENV,
};
