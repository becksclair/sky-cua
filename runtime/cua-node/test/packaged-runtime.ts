import { existsSync } from "node:fs";
import { resolve } from "node:path";

// An explicit installation is a required test input, even when it is broken.
export const releaseRoot = process.env.SKY_CUA_RELEASE_ROOT;
export const runtimeRoot = releaseRoot === undefined
  ? resolve(import.meta.dir, "../out/linux-x64/cua_node")
  : resolve(releaseRoot);
export const skipRuntime = releaseRoot === undefined && !existsSync(runtimeRoot);
