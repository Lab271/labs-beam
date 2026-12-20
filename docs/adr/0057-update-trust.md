# 0057. Trust an update as far as the GitHub release; harden the release, not the client

| | |
|---|---|
| **Status** | Accepted (unsigned for now, as [0049](0049-builds-are-unsigned.md) D6); the hardening below is **Proposed**, for the owner |
| **Date** | 2026-10-25 (#45; the repo goes public, #1) |
| **Area** | Delivery |
| **Evidence** | #45, #1, #46; `src/update.rs:61-81`; `.github/workflows/release.yml:51, 267, 300-358`; `velopack` 1.2.161 `src/manager.rs`, `src/sources/http.rs`; `velopack/velopack@1.2.161` `src/bins/src/commands/` |
| **egui verdict** | Keep (egui-only decision) |
| **egui status** | Done (the record); hardening Not started |

## Context

Beam updates itself silently from GitHub Releases ([0048](0048-package-and-update-from-the-public-repo.md),
D3): a check 3 s after start and every 6 h, a background download, applied on
the next quit or start, with no prompt (`src/update.rs`). The builds are not
signed ([0049](0049-builds-are-unsigned.md), D6). #45 asks what Velopack
checks before it installs, and what that leaves, so "unsigned for now" is a
knowing choice.

[0049](0049-builds-are-unsigned.md#what-an-update-is-checked-against-2026-10-45)
holds a first reading. This ADR re-checks it against the sources, adds the
threat model, and records the decision. On 2026-10-25 the owner decided to
make `LAB271/labs-beam` public (#1; it is private today), so installed copies
can reach the feed. From then on anyone can read the feed and the workflow,
and who can write to the release becomes the question.

## What is verified today

Read from the `velopack` crate 1.2.161 (the version in `Cargo.lock`;
`VPK_VERSION` in `release.yml:51` is the same) and from the native apply step
at tag `1.2.161`. A read of the files named, not an audit of every path.

**Checked, in the crate** (`src/manager.rs`):

- `verify_package_checksum` (`:537-561`) compares the file **size** with
  `asset.Size`, then the **SHA256** with `asset.SHA256`. Only if the feed
  carries no SHA256 does it compare **SHA1** (`:544-559`). It runs on a full
  package after download (`:454`), on the full-package fallback after a failed
  delta update (`:447`), and on each delta (`:504`).
- The `asset` is an entry of `releases.<channel>.json`. Beam's source is
  `HttpSource` on `https://github.com/LAB271/labs-beam/releases/download/<tag>/`
  (`src/update.rs:71`), which fetches the feed (`src/sources/http.rs:38-52`)
  and each package (`:54-66`) from that one URL (the package URL is
  `url.join(asset.FileName)`, so a feed entry with an absolute URL or `../`
  would send the download elsewhere; `vpk` writes plain names, and whoever
  writes the feed also writes the hash). The crate reads the JSON
  feed, not the legacy `RELEASES` file (no code reference in `src/`, only a doc comment at `src/sources/http.rs:11`).
- Transport is HTTPS to `api.github.com` and `github.com`, so TLS protects
  the channel.

**Not checked:**

- **Authenticity.** The expected hash comes from the same release as the
  file, so the check gives integrity in transit (corruption, a truncated
  download) and nothing about who published it. Whoever can replace the
  package can replace the feed entry with it.
- **Any signature, on either platform.** A search of the crate's `src/` for
  `signature`, `codesign`, `WinVerifyTrust`, `SecStatic` and `Authenticode`
  finds only `src/windows_channel_tag.rs`, which parses a channel tag out of an
  installer's signature blob and does not verify the signature. `WinVerifyTrust`-style
  checks exist in `vpk` (`src/vpk/Velopack.Packaging.Windows/CodeSign.cs`, which
  skips files that are already signed and trusted) and in its tests, i.e. at
  *pack* time, not in the client.
- **The native apply step.** `src/bins/src/commands/apply.rs:24-45` takes the
  newest full package in the packages directory; `apply_windows_impl.rs` and
  `apply_osx_impl.rs` extract it and swap the directory or bundle
  (`replace_bundle` on macOS). None of the three mentions a hash, signature or
  trust check.
- **The rebuilt package after a delta.** `download_and_apply_delta_updates`
  (`src/manager.rs:486-534`) checks each delta, runs `Update patch`, and trusts
  its exit status; the result is not compared with `TargetFullRelease`.
- **The updater that runs next.** On Windows, once the package is downloaded,
  the crate overwrites `Update.exe` with `Squirrel.exe` from the new package
  (`:463-473`). The program that applies the update comes from the package
  being applied.
- **Which release.** `newest_tag` takes the **first** non-draft,
  non-prerelease release in GitHub's list order (creation order, not the
  highest version) whose tag is `v<digit>...` (`src/update.rs:45-51`,
  `61-71`). What decides whether it is an update is the `Version` in that
  release's feed (`check_for_updates`), not the tag. Nothing ties the tag to a
  commit on `main` or to a maintainer. Beam builds `UpdateManager::new(...,
  None, ...)`, so `AllowVersionDowngrade` stays false: a version is never
  replaced by a lower one.
- **Beam's own side.** `update.rs` adds no check of its own on the feed or the
  package.

Velopack's signing page says the same by omission: signing is about
SmartScreen reputation and macOS execution, done by `vpk` while packaging
([docs.velopack.io/packaging/signing](https://docs.velopack.io/packaging/signing)).
It describes no client-side verification of a signature.

## What SmartScreen and Gatekeeper do

- **First install, Windows.** `Setup.exe` is unsigned (`release.yml:176-190`
  passes no signing option). A browser download carries the Mark of the Web,
  so SmartScreen warns, per file reputation: Velopack's docs say each new
  unsigned file starts without reputation again.
- **First install, macOS.** The `.pkg` is not notarised. A browser download is
  quarantined and Gatekeeper refuses to open it; the release notes tell the
  user to right-click > Open (`release.yml:353`).
- **On update.** Beam downloads the package itself, with `ureq` (Velopack's own HTTP client, `src/download.rs`), not through a
  browser. As far as we know neither OS marks such a file (Mark of the Web,
  `com.apple.quarantine` come from the downloading app), and Velopack's apply
  step extracts and swaps it without a prompt. So **neither SmartScreen nor
  Gatekeeper is consulted on an update.** This is inference from how the OSes
  work, not verified on the wall or on a Mac; #46 is the end-to-end test.
  It matters for the threat model: the first-install warning is a one-off
  speed bump, and an attacker's update meets no gate at all.
- **The ad-hoc macOS signature** (`codesign --force --deep --sign -`,
  `release.yml:267`) has no identity, no Team ID and no certificate chain: it
  only seals the bundle's contents with a hash. Apple silicon refuses to run
  an unsigned arm64 binary, so this is what lets it run. It does not say who
  built it, does not satisfy Gatekeeper, and Velopack does not check it. A
  new build has a new seal, which is why camera and microphone grants may be
  asked again after an update (#46, [0051](0051-request-capture-permission-up-front.md)).

## Threat model

Asset: code running as `sbpla` on the wall PC (Windows 11, an office LAN),
unattended, installed per user in `%LocalAppData%\Beam`. The update lands
within one 6 h check plus one restart, with nobody looking. It holds no
secrets we know of, but it drives a 6000x1200 display and Art-Net, and it runs
as a logged-in user on a LAN host.

What an attacker needs to push a malicious update:

| Route | Needs | Stopped by today |
|---|---|---|
| **A maintainer account or token** with write access to the repo | A stolen session, a leaked PAT, a malicious collaborator | Nothing in the client. The org already requires 2FA. The cheapest attack is to replace `releases.windows.json` and the `.nupkg` on the *existing* latest release; the hashes agree |
| **A release workflow change** (a PR merged to `main`, or `workflow_dispatch` on a branch) | Write access | Less than it looks. The "main only" check (`release.yml:113-117`) is inside the workflow file, and a dispatch runs the file from the chosen branch, so a branch copy can delete it and ask for `permissions: contents: write`. Its `GITHUB_TOKEN` can then create a release, a `v*` tag and assets. On a private Free-plan repo nothing stops a push to `main` either ([0050](0050-supply-chain-and-licence.md)) |
| **A compromised action** in the release job | A malicious update to an action | Actions are pinned to full SHAs (`release.yml:64, 345`; the repo also enforces SHA pinning), and Dependabot is delayed 7 days. But no workflow has a top-level `permissions:` and the repo default for `GITHUB_TOKEN` is **write**, so every job (`analyze`, both builds, all of `ci.yml`) and every action in it runs with a read/write token, not only `publish` (`:305-306`). "Allow Actions to approve pull requests" is also on |
| **A compromised crate** or the `vpk` tool | A poisoned dependency | `--locked` builds, Dependabot cooldown. No `cargo-deny`/`cargo-audit` yet ([0050](0050-supply-chain-and-licence.md)) |
| **MITM over TLS** | A certificate the wall trusts for `github.com`: a corporate TLS-inspection proxy, a rogue CA | TLS and GitHub's certificate. The hash adds nothing, since the attacker serves the feed too. A proxy that inspects TLS on the office LAN is a real case to check |
| **A release nobody expected** | Anyone who can create a release on the repo | Nothing. The first `v<digit>` release in list order is read (`src/update.rs:45-51`), and its feed's `Version` decides. A new release whose feed says `999.0.0` is installed. A stray `v999` tag with an old feed version only stalls updates. **It persists:** downgrades are off, so no later legitimate release replaces a malicious 999.x and recovery is a manual reinstall |
| **Public read access** | Nothing | It leaks nothing: the feed and packages are already public by design. It means the attacker can study the exact update path |

What public changes: it adds no new way to *write* to the release. It does
add readers (the feed, the workflow, the dependency tree), and it makes
repo-level controls that private Free repos lack available (below). A fork
pull request from outside cannot publish: on a public repo its token is
read-only and has no secrets, dispatching `release.yml` needs write access,
and the pull-request trigger builds but never publishes (`publish=false`,
`:86`). In short, **write access to the repo is release access** today, and
without the controls below it still is after going public.

Signing the builds would not close the rows above. The client does not
check a signature, and `Squirrel.exe` is replaced from the new package before
anything could be (`src/manager.rs:463-473`); a signature the client never
verifies against a pinned identity only helps the first install.

## Decision

- **Unsigned for now**, as [0049](0049-builds-are-unsigned.md) D6, and **no
  client-side signature check yet.** The reasons: the wall is one machine on a
  LAN, installed by the people who own it; the payload reaches users only
  through our own repo; certificates cost money and a process (OV/EV, or
  Azure Artifact Signing at about USD 10/month per the Velopack docs) and
  would not change what the update path trusts. Residual risk, stated plainly:
  **an update is as trustworthy as write access to
  `LAB271/labs-beam` releases.** We accept that for a wall-only app.
- **Harden the release, which is cheap, before the first public release**
  (recommendations 1 to 4).
  The recommendations below are for the owner to adopt or decline. None is
  done by this PR.
- **If Beam goes beyond the wall** (other offices, other people's machines),
  reopen: sign with Velopack (`--signParams` or `--azureTrustedSignFile` on
  Windows; `--signAppIdentity`, `--signInstallIdentity`, `--notaryProfile` on
  macOS, `vpk` 1.2.161 `WindowsPackCommand.cs` / `OsxPackCommand.cs`) and add
  the signed-feed check.

## Recommendations for the owner

Each is an owner decision. Nothing here is applied by this change. Live
settings were read on 2026-10-25 (`gh api`): org plan Free; repo private;
rulesets return 403 ("make this repository public"); no environments;
immutable releases offered and **off**; `default_workflow_permissions: write`;
`can_approve_pull_request_reviews: true`; `sha_pinning_required: true`; org 2FA
enforced; 10 collaborators, all admin.

An **environment gates only the job that references it.** Anyone with write
access can push a branch whose workflow asks for `contents: write` and publish
without touching `release`. So the release is closed by three things *together*
(recommendations 1 to 3); an environment alone is not a gate.

1. **Turn on immutable releases first.** Settings, Releases. The setting is
   offered and off. It locks a release's assets and tag once published, which
   stops the cheapest attack: swapping the feed and package on the existing
   latest release. It covers only releases published after it is on. The
   pinned `softprops/action-gh-release` creates a draft, uploads, then
   publishes, so `publish` keeps working. A release can still be deleted, but
   its tag name cannot be reused. Residual risk: anyone with write access can
   delete the newest release or flip it to pre-release, so `newest_tag` skips
   it and updates stall (and, with no downgrade, a bad newer version is not
   replaced). That is a denial of service, not code execution.
2. **A tag ruleset on `v*`, with Actions not on the bypass
   list.** Block create, update and delete of the tag. The bypass list takes
   roles, teams and GitHub Apps, not individual users, so "only the owner" is
   not expressible; the actor that creates the tag at publish time must be
   the App in recommendation 3, not `GITHUB_TOKEN`. If Actions can bypass,
   any branch workflow can tag a release. Needs the repo public.
3. **Publish with a GitHub App token held as a `release` environment secret.**
   Create a small App with `contents: write` on this repo and nothing else;
   store its id and key as `release` environment secrets (a public repo gets
   environments with required reviewers on Free); limit the environment to
   `main`; set **admin bypass off**; put the App on the tag ruleset's bypass
   list. Reviewers: the owner as the only reviewer, with self-review
   *allowed* (otherwise every release the owner dispatches is blocked), or
   name a second reviewer and then turn "prevent self-review" on; it only
   matters with two or more reviewers. In `publish`: `environment: release`,
   mint the token with `actions/create-github-app-token` (pinned to a full
   SHA), pass it to the release step's `token:` (`release.yml:344-358`, in
   place of `GITHUB_TOKEN`), and drop `contents: write` from the job. Then a
   branch workflow has no way to create the tag or the release, because the
   secret is only released to a run on `main` that was approved. Approving a
   run is not reviewing the `release.yml` diff; see recommendation 5.
4. **Least privilege for the workflow token.** Put `permissions: contents:
   read` at the top of every workflow (`release.yml`, `ci.yml`, others) and
   grant `contents: write` only on `publish` (or none, once the App token is
   used). Set the repo default to **read**, and turn off "Allow GitHub Actions
   to approve pull requests", which would let a workflow approve its own PR
   past a "PR required" rule.
5. **A branch ruleset on `main`:** PR required with 1 approval, code-owner
   review, no force push, no deletion, and a `CODEOWNERS` entry for
   `.github/workflows/` so a change to `release.yml` is reviewed by the owner.
   This makes the open-a-PR convention (`.claude/CLAUDE.md`) enforceable
   (rulesets are unavailable on a private Free repo). Also, in the go-public checklist: under
   Actions settings, require approval for all outside contributors' workflow
   runs.
6. **Cut the admins.** 2FA is already enforced for the org, which is good. But
   10 collaborators are admin, and admins can edit rulesets and bypass
   environment rules by default. Keep one or two admins; give the rest write
   or maintain. No setting limits who can dispatch `release.yml` except write
   access itself, so the list of people with write access is the list of
   people who can try, and 1 to 3 are what stop them.
7. **Put the checksums in the release notes.** Add the SHA256 of each
   `-Setup.exe`/`.pkg` and `releases.<channel>.json` to the release body in the
   `publish` step. It lets a person verify a manual install out of band and
   gives a record to compare against. It does not stop a client being fed a
   different file; it is a convenience for humans. Immutable releases keep
   the title, notes and the pre-release/latest flags editable, so the notes
   are not tamper-proof. The tamper-proof record is the release attestation
   GitHub creates for an immutable release: verify with `gh release verify`
   and `gh release verify-asset`.
8. **A signed feed in the client (a code change, so a separate PR).** The
   cheapest check without a certificate: a detached signature over
   `releases.<channel>.json`, made in `release.yml` with a key held as a
   `release` environment secret, and checked in `Releases::get_release_feed`
   (`src/update.rs:76-81`) against a public key compiled into Beam, before the
   hashes in the feed are trusted. It also covers the feed-entry file-name
   issue above. It costs a key to guard and rotate, and it protects against a
   stolen release or account token, not against an approved malicious run.
   Not worth doing before 1 to 4.
9. **Check the office network for TLS inspection** on the wall's path to
   GitHub. `github.com/.../releases/download/` redirects to
   `release-assets.githubusercontent.com` (older: `objects.githubusercontent.com`),
   and `api.github.com` serves the release list: all three must be reachable
   and not re-signed by a proxy the wall trusts. If one is, the MITM row is
   open to whoever runs the proxy; recommendation 8 covers it.
10. **Signing later**, when Beam leaves the wall or a certificate is cheap: see
    Decision. Sign through `vpk`, not a separate `signtool`/`codesign` step
    (Velopack's signing page).
11. **`cargo-deny` or `cargo-audit` in CI**, as
    [0050](0050-supply-chain-and-licence.md) already lists as missing.

## Consequences

- The "unsigned" decision is now explicit: the update path trusts the GitHub
  release, and the hash is an integrity check only.
- Until recommendations 1 to 3 are done, **write access is release access**:
  a stolen maintainer token, or any collaborator, can ship code to the wall
  within about 6 h and one restart, without any prompt.
- **A bad release persists.** Velopack does not downgrade here, so a malicious
  (or just a wrongly numbered, e.g. 999.x) release stays installed and no later
  legitimate release replaces it. Recovery is a manual reinstall on the wall.
  Immutable releases and the tag ruleset exist to stop it being published.
- The first-install warnings (SmartScreen, Gatekeeper) do not repeat on
  update, so they are not a control against a malicious update.
- Any of these can change with a Velopack upgrade; re-read the files above when
  `velopack` or `VPK_VERSION` moves (Dependabot excludes both,
  [0050](0050-supply-chain-and-licence.md)).
- Not verified: behaviour of the update on a real wall or Mac with an
  attacker-built release (the apply step is read, not run), the ad-hoc
  signature's effect on TCC (#46), and the GitHub features available on
  the plan once public.

## Porting to egui

**Keep** (egui-only decision, there is no Electron counterpart past
[0049](0049-builds-are-unsigned.md)). Done: this record, and the stale
`release.yml` line numbers corrected in 0049. Not started: every item under "Recommendations
for the owner".
