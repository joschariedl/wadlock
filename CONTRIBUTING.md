# Contributing to WADlock

Thanks for your interest in WADlock! The project is open source under the MIT license, and contributions are welcome.

The `main` branch is protected and holds released source; `dev` is where maintainers develop and `release` is the staging branch used by the release workflow. You do not need write access to the repository to contribute — fork it, work on a branch in your fork, and open a pull request against `main`.

## Pull request workflow

1. **Fork** [joschariedl/wadlock](https://github.com/joschariedl/wadlock) on GitHub and clone your fork.
2. **Create a topic branch** for your change, for example `fix/keymap-notice` or `feature/...`.
3. **Make a focused change.** Keep pull requests small and consistent with the existing style. Read [`AGENTS.md`](AGENTS.md) first; it documents the architecture and the project invariants.
4. **Update docs** when behaviour, architecture, commands or limitations change (`README.md`, `AGENTS.md`, `docs/DESIGN.md`, `docs/SECURITY.md`).
5. **Run the checks locally:**
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace --locked
   cargo build --release --locked
   ```
   On Windows, also verify `install.ps1` if you changed the installer or shortcuts.
6. **Commit and push** to your fork, then open a pull request against `main`.

## Review and merge rules

`main` is protected by a branch protection rule:

- Pull requests are required before merging, with at least **one approving review** from a maintainer.
- New commits dismiss stale approvals, and the latest push must be approved.
- Conversations must be resolved before merging.
- Force pushes and branch deletion are disabled; history must be linear.

Maintainers can bypass these rules for direct maintenance, while contributors merge through reviewed pull requests. Maintainers develop on `dev`; the manual **Release** workflow on `dev` fast-forwards `release` and creates a draft release for review and publication.

By submitting a contribution, you agree that it is licensed under the project's MIT license.
