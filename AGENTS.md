Use `just verify-rust` or workspace nextest for Rust. Tests mutate process-wide state and need separate processes.

Report what live checks actually proved. A successful input request alone cannot establish that the intended window changed. Prefer observed bounds and roles over guessed semantics. Keep private captures, credentials and live payloads out of the repo.

For standalone releases, [reuse proven candidate results](docs/operations/plugin-release.md#reuse-proven-candidate-results) by default. Run every required release check fresh and rerun any coverage whose inputs or behavior you cannot match.
