# 0045. Release by hand; derive the version bump from Conventional Commits, with an explicit override

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-04-17 (82baf03, #38, manual release); 2026-08-25 (#290, bump input) |
| **Area** | Delivery |
| **Evidence** | `.github/workflows/release.yml:3-26, 53-91`; `.github/workflows/ci.yml:3-7`; `.claude/CLAUDE.md`, `.claude/DEVELOPMENT.md`; #250 |
| **egui verdict** | Keep |
| **egui status** | Partial |

## Context

Releasing on every merge produced **13 patch releases on 2026-01-16 alone**
(v2.1.0 to v2.1.13). Auto-merge with a PAT was tried and reverted. Commit
analysis reads only subjects, so a `BREAKING CHANGE:` footer is never seen,
and `force_release` could rescue a `none` but never raise the level: shipping
3.0.0 would have meant writing a false `!:` (#290).

## Decision

- CI runs on PRs to `main` and pushes to `main`, nothing else. A stacked PR
  gets no checks until retargeted.
- Releasing is `gh workflow run release.yml` only; nothing triggers on a tag.
- Bump: `!:` or `BREAKING CHANGE` -> major, `feat` -> minor,
  `fix|perf|refactor|build|ci` -> patch, anything else -> none. A `bump`
  input (patch/minor/major) skips analysis.
- Branches `type/short-description`; no commitlint -- the release regex is
  the only consumer.

## Consequences

- **Dependabot's `chore(deps*)` commits never bump.** Electron -- Chromium's
  security fixes -- is a devDependency, so an Electron-only change computes
  `none`; v3.4.1 must have been dispatched with an explicit `patch`.
- `force_release` with no bump builds and then never publishes (the publish
  job needs the bump job) -- likely a latent bug.

## Porting to egui

**Keep.** Beam (`release.yml`): manual dispatch; auto bump from the
commits since the last `v*` tag (before the move to this repo: only commits
touching `input_viewer_egui/`, since the last `egui-v*` tag); an
explicit `bump` input; a no-bump run fails loudly rather than building and
discarding.

**Settled 2026-10 (#44).** Beam's bump regex had the same gap as Electron:
a `chore(deps)` commit gives `none` and the run fails loudly.
`.github/dependabot.yml` closes it with the commit prefix, and the regex is
unchanged:

- Cargo updates are committed as `fix(deps)`, a patch release. Security
  updates read `fix(deps): [security] bump ...`, which matches too.
- GitHub Actions updates are committed as `chore(deps)`: no release, since a
  workflow change ships nothing.
- Dependabot cannot give Cargo dev-dependencies their own prefix
  (`prefix-development` is not supported for cargo), and Beam has none: the
  only non-runtime crate is the build-dependency `winresource`, which embeds
  the exe's Windows resources.
- A dependency commit written by hand should use `fix(deps):` too.
