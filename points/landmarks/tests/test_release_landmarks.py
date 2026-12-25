"""ランドマークの配布物と公開手順を通信なしで確認する。"""

import gzip
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from points.landmarks.scripts import release_landmarks as release
from release_tools import point_release, release_data


class ReleaseTests(unittest.TestCase):
    version = "20261225T010203Z-123-1"

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)
        env = patch.dict(os.environ, GH_REPO="test/repo", GITHUB_REF="refs/heads/main", GITHUB_SHA="a" * 40)
        env.start()
        self.addCleanup(env.stop)

    def test_prepare_and_catalog(self):
        tag, manifest = release.prepare(self.version, self.directory)
        self.assertEqual(tag, "landmarks-" + self.version)
        self.assertEqual(manifest["downloadUrl"],
                         f"https://github.com/test/repo/releases/download/{tag}/landmarks.json.gz")
        archive = self.directory / "landmarks.json.gz"
        body = json.loads(gzip.decompress(archive.read_bytes()))
        original = json.loads(release.DATA.read_bytes())
        self.assertEqual(body["points"], original["points"])
        self.assertEqual(body["metadata"]["sources"], original["metadata"]["sources"])
        self.assertEqual(manifest["metadata"], body["metadata"])
        self.assertIn("国土地理院", (self.directory / "LICENSE.txt").read_text(encoding="utf-8"))
        path = point_release.manifest_path("landmarks", "stable")
        self.assertEqual(path, "points/landmarks/manifest.json")
        catalog = release_data.points_catalog({path: manifest})
        self.assertEqual(catalog["datasets"], [{
            "id": "landmarks", "name": "ランドマーク", "manifest": manifest,
            "manifestUrl": "https://test.github.io/repo/points/landmarks/manifest.json",
        }])
        pages = self.directory / "pages"
        release_data.write_site({path: manifest}, {}, destination=pages)
        self.assertEqual(json.loads((pages / "points/catalog.json").read_bytes()), catalog)
        self.assertEqual(json.loads((pages / path).read_bytes()), manifest)
        archive.write_bytes(archive.read_bytes() + b"x")
        with self.assertRaisesRegex(ValueError, "サイズ"):
            point_release.validate(self.directory, "landmarks", tag, "stable")

    @patch.object(release_data, "append_summary")
    @patch.object(release_data, "create_verified_release", return_value=(None, "https://example.org/draft"))
    def test_draft(self, create, summary):
        with patch.dict(os.environ, GITHUB_REF="refs/heads/feature"):
            with self.assertRaisesRegex(ValueError, "main"):
                release.create_draft(self.version, self.directory)
        create.assert_not_called()
        release.create_draft(self.version, self.directory)
        create.assert_called_once()
        tag, directory, files, notes, title, channel = create.call_args.args
        self.assertEqual(tag, "landmarks-" + self.version)
        self.assertEqual(title, tag)
        self.assertEqual(channel, "stable")
        self.assertEqual(create.call_args.kwargs, {"publish": False})
        self.assertEqual(set(files), {"landmarks.json.gz", "manifest.json", "LICENSE.txt"})
        text = notes.read_text(encoding="utf-8")
        self.assertIn(release_data.TEMPORARY_DRAFT_MARKER, text)
        manifest = json.loads((directory / "manifest.json").read_bytes())
        self.assertEqual(release_data.reviewed_checksum({"body": text}), manifest["sha256"])
        summary.assert_called_once()
