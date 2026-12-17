# Contributing

Bug reports and pull requests are welcome. For a new feature, open an issue first so we can agree on the shape before you write it.

## Working on the code

You need Rust (the minimum version is `rust-version` in `Cargo.toml`) and git 2.38 or newer.

```sh
cargo test                                    # unit and end-to-end tests; no network needed
cargo clippy --all-targets -- -D warnings
cargo build && docs/gen-cli.sh                # after changing commands or flags
```

CI runs all three and fails if `docs/CLI.md` is out of date.

## What a change needs

- A test that fails without it. End-to-end tests live in `tests/cli.rs` and run real git against throwaway local repos.
- No breaking change to JSON output without raising `JSON_SCHEMA_VERSION` in `src/out.rs`.
- Commands that change a remote must honour `--dry-run`, usually through `git::run_remote_change`.
- A line in `CHANGELOG.md` if users will notice it.

## Releasing

1. Set `version` in `Cargo.toml`, run `cargo build` to update `Cargo.lock`, and date the entry in `CHANGELOG.md`.
2. Commit, then push a matching tag: `git tag v0.1.0 && git push origin v0.1.0`.

The tag makes `release.yml` build the binaries and installers, create the GitHub release, and publish to crates.io and the Homebrew tap. A crates.io version can be yanked but never replaced, so check that CI is green first. A prerelease tag such as `v0.2.0-rc.1` (with the same version in `Cargo.toml`) builds everything but skips crates.io and Homebrew.

Publishing to crates.io uses [trusted publishing](https://crates.io/docs/trusted-publishing), set up in the crate's settings for the workflow `release.yml`. The Homebrew tap needs the repository secret `HOMEBREW_TAP_TOKEN`, a GitHub token that can write to `sarvesh4396/homebrew-tap`. `release.yml` is generated: edit `dist-workspace.toml` and run `dist generate` instead.

## License

Contributions are dual-licensed under MIT and Apache-2.0, like the rest of the project.
