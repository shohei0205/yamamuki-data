"""全国版の採否、形状の重複、ダムの標高推定を検査する。"""

import csv
from importlib import import_module
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import numpy as np
import shapely as shp

national = import_module("points.gsi-lakes-dams.scripts.national")
gen = import_module("points.gsi-lakes-dams.scripts.generate")


class NationalTests(unittest.TestCase):
    def test_crest_uses_stable_sections_and_records_dem(self):
        line = shp.LineString([(0, 0), (800, 0)])
        wall = shp.box(0, -10, 800, 100)

        def heights(coords, layer, zoom):
            if layer == "DEM1A":
                return np.full(coords.shape[:2], np.nan)
            return np.where(coords[:, :, 1] > 150, 800., 500. - abs(coords[:, :, 1] - 30) / 10)

        with patch.object(national, "heights", heights):
            z, spread, source = national.crest(line, wall, shp.Point(0, gen.WORLD / 2))
        self.assertAlmostEqual(z, 500, delta=.1)
        self.assertEqual((spread, source), (0, "dem5a_png"))

    def test_small_reservoir_needs_a_nearby_higher_dam(self):
        lake_id = "lake-59400000-26200000"
        dam_id = "dam-59400000-26200200"
        sites = {"include": {lake_id: "試験湖", dam_id: "試験ダム"},
                 "review": {}, "reservoirs": {lake_id: dam_id}}
        poly = shp.box(59399800, 26199800, 59400200, 26200200)
        line = shp.LineString([(59399800, 26200200), (59400200, 26200200)])
        lake = gen.point(lake_id, "試験湖", "lake", 100, poly)
        dam = gen.point(dam_id, "試験ダム", "dam", 110, line)
        dam["provenance"]["elevationSource"] = "dem5a_png"
        rows = [{"point": lake, "key": lake_id, "name": lake["name"], "area": .04},
                {"point": dam, "key": dam_id, "name": dam["name"], "length": 200,
                 "water": 100, "spread": .5}]
        self.assertIn("1 km² 未満", national.reason(rows[0]))
        with tempfile.TemporaryDirectory() as tmp:
            doc = national.assemble(rows, sites, Path(tmp) / "test.csv")
        self.assertEqual(doc["points"], [dam, lake])
        with self.assertRaisesRegex(ValueError, "ダムに湖面"):
            national.validate(dict(doc, points=[dict(dam, areaM2=1), lake]), sites)
        lake["elevationM"] = 110
        with self.assertRaisesRegex(ValueError, "不整合"):
            national.validate(doc, sites)
        lake["elevationM"] = 100
        moved = shp.LineString([(59399800, 26200400), (59400200, 26200400)])
        dam.update(gen.point(dam_id, "試験ダム", "dam", 110, moved))
        dam["provenance"]["elevationSource"] = "dem5a_png"
        with self.assertRaisesRegex(ValueError, "不整合"):
            national.validate(doc, sites)

    def test_small_reservoir_uses_median_only_for_flat_water(self):
        label = shp.Point(59400000, 26200000)
        poly = label.buffer(400)
        with patch.object(national, "heights", return_value=np.linspace(99.8, 100.2, 5000)):
            basin, z = national.reservoir_surface(label, poly, {}, 1)
        self.assertEqual(basin, poly)
        self.assertEqual(z, 100.)
        with patch.object(national, "heights", return_value=np.linspace(80, 120, 5000)):
            with self.assertRaisesRegex(ValueError, "同一標高"):
                national.reservoir_surface(label, poly, {}, 1)

    def test_median_reservoir_excludes_long_inflow_but_keeps_short_inlet(self):
        label = shp.Point(59400000, 26200000)
        x, y = label.coords[0]
        main = shp.box(x - 240, y - 240, x + 240, y + 240)
        river = shp.box(x - 6, y - 1800, x + 6, y)
        inlet = shp.box(x, y - 6, x + 250, y + 6)
        island = shp.Point(x - 100, y).buffer(30)
        water = main.union(river).union(inlet).difference(island)
        with patch.object(national, "water_reference", return_value=1137.4) as estimate:
            lake, level = national.reservoir_surface(label, water, {}, 1)
        self.assertEqual(level, 1137.4)
        self.assertEqual(estimate.call_args.args[0], lake)
        self.assertTrue(lake.contains(label))
        self.assertTrue(lake.covers(inlet))
        self.assertFalse(lake.contains(island.centroid))
        self.assertFalse(lake.contains(shp.Point(x, y - 500)))
        self.assertLessEqual(lake.difference(water).area, 1e-6)

    def test_compact_lakes_reduces_vertices_without_moving_points(self):
        key = "lake-59400000-26200000"
        lake = shp.Point(59400000, 26200000).buffer(800, quad_segs=100)
        point = gen.point(key, "試験湖", "lake", 100, lake)
        original = shp.transform(lake, gen.lonlat)
        point["labelGeometry"] = gen.mapping(original)
        before = point.copy()
        national.compact_lakes([point], {key: "対応ダム"})
        self.assertEqual(point, before)
        national.compact_lakes([point], {})
        result = gen.shape(point["labelGeometry"])
        self.assertLess(shp.get_num_coordinates(result), 100)
        self.assertLessEqual(abs(result.area / original.area - 1), .05)
        self.assertLessEqual(original.symmetric_difference(result).area / original.area, .15)
        self.assertTrue(result.contains(shp.Point(before["longitude"], before["latitude"])))
        self.assertEqual(dict(point, labelGeometry=before["labelGeometry"]), before)

    def test_dam_checks(self):
        dam = {"point": {"type": "dam", "elevationM": 140}, "length": 300, "spread": 2, "water": 130}
        self.assertFalse(national.reason(dam))
        self.assertIn("水面以下", national.reason(dict(dam, water=140)))
        self.assertIn("ばらつき", national.reason(dict(dam, spread=2.1)))
        self.assertIn("150 m", national.reason(dict(dam, length=100)))

    def test_review_is_reported_and_never_published(self):
        key = "lake-59400000-26200000"
        second = "lake-59400001-26200001"
        sites = {"include": {key: "試験湖"}, "review": {second: ["別名", "重複"]}}
        lake = shp.box(59398000, 26198000, 59402000, 26202000)
        point = gen.point(key, "試験湖", "lake", 100, lake)
        row = {"key": key, "name": "試験湖", "area": 4, "point": point}
        other = dict(row, key=second, name="別名", point=dict(point, id="gsi-lakes-dams:"+second, name="別名"))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "check.csv"
            doc = national.assemble([row, other], sites, path)
            self.assertEqual(doc["points"], [point])
            with path.open(encoding="utf-8-sig") as report:
                item = next(csv.DictReader(report))
                self.assertEqual(float(item["湖面の幅(m)"]), point["boundingBoxWidthM"])
                self.assertEqual(float(item["湖面の奥行き(m)"]), point["boundingBoxDepthM"])
            broken = dict(point, boundingBoxDepthM=point["boundingBoxWidthM"]+1)
            with self.assertRaisesRegex(ValueError, "寸法"):
                national.validate(dict(doc, points=[broken]), sites)
            with path.open(encoding="utf-8-sig") as report:
                self.assertEqual([r[0] for r in csv.reader(report)], ["判定", "収録", "保留"])
            with self.assertRaisesRegex(ValueError, "収録条件"):
                national.assemble([dict(row, area=.1)], sites, path)
            with self.assertRaisesRegex(ValueError, "地点数"):
                national.assemble([other], sites, path)
            with self.assertRaisesRegex(ValueError, "重複"):
                national.assemble([row, other], {"include": {key: "試験湖", second: "別名"}, "review": {}}, path)
