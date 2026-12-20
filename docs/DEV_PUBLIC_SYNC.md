# Dev ↔ Public Repository Convergence & Sync Playbook

SnailXR uses a two-repository model:

- **Private development repository (`stwbzy/SnailXR-dev`)**: exploratory prototypes, hardware benchmark logs, internal plans, and active feature branches.
- **Public repository (`stwbzy/SnailXR`)**: sanitized source tree, public roadmap work (`P0`–`P3`), community PRs, CI/CD release workflows, and public GitHub Releases.

Because the legacy export script (`tools/sync_public_repo.sh` in the dev repo) performs a one-way `rsync --delete` snapshot from dev into public, **uncoordinated commits on either side can silently diverge or be overwritten**. This document records the P3-03 branch convergence audit and establishes a repeatable bidirectional sync cadence.

---

## 1. Branch Convergence Audit (2026-12-20)

Every branch in `SnailXR-dev` ahead of its `main` baseline was audited against the public `SnailXR` tree (`v0.2.0` + P0–P3 roadmap branches):

### 1.1 Ported or Superseded in Public

| Dev Branch | Tip Commit | Summary | Public Status |
| --- | --- | --- | --- |
| `origin/main` / `origin/fix/clippy-main` | `cad0003` | Clear Android clippy warnings (`-D warnings`) | **Already ported** (`886aa6e`) |
| `origin/fix/standable-port-conflict` | `244c044` / `cd6ef4e` | Handle Standable TCP port `39741` conflict + `--with-standable-ports` | **Already ported** (`16096a4`) |
| `origin/ci/cut-actions-cost` | `0cea863` | CI change detection, Rust cache, draft skip, local pre-push hook | **Already ported** (`886aa6e`) |
| `origin/feat/fbt-meta-body` | `95ddca0` (+ 5 prior commits) | Earlier prototype of Meta Body (`SettingId::BODY_ESTIMATOR`, height override, calibration reset, automatic VRChat T-pose) | **Superseded + gap closed in P3-03**: core `META_BODY_V1` (`BODY_SOURCE=4`, rest-pose `MetaSkeleton::t_pose()`, `MetaBodyControl`, supervisor, leg lock, `MetaReset`) landed in `160abbe`/`73211e9`. P3-03 selectively ported the remaining Quest UI height row (`RowId::Height` on Meta Body's Stability page), headset-specific height copy (`ArpaHeightHeadsetSub`/`ArpaHeightHeadsetHelp`), and missing-extension calibration warning (`body_meta.rs`). |
| `origin/feat/color-c0-c3` | `bfa7a18` | Dithered 8-bit present pass (`C3`) and colour-depth benchmark (`C0`) | **Already ported** (`CompositorPrefs::dither` and `tools/color_depth_bench.py` present in public) |
| `origin/perf/av1-vaapi-tiles-lowlat` | `29c46f5` | AV1 VA-API 2×2 multi-tile + Quest low-latency MediaCodec decode | **Already ported** (`v0.1.0`) |
| `origin/perf/arpa-ui-sheet` | `8f0e85a` | Cheaper Arpa sheet & alarms card repaint damage | **Already ported** (`v0.1.0`) |
| `origin/feat/hub-autostart` | `3c0f86c` | SnailXR Server login autostart (`xdg-autostart` / systemd user unit) | **Already ported** (`v0.1.0`) |
| `origin/feat/menu-sleep-integration` | `8cb7577` | Sleep mode, alarms, and 20–150% render scale in Arpa | **Already ported** (`v0.1.0`) |
| `origin/feat/watch-centered-capsule` | `5b40aa0` | Centered wrist watch capsule with panel-only notifications | **Already ported** (`v0.1.0`) |
| `feat/passthrough-pt1..pt5` / `pt4` | `3d347c9` / `e45d595` | Passthrough room layers and window mode (`XR_FB_passthrough`, `XR_FB_triangle_mesh`) | **Already ported** (`v0.1.1`) |

### 1.2 Experimental / Research Branches (Intentionally Kept in Dev)

| Dev Branch | Tip Commit | Summary | Promotion Criteria |
| --- | --- | --- | --- |
| `origin/plan/hsaa-calidad-respuesta` | `05cd4eb` (`Q2`), `f5bb477` (`Q0+Q1`) | HSAA temporal history time constants (ms) and halo-free rectification probes | Requires live visual A/B verification in VRChat/Beat Saber against current HSAA (`v0.2.0`) and zero GPU frame-time regression. |
| `origin/feat/fbt-natural-gait` | `56eb069` (`MAR-0`/`MAR-1`) | Natural gait recording/prototype for SnailXR's own estimated FBT | Needs full gait model evaluation (`MAR-2..6`) and regression tests against `snail-body` fixtures. |
| `origin/feat/ssw-lab-parallax` | `ada00b7` (`SSW-16`) | Static-world depth parallax room benchmark in `ssw-lab` | Research harness only; promote only if SSW depth-reprojection architecture is adopted. |
| `plan/*`, `worktree-*`, `docs/resampling-propio-plan`, `exp/av1-0-and-ui-bench` | various | Internal planning notes, one-off worktrees, and raw hardware bench branches | Never synced to public; archive or prune in dev once superseded. |

---

## 2. Sync Cadence

To ensure `SnailXR-dev` and `SnailXR` never drift silently again:

1. **Before every public release (`vX.Y.Z`)**: perform a mandatory bidirectional reconciliation (Section 3) before tagging.
2. **Bi-weekly / end-of-milestone convergence check** (or after merging any roadmap PR directly into public `main`):
   - Backport public-only commits into `SnailXR-dev` so `SnailXR-dev/main` stays a superset of public code.
   - Audit `git branch -r --no-merged main` in `SnailXR-dev` and classify every branch older than 14 days as *Port*, *Keep experimental*, or *Delete*.
3. **Single source of truth per change**:
   - Public roadmap features, CI/packaging changes, docs, and external PRs should land in `SnailXR` and be merged/cherry-picked back to `SnailXR-dev` within the same milestone.
   - Hardware-specific experiments and private logs stay on named dev branches (`exp/*`, `plan/*`) until promoted.

---

## 3. Repeatable Bidirectional Sync Checklist

### 3.1 Direction A: Public → Dev Backport (Mandatory Before Any Snapshot Sync)

Never run `tools/sync_public_repo.sh` until all commits added directly to public `main` exist in `SnailXR-dev`, otherwise `rsync --delete` will erase them:

```sh
# Inside SnailXR-dev on a dedicated convergence branch:
git checkout -b chore/backport-public-YYYY-MM-DD main
git fetch public main

# Review public commits not yet in dev:
git log --oneline --no-merges main..public/main

# Cherry-pick or merge cleanly, resolving any dev-only path differences:
git cherry-pick -x <commit-range>
```

Keep dev-only paths (`docs/plans/`, `docs/research/`, `tools/sync_public_repo.sh`) untouched in `SnailXR-dev`.

### 3.2 Direction B: Dev → Public Selective Port or Release Sync

For **small targeted fixes/features**, prefer `git cherry-pick` or patch application onto a public PR branch rather than a bulk snapshot overwrite:

```sh
# Export patch from dev and inspect every hunk before applying to public:
git -C /path/to/SnailXR-dev format-patch -1 <sha> --stdout > /tmp/port.patch
git -C /path/to/SnailXR apply --stat /tmp/port.patch
```

For **full release snapshots**, run the dev export script (which strips dev-only directories and runs the automated privacy gate) into a clean public checkout and inspect `git diff --stat` before committing.

### 3.3 Mandatory Sanitization & Privacy Gate

Before pushing any commit or PR to `stwbzy/SnailXR`, verify **all** of the following:

- [ ] **No dev-only paths**: no `docs/plans/`, `docs/research/`, `docs/reviews/`, `reviews/`, `ROADMAP.md`, `*_RESULTS.md`, `*.log`, `*.orig`, or `tools/sync_public_repo.sh`.
- [ ] **No secrets or credentials**: no private keys (`-----BEGIN ... PRIVATE KEY-----`), GitHub/cloud API tokens, or keystore files.
- [ ] **No personal identifiers**: no local user home paths (`/home/<user>/`, `/Users/<user>/`, `C:\Users\<user>\`), headset serial numbers, personal hostnames/machine IDs, personal email addresses, or private LAN IP addresses.
- [ ] **Bilingual i18n parity**: any new `TextId` entries in `crates/snail-ui/src/i18n.rs` include clean English and Spanish translations, and user-facing docs match current protocol/version metadata.
- [ ] **Licenses & third-party notices**: any new crate, font, header, or bundled binary is reflected in `THIRD_PARTY_NOTICES.md` and passes `cargo deny check`.

### 3.4 Pre-Merge Verification Gate

Run the following checks on the public branch before opening or merging the sync PR:

```sh
# 1. Formatting & workspace tests
cargo fmt --all -- --check
cargo test --workspace

# 2. Android (Quest) compilation check
cargo check --target aarch64-linux-android -p snail-quest

# 3. Packaging, AppStream metainfo, and docs links
bash tools/dist/test_packaging.sh
python3 .github/scripts/check-md-links.py
```

---

## 4. Branch Lifecycle Hygiene in `SnailXR-dev`

After a dev branch is ported or superseded in public:

1. Verify its commits are either in public `main` or recorded in the audit table above.
2. Delete the stale remote/local branch in `SnailXR-dev` (`git push origin --delete <branch>`) so future convergence audits only surface truly pending work.

See [RELEASING.md](RELEASING.md) for the full release tagging, signing, and publishing procedure.
