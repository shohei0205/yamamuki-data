"""全国版をオフラインで検査し、配布用 gzip の内容まで照合する。"""

import gzip
from importlib import import_module
from io import BytesIO
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError

import numpy as np
from PIL import Image
import shapely as shp

archive = import_module("points.gsi-lakes-dams.scripts.archive")
dam = import_module("points.gsi-lakes-dams.scripts.dam")
download = import_module("points.gsi-lakes-dams.scripts.download")
snapshot = import_module("points.gsi-lakes-dams.scripts.snapshot")
release = import_module("points.gsi-lakes-dams.scripts.release")
ROOT = snapshot.ROOT


class SnapshotTests(unittest.TestCase):
    def test_committed_document_and_release(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, GH_REPO="test/repo"):
            directory = Path(tmp)
            _, manifest = release.prepare("20261225T010203Z-1-1", directory)
            shipped = json.loads(gzip.decompress((directory / manifest["fileName"]).read_bytes()))
            source = json.loads((ROOT / snapshot.FILENAME).read_bytes())
            self.assertEqual(manifest["dataSchemaVersion"], 6)
            self.assertEqual(shipped["schemaVersion"], 6)
            self.assertEqual(source["points"], shipped["points"])
            self.assertEqual(len(source["points"]), manifest["metadata"]["pointCount"])

    def test_lake_sources_in_version_six(self):
        body = json.loads((ROOT / snapshot.FILENAME).read_bytes())
        self.assertEqual(body["schemaVersion"], 6)
        validator = release.landmark_release.validator("gsi-lakes-dams")
        lake = next(p for p in body["points"] if p["type"] == "lake")
        sample = dict(body, points=[lake], metadata=dict(body["metadata"], pointCount=1))
        for source in ("dem_png", "dem5a_png", "dem1a_png", "normal_pool"):
            lake["provenance"]["elevationSource"] = source
            validator.validate(sample)
        lake["provenance"]["elevationSource"] = "dam_crest"
        self.assertFalse(validator.is_valid(sample))

    def test_tampering(self):
        raw = (ROOT / snapshot.FILENAME).read_bytes()
        info = json.loads((ROOT / "snapshot.json").read_bytes())
        rules = (ROOT / "sites.json").read_bytes()
        for data, config in ((raw+b" ", rules), (raw, rules+b" ")):
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                snapshot.verify(data, info, config)
        with self.assertRaisesRegex(ValueError, "件数"):
            snapshot.verify(raw, dict(info, pointCount=0), rules)

    def test_diff_is_by_id(self):
        point = dict(id="x", name="湖", elevationM=10, latitude=34, longitude=135, labelGeometry={})
        previous = {"points": [point, dict(point, id="y")]}
        current = {"points": [dict(point, id="z"), dict(point, elevationM=11, labelGeometry={"a": 1})]}
        self.assertEqual(snapshot.changes(previous, current),
                         {"追加": 1, "削除": 1, "名称変更": 0, "標高変更": 1, "形状変更": 1, "湖面の面積・寸法変更": 0, "代表点変更": 0})

    def test_overlapping_ranges(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "0-8.range").write_bytes(b"abcdefgh")
            (root / "2-2.range").write_bytes(b"cd")
            reader = archive.ranges(root)
            self.assertEqual(reader(4, 4), b"efgh")
            with self.assertRaisesRegex(OSError, "不足"):
                reader(7, 2)
            del reader

    def test_dem_cache(self):
        data = BytesIO()
        Image.new("RGB", (256, 256)).save(data, format="PNG")
        with tempfile.TemporaryDirectory() as tmp, patch.object(download, "sleep"):
            args = (Path(tmp), "DEM1A", 10, 11)
            with patch.object(download, "urlopen", return_value=BytesIO(data.getvalue())) as get:
                self.assertFalse(download.tile_path(*args).exists())
                path = download.tile_path(*args, fetch=True)
                self.assertEqual(download.tile_path(*args, fetch=True), path)
                self.assertEqual(path.read_bytes(), data.getvalue())
                self.assertEqual(get.call_count, 1)
            with patch.object(download, "urlopen", side_effect=HTTPError("", 404, "", {}, None)) as get:
                for _ in range(2):
                    self.assertFalse(download.tile_path(Path(tmp), "DEM5A", 10, 11, True).exists())
                self.assertEqual(get.call_count, 1)

    def test_crest_without_polygon(self):
        # 上流が水面、下流が低い直線状の尾根を模擬する。
        water = shp.box(-200, -300, 200, -20)
        grid = np.zeros((1200, 1200))
        grid[:, :] = 90
        grid[600:604, 400:800] = 110
        line = max(dam.sections(water, [(grid, 1, np.array([600, 600]), "DEM1A")]),
                   key=lambda item: item["score"])
        self.assertTrue(dam.reliable(line))
        self.assertAlmostEqual(line["elevation"], 110)
        self.assertAlmostEqual(line["length"], 400, delta=10)
        self.assertFalse(dam.reliable(dict(line, spread=2)))
        self.assertFalse(dam.reliable(dict(line, layer="DEM10B")))
