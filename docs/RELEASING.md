# Releasing the desktop app

A tag starts `.github/workflows/release.yml`. It builds the Windows installer, signs it, and publishes a GitHub release with `latest.json`. Installed copies look at that file and update themselves.

## Once, before the first release

1. Make a key pair on your own computer, with a password: `npx @tauri-apps/cli@2.12.6 signer generate -w localforge.key`
2. Put the content of `localforge.key.pub` into `crates/desktop/tauri.conf.json` as `pubkey`, in place of the text that starts with `PUBLIC-KEY-GOES-HERE`. Updates are off while that text is there, and the workflow refuses to publish.
3. Add two secrets to the repository: `TAURI_SIGNING_PRIVATE_KEY` with the content of `localforge.key`, and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
4. Keep a copy of the key and the password in a safe place, never in the repository. **Without them, installed copies can never be updated again.** Anyone who has both can ship an update to every user.

## For each release

1. Raise `version` in the main `Cargo.toml`, and the version of `localforge-memory` in `crates/localforge/Cargo.toml`. Run `cargo update --workspace`, commit, and wait until CI is green.
2. Tag that commit with a message. The app shows it as what is new: `git tag -a v0.2.0 -m "Faster start"`
3. Push the tag. The workflow stops if the tag and `Cargo.toml` do not have the same version.

If a release is broken, publish a higher version. Copies that already have the broken one do not go back.

## Try it without publishing

- Build the installer: in `crates/desktop`, `npx @tauri-apps/cli@2.12.6 build`. It ends up in `target/release/bundle/nsis`.
- Make the icons again after a change to `icon.svg`: `sh scripts/icons.sh`

The signature is only for updates. Windows does not know the publisher, so it warns when somebody starts a downloaded installer. A code signing certificate would change that.
