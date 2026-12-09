# Releasing agent-bus

## One-time setup

- Create the public GitHub repository `dangtienhung/homebrew-tap`.
- Add repository secrets in `dangtienhung/agent-bus`: `HOMEBREW_TAP_TOKEN`
  (a GitHub PAT with contents write access to the tap repository) and `NPM_TOKEN`
  (an npm automation token with permission to publish the unscoped `agent-bus` package).
- Run `cargo login` with a crates.io publishing token.
- Install the dist version pinned in `dist-workspace.toml`.

## Release

1. Bump the version in `Cargo.toml` and run `cargo check` to update `Cargo.lock`.
2. Move the `CHANGELOG.md` `[Unreleased]` entries under the new version.
3. Run `cargo build`, `cargo test`, `cargo clippy --all-targets -- -D warnings`,
   `dist plan`, and `cargo publish --dry-run`.
4. Commit and push the changes, then run `git tag vX.Y.Z && git push --tags`.
   The generated release workflow builds the macOS/Linux binaries, creates the
   GitHub Release and shell installer, publishes npm, and updates the Homebrew tap.
5. Run `cargo publish` to publish to crates.io; dist does not publish crates.

After changing `dist-workspace.toml`, run `dist generate` and commit the generated
`.github/workflows/release.yml`. Never edit that workflow by hand. Check locally
with `dist generate --check` and `dist plan`.
