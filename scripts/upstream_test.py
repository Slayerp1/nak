import datetime
import unittest

import upstream

MERGED_AT = "2026-11-30T10:00:00Z"
ENTRY = {"crate": "quinn-proto", "repo": "quinn-rs/quinn", "refs": [3040], "text": "Per stream receive window."}
KEY = "quinn-rs/quinn#3040"
URL = "https://github.com/quinn-rs/quinn/pull/3040"


class UpstreamTest(unittest.TestCase):
    def test_a_release_of_the_older_line_after_a_newer_alpha_is_found(self):
        versions = [version("0.12.0-alpha.1", "2026-12-01"), version("0.11.20", "2026-12-05")]
        checked = {"0.12.0-alpha.1": False}
        candidates = upstream.list_candidates(versions, MERGED_AT, checked)
        self.assertEqual([candidate["num"] for candidate in candidates], ["0.11.20"])

    def test_versions_published_before_the_merge_are_skipped(self):
        versions = [version("0.11.19", "2026-09-30"), version("0.11.20", "2026-12-05")]
        candidates = upstream.list_candidates(versions, MERGED_AT, {})
        self.assertEqual([candidate["num"] for candidate in candidates], ["0.11.20"])

    def test_a_yanked_release_moves_the_ref_back_with_a_comment(self):
        released = ref("released", "0.11.20")
        versions = [version("0.11.20", "2026-12-05", yanked=True)]
        stage = upstream.find_release_stage({"0.11.20": True}, versions)
        self.assertEqual(stage, {"stage": "merged", "version": None})
        comments = upstream.build_comments([ENTRY], state(released), state(ref(**stage)))
        self.assertEqual(len(comments), 1)
        self.assertIn("is back to merged on 0.11.x after quinn-proto 0.11.20 was yanked", comments[0])

    def test_a_pre_release_and_the_stable_release_each_get_one_comment(self):
        versions = [version("0.12.0-rc.1", "2026-12-02"), version("0.12.0-rc.2", "2026-12-04"),
                    version("0.12.0", "2026-12-08")]
        checked = {"0.12.0-rc.1": True}
        prereleased = upstream.find_release_stage(checked, versions)
        self.assertEqual(prereleased, {"stage": "prereleased", "version": "0.12.0-rc.1"})
        candidates = upstream.list_candidates(versions, MERGED_AT, checked)
        self.assertEqual([candidate["num"] for candidate in candidates], ["0.12.0"])
        released = upstream.find_release_stage({**checked, "0.12.0": True}, versions)
        self.assertEqual(released, {"stage": "released", "version": "0.12.0"})
        first = upstream.build_comments([ENTRY], state(ref("merged")), state(ref(**prereleased)))
        second = upstream.build_comments([ENTRY], state(ref(**prereleased)), state(ref(**released)))
        self.assertEqual((len(first), len(second)), (1, 1))
        self.assertEqual(upstream.list_candidates(versions, MERGED_AT, {**checked, "0.12.0": True}), [])

    def test_the_first_run_and_a_new_ref_stay_silent(self):
        current = state(ref("released", "0.11.20"))
        self.assertEqual(upstream.build_comments([ENTRY], {}, current), [])
        self.assertEqual(upstream.build_comments([ENTRY], {"refs": {"quinn-rs/quinn#1": ref("open")}}, current), [])

    def test_a_draft_marked_ready_stays_silent(self):
        self.assertEqual(upstream.build_comments([ENTRY], state(ref("draft")), state(ref("open"))), [])
        self.assertEqual(len(upstream.build_comments([ENTRY], state(ref("open")), state(ref("closed")))), 1)

    def test_the_state_survives_the_body_with_a_closing_marker_inside(self):
        current = state(ref("merged"))
        current["refs"][KEY]["base"] = "evil-->branch"
        current["newest"] = {"quinn-proto": "0.11.19"}
        body = upstream.build_body([ENTRY], current, datetime.datetime(2026, 12, 9))
        self.assertEqual(upstream.read_state(body.replace("\n", "\r\n")), current)


def version(num, day, yanked=False):
    return {"num": num, "created_at": f"{day}T12:00:00.000000Z", "yanked": yanked}


def ref(stage, version=None):
    return {"url": URL, "stage": stage, "version": version, "base": "0.11.x", "crate": "quinn-proto"}


def state(found):
    return {"refs": {KEY: found}, "newest": {}}


if __name__ == "__main__":
    unittest.main()
