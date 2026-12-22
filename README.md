# workctl · standalone development snapshot

A local CLI and supervisor dashboard for coordinating multiple coding agents in one Git repository. This is an internal starting point. The public name and release are undecided.

## First run

Use a fresh, dedicated directory. The parent directory should also be dedicated to this demo because the current CLI creates sibling checkouts. Use Git, a recent stable Rust toolchain, a native compiler for bundled SQLite and `just` for integration fixtures. Run these commands from this folder. Initialize Git only in your own fresh copy.

```powershell
git init -b main
cargo build --locked -j 2
cargo test --locked -j 2
$ctl = (Resolve-Path ./target/debug/workctl.exe).Path
& $ctl spec-check
& $ctl init
& $ctl add DEMO-1 --segment demo --title "Change a greeting" --scope "demo/greeting.txt"
& $ctl ready --json
& $ctl dashboard --bind 127.0.0.1:4317
```

Open http://127.0.0.1:4317/ locally. Stop the dashboard with Ctrl+C. For macOS or Linux use `./target/debug/workctl`. The legacy scripts expect an installation under the Git common directory. Run the local Cargo binary directly during development.

The read-only demo ends at task readiness. Commit your baseline before claiming a task. Test claims, integration and cleanup only in disposable fixture repositories with unique sibling paths. The starter itself has no project-specific justfile, no installed hooks and no live task state. Validate repository identity before reusing any checkout. Scope checks require explicit invocation or hook wiring and cannot prevent arbitrary filesystem writes.

Read [design](docs/intent/workctl/workctl-design.md) and [specifications](docs/intent/workctl/workctl-specs.md) before changing behavior. The separate WORKCTL-HANDOFF.md in the development packet describes the first assignment.
