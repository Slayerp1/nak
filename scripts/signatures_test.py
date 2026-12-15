import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from signatures import PinnedCommits, SignatureError, check_signatures

BACKDATED = "2026-01-01T00:00:00+00:00"
KEY_NAMES = ("machine", "old", "new", "stranger")


class SignaturesTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.keys_dir = tempfile.TemporaryDirectory()
        cls.keys = {name: create_key(Path(cls.keys_dir.name), name) for name in KEY_NAMES}

    @classmethod
    def tearDownClass(cls):
        cls.keys_dir.cleanup()

    def setUp(self):
        self.repo_dir = tempfile.TemporaryDirectory()
        self.repo = Path(self.repo_dir.name)
        run_git(self.repo, "init", "-q", "-b", "main")
        run_git(self.repo, "config", "user.name", "owner")
        run_git(self.repo, "config", "user.email", "owner@example.com")
        run_git(self.repo, "config", "gpg.format", "ssh")
        self.first = self.commit("old", signers=["machine"])
        self.commit("old")
        self.listed_late_through = self.commit("old", signers=["machine", "old"])
        self.key_switch = self.commit("new", signers=["machine", "new"])
        self.after_switch = self.commit("new")
        self.pinned = PinnedCommits(self.listed_late_through, self.key_switch)

    def tearDown(self):
        self.repo_dir.cleanup()

    def test_the_commits_signed_before_their_key_was_listed_and_the_key_switch_pass_with_the_pins(self):
        check_signatures(self.repo, None, self.after_switch, pinned=self.pinned)

    def test_the_first_commit_fails_without_the_pins(self):
        with self.assertRaisesRegex(SignatureError, self.first):
            check_signatures(self.repo, None, self.after_switch, pinned=PinnedCommits(None, None))

    def test_the_key_switch_fails_without_its_pin(self):
        with self.assertRaisesRegex(SignatureError, self.key_switch):
            check_signatures(self.repo, None, self.after_switch, pinned=PinnedCommits(self.listed_late_through, None))

    def test_the_old_key_after_the_pinned_range_fails_with_a_backdated_date(self):
        forged = self.commit("old", date=BACKDATED)
        with self.assertRaisesRegex(SignatureError, forged):
            check_signatures(self.repo, None, forged, pinned=self.pinned)

    def test_an_unknown_key_after_the_switch_fails(self):
        stranger = self.commit("stranger")
        with self.assertRaisesRegex(SignatureError, stranger):
            check_signatures(self.repo, None, stranger, pinned=self.pinned)

    def test_a_later_release_checks_only_its_range_with_the_parent_lists(self):
        later = self.commit("new")
        check_signatures(self.repo, self.after_switch, later, pinned=self.pinned)

    def commit(self, signer, signers=None, date=None):
        target = self.repo / ".github" / "allowed_signers"
        if signers is not None:
            target.parent.mkdir(exist_ok=True)
            target.write_text("".join(f"owner {self.keys[name][1]}\n" for name in signers), encoding="utf-8")
        else:
            notes = self.repo / "notes.txt"
            with notes.open("a", encoding="utf-8") as file:
                file.write("line\n")
        run_git(self.repo, "add", "-A")
        env = None if date is None else {**os.environ, "GIT_AUTHOR_DATE": date, "GIT_COMMITTER_DATE": date}
        key_path = self.keys[signer][0].as_posix()
        run_git(self.repo, "-c", f"user.signingkey={key_path}", "commit", "-q", "-S", "-m", signer, env=env)
        return run_git(self.repo, "rev-parse", "HEAD").strip()


def create_key(folder, name):
    path = folder / name
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", name, "-f", str(path)], check=True)
    public = path.with_suffix(".pub").read_text(encoding="utf-8").split()
    return path, f"{public[0]} {public[1]}"


def run_git(repo, *args, env=None):
    result = subprocess.run(["git", *args], cwd=repo, capture_output=True, text=True, env=env)
    if result.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {result.stderr.strip()}")
    return result.stdout


if __name__ == "__main__":
    unittest.main()
