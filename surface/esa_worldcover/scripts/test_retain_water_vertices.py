import gzip
import unittest

import mapbox_vector_tile as mvt
import numpy as np
import shapely
from shapely.geometry import LineString, Polygon, box, shape

from retain_water_vertices import compact_tile, generate_tile, simplify_marine, simplify_vertices
from rebuild_water_vector_lods import LAYER, OPTIONS


class RetainedVerticesTest(unittest.TestCase):
    def test_simplification_keeps_only_original_coordinates_and_tile_edge(self):
        water = Polygon([(0, 101), (123, 99), (281, 101), (503, 99),
                         (717, 100), (717, 401), (0, 401)])
        result, = simplify_vertices(np.asarray([water]), 1024, 10)
        self.assertTrue(set(result.exterior.coords) < set(water.exterior.coords))
        edge = box(0, 0, 1024, 1024).boundary
        self.assertTrue(result.intersection(edge).equals(water.intersection(edge)))

    def test_compaction_removes_internal_boundary_and_keeps_source_vertices(self):
        extent = 16384
        left = box(13, 17, 8192, 3001)
        right = box(8192, 17, 15001, 3001)
        raw = mvt.encode(
            {"name": LAYER, "features": [{"geometry": p, "properties": {}} for p in (left, right)]},
            default_options={**OPTIONS, "extents": extent},
        )
        _, _, _, compressed = compact_tile((5, 0, 0, gzip.compress(raw)))
        layer = mvt.decode(gzip.decompress(compressed), default_options=OPTIONS)[LAYER]
        result, = [shape(feature["geometry"]) for feature in layer["features"]]
        self.assertTrue(result.equals(left.union(right)))
        self.assertLessEqual(set(result.exterior.coords), set(left.exterior.coords) | set(right.exterior.coords))

    def test_connected_segment_is_kept_at_its_promoted_level(self):
        extent = 16384
        segment = box(0, 501, extent, 701)
        raw = mvt.encode(
            {"name": LAYER, "features": [{"geometry": segment, "properties": {}}]},
            default_options={**OPTIONS, "extents": extent},
        )
        independent = generate_tile((0, 0, gzip.compress(raw), 5, 12))
        connected = generate_tile((0, 0, gzip.compress(raw), 5, 12, np.array([5])))
        self.assertNotIn(5, [tile[0][0] for tile in independent])
        _, body = connected[0]
        layer = mvt.decode(gzip.decompress(body), default_options=OPTIONS)[LAYER]
        self.assertTrue(shape(layer["features"][0]["geometry"]).equals(segment))

    def test_coastal_detail_can_be_omitted_without_simplifying_a_river_mouth(self):
        extent = 1024
        exterior = box(0, 101, extent, 901)
        small_island = box(300, 300, 308, 308)
        sea = Polygon(exterior.exterior.coords, [small_island.exterior.coords])
        coast = shapely.STRtree([exterior.boundary])
        rivers = shapely.STRtree([LineString([(500, 50), (500, 150)])])
        self.assertIsNone(simplify_marine(sea, coast, rivers, extent, 100))
        result = simplify_marine(sea, coast, None, extent, 100)
        self.assertTrue(result.equals(exterior))
        self.assertLessEqual(set(result.exterior.coords), set(sea.exterior.coords))

    def test_finer_levels_include_narrow_water_without_coordinate_rounding(self):
        extent = 16384
        broad = box(17, 31, 10017, 5001)
        narrow = box(3001, 7001, 10003, 7021)
        raw = mvt.encode(
            {"name": LAYER, "features": [{"geometry": p, "properties": {}} for p in (broad, narrow)]},
            default_options={**OPTIONS, "extents": extent},
        )
        levels = {}
        for (z, x, y), payload in generate_tile((7, 6, gzip.compress(raw), 5, 12)):
            step = 1 << (12 - z)
            layer = mvt.decode(gzip.decompress(payload), default_options=OPTIONS)[LAYER]
            self.assertEqual((x, y, layer["extent"]), (7 // step, 6 // step, extent * step))
            ox, oy = 7 % step * extent, 6 % step * extent
            levels[z] = [{(a - ox, b - oy) for a, b in shape(f["geometry"]).exterior.coords}
                         for f in layer["features"]]
        self.assertEqual(levels[5], [set(broad.exterior.coords)])
        self.assertEqual(levels[11], [set(broad.exterior.coords), set(narrow.exterior.coords)])
