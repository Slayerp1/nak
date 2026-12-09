import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from release import (RELEASE_TARGETS, ReleaseError, cut_changelog_section, format_guests_name, format_update_name,
                     list_release_assets, read_target_dir)
from signatures import (ALLOWED_SIGNERS_FILE, SignatureError, check_signatures, check_trusted_commit, holds_key,
                        read_allowed_signers)

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_REPOSITORY = "nak-labs/nak"
WORKFLOW = ".github/workflows/release.yml"
UPDATE_FILE = "update-v1"
DRY_ATTESTATION_SUFFIX = ".attestation.json"
RUNNER_ENVIRONMENT = "github-hosted"
KEY_LIST_FILE = "nak-host/src/update.rs"
KEY_POLL_SECS = 1
SIGNING_PATHS = (
    "nak-pack",
    "nak-abi",
    "nak-transport",
    "Cargo.toml",
    "Cargo.lock",
    ".cargo",
    "scripts/sign-release.py",
    "scripts/release.py",
    "scripts/signatures.py",
    ALLOWED_SIGNERS_FILE,
)
TAG_FORM = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
GITHUB_REMOTE = re.compile(
    r"^(?:https://(?:[^@/]+@)?github\.com/|ssh://git@github\.com(?::22)?/|git@github\.com:)([^/]+/[^/]+?)(?:\.git)?/?$",
    re.IGNORECASE,
)
KEY_LIST = re.compile(r"const (COMPILED|REVOKED)_UPDATE_KEYS: \[\[u8; 32\]; \d+\] = \[(.*?)\];", re.DOTALL)
NO_RELEASE = "release not found"
UPDATE_MAGIC = b"NAKU"
UPDATE_FORMAT = 1


def main():
    parser = argparse.ArgumentParser(description="Sign the update manifest of a draft release and publish it.")
    parser.add_argument("tag", help="the tag of the draft, such as v0.1.0")
    parser.add_argument("--key", required=True, type=Path,
                        help="path to the 32-byte update key (waited for after nak-pack builds)")
    parser.add_argument("--endorsement", type=Path, help="the endorsement file of the key")
    parser.add_argument("--first-release", action="store_true", help="sign a release while no release is latest")
    parser.add_argument("--repo", default=DEFAULT_REPOSITORY, help="the repository of the draft")
    parser.add_argument("--trust-signers-from", metavar="COMMIT",
                        help=f"after a lost key, verify the commit that changes {ALLOWED_SIGNERS_FILE} with its keys")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--dry", type=Path, help="sign the files of a local release build in this folder")
    modes.add_argument("--no-publish", action="store_true", help="stop before the upload of the manifest")
    args = parser.parse_args()
    try:
        sign_release(args)
    except (SignError, ReleaseError, SignatureError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


class SignError(Exception):
    pass


def sign_release(args):
    if TAG_FORM.match(args.tag) is None:
        raise SignError(f"{args.tag} is not a tag of the form vX.Y.Z")
    version = read_tag_version(args.tag)
    source = Path(capture_text(["git", "rev-parse", "--show-toplevel"], Path.cwd()).strip())
    check_origin(source, args.repo)
    commit = find_tag_commit(source, args.tag)
    print(f"{args.tag} at commit {commit} of {source}")
    check_signing_tree(commit)
    if not is_ancestor(source, commit, "refs/heads/main"):
        raise SignError(f"the commit of {args.tag} is not on the local main")
    earlier = list_earlier_releases(source, version)
    check_commit_signatures(source, args.tag, commit, earlier, args.trust_signers_from)
    nak_pack = build_nak_pack()
    latest = None
    if args.dry is None:
        check_remote_tag(source, args.tag, commit)
        latest = find_latest_release(args.repo, version, args.first_release)
    with tempfile.TemporaryDirectory() as temp:
        folder = Path(temp)
        results = []
        if args.dry is None:
            draft = read_draft(args.repo, args.tag)
            digests = read_draft_digests(draft, args.tag)
            for file in download_attested_files(args.repo, args.tag, folder, digests):
                results += verify_attestation(args.repo, file, args.tag, commit)
        else:
            digests = read_folder_digests(args.dry, args.tag)
            for file in copy_attested_files(args.dry, args.tag, folder):
                results += read_dry_attestation(args.dry, file)
        check_attested(results, digests, args.repo, args.tag, commit)
        files = [folder / format_update_name(target) for target in RELEASE_TARGETS]
        changelog_text = capture_text(["git", "show", f"{commit}:CHANGELOG.md"], source)
        changelog = folder / "CHANGELOG.md"
        changelog.write_text(changelog_text, encoding="utf-8", newline="\n")
        notes = folder / "notes.md"
        section = cut_changelog_section(changelog_text, ".".join(map(str, version)))
        notes.write_text(section, encoding="utf-8", newline="\n")
        manifest = folder / UPDATE_FILE
        command = [str(nak_pack), "sign-update", *map(str, files), "--release", ".".join(map(str, version))]
        command += ["--key", str(args.key), "--changelog", str(changelog), "--out", str(manifest)]
        if args.endorsement is not None:
            command += ["--endorsement", str(args.endorsement)]
        wait_for_key(args.key)
        run(command, ROOT)
        signer, endorser = read_manifest_keys(manifest.read_bytes())
        releases = sorted({*earlier, *([latest] if latest else []), args.tag}, key=read_tag_version)
        check_signer_of_releases(source, releases, signer, endorser)
        manifest_digest = calculate_sha256(manifest)
        if args.dry is not None:
            shutil.copyfile(manifest, args.dry / UPDATE_FILE)
            print(f"wrote {args.dry / UPDATE_FILE}, sha256 {manifest_digest}")
            return
        if args.no_publish:
            print(f"{UPDATE_FILE} sha256 {manifest_digest}, {manifest.stat().st_size} bytes, the draft stays as it is")
            return
        upload_manifest(args.repo, args.tag, draft, manifest, manifest_digest)
        check_draft_unchanged(args.repo, args.tag, draft, digests, manifest_digest)
        publish(args.repo, args.tag, notes)


def check_origin(source, repo):
    url = capture_text(["git", "remote", "get-url", "origin"], source).strip()
    match = GITHUB_REMOTE.match(url)
    if match is None or match.group(1).lower() != repo.lower():
        raise SignError(f"origin of {source} is {url}, expected {repo}")


def find_tag_commit(source, tag):
    result = subprocess.run(["git", "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}"], cwd=source,
                            capture_output=True, text=True)
    if result.returncode != 0:
        raise SignError(f"the tag {tag} is not in {source}, fetch it first")
    return result.stdout.strip()


def check_signing_tree(commit):
    changed = capture_text(["git", "status", "--porcelain", "--", *SIGNING_PATHS], ROOT).strip()
    if changed:
        raise SignError(f"the signing code in {ROOT} has changes:\n{changed}")
    head = capture_text(["git", "rev-parse", "HEAD"], ROOT).strip()
    if head != commit and not is_ancestor(ROOT, head, "refs/heads/main"):
        raise SignError(f"HEAD of {ROOT} is not on the local main and differs from the tagged commit")


def is_ancestor(repo, commit, ref):
    return subprocess.run(["git", "merge-base", "--is-ancestor", commit, ref], cwd=repo).returncode == 0


def list_earlier_releases(source, version):
    tags = capture_text(["git", "tag", "--merged", "refs/heads/main", "--list", "v*"], source).split()
    earlier = [tag for tag in tags if TAG_FORM.match(tag) and read_tag_version(tag) < version]
    return sorted(earlier, key=read_tag_version)


def read_tag_version(tag):
    return tuple(int(part) for part in TAG_FORM.match(tag).groups())


def check_commit_signatures(source, tag, commit, earlier, trusted):
    if not holds_key(read_allowed_signers(source, commit)):
        raise SignError(f"{ALLOWED_SIGNERS_FILE} at {tag} has no keys, add a maintainer SSH public key")
    if trusted is not None:
        trusted = check_trusted_commit(source, trusted, tag)
    check_signatures(source, earlier[-1] if earlier else None, commit, trusted)


def build_nak_pack():
    run(["cargo", "build", "--quiet", "--release", "--locked", "--offline", "-p", "nak-pack"], ROOT)
    suffix = ".exe" if os.name == "nt" else ""
    return read_target_dir() / "release" / f"nak-pack{suffix}"


def check_remote_tag(source, tag, commit):
    lines = capture_text(["git", "ls-remote", "origin", f"refs/tags/{tag}", f"refs/tags/{tag}^{{}}"], source).split()
    refs = dict(zip(lines[1::2], lines[0::2]))
    remote = refs.get(f"refs/tags/{tag}^{{}}", refs.get(f"refs/tags/{tag}"))
    if remote != commit:
        raise SignError(f"the tag {tag} of origin points at {remote}, the local tag at {commit}")


def find_latest_release(repo, version, first_release):
    result = subprocess.run(["gh", "release", "view", "--repo", repo, "--json", "tagName"], capture_output=True,
                            text=True)
    if result.returncode != 0:
        if NO_RELEASE not in result.stderr:
            raise SignError(f"gh release view failed: {result.stderr.strip()}")
        if not first_release:
            raise SignError(f"{repo} does not have a latest release, pass --first-release for the first one")
        print(f"{repo} does not have a latest release yet")
        return None
    if first_release:
        raise SignError(f"{repo} has a latest release already, --first-release does not apply")
    latest = json.loads(result.stdout)["tagName"]
    match = TAG_FORM.match(latest)
    if match is None:
        raise SignError(f"the latest release {latest} is not of the form vX.Y.Z")
    latest_version = tuple(int(part) for part in match.groups())
    if version <= latest_version:
        raise SignError(f"the latest release is {latest}, and {repo} publishes only a release above it")
    print(f"the latest release is {latest}")
    return latest


def read_draft(repo, tag):
    fields = "isDraft,databaseId,assets,tagName"
    draft = json.loads(capture_text(["gh", "release", "view", tag, "--repo", repo, "--json", fields], ROOT))
    if not draft["isDraft"]:
        raise SignError(f"the release {tag} is published already")
    return draft


def read_draft_digests(draft, tag):
    digests = {}
    for asset in draft["assets"]:
        digest = asset.get("digest") or ""
        if not digest.startswith("sha256:"):
            raise SignError(f"the asset {asset['name']} of the draft does not carry a sha256 digest")
        digests[asset["name"]] = digest.removeprefix("sha256:")
    digests.pop(UPDATE_FILE, None)
    check_asset_set(digests, tag)
    return digests


def read_folder_digests(dry, tag):
    names = [path for path in dry.iterdir()
             if path.is_file() and path.name != UPDATE_FILE and not path.name.endswith(DRY_ATTESTATION_SUFFIX)]
    digests = {path.name: calculate_sha256(path) for path in names}
    check_asset_set(digests, tag)
    return digests


def check_asset_set(digests, tag):
    expected = set(list_release_assets(tag))
    missing = sorted(expected - set(digests))
    extra = sorted(set(digests) - expected)
    if missing or extra:
        raise SignError(f"the files of {tag} differ from the release, missing {missing}, extra {extra}")


def download_attested_files(repo, tag, folder, digests):
    command = ["gh", "release", "download", tag, "--repo", repo, "--dir", str(folder)]
    for name in list_attested_names(tag):
        command += ["--pattern", name]
    run(command, ROOT)
    files = list_attested_files(folder, tag)
    for file in files:
        if calculate_sha256(file) != digests.get(file.name):
            raise SignError(f"the download of {file.name} differs from the digest of the draft")
    return files


def copy_attested_files(dry, tag, folder):
    for name in list_attested_names(tag):
        shutil.copyfile(dry / name, folder / name)
    return list_attested_files(folder, tag)


def list_attested_names(tag):
    return sorted([format_guests_name(tag), *(format_update_name(target) for target in RELEASE_TARGETS)])


def list_attested_files(folder, tag):
    found = sorted(path.name for path in folder.iterdir())
    expected = list_attested_names(tag)
    if found != expected:
        raise SignError(f"found files {found} to verify, expected {expected}")
    return [folder / name for name in expected]


def read_dry_attestation(dry, file):
    path = dry / f"{file.name}{DRY_ATTESTATION_SUFFIX}"
    if not path.is_file():
        raise SignError(f"{path} is missing (expected gh attestation verify output for {file.name})")
    return json.loads(path.read_text(encoding="utf-8"))


def verify_attestation(repo, file, tag, commit):
    command = ["gh", "attestation", "verify", str(file), "--repo", repo]
    command += ["--signer-workflow", f"{repo}/{WORKFLOW}", "--source-ref", f"refs/tags/{tag}"]
    command += ["--source-digest", commit, "--deny-self-hosted-runners", "--format", "json"]
    result = subprocess.run(command, cwd=ROOT, capture_output=True)
    if result.returncode != 0:
        raise SignError(f"the attestation of {file.name} failed: {result.stderr.decode(errors='replace').strip()}")
    return json.loads(result.stdout)


def check_attested(results, digests, repo, tag, commit):
    expected = {
        "sourceRepositoryURI": f"https://github.com/{repo}",
        "sourceRepositoryRef": f"refs/tags/{tag}",
        "sourceRepositoryDigest": commit,
        "buildSignerURI": f"https://github.com/{repo}/{WORKFLOW}@refs/tags/{tag}",
        "runnerEnvironment": RUNNER_ENVIRONMENT,
    }
    attested = set()
    mismatches = []
    for result in results:
        verification = result.get("verificationResult", {})
        certificate = verification.get("signature", {}).get("certificate", {})
        wrong = [f"{name} is {certificate.get(name)!r}" for name, value in expected.items()
                 if certificate.get(name) != value]
        if wrong:
            mismatches.append(", ".join(wrong))
            continue
        for subject in verification.get("statement", {}).get("subject", []):
            attested.add((subject.get("name"), subject.get("digest", {}).get("sha256")))
    for name, digest in sorted(digests.items()):
        if (name, digest) not in attested:
            reasons = f", other attestations: {', '.join(mismatches)}" if mismatches else ""
            raise SignError(f"{name} with sha256 {digest} is not attested by {WORKFLOW} at {commit}{reasons}")
        print(f"{name}: attested, sha256 {digest}")


def read_manifest_keys(data):
    offset = 0

    def take(count):
        nonlocal offset
        if offset + count > len(data):
            raise SignError(f"{UPDATE_FILE} ends early")
        offset += count
        return data[offset - count:offset]

    if take(4) != UPDATE_MAGIC or int.from_bytes(take(2), "little") != UPDATE_FORMAT:
        raise SignError(f"{UPDATE_FILE} does not start with the header of format {UPDATE_FORMAT}")
    take(6)
    for _ in range(take(1)[0]):
        take(take(1)[0])
        take(32 + 4 + 4)
    take(int.from_bytes(take(4), "little"))
    endorser = None
    if take(1)[0] == 1:
        endorser = take(32)
        take(8 + 64)
    signer = take(32)
    take(64)
    if offset != len(data):
        raise SignError(f"{UPDATE_FILE} holds bytes after its signature")
    return signer, endorser


def wait_for_key(key):
    if key.exists():
        return
    print(f"plug in the key media, signing will start once {key} is available", flush=True)
    while not key.exists():
        time.sleep(KEY_POLL_SECS)


def check_signer_of_releases(source, releases, signer, endorser):
    checked = set()
    for tag in releases:
        compiled, revoked = read_key_lists(source, find_tag_commit(source, tag))
        lists = (frozenset(compiled), frozenset(revoked))
        if lists not in checked:
            checked.add(lists)
            check_trusted_signer(f"{KEY_LIST_FILE} of {tag}", compiled, revoked, signer, endorser)


def check_trusted_signer(where, compiled, revoked, signer, endorser):
    if signer in revoked:
        raise SignError(f"signer {signer.hex()} is revoked in {where}")
    if signer in compiled:
        print(f"signer {signer.hex()} is trusted directly in {where}")
        return
    if endorser is not None and endorser in compiled and endorser not in revoked:
        print(f"signer {signer.hex()} is endorsed by {endorser.hex()} in {where}")
        return
    raise SignError(f"signer {signer.hex()} is not trusted by {where}")


def read_key_lists(source, commit):
    text = capture_text(["git", "show", f"{commit}:{KEY_LIST_FILE}"], source)
    lists = {}
    for kind, body in KEY_LIST.findall(text):
        values = bytes(int(value, 16) for value in re.findall(r"0x([0-9a-fA-F]{2})", body))
        if len(values) % 32:
            raise SignError(f"a key of {kind} in {KEY_LIST_FILE} at {commit} is not 32 bytes")
        lists[kind] = {values[index:index + 32] for index in range(0, len(values), 32)}
    if set(lists) != {"COMPILED", "REVOKED"}:
        raise SignError(f"{KEY_LIST_FILE} at {commit} does not hold both key lists")
    return lists["COMPILED"], lists["REVOKED"]


def upload_manifest(repo, tag, draft, manifest, manifest_digest):
    uploaded = next((asset for asset in draft["assets"] if asset["name"] == UPDATE_FILE), None)
    if uploaded is not None and uploaded.get("digest") == f"sha256:{manifest_digest}":
        print(f"the draft holds this {UPDATE_FILE} already")
        return
    run(["gh", "release", "upload", tag, "--repo", repo, "--clobber", str(manifest)], ROOT)


def check_draft_unchanged(repo, tag, draft, digests, manifest_digest):
    current = read_draft(repo, tag)
    if current["databaseId"] != draft["databaseId"]:
        raise SignError(f"the draft {tag} was replaced by another release")
    now = read_draft_digests(current, tag)
    if now != digests:
        raise SignError(f"the files of the draft {tag} changed after their check")
    uploaded = next((asset for asset in current["assets"] if asset["name"] == UPDATE_FILE), {})
    if uploaded.get("digest") != f"sha256:{manifest_digest}":
        raise SignError(f"the {UPDATE_FILE} of the draft differs from the signed one")


def publish(repo, tag, notes):
    command = ["gh", "release", "edit", tag, "--repo", repo, "--draft=false", "--title", tag]
    command += ["--notes-file", str(notes), "--latest"]
    print("+ " + " ".join(command), flush=True)
    if subprocess.run(command, cwd=ROOT).returncode != 0:
        raise SignError(f"publishing {tag} failed, re-run this script with the same arguments to finish")
    released = json.loads(capture_text(["gh", "release", "view", tag, "--repo", repo, "--json", "isImmutable"], ROOT))
    if not released["isImmutable"]:
        raise SignError(f"{tag} is published but its release is mutable, turn on release immutability for {repo}")
    print(f"published {tag}, immutable")


def calculate_sha256(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


def run(command, cwd):
    print("+ " + " ".join(command), flush=True)
    if subprocess.run(command, cwd=cwd).returncode != 0:
        raise SignError(f"{' '.join(command[:3])} failed")


def capture_text(command, cwd):
    result = subprocess.run(command, cwd=cwd, capture_output=True, text=True, encoding="utf-8")
    if result.returncode != 0:
        raise SignError(f"{' '.join(command[:3])} failed: {result.stderr.strip()}")
    return result.stdout


if __name__ == "__main__":
    sys.exit(main())
