import argparse
import datetime
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIST_FILE = ROOT / ".github" / "upstream.toml"
ISSUE_REPO = "nak-labs/nak"
DEFAULT_LABEL = "upstream-status"
ISSUE_TITLE = "Upstream status"
LABEL_COLOR = "ededed"
GITHUB_API = "https://api.github.com"
GITHUB_API_VERSION = "2022-11-28"
CRATES_API = "https://crates.io/api/v1/crates"
CRATE_FILES = "https://static.crates.io/crates"
USER_AGENT = "nak-upstream-status (https://github.com/nak-labs/nak)"
MAINTAINERS = ("OWNER", "MEMBER", "COLLABORATOR")
CONTAINED = ("ahead", "identical")
QUIET_STAGES = ("open", "draft")
MERGE_SKEW = datetime.timedelta(minutes=5)
CRATES_API_PAUSE_SECONDS = 1
MAX_CRATE_BYTES = 64 * 1024 * 1024
MAX_VCS_INFO_BYTES = 64 * 1024
MAX_BODY_CHARS = 65536
RETRIES = 3
RETRY_SECONDS = 5
NEXT_PAGE = re.compile(r'<([^>]+)>;\s*rel="next"')
STATE_BLOCK = re.compile(r"<!-- upstream-state\r?\n(.*?)\r?\n-->", re.DOTALL)
PIN_MUTATION = "mutation($id: ID!) { pinIssue(input: {issueId: $id}) { issue { number } } }"


def main():
    parser = argparse.ArgumentParser(description="Keep the pinned issue of the upstream changes NAK waits for current.")
    parser.add_argument("--list", type=Path, default=LIST_FILE, help="the list of entries, .github/upstream.toml by default")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ISSUE_REPO),
                        help="the repository of the issue")
    parser.add_argument("--label", default=DEFAULT_LABEL, help="the label of the issue, upstream-status by default")
    parser.add_argument("--state", type=Path, help="a JSON file with the previous state (the issue body is not read)")
    parser.add_argument("--print", action="store_true", dest="dry",
                        help="print the body and the comments, without a write to GitHub")
    args = parser.parse_args()
    try:
        run(find_token(), args)
    except (UpstreamError, urllib.error.URLError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


class UpstreamError(Exception):
    pass


def run(token, args):
    entries = read_entries(args.list)
    issue = find_issue(token, args.repo, args.label)
    if args.state:
        previous = json.loads(args.state.read_text(encoding="utf-8"))
    else:
        previous = read_state(issue["body"] or "") if issue else {}
    now = datetime.datetime.now(datetime.timezone.utc)
    current = collect_state(token, entries, previous, now)
    body = build_body(entries, current, now)
    comments = build_comments(entries, previous, current)
    if args.dry:
        print(body)
        for comment in comments:
            print("\n----- comment -----\n")
            print(comment)
        return
    if issue is None:
        issue = create_issue(token, args.repo, args.label, body)
    else:
        github(token, "PATCH", f"/repos/{args.repo}/issues/{issue['number']}", {"body": body})
    for comment in comments:
        github(token, "POST", f"/repos/{args.repo}/issues/{issue['number']}/comments", {"body": comment})
    print(f"issue #{issue['number']} updated with {len(comments)} comments")


def read_entries(path):
    with open(path, "rb") as file:
        entries = tomllib.load(file).get("entry", [])
    for entry in entries:
        if not entry.get("repo") or not entry.get("refs") or not entry.get("text"):
            raise UpstreamError(f"{path}: every entry needs repo, refs and text")
    return entries


def collect_state(token, entries, previous, now):
    old_refs = previous.get("refs", {})
    shas = dict(previous.get("crates", {}))
    since = previous.get("checked_at")
    releases = {}
    refs = {}
    for entry in entries:
        crate = entry.get("crate")
        if crate and crate not in releases:
            releases[crate] = read_crate_releases(crate)
        versions = releases[crate]["versions"] if crate else None
        for number in entry["refs"]:
            key = format_key(entry["repo"], number)
            if key not in refs:
                refs[key] = read_ref(token, entry["repo"], number, crate, versions, shas, old_refs.get(key, {}), since)
    newest = {crate: release["newest"] for crate, release in releases.items()}
    return {"checked_at": format_time(now), "refs": refs, "crates": shas, "newest": newest}


def find_release_stage(checked, versions):
    contained = [version for version in sort_by_date(versions)
                 if checked.get(version["num"]) and not version["yanked"]]
    stable = [version for version in contained if not is_prerelease(version["num"])]
    if stable:
        return {"stage": "released", "version": stable[0]["num"]}
    if contained:
        return {"stage": "prereleased", "version": contained[0]["num"]}
    return {"stage": "merged", "version": None}


def list_candidates(versions, merged_at, checked):
    found = find_release_stage(checked, versions)
    if found["stage"] == "released":
        return []
    start = parse_time(merged_at) - MERGE_SKEW
    return [version for version in sort_by_date(versions)
            if not version["yanked"]
            and version["num"] not in checked
            and parse_time(version["created_at"]) >= start
            and not (found["stage"] == "prereleased" and is_prerelease(version["num"]))]


def build_body(entries, current, now):
    rows = ["| Crate | Waiting on | Upstream | Latest |", "| --- | --- | --- | --- |"]
    for entry in entries:
        cells = "<br>".join(format_ref_cell(number, current["refs"][format_key(entry["repo"], number)])
                            for number in entry["refs"])
        newest = current["newest"].get(entry.get("crate"), "")
        name = f"[{format_entry_name(entry)}](https://github.com/{entry['repo']})"
        rows.append(f"| {name} | {escape_cell(entry['text'])} | {cells} | {newest} |")
    body = "\n".join([
        "This table tracks the upstream issues and pull requests NAK waits on. "
        "A weekly workflow updates it from `.github/upstream.toml` and comments here when an item merges, "
        "ships in a release, or closes. Dates show the latest maintainer reply.",
        "",
        *rows,
        "",
        f"Last checked {now.date().isoformat()}.",
        "",
        write_state(current),
    ])
    if len(body) > MAX_BODY_CHARS:
        raise UpstreamError(f"the body has {len(body)} characters, GitHub takes {MAX_BODY_CHARS}")
    return body


def build_comments(entries, previous, current):
    old_refs = previous.get("refs")
    if not old_refs:
        return []
    comments = []
    for entry in entries:
        lines = []
        for number in entry["refs"]:
            key = format_key(entry["repo"], number)
            old, new = old_refs.get(key), current["refs"][key]
            if old is not None and is_announced(old, new):
                lines.append(f"- [{key}]({new['url']}) {describe_change(old, new)}.")
        if lines:
            comments.append("\n".join([f"**{format_entry_name(entry)}**", "", *lines, "", entry["text"]]))
    return comments


def is_announced(old, new):
    if old.get("stage") in QUIET_STAGES and new.get("stage") in QUIET_STAGES:
        return False
    return (old.get("stage"), old.get("version")) != (new.get("stage"), new.get("version"))


def describe_stage(ref):
    stage = ref.get("stage")
    if stage == "merged":
        return f"merged to {ref.get('base')}"
    if stage == "prereleased":
        return f"prerelease {ref.get('version')}"
    if stage == "released":
        return f"released in {ref.get('version')}"
    return {
        "open": "open",
        "draft": "draft",
        "closed": "closed unmerged",
        "completed": "closed (completed)",
        "not_planned": "closed (not planned)",
    }.get(stage, str(stage))


def describe_change(old, new):
    old_stage, new_stage = old.get("stage"), new.get("stage")
    crate = new.get("crate") or old.get("crate")
    prefix = f"{crate} " if crate else ""
    if new_stage == "released" and old_stage == "prereleased" and old.get("version"):
        return f"shipped in stable {prefix}{new['version']} (previously in {old['version']})"
    if new_stage == "released":
        return f"shipped in {prefix}{new['version']}"
    if new_stage == "prereleased" and old_stage == "released" and old.get("version"):
        return f"fell back to {prefix}{new['version']} after {old['version']} was yanked"
    if new_stage == "prereleased":
        return f"is in prerelease {prefix}{new['version']}"
    if new_stage == "merged" and old_stage in ("released", "prereleased") and old.get("version"):
        return f"is back to merged on {new.get('base')} after {prefix}{old['version']} was yanked"
    if new_stage == "merged":
        return f"was merged into {new.get('base')}"
    if new_stage == "closed":
        return "was closed without merging"
    if new_stage == "completed":
        return "was closed as completed"
    if new_stage == "not_planned":
        return "was closed as not planned"
    if new_stage in QUIET_STAGES:
        return "was reopened"
    return f"is now {describe_stage(new)}"


def read_state(body):
    match = STATE_BLOCK.search(body)
    return json.loads(match.group(1)) if match else {}


def write_state(state):
    text = json.dumps(state, sort_keys=True, separators=(",", ":")).replace(">", "\\u003e")
    return f"<!-- upstream-state\n{text}\n-->"


def read_ref(token, repo, number, crate, versions, shas, old, since):
    issue = github(token, "GET", f"/repos/{repo}/issues/{number}")
    ref = {"url": issue["html_url"], "maintainer_at": old.get("maintainer_at"), "checked": dict(old.get("checked", {}))}
    reply = find_maintainer_reply(token, repo, number, issue, since)
    if reply and (ref["maintainer_at"] is None or reply > ref["maintainer_at"]):
        ref["maintainer_at"] = reply
    if "pull_request" not in issue:
        ref["stage"] = "open" if issue["state"] == "open" else (issue.get("state_reason") or "completed")
        return ref
    pull = github(token, "GET", f"/repos/{repo}/pulls/{number}")
    ref["base"] = pull["base"]["ref"]
    if pull["merged_at"] is None:
        ref["stage"] = "closed" if pull["state"] == "closed" else ("draft" if pull.get("draft") else "open")
        return ref
    ref["crate"] = crate
    if versions is None:
        ref["stage"] = "merged"
        return ref
    unverified = []
    for version in list_candidates(versions, pull["merged_at"], ref["checked"]):
        sha = find_crate_commit(crate, version["num"], shas)
        status = compare_commits(token, repo, pull["merge_commit_sha"], sha) if sha else None
        if status is None:
            unverified.append(version["num"])
        else:
            ref["checked"][version["num"]] = status in CONTAINED
    ref.update(find_release_stage(ref["checked"], versions))
    ref["unverified"] = unverified
    return ref


def find_maintainer_reply(token, repo, number, issue, since):
    dates = []
    if issue["comments"]:
        params = {"per_page": 100, **({"since": since} if since else {})}
        for comment in list_pages(token, f"/repos/{repo}/issues/{number}/comments", params):
            if is_maintainer(comment):
                dates.append(comment["created_at"])
    if "pull_request" in issue:
        for review in list_pages(token, f"/repos/{repo}/pulls/{number}/reviews", {"per_page": 100}):
            if is_maintainer(review) and review.get("submitted_at"):
                dates.append(review["submitted_at"])
    return max(dates, default=None)


def is_maintainer(item):
    return item.get("author_association") in MAINTAINERS and (item.get("user") or {}).get("type") != "Bot"


def compare_commits(token, repo, merge_sha, release_sha):
    try:
        found = github(token, "GET", f"/repos/{repo}/compare/{merge_sha}...{release_sha}?per_page=1")
    except urllib.error.HTTPError as error:
        if error.code in (404, 422):
            return None
        raise
    return found["status"]


def read_crate_releases(crate):
    info = read_json(f"{CRATES_API}/{crate}")["crate"]
    time.sleep(CRATES_API_PAUSE_SECONDS)
    versions = read_json(f"{CRATES_API}/{crate}/versions?per_page=100&sort=date")["versions"]
    time.sleep(CRATES_API_PAUSE_SECONDS)
    found = [{"num": version["num"], "created_at": version["created_at"], "yanked": version["yanked"]}
             for version in versions]
    return {"versions": found, "newest": format_newest(info.get("max_stable_version"), info.get("max_version"))}


def find_crate_commit(crate, num, shas):
    key = f"{crate} {num}"
    if key not in shas:
        data, _ = send(f"{CRATE_FILES}/{crate}/{crate}-{num}.crate", limit=MAX_CRATE_BYTES)
        shas[key] = read_vcs_commit(data, f"{crate}-{num}/.cargo_vcs_info.json")
    return shas[key] or None


def read_vcs_commit(data, member):
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        try:
            file = archive.extractfile(member)
        except KeyError:
            return ""
        if file is None:
            return ""
        text = file.read(MAX_VCS_INFO_BYTES + 1)
    if len(text) > MAX_VCS_INFO_BYTES:
        return ""
    return json.loads(text).get("git", {}).get("sha1", "")


def find_issue(token, repo, label):
    params = urllib.parse.urlencode({"labels": label, "state": "open", "per_page": 100})
    issues = [issue for issue in list_pages(token, f"/repos/{repo}/issues?{params}", {})
              if "pull_request" not in issue]
    if len(issues) > 1:
        numbers = ", ".join(f"#{issue['number']}" for issue in issues)
        raise UpstreamError(f"{len(issues)} open issues carry the label {label} ({numbers})")
    return issues[0] if issues else None


def create_issue(token, repo, label, body):
    try:
        github(token, "POST", f"/repos/{repo}/labels", {"name": label, "color": LABEL_COLOR})
    except urllib.error.HTTPError as error:
        if error.code != 422:
            raise
    title = ISSUE_TITLE if label == DEFAULT_LABEL else f"{ISSUE_TITLE} ({label})"
    issue = github(token, "POST", f"/repos/{repo}/issues", {"title": title, "body": body, "labels": [label]})
    github(token, "PUT", f"/repos/{repo}/issues/{issue['number']}/lock", {})
    pinned = github(token, "POST", "/graphql", {"query": PIN_MUTATION, "variables": {"id": issue["node_id"]}})
    if pinned.get("errors"):
        print(f"warning: issue #{issue['number']} is not pinned: {pinned['errors'][0].get('message')}", file=sys.stderr)
    return issue


def github(token, method, path, body=None):
    data, _ = send(f"{GITHUB_API}{path}", token=token, method=method, body=body)
    return json.loads(data) if data else {}


def list_pages(token, path, params):
    url = f"{GITHUB_API}{path}"
    if params:
        url += ("&" if "?" in url else "?") + urllib.parse.urlencode(params)
    while url:
        data, headers = send(url, token=token)
        yield from json.loads(data)
        match = NEXT_PAGE.search(headers.get("Link") or "")
        url = match.group(1) if match else None


def read_json(url):
    data, _ = send(url)
    return json.loads(data)


def send(url, token=None, method="GET", body=None, limit=None):
    headers = {"User-Agent": USER_AGENT, "Accept": "application/vnd.github+json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
        headers["X-GitHub-Api-Version"] = GITHUB_API_VERSION
    data = None if body is None else json.dumps(body).encode()
    for attempt in range(RETRIES):
        request = urllib.request.Request(url, data=data, method=method, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                payload = response.read(-1 if limit is None else limit + 1)
                if limit is not None and len(payload) > limit:
                    raise UpstreamError(f"{url} is larger than {limit} bytes")
                return payload, response.headers
        except urllib.error.HTTPError as error:
            if error.code < 500 or attempt + 1 == RETRIES:
                raise
        time.sleep(RETRY_SECONDS)
    raise UpstreamError(f"{url} failed {RETRIES} times")


def find_token():
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if token:
        return token
    found = subprocess.run(["gh", "auth", "token"], capture_output=True, text=True, check=False)
    if found.returncode != 0 or not found.stdout.strip():
        raise SystemExit("error: set GH_TOKEN or sign in with gh auth login")
    return found.stdout.strip()


def format_ref_cell(number, ref):
    parts = [f"[#{number}]({ref['url']}) {describe_stage(ref)}"]
    if ref.get("unverified") and ref.get("stage") != "released":
        parts.append(f"could not check {', '.join(ref['unverified'])}")
    if ref.get("maintainer_at"):
        parts.append(f"reply {ref['maintainer_at'][:10]}")
    return ", ".join(parts)


def format_newest(stable, top):
    if not stable:
        return top or ""
    return stable if not top or top == stable else f"{stable} ({top})"


def format_entry_name(entry):
    return entry.get("crate") or entry.get("name") or entry["repo"]


def format_key(repo, number):
    return f"{repo}#{number}"


def format_time(moment):
    return moment.strftime("%Y-%m-%dT%H:%M:%SZ")


def escape_cell(text):
    return text.replace("|", "\\|").replace("\n", " ")


def sort_by_date(versions):
    return sorted(versions, key=lambda version: parse_time(version["created_at"]))


def parse_time(text):
    return datetime.datetime.fromisoformat(text.replace("Z", "+00:00"))


def is_prerelease(num):
    return "-" in num.split("+")[0]


if __name__ == "__main__":
    sys.exit(main())
