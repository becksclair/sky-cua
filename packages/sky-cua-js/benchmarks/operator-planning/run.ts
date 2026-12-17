import {
  formatBenchmarkMarkdown,
  runOperatorPlanningBenchmarkSuite
} from "./suite";

const argv = (process as unknown as { argv?: readonly string[] }).argv ?? [];
const args = new Set(argv.slice(2));
const wantJson = args.has("--json");
const wantMarkdown = args.has("--markdown") || !wantJson;

const report = await runOperatorPlanningBenchmarkSuite();

if (wantJson && wantMarkdown) {
  console.log(formatBenchmarkMarkdown(report));
  console.log("\n---JSON---\n");
  console.log(JSON.stringify(report, null, 2));
} else if (wantJson) {
  console.log(JSON.stringify(report, null, 2));
} else {
  console.log(formatBenchmarkMarkdown(report));
}
