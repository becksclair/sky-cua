import { strict as assert } from "node:assert";
import { spawnSync } from "node:child_process";

/** Runs an acceptance script and parses the JSON report it must print even when it fails. */
export function runAcceptanceCli<Report>(
  script: string,
  arguments_: string[],
  timeout = 10_000,
): { status: number | null; report: Report; stderr: string } {
  const result = spawnSync(process.execPath, [script, ...arguments_], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    timeout,
    maxBuffer: 4 * 1024 * 1024,
  });
  const stdout = (result.stdout ?? "").trim();
  assert.notEqual(stdout, "", result.stderr);
  return {
    status: result.status,
    report: JSON.parse(stdout) as Report,
    stderr: result.stderr ?? "",
  };
}
