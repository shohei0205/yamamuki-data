"""標高不足のダム湖を再判定し、表記した出典まで照合する。"""

from importlib import import_module
import unittest

import numpy as np
import shapely as shp

levels = import_module("points.gsi-lakes-dams.scripts.water_levels")


class WaterLevelTests(unittest.TestCase):
    def test_flat_water_needs_coverage_and_consensus(self):
        self.assertIsNone(levels.flat_level(np.ones(19)))
        self.assertIsNone(levels.flat_level(np.r_[np.ones(20), np.full(21, np.nan)]))
        self.assertIsNone(levels.flat_level(np.arange(100)))
        self.assertEqual(levels.flat_level(np.r_[np.full(65, 18.13), np.full(35, 30)]), 18.1)

    def test_precise_dem_has_priority_but_conflicting_measurements_are_held(self):
        low = ("dem5a_png", 99.)
        self.assertEqual(levels.choose([low, ("dem1a_png", 99.1)], 99., 102., 102., 105.), low)
        for readings, ref in [([low], None), ([low], 101.), ([low, ("dem1a_png", 95.)], 99.)]:
            with self.assertRaises(ValueError):
                levels.choose(readings, ref, 102., 102., 105.)

    def test_public_level_must_agree_with_shore_and_be_below_crest(self):
        self.assertEqual(levels.choose([], None, 583., 582.5, 586.1), ("normal_pool", 583.))
        for published, shore in [(None, 582.), (583., np.nan), (583., 577.), (586.1, 586.)]:
            with self.assertRaises(ValueError):
                levels.choose([], None, published, shore, 586.1)

    def test_river_and_island_are_not_filled(self):
        label = shp.Point(10, 50)
        island = shp.box(100, 100, 120, 120)
        river = shp.box(190, 15, 700, 35)
        water = shp.box(0, 0, 200, 200).union(river).difference(island)
        for confirmed in (False, True):
            lake = levels.cut_rivers(water, label, 1, confirmed)
            self.assertFalse(lake.intersects(shp.Point(600, 20)))
            self.assertFalse(lake.intersects(island.centroid))
            self.assertTrue(water.covers(lake))
        narrow = shp.box(0, 0, 500, 50)
        self.assertIsNone(levels.cut_rivers(narrow, narrow.centroid, 1))
        self.assertIsNotNone(levels.cut_rivers(narrow, narrow.centroid, 1, True))

    def test_published_source_must_match_the_record(self):
        info = {"damName": "試験ダム", "levelM": 98., "url": "https://example.org/", "publisher": "試験"}
        row = {"name": "試験湖", "id": "gsi-lakes-dams:lake-1-1", "elevationM": 98.,
               "provenance": {"elevationSource": "normal_pool"}}
        sites = {"levelChecks": {"lake-1-1": info}}
        self.assertEqual(levels.sources([row], sites)[1]["source"], info["url"])
        with self.assertRaises(ValueError):
            levels.sources([dict(row, elevationM=96.)], sites)
