This repository contains Chabeau, an open source (CC-0) chatbot TUI for remote API-based access.

## General guidelines

- Follow best practices for Rust development and build/test/release processes.
- Ensure new functionality does not introduce usability, security or accessibility regressions.
- Add unit tests opportunistically.
- Update docs as needed after you've completed the main objective:
  - Put user-facing behavior and usage guidance in `README.md`. Keep it short and about what to do inside the app. Details go in `docs/`: `guide.md` for chatting and keys, `command-line.md` for commands and options, `configuration.md` for `config.toml`, `tools.md` for MCP and built-in tools.
  - Put architecture notes, internal module responsibilities, design rationale, and source file-tree updates in `ARCHITECTURE.md`.
- Always run `cargo test`, `cargo check`, `cargo fmt` and `cargo clippy` after you've completed the main objective.
- Feel free to suggest changes to WISHLIST.md after all these steps have been completed. Thanks for making Chabeau better!
- Do not add bugfix notes to the README. Keep README focused on user-facing features and behavior; document fixes in commit messages.

## Additional style note for agents
- Do not leave breadcrumb comments about past changes (e.g., "removed", "replaced", or historical notes in code). Keep comments focused on current behavior and intent only.

## Trying out the interface
- For changes to the interface or to requests, also try them in the app with `scripts/tui`, which runs Chabeau in an invisible terminal and lets you type, wait for text and read the screen. Run `scripts/tui --help` for the commands.
- It needs a checkout of https://github.com/permacommons/chabeau-server in `../chabeau-server`, or in the folder that `CHABEAU_SERVER_DIR` names. Its README lists the messages that trigger tool calls, thinking, errors and more.
- Use `scripts/tui wait` instead of `sleep`, and `scripts/tui stop` when you are done. For several sessions at once, use `--name`.
- For changes to MCP, `scripts/tui start --mcp stdio` or `--mcp http` connects Chabeau to the official MCP test server. Also run `scripts/mcp-conformance`, which checks our client against the specification. When a gap is closed, remove it from `scripts/mcp/known-gaps-*.yml`. Both need Node.js and download pinned packages into `target/mcp` once.
- It doesn't replace unit tests: cover what you find with a test. It also can't tell you how real providers or other terminals behave.

## Commit summaries
- When asked to draft a commit message, use a conventional commit format. The first line should be 50 characters wide max; subsequent lines 72 characters wide max. Keep it under 5 bullet points. Only summarize uncommitted (staged or working area) changes, not prior versions of those changes (e.g., if you refactored a function, and then refactored it again, only summarize its final state)
- When constructing commit messages via CLI flags, prefer a single `-m` body with newline-separated bullets (or a heredoc) rather than multiple `-m` flags, to avoid extra blank lines between bullets.
- When in interactive mode, present commit summaries to the user in a way that is easy to copy and paste with any formatting (e.g., markdown) intact.
- Do not mention passing tests.

## Releases
- Follow `RELEASE.md` step by step when you prepare a release. If you skip a step, say so before anything is pushed.
- Merging a release branch publishes to crates.io and GitHub, which can't be undone. Leave the merge to the user.

## Performance validations
- When you implement performance-sensitive features (rendering, scrolling, parsing, streaming), validate with Criterion benchmarks in addition to unit tests.
- See `benches/README.md` for what the benches cover and how to add one.
- Prefer deterministic unit tests for performance properties (cache reuse, bounded work). Avoid wall-clock thresholds in `cargo test`; use `cargo bench` to quantify improvements and regressions.
