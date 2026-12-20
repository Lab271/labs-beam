# 0049. Builds are unsigned

| | |
|---|---|
| **Status** | Accepted (by default) |
| **Date** | not recorded; #56 open and on hold |
| **Area** | Delivery |
| **Evidence** | `release.yml:196-199` (`CSC_IDENTITY_AUTO_DISCOVERY: false`); `build/entitlements.mac.plist`; `SECURITY.md`; #56, #86 |
| **egui verdict** | Keep unsigned |
| **egui status** | Same as Electron (ad-hoc on macOS) |

## Context

No Apple Developer ID or Authenticode certificate is configured. The rationale
is not recorded; presumably there is no certificate. `hardenedRuntime` and
entitlements are configured anyway, to little effect while unsigned.

## Decision

Ship unsigned. electron-updater verifies only the SHA-512 that sits in the
same feed, so trust in an update is write access to the GitHub repo.

## Consequences

- Gatekeeper and SmartScreen warnings on install.
- macOS auto-update (Squirrel.Mac validates the signature) has **never been
  confirmed end to end**: #86's checkbox "confirm an installed macOS client
  actually updates" is unchecked.
- The wall is Windows, so the practical cost lands on macOS users.

## Porting to egui

**Decide**, consciously this time. The prototype signs the macOS app ad hoc
(`codesign --sign -`) because Apple silicon will not run an unsigned arm64
binary, and leaves the Windows installer unsigned. Velopack can sign and
notarise if certificates exist. The JIT and library-validation entitlements
are V8's and are not needed; the camera usage string is
([0051](0051-request-capture-permission-up-front.md)).

- Velopack checks only size and SHA256 from a feed in the same release, so an update is trusted as far as the GitHub release is. What exactly is checked, and the risk that leaves: [below](#what-an-update-is-checked-against-2026-10-45) (#45).
- A macOS N-1 to N update with the ad-hoc signature is still unconfirmed (#46).

## Decided 2026-10-13

D6: **unsigned for now**, as Electron. SmartScreen warns on first install
only; Velopack updates work unsigned. Revisit if the app goes beyond the wall.

## What an update is checked against (2026-10, #45)

Read from the `velopack` crate 1.2.161 (`release.yml:51` pins `VPK_VERSION`
to the same version) in `~/.cargo/registry/src`, and from the native apply
step in `velopack/velopack` at tag `1.2.161`. This is a read of the files
named here and a code search, not an audit of every code path.

**In the crate** (`src/manager.rs`):

- A full package is checked right after it downloads, on the plain path
  (`:453-454`) and on the fallback after a failed delta update (`:446-447`).
  Each delta is checked too (`:504`).
- `verify_package_checksum` (`:537-561`) does three things. The file size must
  equal `asset.Size` (`:538-542`). The SHA256 must equal `asset.SHA256`
  (`:548-555`). Only if the feed has no SHA256 is the SHA1 compared instead
  (`:556-559`).
- Nothing in the crate checks a signature. A search of `src/` for `signature`,
  `codesign` and `WinVerifyTrust` finds only `src/windows_channel_tag.rs`,
  which reads a channel tag out of an installer's signature blob and verifies
  nothing about the signature.
- The hashes and the files come from the same place. `HttpSource` fetches
  `releases.<channel>.json` (`src/sources/http.rs:38-52`) and each asset
  (`:54-66`) from one base URL. Beam's base is the download URL of one
  release (`src/update.rs:71`), so the hashes are as trustworthy as the files
  they check.
- After a delta update the crate does not check the rebuilt full package
  against `TargetFullRelease`. It trusts the exit status of `Update patch`
  (`src/manager.rs:486-534`, the only checks in that function are on each
  delta, `:504`).
- On Windows, once the download is done, the crate extracts `Squirrel.exe`
  from the **new package** over `Update.exe` (`:463-476`). The program that
  applies the next update therefore comes from the package it is about to
  apply. A verifying `Update.exe` would not help unless the check ran before
  this step.

**In the native apply step** (`velopack/velopack@1.2.161`,
`src/bins/src/commands/`):

- `apply.rs:24-70`: without `--package` it takes the newest full package in
  the packages directory (`:35`) and calls `apply_package_impl`.
- Windows, `apply_windows_impl.rs:47-177`: load the bundle and read its
  manifest (`:50-59`), check that the install dir is writable or elevate
  (`:62-108`), take the lock (`:113`), prompt for prerequisites (`:120`),
  extract to a temp dir (`:137-147`), run the obsolete hook, stop the app, and
  rename the old dir aside and the new dir into place (`:152-177`). No hash and no signature is
  checked.
- macOS, `apply_osx_impl.rs:52-134`: load the bundle and manifest (`:57-66`),
  extract (`:76`), `replace_bundle` (`:82`), with an `osascript` admin
  fallback on a permission error (`:92-116`). No hash and no `codesign`
  verification.
- `gh search code --repo velopack/velopack` (which searches the default
  branch, not the tag) finds `WinVerifyTrust` only in
  `src/vpk/Velopack.Packaging.Windows/CodeSign.cs` and the signing tests,
  `SecStaticCode` nowhere, and `verify_package_checksum` only in
  `src/lib-rust/src/manager.rs`.

So at 1.2.161 the apply step verifies nothing. It trusts the package the
crate's size and SHA256 check already accepted.

**Residual risk.** Anyone who can write to a GitHub release of
`LAB271/labs-beam` can ship code to the wall: by publishing or editing a
release, or by running `release.yml` with `contents: write`. That includes a
stolen maintainer token, or a compromised action in the release workflow
([0050](0050-supply-chain-and-licence.md)). They replace the package and
`releases.<channel>.json` together, and the hashes match. The update installs
per user without admin and runs unattended as the wall's user at the next restart,
within one 6 h check plus one restart, with no prompt (D3 in
[0048](0048-package-and-update-from-the-public-repo.md)). TLS and GitHub
protect only the transport.

Signing the builds would not change this unless the updater checked the
signature against a pinned identity **before** `Squirrel.exe` is extracted.

The cheapest mitigation that needs no certificate is a signature over
`releases.<channel>.json` with a key pinned in the app, checked in `Releases`
(`src/update.rs`) before the hashes in the feed are trusted. **Not decided**;
that is the owner's call. The threat model, the decision and the cheaper
release-side hardening are in [0057](0057-update-trust.md).

Locally, whoever can write `%LocalAppData%\Beam\packages` can stage a package
that `apply` picks up (`apply.rs:35`). That is the same user as the app, so it
is no new boundary.

**If signing is added later**, `vpk pack` has these flags at 1.2.161:

- Windows (`WindowsPackCommand.cs`): `--signParams`/`-n` (`:93`) and
  `--azureTrustedSignFile` (`:97`), both registered only when `vpk` runs on
  Windows (`:92`); also `--signTemplate` (`:67`), `--signExclude` (`:71`) and
  `--signParallel` (`:76`).
- macOS (`OsxPackCommand.cs`): `--signAppIdentity` (`:44`),
  `--signInstallIdentity` (`:48`, for the `.pkg` installer),
  `--signEntitlements` (`:52`), `--signDisableDeep` (`:56`), `--notaryProfile`
  (`:59`) and `--keychain` (`:63`).
