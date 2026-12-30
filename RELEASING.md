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
