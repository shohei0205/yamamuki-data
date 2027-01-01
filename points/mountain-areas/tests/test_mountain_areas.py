"""山域の所属と配布ファイルを通信なしで確認する。"""

import gzip
from importlib import import_module
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from jsonschema import ValidationError
from shapely.geometry import Point, shape

release = import_module("points.mountain-areas.scripts.release_mountain_areas")


class MountainAreasTest(unittest.TestCase):
    def setUp(self):
        self.body = json.loads(release.DATA.read_bytes())
        areas = {p["name"]: p for p in self.body["points"]}
        self.root = areas["北アルプス"]
        self.hotaka = areas["穂高連峰"]
        self.yari = areas["槍ヶ岳周辺"]

    def test_area_and_alias_readings(self):
        for area in self.body["points"]:
            for entry in [area, *area.get("aliases", [])]:
                with self.subTest(area=area["name"], name=entry["name"]):
                    self.assertRegex(entry["nameReading"], r"^[ぁ-ゖー]+(?:・[ぁ-ゖー]+)*$")

    def test_alps_aliases(self):
        areas = {p["name"]: p for p in self.body["points"]}
        for name, alias, reading in [
            ("北アルプス", "飛騨山脈", "ひださんみゃく"),
            ("北アルプス", "飛驒山脈", "ひださんみゃく"),
            ("中央アルプス", "木曽山脈", "きそさんみゃく"),
            ("南アルプス", "赤石山脈", "あかいしさんみゃく"),
        ]:
            with self.subTest(area=name, alias=alias):
                self.assertIn({"name": alias, "nameReading": reading}, areas[name]["aliases"])

    def test_peaks(self):
        release.validate(self.body)
        path = release.ROOT.parent / "gsi-peaks/gsi-peaks-source.json"
        peaks = json.loads(path.read_bytes())["points"]
        for area, names in [
            (self.hotaka, ["奥穂高岳", "北穂高岳", "前穂高岳", "西穂高岳"]),
            (self.yari, ["槍ヶ岳", "大喰岳", "南岳"]),
            (self.root, ["白馬岳", "立山", "乗鞍岳"]),
        ]:
            region = shape(area["boundary"])
            for name in names:
                self.assertTrue(any(p["name"] == name and region.contains(
                    Point(p["longitude"], p["latitude"])) for p in peaks), name)

    def test_membership_across_japan(self):
        path = release.ROOT.parent / "gsi-peaks/gsi-peaks-source.json"
        peaks = {p["id"]: p for p in json.loads(path.read_bytes())["points"]}
        regions = {p["name"]: shape(p["boundary"]) for p in self.body["points"]}
        self.assertEqual(len(regions), len(self.body["points"]))
        # 同名の天狗岳や剣ヶ峯を区別するため国土地理院の ID で調べる。
        for number, names in {
            "70": {"日高山脈"},
            "141": {"北上山地"},
            "350": {"関東山地", "高尾・陣馬"},  # 陣馬山
            "351": {"関東山地", "高尾・陣馬"},  # 高尾山
            "361-1": {"丹沢山地"},
            "417": {"八ヶ岳連峰", "北八ヶ岳"},
            "434": {"北アルプス", "後立山連峰", "白馬連峰"},
            "555": {"南アルプス", "白峰三山"},
            "718": {"紀伊山地", "大峰山脈"},
            "773": {"中国山地"},
            "888": {"四国山地", "石鎚山脈"},
            "967-1": {"霧島山"},
            "998": {"やんばる"},
            "1002": {"西表島"},
            "17": {"利尻山"},
            "100": {"羊蹄山"},
            "166": {"岩木山"},
            "277": {"武尊山"},
            "368": {"富士山"},  # 剣ヶ峯
            "977": {"開聞岳"},
            "101": set(),  # 尻別岳は羊蹄山に含めない
        }.items():
            peak = peaks["gsi-mountain-list:" + number]
            location = Point(peak["longitude"], peak["latitude"])
            with self.subTest(peak=peak["name"], number=number):
                self.assertEqual(names, {k for k, region in regions.items() if region.covers(location)})

    def test_all_hundred_mountains_have_an_area(self):
        directory = release.ROOT.parent / "gsi-peaks"
        supplements = json.loads((directory / "supplements.json").read_bytes())["points"]
        ids = {p["id"] for p in supplements if "日本百名山" in p.get("tags", [])}
        self.assertEqual(len(ids), 100)
        peaks = json.loads((directory / "gsi-peaks-source.json").read_bytes())["points"]
        locations = {p["id"]: Point(p["longitude"], p["latitude"]) for p in peaks if p["id"] in ids}
        roots = [shape(p["boundary"]) for p in self.body["points"] if p["parentId"] is None]
        for key in sorted(ids):
            with self.subTest(peak=key):
                self.assertTrue(any(region.covers(locations[key]) for region in roots))

    def test_source_and_peak_ids(self):
        source = self.root["provenance"]
        doc = {"points": [self.root]}
        with patch.dict(source, revisionId=0), self.assertRaisesRegex(ValueError, "版番号"):
            release.check_references(doc, {})
        with self.assertRaisesRegex(ValueError, "見つかりません"):
            release.check_references(doc, {})
        with patch.dict(source, referencePeakIds=["test"]), self.assertRaisesRegex(ValueError, "内側"):
            release.check_references(doc, {"test": {"name": "富士山", "longitude": 138.73, "latitude": 35.36}})

    def test_terrain_adjustment(self):
        builder = import_module("points.mountain-areas.scripts.suggest_boundaries")
        # 東側だけが低地。標高が欠けた西側は基準半径を維持する。
        ring = builder.extent(Point(0, 0), 10, 1000, lambda x, y: 0 if x > 0.01 else None)
        self.assertEqual(ring.bounds, (-10, -10, 6.5, 10))

    def test_missing_parent(self):
        self.hotaka["parentId"] = "mountain-areas:missing"
        with self.assertRaisesRegex(ValueError, "親山域がありません"):
            release.validate(self.body)

    def test_cycle(self):
        self.root["parentId"] = self.hotaka["id"]
        with self.assertRaisesRegex(ValueError, "循環"):
            release.validate(self.body)

    def test_duplicate(self):
        self.hotaka["id"] = self.yari["id"]
        with self.assertRaisesRegex(ValueError, "重複"):
            release.validate(self.body)

    def test_outside_parent(self):
        self.hotaka["parentId"] = self.yari["id"]
        with self.assertRaisesRegex(ValueError, "はみ出し"):
            release.validate(self.body)

    def test_overlap(self):
        self.yari["boundary"]["coordinates"][0][1][1] -= 0.005
        with self.assertRaisesRegex(ValueError, "重なって"):
            release.validate(self.body)

    def test_open_ring(self):
        self.hotaka["boundary"]["coordinates"][0].pop()
        with self.assertRaisesRegex(ValueError, "閉じて"):
            release.validate(self.body)

    def test_invalid_shape(self):
        ring = self.hotaka["boundary"]["coordinates"][0]
        ring[1], ring[2] = ring[2], ring[1]
        with self.assertRaisesRegex(ValueError, "境界が不正"):
            release.validate(self.body)

    def test_multipolygon_and_hole(self):
        rings = self.hotaka["boundary"]["coordinates"]
        self.hotaka["boundary"] = {"type": "MultiPolygon", "coordinates": [rings]}
        release.validate(self.body)
        rings.append([[137.64, 36.28], [137.64, 36.29], [137.65, 36.29],
                      [137.65, 36.28], [137.64, 36.28]])
        with self.assertRaisesRegex(ValueError, "表示位置"):
            release.validate(self.body)

    def test_required_fields(self):
        for field in ["nameReading", "parentId", "priority", "boundary"]:
            with self.subTest(field=field), patch.dict(self.hotaka):
                del self.hotaka[field]
                with self.assertRaises(ValidationError):
                    release.validate(self.body)

    @patch.dict(os.environ, GH_REPO="test/repo")
    def test_prepare(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            version = "20270101T000000Z-1-1"
            tag, manifest = release.prepare(version, output)
            self.assertEqual(tag, "mountain-areas-" + version)
            self.assertEqual(manifest["name"], "山域")
            archive = output / "mountain-areas.json.gz"
            body = json.loads(gzip.decompress(archive.read_bytes()))
            self.assertEqual(body["points"], self.body["points"])
            self.assertEqual(body["metadata"], manifest["metadata"])
            self.assertIn("国土地理院", (output / "LICENSE.txt").read_text(encoding="utf-8"))
