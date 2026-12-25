import contextlib
import http.server
import importlib.util
import io
import json
import os
import pathlib
import subprocess
import tempfile
import threading
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("fork_release_check", ROOT / "scripts/fork-release-check.py")
check = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check)

TOKEN = "ab" * 32


class ReleaseCase(unittest.TestCase):

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.dir = pathlib.Path(directory.name)
        self.repo = self.dir / "repo"
        self.repo.mkdir()
        self.git("init", "-q", "-b", "main")
        self.base = self.commit("base")
        environment = mock.patch.dict(os.environ)
        environment.start()
        self.addCleanup(environment.stop)
        os.environ.pop(check.OVERRIDE, None)

    def git(self, *args):
        return subprocess.run(["git", "-C", str(self.repo), *args], check=True, capture_output=True, text=True,
                              env={**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
                                   "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}).stdout.strip()

    def commit(self, message):
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def side_release(self):
        """Commits a fix on a side branch, then moves main on without it."""
        self.git("switch", "-q", "-c", "side")
        fix = self.commit("Files panel fix")
        self.git("switch", "-q", "main")
        self.commit("composer change")
        return fix

    @contextlib.contextmanager
    def stderr(self):
        with contextlib.redirect_stderr(io.StringIO()) as output:
            yield output


class Ancestry(ReleaseCase):

    def test_contained_commit_passes_quietly(self):
        self.commit("next")
        with self.stderr() as output:
            check.check_ancestry({"commit": self.base, "dirty": False}, self.repo)
        self.assertEqual(output.getvalue(), "")

    def test_side_branch_release_missing_from_head_fails_and_lists_it(self):
        fix = self.side_release()
        with self.assertRaises(check.CheckFailed) as failure:
            check.check_ancestry({"commit": fix}, self.repo)
        self.assertIn(f"{fix[:7]} Files panel fix", str(failure.exception))
        self.assertNotIn("composer change", str(failure.exception))

    def test_merging_the_side_branch_passes(self):
        fix = self.side_release()
        self.git("merge", "-q", "--no-edit", "side")
        check.check_ancestry({"commit": fix}, self.repo)

    def test_unknown_commit_fails_even_with_the_override(self):
        with self.assertRaisesRegex(check.CheckFailed, "Fetch the branch"):
            check.check_ancestry({"commit": "1" * 40}, self.repo, "1" * 40)

    def test_malformed_commit_never_reaches_git(self):
        for commit in (None, 7, "", "HEAD", "--all", self.base[:12], self.base + "\n"):
            with self.subTest(commit=commit), mock.patch.object(check, "git") as git:
                with self.assertRaisesRegex(check.CheckFailed, "no valid commit"):
                    check.check_ancestry({"commit": commit}, self.repo)
                git.assert_not_called()

    def test_dirty_release_warns(self):
        with self.stderr() as output:
            check.check_ancestry({"commit": self.base, "dirty": True}, self.repo)
        self.assertIn("uncommitted edits", output.getvalue())

    def test_override_passes_and_still_lists_what_is_dropped(self):
        fix = self.side_release()
        with self.stderr() as output:
            check.check_ancestry({"commit": fix}, self.repo, fix)
        self.assertIn("Files panel fix", output.getvalue())

    def test_override_for_another_commit_fails(self):
        fix = self.side_release()
        for value in ("1", self.base):
            with self.subTest(value=value), self.assertRaises(check.CheckFailed):
                check.check_ancestry({"commit": fix}, self.repo, value)


class Feed(ReleaseCase):

    def setUp(self):
        super().setUp()
        self.manifest = None
        self.token_status = None
        self.anonymous_status = 401
        case = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                if self.headers.get("X-Zeron-Update-Token") != TOKEN:
                    status = case.anonymous_status
                else:
                    status = case.token_status or (404 if case.manifest is None else 200)
                body = json.dumps(case.manifest).encode() if status == 200 else b"{}"
                self.send_response(status)
                if status == 302:
                    self.send_header("Location", "/fork-updates/elsewhere")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                case.paths.append(self.path)

            def log_message(self, *args):
                pass

        self.paths = []
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        token_file = self.dir / "token"
        token_file.write_text(TOKEN + "\n")
        for name, value in (("FEED_URL", f"http://127.0.0.1:{server.server_port}/fork-updates/manifest.json"),
                            ("TOKEN_FILE", token_file)):
            patch = mock.patch.object(check, name, value)
            patch.start()
            self.addCleanup(patch.stop)

    def local_manifest(self, manifest):
        path = self.dir / "manifest.json"
        path.write_text(json.dumps(manifest, indent=2) + "\n")
        return path

    def test_first_release_passes_both_reads(self):
        with self.stderr():
            check.check_unchanged(check.preflight(self.repo), self.repo)

    def test_unchanged_manifest_passes_both_reads(self):
        self.manifest = {"version": "1.0.0.1", "commit": self.base}
        check.check_unchanged(check.preflight(self.repo), self.repo)

    def test_manifest_changed_during_the_build_fails(self):
        first = {"version": "1.0.0.1", "commit": self.base}
        second = {"version": "1.0.0.2", "commit": self.base}
        for before, after in ((first, second), (None, first), (first, None)):
            with self.subTest(before=before, after=after), self.stderr():
                self.manifest = before
                published = check.preflight(self.repo)
                self.manifest = after
                with self.assertRaisesRegex(check.CheckFailed, "changed during this build"):
                    check.check_unchanged(published, self.repo)

    def test_head_moved_during_the_build_fails(self):
        self.manifest = {"version": "1.0.0.1", "commit": self.base}
        published = check.preflight(self.repo)
        self.commit("landed mid-build")
        with self.assertRaisesRegex(check.CheckFailed, "HEAD moved"):
            check.check_unchanged(published, self.repo)

    def test_not_found_without_a_token_is_not_a_first_release(self):
        self.anonymous_status = 404
        with self.assertRaisesRegex(check.CheckFailed, "check the edge deployment"):
            check.preflight(self.repo)

    def test_preflight_refuses_a_dropped_commit_unless_overridden(self):
        fix = self.side_release()
        self.manifest = {"version": "1.0.0.1", "commit": fix}
        with self.assertRaisesRegex(check.CheckFailed, "Files panel fix"):
            check.preflight(self.repo)
        os.environ[check.OVERRIDE] = fix
        with self.stderr() as output:
            check.preflight(self.repo)
        self.assertIn("Files panel fix", output.getvalue())

    def test_refused_credential_fails_without_printing_it(self):
        for status in (401, 403, 500):
            self.token_status = status
            with self.subTest(status=status), self.assertRaisesRegex(check.CheckFailed, f"HTTP {status}") as failure:
                check.preflight(self.repo)
            self.assertNotIn(TOKEN, str(failure.exception))

    def test_redirect_is_not_followed(self):
        self.token_status = 302
        with self.assertRaisesRegex(check.CheckFailed, "HTTP 302"):
            check.preflight(self.repo)
        self.assertEqual(self.paths, ["/fork-updates/manifest.json"])

    def test_unreachable_feed_fails(self):
        with mock.patch.object(check, "FEED_URL", "http://127.0.0.1:1/manifest.json"):
            with self.assertRaisesRegex(check.CheckFailed, "Could not read"):
                check.preflight(self.repo)

    def test_manifest_that_is_not_an_object_fails(self):
        self.manifest = ["unexpected"]
        with self.assertRaisesRegex(check.CheckFailed, "not a JSON object"):
            check.preflight(self.repo)

    def test_published_manifest_verifies(self):
        self.manifest = {"version": "1.0.0.2", "commit": self.base}
        check.verify_published(self.local_manifest(self.manifest))

    def test_read_back_mismatch_fails_after_the_upload(self):
        local = self.local_manifest({"version": "1.0.0.2", "commit": self.base})
        for remote in ({"version": "1.0.0.1", "commit": self.base}, None):
            self.manifest = remote
            with self.subTest(remote=remote):
                with self.assertRaisesRegex(check.CheckFailed, "upload already happened"):
                    check.verify_published(local)

    def test_feed_not_refusing_anonymous_requests_fails_after_the_upload(self):
        self.manifest = {"version": "1.0.0.2", "commit": self.base}
        local = self.local_manifest(self.manifest)
        for status in (200, 404):
            self.anonymous_status = status
            with self.subTest(status=status):
                with self.assertRaisesRegex(check.CheckFailed, f"upload already happened(.|\n)*HTTP {status}"):
                    check.verify_published(local)


if __name__ == "__main__":
    unittest.main()
