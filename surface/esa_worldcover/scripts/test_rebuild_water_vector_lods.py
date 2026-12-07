import gzip
import unittest

import mapbox_vector_tile as mvt
from shapely.geometry import LineString, Polygon, box, shape

from rebuild_water_vector_lods import PACK_OPTIONS, OPTIONS, build_parent, simplify_coast


class WaterVectorLodTest(unittest.TestCase):
    def test_parent_keeps_integer_coordinates_and_small_feature_policy(self):
        main = box(513, 2049, 1801, 2101)
        tiny = box(2001, 3001, 2003, 3003)
        at_edge = box(0, 5001, 5, 5006)
        original = mvt.encode(
            {"name": "water", "features": [{"geometry": g, "properties": {}} for g in (main, tiny, at_edge)]},
            default_options={**PACK_OPTIONS, "extents": 16384},
        )
        key, payload = build_parent((32768, (1, 2), [(0, 0, gzip.compress(original))]))
        result = mvt.decode(gzip.decompress(payload), default_options=OPTIONS)["water"]
        self.assertEqual(key, (1, 2))
        self.assertEqual(result["extent"], 32768)
        bounds = sorted(shape(f["geometry"]).bounds for f in result["features"])
        self.assertEqual(bounds, [at_edge.bounds, main.bounds])


    def test_coast_removes_vertices_without_moving_boundary_or_remaining_points(self):
        points = [
            (0, 11), (2, 11), (5, 12), (8, 11), (10, 13),
            (10, 26), (8, 25), (5, 26), (2, 25), (0, 25),
        ]
        coast = Polygon(points)
        simplified = simplify_coast(coast, 10, 1.5)
        self.assertTrue(simplified.is_valid)
        self.assertLess(len(simplified.exterior.coords), len(coast.exterior.coords))
        self.assertTrue(set(simplified.exterior.coords) <= set(coast.exterior.coords))
        for x in (0, 10):
            edge = LineString([(x, 0), (x, 30)])
            self.assertTrue(simplified.intersection(edge).equals(coast.intersection(edge)))

    def test_simplification_keeps_a_gap_along_a_tile_edge(self):
        coast = Polygon([(0, 1), (9, 1), (9, 9), (0, 9), (0, 7), (2, 5), (0, 3)])
        edge = LineString([(0, 0), (0, 10)])
        simplified = simplify_coast(coast, 10, 3.)
        self.assertTrue(simplified.intersection(edge).equals(coast.intersection(edge)))

    def test_single_unanchored_ring_can_be_simplified(self):
        coast = Polygon([(1, 1), (3, 0.9), (7, 1), (7, 7), (1, 7)])
        simplified = simplify_coast(coast, 100, 0.5)
        self.assertEqual(len(simplified.exterior.coords), 5)
        self.assertTrue(set(simplified.exterior.coords) <= set(coast.exterior.coords))

if __name__ == "__main__":
    unittest.main()
