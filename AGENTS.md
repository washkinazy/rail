# Working on Vantage

Vantage is a Rust Wayland panel. Target Fedora and Niri first. Read README.md
for scope and behavior. Follow Vigil's branch, review, and validation pattern.

- Keep application code here and session startup and personal preferences in
  the dotfiles repository. Preserve unrelated work.
- For the local prototype, use `just install` to install to `~/.local/bin/vantage`.
  Add Fedora RPM and COPR publishing when the suite is ready for packaging.
- Do not select a license or claim compatibility with untested compositors.

## Branch and review workflow

1. Work on a feature branch. Use `codex/` for agent-created branches unless the
   user requests another prefix. Keep fixes on the same branch.
2. Read the affected code and define scope, assumptions, and acceptance checks.
   For substantial changes headed to a PR, assign planning and implementation
   to separate agents where available.
3. Test and review the diff for correctness, security, and maintainability.
   Assign testing and final audit to separate agents where available. Address
   findings and rerun the affected checks.
4. Open a draft PR against `main` with a
   Conventional Commit title, a change summary, and validation results. Mark it
   ready after the required checks pass on the reviewed head. If the base
   advances, update the branch and rerun validation. Confirm the merge and sync
   local `main` before calling the PR complete.

The main ruleset requires the `CI` check. Markdown-only changes run a
lightweight gate and skip builds, tests, and Release Please. Mixed changes
retain normal validation. Owner-authored PRs and Cargo-only Dependabot PRs
can auto-merge after validation. Release Please owns version bumps.

## Architecture and implementation

- Keep compositor, mixer, and tray integrations independent of the GTK layout.
- Support parallel testing with Waybar. Preserve its ownership of the status
  notifier watcher when it is running.
- Treat compositor, D-Bus, and subprocess data as external input. Keep commands
  typed, bound work, and display unavailable data honestly.
- Keep `Cargo.lock` and document native dependencies. Use typed argument lists
  for subprocesses. Keep first-party Rust free of unsafe code unless an
  integration needs a narrowly scoped, reviewed exception with documented
  invariants.

## Validation

Run the checks appropriate to the change once the Rust project exists:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline
cargo build --workspace --locked --offline
cargo doc --workspace --no-deps --locked --offline
```

- Report missing tools, unavailable dependencies, and blocked checks. Run
  `cargo audit --deny unsound --deny yanked` after dependency updates. Keep
  RustSec auditing in CI when the hosted workflow is added.
- Test workspace and output changes in an isolated compositor. Verify tray
  registration and audio against private services or fixtures. Preserve the
  live session's settings during testing.
