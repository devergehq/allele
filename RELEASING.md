# Releasing Allele

This document describes how Allele is versioned and how a release is cut. It is
the process reference for maintainers; end users just download from the
[Releases page](https://github.com/devergehq/allele/releases).

## Versioning

Allele follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html) on a
pre-1.0 `0.MINOR.PATCH` line while the project is in alpha:

- **`MINOR`** (e.g. `0.1.0 → 0.2.0`) — a batch of features; may include breaking
  changes to state files, config, or behaviour. This is the normal release bump today.
- **`PATCH`** (e.g. `0.2.0 → 0.2.1`) — bug-fix-only releases off a `MINOR` line.
- Tags are prefixed with `v` (e.g. `v0.2.0`).

`0.x` releases are published as **pre-releases** on GitHub (the release workflow marks
them so automatically). We move to `1.0.0` only when the project is considered
generally usable and the public API/behaviour is stable enough to promise compatibility.

## Cadence

Alpha cadence is **batch-driven, not calendar-driven**: cut a release when a
meaningful group of PRs has landed on `master` and the build is in a coherent,
runnable state. There is no fixed schedule. Prefer more frequent, smaller releases
over rare, giant ones so the auto-generated notes stay readable.

## Cutting a release (normal path)

> **Shortcut:** [`script/cut-release.sh`](script/cut-release.sh) automates steps 2-4 —
> it bumps all three version files, rolls `CHANGELOG.md`'s `[Unreleased]` into a dated
> section (merging the duplicate `### Added` / `### Fixed` headings that accumulate on
> master), refreshes the compare links, and commits.
>
> ```sh
> ./script/cut-release.sh minor --dry-run   # show the diff, change nothing
> ./script/cut-release.sh minor --pr        # push a branch and open the prep PR
>                                            # (from master it creates chore/release-X.Y.Z)
> ./script/cut-release.sh minor --tag       # on master: commit, tag, push
> ```
>
> Every refusal happens before any file is edited. It refuses to run on a dirty tree, on a `master` out of sync with `origin`, when the
> tag already exists, or when `[Unreleased]` is empty, and `--tag` re-checks the
> invariant below before tagging. The manual steps remain the reference for what it does.

> **Invariant:** the commit a release tag points at must have its `Cargo.toml`
> `version` equal to the tag without the `v` (e.g. tag `v0.2.0` → `version = "0.2.0"`).
> The version bump and the tag therefore live on the **same commit** — never bump
> `master` to a version ahead of the latest release "in advance". Between releases,
> `master` carries the last released version. (`Cargo.toml` drives the binary's own
> `--version`; the workflow only stamps the `.app` bundle, so the source must be right
> at the tagged commit.)

1. **Confirm `master` is releasable** — all intended PRs merged and the tree coherent.
2. **Create a release-prep commit** (a tiny PR, or the last commit before tagging) that
   sets the version to `X.Y.Z` in **all three** places and updates the changelog:
   - [`Cargo.toml`](Cargo.toml) → `version = "X.Y.Z"`.
   - [`Cargo.lock`](Cargo.lock) → the `[[package]] name = "allele"` entry's
     `version = "X.Y.Z"` (edit it directly, or run `cargo build` once to let cargo sync
     the lockfile). Easy to forget — the tagged commit is inconsistent without it.
   - [`resources/Info.plist`](resources/Info.plist) → `CFBundleShortVersionString` = `X.Y.Z`.
   - [`CHANGELOG.md`](CHANGELOG.md) → move the `## [Unreleased]` items into a new
     `## [X.Y.Z] - YYYY-MM-DD` section and refresh the compare/tag links at the bottom.
3. **Merge the prep commit to `master`.**
4. **Tag that commit and push** — this is the trigger:
   ```sh
   git checkout master && git pull
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```
5. **Everything after the tag push is automatic — do not do it by hand.**
   [`release.yml`](.github/workflows/release.yml) builds the `.app`, signs it with
   Developer ID and notarises it (or ad-hoc signs it if the signing secrets are absent —
   see [Signing & notarization](#signing--notarization)), zips it as
   `Allele-vX.Y.Z-macos.zip` with a matching `.sha256`, and creates the GitHub
   **pre-release** with auto-generated notes. For an ad-hoc build only, it also prepends
   the first-launch instructions from
   [`.github/RELEASE_INSTALL.md`](.github/RELEASE_INSTALL.md).
6. **Verify:** the Actions → Release run is green, the release exists, and the zip and
   its `.sha256` are attached. Optionally paste curated `CHANGELOG.md` highlights above the auto PR list.

## Cutting a release from an arbitrary commit (manual path)

Because the release workflow reads its own definition from the ref it runs on, a tag
placed on a commit *older than the workflow* won't trigger it. To build any commit —
including historical ones — use the manual dispatch, which runs the workflow from
`master` but checks out the commit you name:

1. GitHub → **Actions → Release → Run workflow**.
2. Inputs:
   - **tag** — the tag to create, e.g. `v0.1.0`.
   - **ref** — the commit SHA / branch / tag to build, e.g. `8f7e2be`. Leave blank to
     build the tag itself.
   - **prerelease** — leave `true` for `0.x`.
3. The workflow builds that ref, creates the tag pointing at it, and publishes the release.

Equivalent CLI:
```sh
gh workflow run release.yml -f tag=v0.1.0 -f ref=8f7e2be -f prerelease=true
```

## Signing & notarization

The **Code-sign** step in [`release.yml`](.github/workflows/release.yml) picks one of two
paths, depending on whether the `MACOS_CERT_P12` secret is set:

| | Developer ID (secrets set) | Ad-hoc (no `MACOS_CERT_P12`) |
|---|---|---|
| Signature | `Developer ID Application`, `--options runtime --timestamp`, from a temporary keychain | `codesign --sign -` |
| Notarise + staple | `notarytool submit --wait` → `stapler staple` → `spctl --assess` | Skipped |
| First launch | Double-click, no prompt | One-time Gatekeeper prompt |
| Release notes | Generated notes only | [`.github/RELEASE_INSTALL.md`](.github/RELEASE_INSTALL.md) workaround prepended |
| Assets | `Allele-vX.Y.Z-macos.zip` + `.zip.sha256` | Same |

The ad-hoc path is the fallback that keeps releases working before the certificate exists,
and it logs a warning. If `MACOS_CERT_P12` is set but any other secret below is missing,
the run **fails** rather than publishing a half-signed build. The bundle has no
entitlements: Allele isn't sandboxed and uses no JIT, and the hardened runtime applies
only to Allele's own process, not to the shells and `claude` processes it starts.

### Secrets

Repo → Settings → Secrets and variables → Actions. Workflows triggered from forks never
receive them.

| Secret | Holds | Source |
|---|---|---|
| `MACOS_CERT_P12` | The Developer ID Application `.p12` (cert + private key), **base64** | Keychain Access → export |
| `MACOS_CERT_PASSWORD` | The `.p12` export password | Chosen at export |
| `APPLE_TEAM_ID` | 10-character Team ID; the signed bundle's `TeamIdentifier` must match it | developer.apple.com → Membership |
| `ASC_KEY_P8` | App Store Connect API key `AuthKey_XXXX.p8`, **base64** | App Store Connect → Users and Access → Integrations → Team Keys (role *Developer*) |
| `ASC_KEY_ID` | That key's Key ID | Same page |
| `ASC_ISSUER_ID` | The Issuer ID (a UUID) | Same page |

Keep the `.p12`, its password and the `.p8` in 1Password. Apple lets you download the
`.p8` only once, and only the Account Holder can create Developer ID certificates. Set
the secrets from the terminal. A `gh secret set` without a pipe prompts for the value,
so nothing lands in shell history. The commands call macOS's own `/usr/bin/base64`
because Homebrew's `base64`, if it comes first on `PATH`, rejects `-i`; the pipe then
hands `gh secret set` nothing, and it saves an empty secret without complaint:

```sh
/usr/bin/base64 -i DeveloperID.p12 | gh secret set MACOS_CERT_P12 -R devergehq/allele
gh secret set MACOS_CERT_PASSWORD -R devergehq/allele
gh secret set APPLE_TEAM_ID       -R devergehq/allele
/usr/bin/base64 -i AuthKey_XXXX.p8 | gh secret set ASC_KEY_P8 -R devergehq/allele
gh secret set ASC_KEY_ID          -R devergehq/allele
gh secret set ASC_ISSUER_ID       -R devergehq/allele
```

### Expiry and rotation

- **The Developer ID certificate is valid for 5 years.** Note its expiry date (Keychain
  Access → the certificate → *Expires*) in 1Password and on the calendar. Builds signed
  and notarised before expiry **keep opening afterwards**, because each signature carries
  a secure timestamp. Only *new* releases need a valid certificate.
- **Rotating the certificate** (before expiry, or at once if the private key leaks):
  create a new Developer ID Application certificate from a fresh CSR, export the new
  `.p12`, then update `MACOS_CERT_P12` and `MACOS_CERT_PASSWORD`. The Team ID doesn't
  change. Revoke the old certificate **only if it was compromised**: revoking it
  can stop the releases it signed from opening, while letting it expire does not.
- **Rotating the API key:** create a new Team Key, update `ASC_KEY_P8`, `ASC_KEY_ID` and
  `ASC_ISSUER_ID` if it changed, then revoke the old key in App Store Connect. API keys
  don't expire on their own.
- After any rotation, check the next release run's Code-sign and Notarise logs, or
  re-run a release with the manual dispatch.

### Checking a build

On a downloaded (quarantined) copy:

```sh
shasum -a 256 -c Allele-vX.Y.Z-macos.zip.sha256          # zip matches the release asset
ditto -x -k Allele-vX.Y.Z-macos.zip .
codesign --verify --deep --strict --verbose=2 Allele.app  # signature intact
codesign -dvv Allele.app 2>&1 | grep -E 'Authority|TeamIdentifier|Runtime|Timestamp'
xcrun stapler validate Allele.app                         # notarisation ticket stapled
spctl --assess --type execute -vvv Allele.app             # Gatekeeper verdict
```

A notarised build reports `source=Notarized Developer ID` from `spctl` and
`The validate action worked!` from `stapler`. An ad-hoc build is `rejected` by `spctl`
and has no ticket. That's expected, and it's why ad-hoc releases keep the
first-launch instructions.

## In-app updates

Installed release builds update themselves (DEV-1494, `src/update/`). Within
6 hours of a release being published, every running copy reads
`/repos/devergehq/allele/releases?per_page=10`, takes the highest non-draft
`vX.Y.Z` tag newer than itself, and downloads `Allele-vX.Y.Z-macos.zip` and
`Allele-vX.Y.Z-macos.zip.sha256`. It stages the update only if the sha256
matches, the app is signed by team `X5QKPRCC72`, and its
`CFBundleShortVersionString` equals the tag. So:

- **Do not rename the release assets** or change the tag format.
- The updater is compiled in only when `ALLELE_UPDATE_CHANNEL` is set at build
  time, which the workflow's build step does. Local builds never update.
- A tag with a suffix (`v0.13.0-rc1`) is never offered to installed copies.
- An ad-hoc signed release (signing secrets missing) is refused by every
  installed copy, since it fails the team check.

To try the swap without publishing anything, use a debug build:
`ALLELE_UPDATE_TEST_ZIP=/path/Allele-vX.Y.Z-macos.zip` (with the `.sha256`
beside it) makes that zip the only source and skips the team check, and
`ALLELE_UPDATE_TEST_AUTO=update-now` (or `quit`) acts on it once staged, without
a click. Release builds ignore both variables. Debug builds, and any build
using a test zip, stage into their own cache (`updates-test`, or
`$ALLELE_HOME/.cache/allele-updates-test` in a sandbox), never the release
cache at `~/Library/Caches/au.com.deverge.allele/updates`. A test run can then
never delete a real staged update (DEV-1498).

## Windows / Linux

Out of scope. The APFS copy-on-write workspace model is Apple-specific and central to
the tool, so releases are macOS-only for the foreseeable future.
