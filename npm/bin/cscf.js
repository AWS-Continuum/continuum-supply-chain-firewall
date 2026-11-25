#!/usr/bin/env node
// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

// Runs the executable this package bundles for the current platform.

"use strict";

const { existsSync } = require("node:fs");
const { join } = require("node:path");
const { spawn } = require("node:child_process");

const platform = `${process.platform}-${process.arch}`;
const executable = process.platform === "win32" ? "cscf.exe" : "cscf";
const binary = join(__dirname, "..", "vendor", platform, executable);

if (!existsSync(binary)) {
  console.error(`cscf: this package has no build for ${platform}.`);
  process.exit(1);
}

function couldNotRun(error) {
  console.error(`cscf: could not run ${binary}: ${error.message}`);
  process.exit(1);
}

let child;
try {
  child = spawn(binary, process.argv.slice(2), { stdio: "inherit" });
} catch (error) {
  // spawn() emits only some start-up errors (ENOENT, EACCES and a few more)
  // and throws the others, such as E2BIG.
  couldNotRun(error);
}
// Pass SIGINT and SIGTERM on to cscf, which handles them as when it gets them
// itself; without a handler Node would exit and leave cscf running. Windows
// delivers Ctrl-C to cscf itself, and Node's kill() there would end cscf before
// it cleans up, so Node only waits.
for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => {
    if (process.platform !== "win32") {
      child.kill(signal);
    }
  });
}
child.on("error", couldNotRun);
child.on("exit", (status, signal) => {
  if (signal) {
    process.removeAllListeners(signal);
    process.kill(process.pid, signal);
  }
  process.exit(status ?? 1);
});
