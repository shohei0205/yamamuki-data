import unittest

from shapely import STRtree
from shapely.geometry import LineString, Polygon, box

from simplify_overview_coast import can_omit_river, narrow_river_tolerance, round_polygon, simplify_polygon


class CoastOnlyTest(unittest.TestCase):
    def test_only_the_matched_coast_can_lose_vertices(self):
        coast = [(0, 100), (200, 101), (400, 98), (600, 100), (800, 100)]
        inland = [(800, 400), (700, 401), (600, 400), (500, 400), (0, 400)]
        geometry = Polygon(coast + inland)
        result = simplify_polygon(geometry, STRtree([LineString(coast)]), (0, 0), 25)
        self.assertIsNotNone(result)
        self.assertTrue(result.is_valid)
        self.assertTrue(set(result.exterior.coords) <= set(geometry.exterior.coords))
        self.assertTrue(set(inland) <= set(result.exterior.coords))
        self.assertLess(len(result.exterior.coords), len(geometry.exterior.coords))
        boundary = LineString([(0, 0), (0, 500)])
        self.assertTrue(result.intersection(boundary).equals(geometry.intersection(boundary)))

    def test_inland_water_without_coast_match_is_unchanged(self):
        inland = box(1000, 1000, 1400, 1200)
        coast = STRtree([LineString([(1, 1), (30, 80)])])
        self.assertIsNone(simplify_polygon(inland, coast, (0, 0), 25))


    def test_river_reduction_depends_on_zoom_and_leaves_wide_rivers(self):
        narrow = box(100, 100, 900, 160)
        broad = box(100, 50, 900, 400)
        lines = STRtree([LineString([(150, 120), (800, 120)])])
        coarse = narrow_river_tolerance(narrow, lines, (0, 0), 2048, 5, 5000)
        fine = narrow_river_tolerance(narrow, lines, (0, 0), 2048, 7, 5000)
        self.assertGreater(coarse, fine)
        self.assertIsNone(narrow_river_tolerance(broad, lines, (0, 0), 2048, 5, 5000))
        self.assertIsNone(narrow_river_tolerance(
            narrow, STRtree([LineString([(150, 300), (800, 300)])]), (0, 0), 2048, 5, 5000
        ))

    def test_narrow_isolated_water_is_omitted_only_below_the_level_limit(self):
        narrow = box(10, 10, 200, 60)
        self.assertTrue(can_omit_river(narrow, (0, 0), 52, 5))
        self.assertTrue(can_omit_river(narrow, (0, 0), 52, 6))
        self.assertFalse(can_omit_river(narrow, (0, 0), 52, 7))
        self.assertFalse(can_omit_river(narrow, (0, 0), 60, 5))
        self.assertFalse(can_omit_river(box(0, 10, 200, 60), (0, 0), 20, 5))

    def test_rounding_keeps_boundary_intersection_and_valid_water_area(self):
        water = Polygon([(0, 101), (111, 105), (401, 104), (402, 410), (0, 403)])
        boundary = LineString([(0, 0), (0, 600)])
        candidate = round_polygon(water, (0, 0), 16)
        self.assertIsNotNone(candidate)
        self.assertTrue(candidate.is_valid)
        self.assertTrue(candidate.intersection(boundary).equals(water.intersection(boundary)))
        self.assertNotEqual(candidate.exterior, water.exterior)

if __name__ == "__main__":
    unittest.main()
