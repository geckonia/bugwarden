# Releasing Bugwarden

One annotated tag on the reviewed tip of `main` starts
[release.yml](../.github/workflows/release.yml). Coordinate one tagger
per version. Pushing the tag can publish immutable crates.

## Who can release

Use your own GitHub account, Git identity and authenticated `git` and `gh`
in a clean clone of `geckonia/bugwarden`. Access to geectl alone is
insufficient. A contributor can propose the version. An independent reviewer
with write access approves it; a maintainer rebase-merges it. The tagger
needs repository write access and permission to create version tags under
the [version-tags ruleset](https://github.com/geckonia/bugwarden/rules/25413375).
Check your account before preparing a tag:

```bash
gh api user --jq .login
gh api repos/geckonia/bugwarden --jq '.permissions.push'
gh api repos/geckonia/bugwarden/rulesets/25413375 --jq .current_user_can_bypass
```

Expect `true` and `always` for the protected tag role. If access is unclear
or the ruleset is unreadable, ask a repository administrator to confirm the
effective role or have an authorized maintainer tag. Never test with a live
version tag, override branch protections or borrow credentials.

## Prepare the version PR

1. Check [releases](https://github.com/geckonia/bugwarden/releases), remote
   tags, [release runs](https://github.com/geckonia/bugwarden/actions/workflows/release.yml),
   open bump PRs and both crates on crates.io. A failed run can have
   published some outputs. Stop on duplicates, an active release or an
   undecided version. Compare the last tag with `origin/main` and agree on
   the version with the reviewer.
2. Reuse an appropriate [post-release bump](../.github/workflows/post-release-bump.yml)
   if available. After a successful stable release it proposes the next
   patch for human review. Otherwise branch from current `origin/main`.
   Set `[workspace.package].version` in `Cargo.toml` and the `bugwarden-core`
   requirement in `crates/bugwarden/Cargo.toml` to the same bare version.
   Keep both members inheriting the workspace version. Use the toolchain
   in `rust-toolchain.toml` and run from the root:

   ```bash
   version=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml","rb"))["workspace"]["package"]["version"])')
   cargo update -p bugwarden --precise "$version"
   cargo update -p bugwarden-core --precise "$version"
   cargo metadata --locked --format-version 1 >/dev/null
   cargo run --locked -p bugwarden --features gen --bin bugwarden-gen
   git status --short
   ```

3. Expect only those two manifests, `Cargo.lock` (both workspace packages)
   and `crates/bugwarden/man/bugwarden.1`. Run the
   [workspace checks](../AGENTS.md#workspace-commands). Open a version-only
   PR. Obtain at least one independent approval, resolve every thread and
   satisfy the [main rules](https://github.com/geckonia/bugwarden/rules/24838333)
   on the up-to-date head. Check Rust, MSRV, macOS verdict, both CodeQL
   analyses and lint. Confirm Docker smoke passes: pinned base images can
   disappear from the registry. Rebase-merge normally.

## Pre-tag crates.io check

For both `bugwarden-core` and `bugwarden`, verify before tagging:

- [ ] Trusted Publishing configured: repository `geckonia/bugwarden`,
  workflow `release.yml`, no environment.
- [ ] Require trusted publishing for all new versions: enabled.
- [ ] Owner `github:geckonia:maintainers` present.
- [ ] A second authorized owner exists for recovery.

## Publish once

Record the merged PR's full commit SHA. Wait for green `main` checks on
that SHA. Recheck for competing releases and confirm `origin` points to
`geckonia/bugwarden`. In Bash, set `sha` and `version` to the approved
values. Use `X.Y.Z` or a hyphenated prerelease such as `X.Y.Z-rc.1`,
without a `v`.

Check the `image-publish` queue before tagging. `release.yml` shares that
concurrency group with the image-refresh workflow, workflow-wide, so a
release run queues behind a running refresh before even `check-version`
starts; if `main` advances during that wait, the tip check rejects an
otherwise current tag. Wait for any running or queued refresh to finish,
then recheck the tip immediately before pushing the tag. The check narrows
the race rather than eliminating it: a refresh starting after the check
still queues the release ahead of `check-version`.

```bash
gh run list --workflow image-refresh.yml --status in_progress
gh run list --workflow image-refresh.yml --status queued
gh run list --workflow image-refresh.yml --status pending
```

Run the checks before pushing:

```bash
(
  set -eu
  : "${sha:?set the merged commit SHA}" "${version:?set the approved version}"
  git fetch --no-tags origin main
  test "$(git rev-parse FETCH_HEAD)" = "$sha"
  actual=$(git show "$sha:Cargo.toml" | python3 -c 'import sys,tomllib; print(tomllib.load(sys.stdin.buffer)["workspace"]["package"]["version"])')
  test "$actual" = "$version"
  existing=$(git ls-remote --tags origin "refs/tags/$version")
  test -z "$existing"
  git tag -a "$version" "$sha" -m "bugwarden $version"
  git push origin "refs/tags/$version:refs/tags/$version"
)
```

If `main` advances, stop and review the new tip. Never move or delete a
published tag. `check-version` verifies the tip and exact version match.
Prereleases do not advance Latest or the image's `latest` tag.

## Verify and recover

Find the run matching **both** the tag and SHA. Check each publishing
job independently. Record the version, SHA, release URL and image digest.

```bash
gh run list --workflow release.yml --commit "$sha" --event push
gh release view "$version" --json url,tagName,isPrerelease,assets
git ls-remote --tags origin "refs/tags/$version^{}"
docker buildx imagetools inspect "ghcr.io/geckonia/bugwarden:$version"
```

- Match the peeled tag to the merged SHA. Verify the Linux and macOS
  tarballs, x86_64 DEB and RPM, checksums and detached signatures.
  In a fresh directory download with `gh release download "$version" --repo geckonia/bugwarden`.
  Check `sha256sum -c SHA256SUMS`, verify each `.asc` against the
  independently trusted release public key, and run
  `gh attestation verify FILE --repo geckonia/bugwarden` for each primary asset.
- Confirm the exact unyanked version of [bugwarden-core](https://crates.io/crates/bugwarden-core)
  and [bugwarden](https://crates.io/crates/bugwarden). `publish` uploads core first.
- Check both native container smoke jobs and `container-manifest`. Confirm
  Linux amd64 and arm64, then verify the index and each platform digest
  with `gh attestation verify "oci://ghcr.io/geckonia/bugwarden@$digest" --repo geckonia/bugwarden`.
  Use the full `sha256:…` values. For stable releases check `latest` too.
- On failure, inspect `gh run view RUN_ID --log-failed` privately. Check
  existing outputs before retrying only failed jobs on the original run.
  The crate publisher skips versions already present. A container failure
  can leave GitHub and crates.io published. If source or workflow changes
  are needed, fix forward through a new reviewed version.

## Maintainer access checks

The tagger needs no local signing key or crates.io token. Actions signs
with repository secrets `GPG_PRIVATE_KEY`, `GPG_PASSPHRASE` and
`GPG_SIGNING_FINGERPRINT` and verifies with `GPG_PUBLIC_KEY` (variable).
An administrator should confirm these are maintained by the project.
The workflow uses its job token for GitHub releases and GHCR. On a
package permission failure, have the organization package owner check
that `geckonia/bugwarden` has Actions write access to the `bugwarden`
container and that organization policy permits publication.

The separate bump PR uses `BUMP_PAT`. The token owner has
confirmed its scope for `geckonia/bugwarden`: contents,
pull-requests and workflows write access on this repository
(workflows write is for the maintenance pin-bump job, which
rewrites `.github/workflows`), so the weekly maintenance
schedule stays enabled. When rotating the token, recheck its
repository access, required permissions and expiry.
If the bump fails, prepare the PR manually. Never rerun publication just
to create a bump PR.
