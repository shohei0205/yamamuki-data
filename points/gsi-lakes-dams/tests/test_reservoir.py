"""ダム湖の補完と、流入河川を切り離す条件を検査する。"""

from importlib import import_module
import unittest
from unittest.mock import patch

import numpy as np
import shapely as shp

reservoir = import_module("points.gsi-lakes-dams.scripts.reservoir")


class ReservoirTests(unittest.TestCase):
    def setUp(self):
        self.base = shp.box(0, 0, 500, 500)
        self.center = self.base.centroid

    def extend(self, wide, middle=None, strict=None):
        return reservoir.extension(self.base, self.base if middle is None else middle,
                                   wide, self.base if strict is None else strict, self.center, 1)

    def test_lake_expands_without_following_narrow_inflow(self):
        wide = shp.box(-60, -60, 560, 560).union(shp.box(550, 230, 1900, 270))
        lake, reason = self.extend(wide, self.base.buffer(20))
        self.assertEqual(reason, "湖岸")
        self.assertTrue(lake.covers(self.base))
        self.assertTrue(lake.contains(shp.Point(540, 250)))
        self.assertLess(lake.bounds[2], 630)
        self.assertIsNone(self.extend(wide))

    def test_long_river_is_not_added_even_if_level_changes_gradually(self):
        river = shp.box(480, 160, 2000, 340)
        wide = self.base.union(river)
        self.assertIsNone(self.extend(wide, wide))
        self.assertIsNone(self.extend(wide, wide, self.base.union(shp.box(1500, 160, 1600, 340))))

    def test_distant_level_requires_connected_water(self):
        anchor = shp.box(1600, 0, 2100, 500)
        strict = self.base.union(anchor)
        self.assertIsNone(self.extend(strict, strict=strict))
        wide = strict.union(shp.box(480, 150, 1610, 350))
        lake, reason = self.extend(wide, strict=strict)
        self.assertEqual(reason, "同水位")
        self.assertTrue(lake.contains(anchor.centroid))
        self.assertIsNone(self.extend(wide.union(shp.box(950, 300, 1150, 2000)), strict=strict))

    def test_short_branch_is_clipped_without_losing_distant_water(self):
        anchor = shp.box(1600, 0, 2100, 500)
        strict = self.base.union(anchor)
        wide = strict.union(shp.box(480, 150, 1610, 350)).union(shp.box(950, 300, 1050, 800))
        lake, reason = self.extend(wide, strict=strict)
        self.assertEqual(reason, "同水位")
        self.assertTrue(lake.contains(anchor.centroid))
        self.assertFalse(lake.contains(shp.Point(1000, 780)))

    def test_tiles_of_same_wall_are_joined_before_comparison(self):
        x, y = reservoir.gen.tile_xy(139, 36)
        u, v = x * 4096, y * 4096
        water = shp.box(u + 400, v + 500, u + 1900, v + 2000)
        cm = np.full((256, 256), 10150)
        cm[:, :96] = 10000
        mask = reservoir.gen.level_mask({(x, y): cm}, 10000)
        base = reservoir.surface(water, mask, water.centroid)
        key = f"lake-{u + 1000}-{v + 1000}"
        point = reservoir.gen.point(key, "試験湖", "lake", 100, base)
        walls = [shp.box(u + 1500, v + 450, u + 1750, v + 500),
                 shp.box(u + 1750, v + 450, u + 1900, v + 500)]

        def tile(i, j):
            return ([water], walls, [], cm) if (i, j) == (x, y) else ([], [], [], None)

        with patch.object(reservoir.national, "read_tile", tile):
            reason, candidate, _ = reservoir.investigate(point)
            self.assertEqual(reason, "湖岸")
            self.assertGreater(candidate["areaM2"], point["areaM2"])
            self.assertEqual(candidate["id"], point["id"])
            self.assertEqual(candidate["elevationM"], point["elevationM"])
            walls.clear()
            self.assertIsNone(reservoir.investigate(point))

    def test_other_dam_blocks_expansion(self):
        wall = shp.box(0, -40, 500, 0)
        upstream = shp.box(0, 800, 500, 850)
        wide = shp.box(0, 0, 500, 780)
        self.assertFalse(reservoir.reaches_other_dam(self.base, wide, [wall], 1))
        self.assertTrue(reservoir.reaches_other_dam(self.base, wide, [wall, upstream], 1))

    def test_tolerance_does_not_cross_channel_or_fill_island(self):
        cm = np.full((256, 256), 10000)
        cm[:, 80:140] += 500
        tiles = {(0, 0): cm}
        water = shp.box(0, 0, 4000, 4000).difference(shp.box(500, 500, 1000, 1000))
        for tolerance, reaches in [(75, False), (200, False), (550, True)]:
            mask = reservoir.gen.level_mask(tiles, 10000, tolerance)
            lake = reservoir.surface(water, mask, self.center)
            self.assertEqual(lake.contains(shp.Point(3500, 2000)), reaches)
            self.assertFalse(lake.contains(shp.Point(750, 750)))
