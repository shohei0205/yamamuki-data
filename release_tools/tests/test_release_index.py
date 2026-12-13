import io
import json
import unittest
from unittest.mock import patch

from release_tools import release_index


def response(items, link=""):
    stream = io.BytesIO(json.dumps(items).encode())
    stream.headers = {"Link": link}
    return stream


class ReleaseIndexTest(unittest.TestCase):
    def test_fetches_all_public_pages_without_credentials(self):
        stable = {
            "tag_name": "viewer-v1", "name": "Viewer", "published_at": "2026-01-01T00:00:00Z",
            "draft": False, "prerelease": False, "assets": [
                {"name": "viewer.zip", "size": 100, "state": "uploaded", "uploader": {"login": "example"}},
                {"name": "unfinished.zip", "size": 0, "state": "starter"},
            ],
        }
        preview = {**stable, "tag_name": "viewer-v2", "prerelease": True,
                   "published_at": "2026-02-01T00:00:00Z", "assets": []}
        draft = {**stable, "tag_name": "draft", "draft": True}
        pages = [response([stable, draft], '<https://api.github.com/next>; rel="next"'), response([preview])]

        with patch.object(release_index, "urlopen", side_effect=pages) as fetch:
            items = release_index.public_releases("owner/repo")

        self.assertEqual(["viewer-v2", "viewer-v1"], [item["tag_name"] for item in items])
        self.assertTrue(items[0]["prerelease"])
        self.assertEqual([{"name": "viewer.zip", "size": 100}], items[1]["assets"])
        for number, call in enumerate(fetch.call_args_list, 1):
            request = call.args[0]
            self.assertTrue(request.full_url.endswith(f"&page={number}"))
            self.assertNotIn("Authorization", request.headers)
