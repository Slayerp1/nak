# Scripts

## Licenses

`licenses.py` writes `THIRD_PARTY_LICENSES` from `Cargo.lock` and `guests/Cargo.lock` with `cargo-about` 0.9.3. It lists the crates linked into `nak`, `nakd`, and `nak-pack` on Windows and Linux, plus the embedded Markdown viewer inside `nak`, grouped by license text. `--check` fails when the file differs, as in the `dependencies` CI job.

```bash
cargo install --locked cargo-about@0.9.3 --features cli
python scripts/licenses.py
python scripts/licenses.py --check
```

## Markdown viewer

`viewer.py` builds `guests/viewer` and writes the compressed `.nak` image to `nak-pack/viewer/viewer.nak.zlib`, which every `nak` embeds. Builds are byte-identical across checkout paths and host platforms. Run it after changing `guests/viewer`. It signs with the public seed `nak-pack/viewer/viewer.seed`: `nak` accepts that key only for its embedded viewer, and `nakd` refuses to start with it. `--check` fails if the committed copy differs from a fresh build, and runs in CI and release workflows.

```bash
python scripts/viewer.py
python scripts/viewer.py --check
```

## Release builds

`release.py` runs each step of `release.yml` so local builds match CI runners. `check-paths` fails if a binary contains paths from the build machine, and `check-test-seams` fails if a binary contains strings from the `e2e-test` feature of `nak-host` and `nakd`.

```bash
python scripts/release.py build --target x86_64-unknown-linux-gnu --tagged
python scripts/release.py check-paths --target x86_64-unknown-linux-gnu
python scripts/release.py check-test-seams --target x86_64-unknown-linux-gnu
```

A release contains `nak-<tag>-x86_64-pc-windows-msvc.zip`, `nak-<tag>-x86_64-unknown-linux-gnu.tar.gz`, `nak-x86_64-pc-windows-msvc.zlib`, `nak-x86_64-unknown-linux-gnu.zlib`, `nak-guests-<tag>.zip` and `update-v1`.

`sign-release.py` verifies the build attestations of a draft release, signs `update-v1`, and publishes the draft as the latest release. Pass `--no-publish` to stop before uploading `update-v1`, `--first-release` when the repository has no latest release yet, or `--dry <folder>` to run the checks and signing against a local folder.

```bash
python scripts/sign-release.py v0.1.0 --key <file> --no-publish
python scripts/sign-release.py v0.1.0 --key <file>
```

Start the script with the key media unplugged. It builds `nak-pack` first, then prompts for the media and waits for the `--key` file to appear.

The checkout's `origin` remote must match `--repo`.

Every first-parent commit since the previous release must be signed by a key in `.github/allowed_signers` of its parent commit. After a lost key, `--trust-signers-from <commit>` verifies the commit that changes `.github/allowed_signers` against the keys it adds.

The signer must be trusted by the key lists in `nak-host/src/update.rs` at every earlier release tag on `main`. After a key rotation, pass `--endorsement` so clients on older releases accept the update.

If publishing fails, re-run the script with the same arguments to finish the release.

In `--dry` mode, place `<file>.attestation.json` beside each `.zlib` file and the guests zip in the JSON format produced by `gh attestation verify --format json`.

## Upstream status

`upstream.py` keeps the pinned issue `Upstream status` current from `.github/upstream.toml`. It reads each issue and pull request of the list on GitHub. For a merged pull request it compares the merge commit with the commit in `.cargo_vcs_info.json` of each later `.crate` on crates.io. The state of each ref lives in a hidden comment at the end of the issue body. `upstream.yml` runs it every Monday.

```bash
python scripts/upstream_test.py
python scripts/upstream.py --print
python scripts/upstream.py --print --list <file> --state <file>
```

`--print` writes the body and the comments to stdout without a write to GitHub. `--state` reads the previous state from a JSON file. `--label` picks a test issue, and `upstream.yml` takes the same label as an input.

## Frame colors

`check-frame-colors.py` fails unless a PNG holds a pixel of each color it names. CI runs it on the first frame of `guests/hello-c`.

```bash
python3 scripts/check-frame-colors.py hello-c.png 11111B 89B4FA
```

## Hardware counters on Linux

`measure-counters.sh` runs the pinned multi-pass measure tests under `perf stat`.

```bash
bash scripts/measure-counters.sh [filter]
```

## Comparing two commits

`measure-compare.py keep <folder>` builds the tree with identical code alignment. It copies the test binaries with `measure_` rows, the guest ELFs and `doom.nak` into `<folder>`. The kept build of a commit goes to `scratch/measure_builds/<tree>`, named by the first 8 characters of the tree of the commit. The tree stays the same when a commit gets new dates.

```bash
python scripts/measure-compare.py keep scratch/measure_builds/$(git rev-parse HEAD^{tree} | cut -c1-8)
```

The compare mode runs named tests on two kept builds and builds no code. A name is the full path of a test or its last `::` part. It has to match exactly one test of the base build. Before the runs the script prints the minutes each test took in its last comparison.

```bash
python scripts/measure-compare.py scratch/measure_builds/<base> scratch/measure_builds/<work> measure_dashboard_render measure_doom_timedemo
```

Each test runs five times per build, alternated, with the order flipped each round. The script prints the five medians and the range of every row. It flags rows whose work median falls outside the base range.

`scratch/measure_builds` keeps the builds of the six newest trees, each dated by the newest commit of its tree. Of the older ones, the newest of each week stays for 28 days. Then the newest of each 30 days stays for 90 more days. `keep` removes the rest after each kept build there.
