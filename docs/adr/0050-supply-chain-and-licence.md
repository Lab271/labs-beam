# 0050. Supply chain and licence: SHA-pinned actions, delayed Dependabot, public registries, Apache-2.0 with SPDX headers

| | |
|---|---|
| **Status** | Accepted |
| **Date** | 2026-04-16 (75c56d7, #34, SHA pins); 2026-07-22 (604c8be Apache-2.0, 45346aa SPDX); 2026-07-30 (b819078 Dependabot, SECURITY.md, NOTICE removed); 2026-10-25 (NOTICE restored, cargo-deny, licence bundle, SPDX in shaders) |
| **Area** | Delivery |
| **Evidence** | `.github/dependabot.yml`; `.github/workflows/*`; `LICENSE`; `SECURITY.md`; `CODE_OF_CONDUCT.md`; Lab271's org rules |
| **egui verdict** | Keep |
| **egui status** | Partial |

## Decision

- Every GitHub Action pinned to a full commit SHA (org rule).
- Dependabot for npm and GitHub Actions, weekly, with a 7-day cooldown --
  "a public repo publishes its dependency tree". Dependabot security updates,
  secret scanning and push protection on.
- Packages from public registries only; there has never been a JFrog
  registry in this repo.
- Relicensed MIT -> Apache-2.0. Every source file carries
  `SPDX-License-Identifier: Apache-2.0` and
  `SPDX-FileCopyrightText: 2025-2026 Schuberg Philis / Lab271`.
- **NOTICE deliberately removed:** Apache-2.0 section 4(d) would oblige every
  fork to carry a NOTICE that adds nothing. *Reversed 2026-10-25, see
  "Amended before going public" below.*
- SECURITY.md reports to abuse@schubergphilis.com and states the code is
  AI-written and unaudited.

## Consequences

- Trailing version comments on pinned SHAs go stale (`actions/checkout@... #
  v4` is actually v7.0.1).
- The removed NOTICE conflicts with the org's OSS release check, which
  expects one (resolved below).

## Amended before going public (2026-10-25)

The org's open-source policy (Schuberg Philis / Lab271 OSS release check)
requires a NOTICE, so the decision to drop it is reversed. The cost noted
above is accepted: a fork carries a short NOTICE. The pre-flight for making
the repo public also found gaps the original decision did not cover:

- **NOTICE is back**, in the house form, and lists the portions that come
  from other projects. `THIRD-PARTY-NOTICES.md` holds the full text for code
  copied into the shaders (webgl-noise, MIT).
- **SPDX headers now cover `shaders/`** too, on the line after `#version`
  where a file has one. Files with webgl-noise code are
  `Apache-2.0 AND MIT`.
- **cargo-deny** runs in CI (`deny.toml`; licences, advisories, bans and
  sources) with the licence allowlist, and only crates.io as a registry.
- **A third-party licence bundle ships in both installers.**
  `release.yml` generates `THIRD-PARTY-LICENSES.html` with `cargo-about`
  (`about.toml`, `about.hbs`) and puts it next to the binary (Windows) and in
  `Beam.app/Contents/Resources` (macOS). egui's fonts (OFL-1.1, Ubuntu Font
  Licence) and mozjpeg (IJG) require their licence text to travel with
  binaries.
- **The wall's login is no longer in the tree.** The user and host
  moved to the private `LAB271/labs-videowall-config`.

## Porting to egui

**Keep.** Prototype: actions SHA-pinned (including `actions/setup-dotnet`);
SPDX headers on every `.rs` file; `license = "Apache-2.0"` in `Cargo.toml`;
crates from crates.io. Done: `.github/dependabot.yml` with `cargo` and
`github-actions`, weekly, 7-day cooldown, minor and patch grouped, `velopack`
and the vendored nokhwa bindings excluded. `cargo-deny` in CI was
added on 2026-10-25 (see above).

The commit prefixes make Cargo updates (`fix(deps)`) bump a patch release and
Actions updates (`chore(deps)`) bump none; see
[0045](0045-release-by-hand-bump-from-commits.md) (#44).
