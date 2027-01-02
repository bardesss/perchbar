# Releasing

1. Set the same version in `app/Cargo.toml` and `app/tauri.conf.json` (for example `0.2.0`), and run `cargo check` so that `Cargo.lock` gets it too. Commit all three. In `CHANGELOG.md`, add a section `## [0.2.0] - YYYY-MM-DD` with what changed for users, under `Added`, `Changed`, `Fixed` or `Removed`, and its link at the bottom. The app shows that section, also to people who have not updated yet, so it has to be right before you tag. The tests fail when the current version has no section or the app cannot read a line. Merge that to `main`.
2. Tag the merge commit and push the tag:

   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

3. The **Release** workflow tests, builds and signs the installers, records at GitHub where they were built (see below), writes `latest.json` and `SHA256SUMS.txt` and creates a **draft** release with generated notes.
4. Open the draft on the Releases page, put the changelog section above the generated notes, check the files (see below), then publish it as the latest release. For 0.4.0, put the line about the portable exe from the changelog at the very top of the text.

The workflow fails if the tag does not match the version in both files.

Perchbar replaces a widget from `widgets/` on the PCs of people who did not change it. It knows those by the checksums in `app/src/shipped.rs`. When you change a widget, a test fails and prints the record to add there. Leave the other records as they are: without the one of a released version, people who still have that version keep the old widget.

A release has these files:

- `Perchbar-<version>-x64-setup.exe` and `Perchbar-<version>-arm64-setup.exe`
- `latest.json`: the version, the changelog, and the download link and signature of each installer
- `SHA256SUMS.txt`: the checksums of the installers

The Rust build embeds the settings window from `ui/dist`. The workflow builds it with Node 22 before the Rust steps; for a local build run these first:

```bash
npm --prefix ui ci
npm --prefix ui run build
```

`cargo tauri build` (run in `app/`) also runs both through `beforeBuildCommand`.

To build without releasing, run the **Release** workflow by hand from the Actions tab. The files are attached to the run as artifacts. A manual run signs the installers too, so it needs both secrets (see below).

Builds are not code-signed yet, so SmartScreen warns on first run.

## The update key

The `sign` job of the workflow signs both installers with the update key. Each signature also contains the version of the release. The signatures end up in `latest.json`. The app uses `latest.json` to see whether there is a new version and to show its notes, which are not signed. When the user chooses **Install**, or has turned on **Install updates automatically**, it downloads the installer from the link in that file and runs it only if the signature and the version in it are right. This is separate from code signing and does not affect SmartScreen.

- The private key and its password are the repository secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. GitHub does not show them again, so the owner also keeps a backup of both outside GitHub. Never commit them.
- The public key is `plugins.updater.pubkey` in `app/tauri.conf.json` and is built into the app. The workflow fails if it does not belong to the private key in the secrets.
- An installed copy with the updater accepts only installers signed with the key it was built with. If the key or its password is lost, those copies cannot update any more. Make a new key, replace both secrets and the public key, and release. Everyone has to run that installer by hand once. Say so in the section of that version in `CHANGELOG.md`: the app shows that section, not the text of the GitHub release.
- If the key leaks, someone who can also publish a release in this repository can get their own installer accepted by those copies. Replace the key in the same way at once, and tell people in the same place, the section in `CHANGELOG.md`, to run the new installer by hand.

Make a key with:

```bash
npx @tauri-apps/cli@2.13.1 signer generate -w "$HOME/perchbar-updater.key"
```

Builds do not sign, so a local `tauri build` needs no key.

## Proof of where a build comes from

The `attest` job of the workflow makes a [GitHub attestation](https://docs.github.com/en/actions/concepts/security/artifact-attestations) for each installer: a signed record of the repository, the commit and the workflow run that built it. The job then checks both, and without them there is no draft release. It needs no key or secret. It is not code signing and does not affect SmartScreen.

- The record holds the checksum of the installer. Do not replace an installer in a release by hand, because the check in the README then fails.
- The records are under **Actions > Attestations**. They are also in a public log that cannot be changed, so the job runs only for a tag.

## winget

Perchbar is not in winget yet: the first version, 0.7.0, waits for review in [microsoft/winget-pkgs#525068](https://github.com/microsoft/winget-pkgs/pull/525068). The steps below are for each release after it is accepted ([#114](https://github.com/bardesss/perchbar/issues/114)). Do them after the release is published, because winget downloads the installers from it.

1. In your fork of [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs), make a branch from the latest `master`. Copy the folder of the last version in `manifests/p/Perchbar/Perchbar/` and give it the new version as its name.
2. In the three files, change `PackageVersion`, `ReleaseDate`, both `InstallerUrl` lines, both `InstallerSha256` lines (from `SHA256SUMS.txt`) and `ReleaseNotesUrl`. Check that the description still fits. Leave the other lines as they are, unless the installer changed.
3. Check the files:

   ```powershell
   winget validate --manifest manifests/p/Perchbar/Perchbar/<version>
   ```

4. If the installer or `app/installer/hooks.nsh` changed, also test `winget install`, `winget upgrade` and `winget uninstall` with these files on a PC or virtual machine without Perchbar. Installing from your own files needs `winget settings --enable LocalManifestFiles` once, as administrator.
5. Commit only the new folder and open a pull request with the title `Update: Perchbar.Perchbar to <version>`. The commit is public, so use the noreply address of GitHub if you do not want to show your own. Microsoft runs its checks, and a moderator reviews the pull request.

Do not replace an installer after this: winget refuses a file with another checksum.

These steps are by hand on purpose. An action that sends each release needs a token that can write to all public repositories of the account.

## Microsoft Store

Perchbar is not in the Store yet, so a release needs none of the steps below. They are for when it is ([#160](https://github.com/bardesss/perchbar/issues/160)).

The **Release** workflow also makes `Perchbar-<version>.msixbundle`, with the x64 and the ARM64 app in it. It is not part of the GitHub release: it is unsigned, so Windows will not install it. The Store signs it.

1. Open the workflow run of the tag and download the artifact `store-bundle`. GitHub packs it in a zip; take the `.msixbundle` out.
2. Open Perchbar in [Partner Center](https://partner.microsoft.com/dashboard) and start an update.
3. Under **Packages**, upload the `.msixbundle`. Put the changelog section in "What's new in this version", then submit.

The package version is the app version with `.0` behind it. Use a higher version each time, or people who already have Perchbar get no update. The Store does not accept a version that starts with 0, so that has to be solved before the first upload ([#160](https://github.com/bardesss/perchbar/issues/160)).

The package name and publisher in `packaging/store/identity.json` must be the ones Partner Center shows under **Product identity**. Until they are filled in, the file holds test values and the Store refuses the bundle.

To make the package on your own PC you need PowerShell 7 and the Windows SDK. After a release build:

```powershell
packaging/store/build.ps1 -Exe target/release/perchbar.exe -Arch x64 -Out target/store
```

With `-LayoutOnly` you get an unpacked folder instead. With developer mode on, `Add-AppxPackage -Register <folder>/AppxManifest.xml` installs it for a test.
