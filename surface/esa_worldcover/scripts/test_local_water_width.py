import unittest

import numpy as np
import shapely
from shapely import affinity
from shapely.geometry import Point, box

from local_water_width import select_parts, width_guide


class LocalWaterWidthTest(unittest.TestCase):
    def test_removes_only_narrow_part_of_a_single_waterbody(self):
        water = shapely.union_all([
            box(100, 100, 400, 400),
            box(400, 247, 700, 253),
            box(700, 100, 1000, 400),
        ])
        parts = select_parts(np.asarray([water]), width_guide(water, 40), {}, 1024)
        actual = shapely.union_all(parts)
        self.assertTrue(actual.covers(Point(250, 250)))
        self.assertFalse(actual.covers(Point(550, 250)))
        self.assertTrue(actual.covers(Point(850, 250)))
        originals = set(map(tuple, shapely.get_coordinates(water)))
        self.assertLessEqual(set(map(tuple, shapely.get_coordinates(actual))), originals)

    def test_width_filter_keeps_a_wide_river_across_a_tile_boundary(self):
        extent = 1024
        river = box(300, 400, 1700, 540)
        cut = box(0, 0, extent, extent)
        for dx in (0, extent):
            whole = affinity.translate(river, -dx)
            parts = select_parts(np.asarray([whole.intersection(cut)]),
                                 width_guide(whole, 100), {}, extent)
            self.assertTrue(shapely.union_all(parts).covers(Point(extent-dx, 470)))
