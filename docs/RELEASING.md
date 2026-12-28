# Releasing Tamlil

## Continuous builds

[`ci.yml`](../.github/workflows/ci.yml) runs on every push and pull request to `main`:

1. **check** (Linux): Rust unit tests for the Tauri crate and `llama-helper`, TypeScript type-check.
2. **build**: unsigned bundles for macOS (Apple Silicon), Windows and Linux through the shared [`build.yml`](../.github/workflows/build.yml).
3. **publish** (pushes to `main` only): recreates the rolling [`latest`](https://github.com/enpitech/Tamlil/releases/tag/latest) pre-release with every bundle, plus stable-named copies (`Tamlil-macos-arm64.dmg`, `Tamlil-windows-x64-setup.exe`, `Tamlil-windows-x64.msi`, `Tamlil-linux-x64.AppImage`, `Tamlil-linux-x64.deb`) that the README download buttons point to.

The build workflow runs the Tauri CLI directly for CI builds so compiler and bundler errors appear as annotations. Unsigned macOS builds are ad-hoc signed.

### Auto-update from the rolling release

Continuous builds carry the CI run number as a numeric pre-release suffix (`0.5.0-131`), so every push to `main` is newer than the one before and a versioned release (`0.5.0`) is newer than all of them. The publish job writes `latest.json` into the `latest` pre-release, and the app's updater (`plugins.updater.endpoints` in `tauri.conf.json`) reads `releases/download/latest/latest.json` at startup and from Settings.

This only works when the bundles are signed with the real updater key: `latest.json` is written only when the `TAURI_SIGNING_PRIVATE_KEY` secret is set (the step warns otherwise, and the release notes say auto-update is off). Linux AppImages are rebuilt after bundling, so they are not in the manifest yet; macOS and Windows are.

### macOS permissions survive updates only with a stable signature

macOS ties the Screen Recording and microphone grants to the app's code signature. Ad-hoc signed builds (the default when no certificate is configured) all differ, so after every update macOS shows the permission prompt again even though Tamlil is already switched on in System Settings (remove the entry with "−" and allow again, quit Tamlil, and open it again; system audio has its own entry under "System Audio Recording Only"). To stop that, continuous builds sign with the certificate in the `APPLE_CERTIFICATE` secret whenever it exists:

- **Developer ID Application** certificate (paid Apple Developer account): also what releases need for notarisation.
- **Self-signed certificate**, free: on a Mac, Keychain Access → Certificate Assistant → Create a Certificate…, name e.g. `Tamlil`, Identity Type *Self Signed Root*, Certificate Type *Code Signing*. Then in Keychain Access select the certificate (with its private key), File → Export Items… as `.p12` with a password. Gatekeeper still needs right-click → Open on first launch, but the signature is the same on every build, so permissions stick.

Secrets: `APPLE_CERTIFICATE` = `base64 -i tamlil.p12 | pbcopy` (one line), `APPLE_CERTIFICATE_PASSWORD` = the export password, `KEYCHAIN_PASSWORD` = any string. Continuous builds then sign (no notarisation); the first signed build asks for the permissions one last time.

If the private key for the public key in `tauri.conf.json` is lost: run `pnpm tauri signer generate -w ~/.tauri/tamlil.key` locally, put the new public key in `plugins.updater.pubkey`, store the private key as the secret, and tell users of earlier builds to reinstall once.

## Versioned releases

[`release.yml`](../.github/workflows/release.yml) (manual trigger) creates a draft GitHub release named after the version in `frontend/src-tauri/tauri.conf.json`, builds signed macOS and Windows bundles and uploads them with the updater manifest.

Secrets it expects:

| Secret | Purpose |
| --- | --- |
| `TAURI_SIGNING_PRIVATE_KEY` | Updater signatures. The matching public key is in `tauri.conf.json` (`plugins.updater.pubkey`). Without it, CI signs with a throwaway key and the bundles cannot be used as auto-updates. No password is set, so `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` can be omitted. |
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `KEYCHAIN_PASSWORD`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | macOS code signing and notarisation. |
| `SM_HOST`, `SM_API_KEY`, `SM_CLIENT_CERT_FILE_B64`, `SM_CLIENT_CERT_PASSWORD`, `SM_CODE_SIGNING_CERT_SHA1_HASH` | Windows code signing through DigiCert KeyLocker. |

Keep an offline copy of the updater private key. If it is lost, a new key can be generated (`pnpm tauri signer generate`), but installs built with the old key will reject updates signed with the new one and need a manual reinstall.

## Build notes

- The workspace `.cargo/config.toml` disables OpenSSL in the bundled llama.cpp build (`CMAKE_DISABLE_FIND_PACKAGE_OpenSSL`). Without it the `llama-helper` sidecar fails to compile against recent Homebrew OpenSSL; the sidecar never needs HTTPS.
- Model downloads need access to `huggingface.co` and its `cdn-lfs*` hosts.
- Telemetry is removed; nothing phones home.
