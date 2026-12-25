#!/usr/bin/env python3
"""Checks scripts/release-fork-macos.sh runs against the private update feed.

  preflight            refuse if HEAD lacks the published commit; print the
                       published manifest's SHA-256 and HEAD
  unchanged STATE      refuse if either differs from preflight's output
  verify MANIFEST      after upload: the feed serves MANIFEST and refuses
                       anonymous requests

Exits nonzero with the reason on stderr. See docs/macos-private-updates.md.
"""

import argparse
import hashlib
import http.client
import json
import os
import pathlib
import re
import subprocess
import sys
import urllib.error
import urllib.request

FEED_URL = "https://zeron.clemann.app/fork-updates/manifest.json"
TOKEN_FILE = pathlib.Path.home() / ".zeron-selfhost/macos-update-token"
ROOT = pathlib.Path(__file__).resolve().parents[1]
OVERRIDE = "ZERON_FORK_ALLOW_DROPPING_COMMIT"
NO_MANIFEST = "none"


class CheckFailed(Exception):
    pass


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Refuses redirects, which would forward the token to another URL."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def warn(message):
    print(message, file=sys.stderr)


def read_token():
    if not TOKEN_FILE.is_file():
        raise CheckFailed("Configure macos-update-token first; see docs/macos-private-updates.md")
    token = TOKEN_FILE.read_text().strip()
    if not re.fullmatch(r"[a-f0-9]{64}", token):
        raise CheckFailed("Invalid macos-update-token: expected 32 random bytes as hex")
    return token


def request_feed(token=None):
    """Returns the feed's HTTP status and body. Anonymous without a token."""
    headers = {"User-Agent": "zeron-release/1"}
    if token:
        headers["X-Zeron-Update-Token"] = token
    request = urllib.request.Request(FEED_URL, headers=headers)
    try:
        with urllib.request.build_opener(NoRedirect()).open(request, timeout=30) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        with error:
            return error.code, b""
    except (OSError, http.client.HTTPException) as error:
        raise CheckFailed(f"Could not read the private update feed: {error}") from None


def fetch_published(token):
    """Returns the published manifest's bytes, or None before the first release."""
    status, body = request_feed(token)
    if status == 404:
        # The edge also returns 404, with or without a token, when its private
        # bucket isn't bound. Only a bound bucket refuses anonymous requests.
        anonymous, _ = request_feed()
        if anonymous not in (401, 403):
            raise CheckFailed(f"The feed returned HTTP 404, and HTTP {anonymous} without the token, so this "
                              "can't tell whether a release is published; check the edge deployment")
        return None
    if status != 200:
        raise CheckFailed(f"Private update credential check failed (HTTP {status}); "
                          "configure the edge before publishing")
    return body


def parse_manifest(body):
    try:
        manifest = json.loads(body)
    except ValueError:
        manifest = None
    if not isinstance(manifest, dict):
        raise CheckFailed("The published manifest is not a JSON object; inspect the feed before publishing")
    return manifest


def fingerprint(body):
    return NO_MANIFEST if body is None else hashlib.sha256(body).hexdigest()


def git(repo, *args):
    return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, errors="replace")


def head_commit(repo):
    head = git(repo, "rev-parse", "--verify", "HEAD")
    if head.returncode:
        raise CheckFailed(f"git could not read HEAD: {head.stderr.strip()}")
    return head.stdout.strip()


def check_ancestry(manifest, repo, allow_dropping=None):
    """Raises CheckFailed unless HEAD contains the manifest's commit.

    `allow_dropping` is the full SHA of a published commit HEAD may omit.
    """
    commit = manifest.get("commit")
    if not isinstance(commit, str) or not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", commit):
        raise CheckFailed("The published manifest has no valid commit, so this release can't be "
                          "compared with it; inspect the feed before publishing")
    if git(repo, "cat-file", "-e", f"{commit}^{{commit}}").returncode:
        raise CheckFailed(f"The published commit {commit} is not in this repository. "
                          "Fetch the branch that contains it, then retry.")
    if manifest.get("dirty"):
        warn(f"Warning: the published release was built from {commit} plus uncommitted edits. "
             "Ancestry can't show whether HEAD includes those edits.")
    ancestor = git(repo, "merge-base", "--is-ancestor", commit, "HEAD")
    if ancestor.returncode == 0:
        return
    if ancestor.returncode != 1:
        raise CheckFailed(f"git could not compare HEAD with {commit}: {ancestor.stderr.strip()}")
    log = git(repo, "log", "--oneline", f"HEAD..{commit}")
    if log.returncode:
        raise CheckFailed(f"git could not list the commits missing from HEAD: {log.stderr.strip()}")
    dropped = f"Published commits missing from HEAD:\n{log.stdout.rstrip()}"
    if allow_dropping == commit:
        warn(f"Warning: {OVERRIDE} is set; publishing without them.\n{dropped}")
        return
    raise CheckFailed(f"Refusing to publish: HEAD does not contain the published commit {commit}.\n"
                      f"{dropped}\nMerge them first. For a deliberate rollback, see {OVERRIDE} "
                      "in docs/macos-private-updates.md.")


def preflight(repo=ROOT):
    head = head_commit(repo)
    body = fetch_published(read_token())
    if body is None:
        warn("No Mac release is published yet.")
    else:
        check_ancestry(parse_manifest(body), repo, os.environ.get(OVERRIDE))
    return f"{fingerprint(body)} {head}"


def check_unchanged(state, repo=ROOT):
    published, _, head = state.partition(" ")
    if head_commit(repo) != head:
        raise CheckFailed(f"HEAD moved from {head} during this build, so the new manifest may name a commit "
                          "that wasn't built. Nothing was uploaded. Run publish again.")
    if fingerprint(fetch_published(read_token())) != published:
        raise CheckFailed("The published manifest changed during this build. Nothing was uploaded. "
                          "Run publish again to compare HEAD with the new release.")


def verify_published(manifest_path):
    problems = []
    try:
        body = fetch_published(read_token())
        if body is None:
            problems.append("The feed has no manifest.")
        elif parse_manifest(body) != json.loads(pathlib.Path(manifest_path).read_text()):
            problems.append(f"The feed's manifest differs from {manifest_path}.")
    except CheckFailed as error:
        problems.append(str(error))
    try:
        status, _ = request_feed()
        if status not in (401, 403):
            problems.append(f"An anonymous request returned HTTP {status}; expected 401 or 403.")
    except CheckFailed as error:
        problems.append(f"Anonymous request: {error}")
    if problems:
        raise CheckFailed("The upload already happened, but checking it failed. "
                          "Inspect the remote state before retrying.\n" + "\n".join(problems))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("preflight")
    commands.add_parser("unchanged").add_argument("state")
    commands.add_parser("verify").add_argument("manifest")
    args = parser.parse_args()
    try:
        if args.command == "preflight":
            print(preflight())
        elif args.command == "unchanged":
            check_unchanged(args.state)
        else:
            verify_published(args.manifest)
    except CheckFailed as error:
        sys.exit(str(error))


if __name__ == "__main__":
    main()
