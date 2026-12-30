# Development

See [ARCHITECTURE.md](../ARCHITECTURE.md) for a walkthrough of the design, a guide to [making common changes](../ARCHITECTURE.md#making-common-changes), and an annotated [source file tree](../ARCHITECTURE.md#source-file-tree).

## Running Tests
```bash
cargo test                    # All tests
cargo test scroll::           # Scroll functionality tests
cargo test --release          # Faster execution
```

## Trying Changes in the App

`scripts/tui` runs Chabeau in an invisible terminal against
[chabeau-server](https://github.com/permacommons/chabeau-server), with temporary
settings and without access to other computers. It is meant for coding agents, but works
by hand too:

```bash
scripts/tui start --api anthropic --model claude-opus-5-6
scripts/tui send "think I like trees"
scripts/tui wait       # until the screen stops changing, or for a given text
scripts/tui requests   # what Chabeau sent
scripts/tui clipboard  # what Chabeau copied
scripts/tui attach     # use it yourself; leave with Ctrl+B, D
scripts/tui stop
scripts/tui start --new-user   # start without any provider, like a new user
```

It expects chabeau-server in `../chabeau-server`; set `CHABEAU_SERVER_DIR` if it is
elsewhere. It only runs on Linux, and needs tmux, Node.js, `dbus-run-session`, `gdbus` and
`gnome-keyring-daemon`. See `scripts/tui --help` for all commands.

Two official test tools for MCP are downloaded into `target/mcp` when they are first used:

- `scripts/tui start --mcp stdio` (or `http`) connects Chabeau to a test server that has all
  features of the protocol.
- `scripts/mcp-conformance` checks Chabeau against the MCP specification. It fails if a test
  fails that isn't listed in `scripts/mcp/known-gaps-*.yml`.

## Local Quality Checks
```bash
cargo check
cargo fmt
cargo test
cargo clippy --all-targets -- -D warnings
```

## CI and Release Workflows

The steps for a release are in [RELEASE.md](../RELEASE.md).

- `.github/workflows/ci.yml` runs on pull requests, in the merge queue and on `main`. To check a branch without a pull request, start it by hand: `gh workflow run ci.yml --ref <branch>`. Besides building, testing and checking that builds are reproducible, it has these jobs:
  - `lint`: `cargo fmt --check`, `cargo clippy --all-targets -D warnings`, and a compile check of the Criterion benches, using the Rust version pinned in `LINT_RUST_TOOLCHAIN` so new lints in later releases cannot break unrelated PRs.
  - `msrv`: builds with the `rust-version` declared in `Cargo.toml`.
  - `windows-check`: `cargo check` on Windows with warnings denied, so Windows-only code and dependencies are verified on every PR.
  - `macos-check`: `cargo check` on an Intel Mac, also with warnings denied. It only runs on pull requests, because GitHub often has no Mac free. It can wait for over an hour; if GitHub cancels it, start it again. The nightly and release builds cover Apple Silicon.
  - `audit`: `cargo audit`, failing on RustSec vulnerabilities in dependencies.
- `.github/workflows/clippy-latest.yml` runs the same fmt and clippy checks weekly on the latest stable Rust. When they fail, it opens (or comments on) a tracking issue listing the new lints; fix them and bump `LINT_RUST_TOOLCHAIN` in the same PR. The issue closes automatically on the next passing run.
- `.github/dependabot.yml` opens weekly grouped pull requests for Cargo dependencies (minor and patch updates together, major updates individually) and GitHub Actions.
- `.github/workflows/publish.yml` selects the newest semver tag reachable from `main`, then publishes the matching crates.io release and GitHub Release binaries with SHA-256 checksums, a keyless Sigstore-signed checksum manifest, and a GitHub Release description extracted from the matching `CHANGELOG.md` version section.
- `.github/workflows/nightly.yml` builds Linux/macOS/Windows release binaries on a schedule and updates the moving `Nightly` pre-release with checksummed artifacts and a keyless Sigstore-signed checksum manifest.

## Performance

Performance is measured with optional Criterion benches (release mode):

- Run all of them with `cargo bench --features bench`.
- See [benches/README.md](../benches/README.md) for what they cover and how to add one.
