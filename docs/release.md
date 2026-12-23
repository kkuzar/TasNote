# Release TasNote

The primary release is a DMG that is signed with Developer ID and notarized by Apple.
The Mac App Store is a second track. It does not block a release.

Bundle ID: `fi.kuzar.noterized.tasnote`. Team ID: `B6NTZ99L69`. Minimum macOS: 13. The build is for Apple silicon (arm64).

## Build locally

```bash
scripts/build-app.sh --release          # makes dist/TasNote.app
scripts/sign-notarize.sh --skip-notarize  # signs and makes dist/TasNote-<version>.dmg for a local test
```

Do not distribute a DMG that you did not notarize.

## Sign and notarize

1. Store the notary credentials one time:
   ```bash
   xcrun notarytool store-credentials tasnote-notary --key <AuthKey.p8> --key-id <KEY_ID> --issuer <ISSUER_ID>
   ```
2. Run:
   ```bash
   scripts/build-app.sh --release
   NOTARY_KEYCHAIN_PROFILE=tasnote-notary scripts/sign-notarize.sh
   ```

If Apple rejects the file, the script prints the notary log.

## Release with GitHub Actions

1. Set the version in `src/Cargo.toml`. Update `Cargo.lock`. Commit.
2. Push the tag `v<version>`. The tag must agree with the version.
3. The `Release` workflow runs on the runner `studio` and attaches the DMG to the GitHub Release.

A manual run (`workflow_dispatch`) makes a draft release. The workflow does not run the tests. Make sure that `CI` passed on the same commit.

### Repository secrets

| Secret | Content |
|---|---|
| `DEVELOPER_ID_P12_BASE64` | The Developer ID Application certificate and private key (`.p12`), in base64 |
| `DEVELOPER_ID_P12_PASSWORD` | The password of the `.p12` file |
| `KEYCHAIN_PASSWORD` | A random value. It protects the temporary keychain |
| `APP_STORE_CONNECT_API_KEY` | The API key file (`.p8`), in base64 |
| `APP_STORE_CONNECT_API_KEY_ID` | The Key ID |
| `APP_STORE_CONNECT_API_ISSUER_ID` | The Issuer ID |
| `SPARKLE_ED_PRIVATE_KEY` | The Sparkle EdDSA private key: `generate_keys --account tasnote -x <file>`, then the file contents |

To set a file secret: `base64 -i <file> | gh secret set <NAME> -R kkuzar/TasNote`.

## Mac App Store track

```bash
scripts/build-app.sh --release
STORE_PROFILE_PATH=<file.provisionprofile> scripts/package-store.sh            # makes dist/TasNote.pkg
ASC_KEY_ID=<id> ASC_ISSUER_ID=<id> ASC_KEY_PATH=<AuthKey.p8> \
  STORE_PROFILE_PATH=<file.provisionprofile> scripts/package-store.sh --validate
```

The store app uses the App Sandbox. The script does not upload the package.

Set `BUILD_NUMBER` to a higher value for each upload: `BUILD_NUMBER=2 scripts/build-app.sh --release`.

## What the owner must get from Apple

- [ ] Register the bundle ID `fi.kuzar.noterized.tasnote` (developer.apple.com, Identifiers).
- [ ] Make the app record in App Store Connect (platform macOS).
- [ ] Make a **Mac App Store Connect** provisioning profile for this bundle ID. Use the Mac App Distribution certificate.
- [ ] Copy the **Issuer ID** (App Store Connect, Users and Access, Integrations).
- [ ] Make a new **Developer ID Application** certificate. The current one expires on 2027-02-01. Then export the new `.p12` and update the two `DEVELOPER_ID_*` secrets. Signed and timestamped releases continue to open after the date.

Also necessary for the store: an app icon in `platform/macos/AppIcon.icns`.

## Updates (Sparkle)

The Developer ID build updates itself with Sparkle 2.9.0 (`scripts/lib.sh` pins it and checks its SHA-256).
The App Store build has no Sparkle: `scripts/package-store.sh` removes it.

- Feed: `SUFeedURL` = `https://tasnote.com/appcast.xml`. Downloads: `https://tasnote.com/releases/TasNote-<version>.dmg`.
- Key: the EdDSA private key is in the login keychain, account `tasnote`. The public key is `SUPublicEDKey` in `platform/macos/Info.plist.in`. If the private key is lost, installed apps cannot accept updates.
- `CFBundleVersion` is the version (`0.1.1`). Sparkle compares it, so each release must have a larger version.

To release an update:

1. Run `scripts/build-app.sh --release`, then `NOTARY_KEYCHAIN_PROFILE=tasnote-notary scripts/sign-notarize.sh`.
2. Run `APPCAST_PREVIOUS=<current appcast.xml from the website> scripts/make-appcast.sh`. It writes `dist/appcast.xml` and checks it.
3. Upload the DMG to `https://tasnote.com/releases/`, then upload `dist/appcast.xml`. Upload the DMG first: an appcast must not point at a missing file.

The release workflow does steps 1 and 2 and attaches `appcast.xml` to the GitHub Release.
