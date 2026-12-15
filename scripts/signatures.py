import argparse
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

ALLOWED_SIGNERS_FILE = ".github/allowed_signers"
KEY_LISTED_LATE_THROUGH = "8e982aaebed20e452d2c12db32c4fa209b4d85f9"
KEY_SWITCH = "1cdd751040bef7729c2c3721f9a8db31bb495099"
GOOD_SIGNATURE = re.compile(r'^Good "git" signature for \S+ with ', re.MULTILINE)
ALL_ZEROS = re.compile(r"^0+$")
PUSH_TOOL = "commits reach main through the owner's push tool, which signs them"


def main():
    parser = argparse.ArgumentParser(description="Check the SSH signatures of the first-parent commits of a branch.")
    commands = parser.add_subparsers(dest="command", required=True)
    check = commands.add_parser("check", help="check the first-parent commits after <from> up to <to>")
    check.add_argument("start", metavar="<from>", nargs="?", default="",
                       help="the commit before the push, all zeros or left out for the whole history")
    check.add_argument("tip", metavar="<to>", help="the commit of the push")
    args = parser.parse_args()
    try:
        check_push(Path.cwd(), args.start, args.tip)
    except SignatureError as error:
        print(f"error: {error}", file=sys.stderr)
        print(PUSH_TOOL, file=sys.stderr)
        return 1
    return 0


class SignatureError(Exception):
    pass


@dataclass(frozen=True)
class PinnedCommits:
    key_listed_late_through: str | None
    key_switch: str | None


PINNED_COMMITS = PinnedCommits(KEY_LISTED_LATE_THROUGH, KEY_SWITCH)


def check_push(repo, start, tip):
    commit = find_commit(repo, tip)
    if commit is None:
        raise SignatureError(f"{tip} is not a commit of {repo}")
    if not holds_key(read_allowed_signers(repo, commit)) and find_first_key_commit(repo, commit) is None:
        print(f"{ALLOWED_SIGNERS_FILE} at {commit} has no keys, signatures are not checked")
        return
    previous = None if ALL_ZEROS.match(start) else find_commit(repo, start)
    check_signatures(repo, previous, commit)


def check_signatures(repo, previous, tip, trusted=None, pinned=PINNED_COMMITS):
    start = find_first_key_commit(repo, tip)
    commits = list_first_parent_commits(repo, previous, tip)
    if start in commits:
        commits = commits[commits.index(start):]
        print(f"checking signatures of {len(commits)} commits from {start} "
              f"(where {ALLOWED_SIGNERS_FILE} first added a key)")
    else:
        print(f"checking signatures of {len(commits)} commits since {previous}")
    listed_late = find_commits_listed_late(repo, pinned.key_listed_late_through)
    key_switch = find_commit(repo, pinned.key_switch)
    for commit in commits:
        if commit in listed_late:
            keys_from = find_commit(repo, pinned.key_listed_late_through)
        elif commit in (start, trusted, key_switch):
            keys_from = commit
        else:
            keys_from = find_commit(repo, f"{commit}^1")
        verify_commit(repo, commit, keys_from)
    print(f"verified the signatures of {len(commits)} commits")


def check_trusted_commit(repo, name, tip):
    commit = find_commit(repo, name)
    if commit is None:
        raise SignatureError(f"--trust-signers-from {name} is not a commit of {repo}")
    if commit not in list_first_parent_commits(repo, None, tip):
        raise SignatureError(f"--trust-signers-from {commit} is not on the first-parent history of {tip}")
    parent = find_commit(repo, f"{commit}^1")
    if find_blob(repo, commit) == (None if parent is None else find_blob(repo, parent)):
        raise SignatureError(f"--trust-signers-from {commit} does not change {ALLOWED_SIGNERS_FILE}")
    print(f"--trust-signers-from {commit}, verified against {ALLOWED_SIGNERS_FILE} at {commit}")
    return commit


def holds_key(signers):
    return any(line.strip() and not line.strip().startswith(b"#") for line in signers.splitlines())


def read_allowed_signers(repo, commit):
    blob = None if commit is None else find_blob(repo, commit)
    if blob is None:
        return b""
    result = subprocess.run(["git", "cat-file", "blob", blob], cwd=repo, capture_output=True)
    if result.returncode != 0:
        raise SignatureError(f"git cat-file of {ALLOWED_SIGNERS_FILE} at {commit} failed")
    return result.stdout


def find_first_key_commit(repo, tip):
    changes = capture_text(repo, ["git", "rev-list", "--first-parent", "--reverse", tip, "--", ALLOWED_SIGNERS_FILE])
    return next((commit for commit in changes.split() if holds_key(read_allowed_signers(repo, commit))), None)


def find_commits_listed_late(repo, through):
    commit = find_commit(repo, through)
    if commit is None:
        return set()
    return set(list_first_parent_commits(repo, None, commit))


def list_first_parent_commits(repo, previous, tip):
    revisions = [tip] if previous is None else [tip, f"^{previous}"]
    return capture_text(repo, ["git", "rev-list", "--first-parent", "--reverse", *revisions, "--"]).split()


def verify_commit(repo, commit, keys_from):
    with tempfile.TemporaryDirectory() as temp:
        signers = Path(temp) / "allowed_signers"
        signers.write_bytes(read_allowed_signers(repo, keys_from))
        command = ["git", "-c", f"gpg.ssh.allowedSignersFile={signers}", "verify-commit", commit]
        result = subprocess.run(command, cwd=repo, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if result.returncode != 0 or GOOD_SIGNATURE.search(result.stderr) is None:
        detail = " ".join(result.stderr.split()) or "unsigned"
        raise SignatureError(
            f"commit {commit} failed verification against {ALLOWED_SIGNERS_FILE} at {keys_from}: {detail}")


def find_commit(repo, name):
    if not name:
        return None
    result = subprocess.run(["git", "rev-parse", "--verify", "--quiet", f"{name}^{{commit}}"], cwd=repo,
                            capture_output=True, text=True)
    return result.stdout.strip() if result.returncode == 0 else None


def find_blob(repo, commit):
    result = subprocess.run(["git", "rev-parse", "--verify", "--quiet", f"{commit}:{ALLOWED_SIGNERS_FILE}"],
                            cwd=repo, capture_output=True, text=True)
    return result.stdout.strip() if result.returncode == 0 else None


def capture_text(repo, command):
    result = subprocess.run(command, cwd=repo, capture_output=True, text=True, encoding="utf-8")
    if result.returncode != 0:
        raise SignatureError(f"{' '.join(command[:3])} failed: {result.stderr.strip()}")
    return result.stdout


if __name__ == "__main__":
    sys.exit(main())
