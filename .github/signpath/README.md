# SignPath code signing setup

This directory holds the SignPath artifact configurations used by `.github/workflows/release-signed.yml`.

## Artifact configurations

- `artifact-configurations/binaries.xml`: signs the six application PE files in the unsigned binaries artifact (`PengPaiTSF.x64.dll`, `PengPaiTSF.x86.dll`, `PengPaiSettings.exe`, `PengPaiTray.exe`, `ppwb-convert.exe`, `pengpai-installer.exe`).
- `artifact-configurations/installer.xml`: signs the final Inno Setup installer after it has been built from the signed binaries.

Add both configurations in the SignPath project (Artifact Configurations) with the slugs configured in the repository variables below. The name of each configuration can be verified in the artifact-configuration editor; the XML files are the source of truth in this repository.

## One-time project configuration (after SignPath Foundation onboarding)

- Link the GitHub.com trusted build system to the SignPath project.
- Create the artifact configurations with slugs `binaries` and `installer` (or change the repository variables to the slugs actually chosen).
- Use the signing policy agreed with SignPath for releases (e.g. `release-signing`) and make sure tag builds are permitted by that policy.
- GitHub repository variables:
  - `SIGNPATH_ORGANIZATION_ID` — SignPath organization ID
  - `SIGNPATH_PROJECT_SLUG` — SignPath project slug
  - `SIGNPATH_SIGNING_POLICY_SLUG` — signing policy slug
  - `SIGNPATH_ARTIFACT_CONFIG_BINARIES` — artifact configuration slug for the six binaries
  - `SIGNPATH_ARTIFACT_CONFIG_INSTALLER` — artifact configuration slug for the installer
- GitHub repository secrets:
  - `SIGNPATH_API_TOKEN` — SignPath API token with submitter permission for the project/signing policy
  - `GITEE_TOKEN` — Gitee API token allowed to create releases and upload release assets for `coolglay/pengpai-wubi`

## Release flow

1. Push a new tag `v<major>.<minor>.<patch>-open.<N>` that points to a commit containing this workflow and whose `源码/Cargo.toml` workspace version matches `<major>.<minor>.<patch>`.
2. The workflow builds the x64/x86 release binaries on `windows-2022`, sanitizes build-environment paths, uploads the six PE files as a GitHub artifact, and submits the first SignPath signing request (`binaries`).
3. After the signed files are returned and their Authenticode signatures verify, the workflow stages them, builds the Inno Setup installer, uploads it, and submits the second signing request (`installer`).
4. The signed installer and the portable ZIP are finalized with SHA-256 manifests and published to GitHub and Gitee. Both release pages state that signing is provided by SignPath Foundation.

Before the first signed release, run the workflow manually with `tag: master` (or another branch that contains these workflow files) and `dry_run: true`. This builds and verifies the unsigned pipeline without calling SignPath or creating releases.

To enable automatic tag releases, set the repository variable `RELEASE_FLOW=github-signed`. The legacy Gitee-to-GitHub release sync workflow (`release-sync.yml`) then skips its automatic push runs; `workflow_dispatch` remains available there as a manual fallback.

## Notes

- SignPath Foundation issues the signing certificate in its own name; signed files show SignPath Foundation as the publisher, not PengPai Wubi.
- The private key never leaves SignPath's HSM. The workflow only receives short-lived signed artifacts through the SignPath GitHub Action.
- Signing is performed from GitHub-hosted runners (`windows-2022`) as required by SignPath for open-source projects.
