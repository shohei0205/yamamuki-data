"""国土地理院に接続せず、合成タイルで抽出から配布までを検査する。"""

from importlib import import_module
import gzip
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import mapbox_vector_tile
import numpy as np
from PIL import Image
from pmtiles.tile import Compression, TileType, zxy_to_tileid
from pmtiles.writer import write
import shapely as shp

from release_tools import point_release, release_data

gen = import_module("points.gsi-lakes-dams.scripts.generate")
release = import_module("points.gsi-lakes-dams.scripts.release")


class WaterTests(unittest.TestCase):
    def test_display_omits_small_islands_and_preserves_large_island(self):
        x, y = (v * gen.SIDE for v in gen.tile_xy(140, 36))
        center = shp.Point(x, y)
        water = center.buffer(6000, quad_segs=200)
        large = shp.Point(x + 3000, y).buffer(600)
        small = [shp.Point(x - 2000, y + i * 300).buffer(50) for i in range(-10, 11)]
        lake = water.difference(shp.union_all([large, *small]))
        display = gen.display_lake(lake, shp.transform(center, gen.lonlat).coords[0])
        self.assertTrue(display.is_valid)
        self.assertEqual(len(display.interiors), 1)
        self.assertFalse(display.contains(shp.transform(large.centroid, gen.lonlat)))
        self.assertTrue(all(display.contains(shp.transform(s.centroid, gen.lonlat)) for s in small))
        self.assertLess(shp.get_num_coordinates(display), shp.get_num_coordinates(lake) / 10)
        reference = shp.transform(water.difference(large), gen.lonlat)
        self.assertLessEqual(abs(display.area / reference.area - 1), 0.01)
        self.assertLessEqual(reference.symmetric_difference(display).area / reference.area, 0.05)

    def test_lake_with_island_and_river(self):
        water = shp.box(250, 250, 3000, 3500).difference(shp.box(800, 800, 1600, 1600))
        water = water.union(shp.box(3000, 1400, 4096, 1700))
        heights = np.full((256, 256), 15000)
        heights[:, 190:] = 16700
        lake, level = gen.lake_surface(water, {(0, 0): heights}, shp.Point(1000, 1000))
        self.assertEqual(level, 150)
        self.assertFalse(lake.contains(shp.Point(1000, 1000)))
        self.assertFalse(lake.contains(shp.Point(3900, 1500)))
        self.assertTrue(lake.contains(shp.Point(2000, 1500)))
        heights.fill(-(2**23))
        with self.assertRaisesRegex(ValueError, "画素"):
            gen.lake_surface(water, {(0, 0): heights}, shp.Point(1000, 1000))

    def test_lakes_connected_by_a_wide_channel(self):
        water = shp.union_all([shp.box(100, 500, 1600, 3500), shp.box(2350, 500, 3950, 3500),
                               shp.box(1500, 1800, 2450, 2250)])
        dem = {(0, 0): np.full((256, 256), 20)}
        cut = gen.lonlat(np.array([[2048, 1000], [2048, 3000]])).tolist()
        left, z = gen.lake_surface(water, dem, shp.Point(450, 2000), cut)
        right, other = gen.lake_surface(water, dem, shp.Point(3650, 2000), cut)
        self.assertEqual((z, other), (0.2, 0.2))
        self.assertTrue(left.disjoint(right))
        self.assertLess(left.bounds[2], right.bounds[0])

    def test_pieces_of_dam(self):
        area = shp.MultiPolygon([shp.Polygon([(0, 0), (200, 0), (0, 70)]),
                                 shp.Polygon([(200, 0), (400, 0), (400, 70)])])
        lake = shp.box(0, -900, 400, -10)
        line = gen.dam_line(area, shp.Point(200, 0), lake)
        self.assertEqual(line.length, 400)
        with self.assertRaisesRegex(ValueError, "ダム面"):
            gen.dam_line(area, shp.Point(1000, 0), lake)

    def test_rotated_rectangle_with_island(self):
        # 赤道付近で東西と南北の縮尺を個別に設定し、200 m × 80 m の湖を回転する。
        theta = np.radians(33)
        rotation = np.array([[np.cos(theta), -np.sin(theta)], [np.sin(theta), np.cos(theta)]])
        scale = np.array([6378137, 6335439.327]) * (2*np.pi/gen.WORLD)
        def project(xy):
            return (xy @ rotation) / scale + gen.WORLD/2

        water = shp.box(-100, -40, 100, 40)
        lake = shp.transform(water.difference(shp.box(-10, -5, 10, 5)), project)
        self.assertEqual(gen.lake_dimensions(lake),
                         {"areaM2": 15800, "boundingBoxWidthM": 200., "boundingBoxDepthM": 80.})
        point = gen.point("test", "試験湖", "lake", 123., lake)
        self.assertEqual(point["areaM2"], 15800)
        self.assertEqual(len(point["labelGeometry"]["coordinates"]), 1)
        dam = gen.point("test", "試験ダム", "dam", 133.,
                        shp.transform(shp.LineString([(0, 0), (100, 0)]), project))
        for key in gen.lake_dimensions(lake):
            self.assertNotIn(key, dam)

    def test_lake_dimensions_account_for_latitude(self):
        def square(latitude):
            y = gen.WORLD * (1-np.arcsinh(np.tan(np.radians(latitude)))/np.pi)/2
            return gen.lake_dimensions(shp.box(500, y-500, 1500, y+500))
        ratio = square(45)["areaM2"] / square(0)["areaM2"]
        self.assertAlmostEqual(ratio, .5, delta=.005)

    def test_read_dem(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "elevation.png"
            im = Image.new("RGB", (256, 256), (128, 0, 0))
            im.putpixel((1, 0), (255, 255, 206))
            im.save(path)
            self.assertEqual(gen.read_dem(path)[0, :2].tolist(), [-(2**23), -50])

    def test_generate_and_package(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, GH_REPO="test/repo"):
            directory = Path(tmp)
            x, y = 14500, 6400
            path = directory / "14" / str(x)
            path.mkdir(parents=True)
            Image.new("RGB", (256, 256), (0, 39, 16)).save(path / f"{y}.png")

            def feature(geometry, code, name=""):
                return {"geometry": geometry, "properties": {"vt_code": code, "vt_text": name}}

            payload = mapbox_vector_tile.encode([
                {"name": "Anno", "features": [feature(shp.Point(1500, 1500), 321, "試験湖"),
                                              feature(shp.Point(1500, 3010), 521, "試験ダム")]},
                {"name": "WA", "features": [feature(shp.box(500, 500, 3000, 3000), 5200)]},
                {"name": "WStrA", "features": [feature(shp.box(1000, 3000, 2000, 3150), 5401)]},
            ], default_options={"y_coord_down": True})
            archive = directory / "test.pmtiles"
            with write(str(archive)) as writer:
                writer.write_tile(zxy_to_tileid(14, x, y), gzip.compress(payload))
                writer.finalize({"tile_type": TileType.MVT, "tile_compression": Compression.GZIP}, {})
            scanner = import_module("points.gsi-lakes-dams.scripts.archive")
            self.assertEqual(scanner.scan(scanner.Archive(archive)), [
                (321, "試験湖", x*4096+1500, y*4096+1500),
                (521, "試験ダム", x*4096+1500, y*4096+3010)])
            west, north = gen.lonlat(np.array([[x * 4096 + 5, y * 4096 + 5]]))[0]
            east, south = gen.lonlat(np.array([[(x + 1) * 4096 - 5, (y + 1) * 4096 - 5]]))[0]
            areas = [{"bounds": [west, south, east, north], "sites": [
                {"id": "test-lake", "name": "試験湖", "dam": {
                    "id": "test-dam", "name": "試験ダム", "crestM": 115, "source": "https://example.org/dam"}}]}]
            body = gen.generate(archive, directory, areas)
            self.assertEqual([r["elevationM"] for r in body["points"]], [100, 115])
            release.validate(body, areas)
            tag, manifest = release.landmark_release.prepare(
                "20261225T010203Z-1-1", directory, "gsi-lakes-dams", release.NAME, json.loads(json.dumps(body)))
            self.assertEqual(tag, "gsi-lakes-dams-20261225T010203Z-1-1")
            self.assertEqual(manifest["name"], "国土地理院の湖沼・ダム")
            self.assertEqual(manifest["fileName"], "gsi-lakes-dams.json.gz")
            key = point_release.manifest_path("gsi-lakes-dams", "stable")
            self.assertEqual(release_data.points_catalog({key: manifest})["datasets"][0]["id"], "gsi-lakes-dams")
            body["points"][0]["latitude"] = 0
            with self.assertRaisesRegex(ValueError, "代表点"):
                release.validate(body, areas)
