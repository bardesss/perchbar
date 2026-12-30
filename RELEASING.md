# Releasing

1. Set the same version in `app/Cargo.toml` and `app/tauri.conf.json` (for example `0.2.0`). In `CHANGELOG.md`, add a section `## [0.2.0] - YYYY-MM-DD` with what changed for users, under `Added`, `Changed`, `Fixed` or `Removed`, and its link at the bottom. Merge that to `main`.
2. Tag the merge commit and push the tag:

   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

3. The **Release** workflow tests, builds the installer and the portable exe, writes `SHA256SUMS.txt` and creates a **draft** release with generated notes.
4. Open the draft on the Releases page, put the changelog section above the generated notes, check the files, then publish it as the latest release.

The workflow fails if the tag does not match the version in both files.

The Rust build embeds the settings window from `ui/dist`. The workflow builds it with Node 22 before the Rust steps; for a local build run these first:

```bash
npm --prefix ui ci
npm --prefix ui run build
```

`cargo tauri build` (run in `app/`) also runs both through `beforeBuildCommand`.

To build without releasing, run the **Release** workflow by hand from the Actions tab. The files are attached to the run as an artifact.

Builds are not code-signed yet, so SmartScreen warns on first run.

## Microsoft Store

Perchbar is not in the Store yet, so a release needs none of the steps below. They are for when it is ([#39](https://github.com/bardesss/perchbar/issues/39)).

The **Release** workflow also makes `Perchbar-<version>.msixbundle`, with the x64 and the ARM64 app in it. It is not part of the GitHub release: it is unsigned, so Windows will not install it. The Store signs it.

1. Open the workflow run of the tag and download the artifact `store-bundle`. GitHub packs it in a zip; take the `.msixbundle` out.
2. Open Perchbar in [Partner Center](https://partner.microsoft.com/dashboard) and start an update.
3. Under **Packages**, upload the `.msixbundle`. Put the changelog section in "What's new in this version", then submit.

The package version is the app version with `.0` behind it. Use a higher version each time, or people who already have Perchbar get no update. The Store does not accept a version that starts with 0, so that has to be solved before the first upload ([#50](https://github.com/bardesss/perchbar/issues/50)).

The package name and publisher in `packaging/store/identity.json` must be the ones Partner Center shows under **Product identity**. Until they are filled in, the file holds test values and the Store refuses the bundle.

To make the package on your own PC you need PowerShell 7 and the Windows SDK. After a release build:

```powershell
packaging/store/build.ps1 -Exe target/release/perchbar.exe -Arch x64 -Out target/store
```

With `-LayoutOnly` you get an unpacked folder instead. With developer mode on, `Add-AppxPackage -Register <folder>/AppxManifest.xml` installs it for a test.
