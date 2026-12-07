import gzip
import unittest

import mapbox_vector_tile as mvt
from shapely.geometry import box, shape

import numpy as np

from filter_water_vector_lods import OPTIONS, connected_levels, wide_features


class WideWaterLodTest(unittest.TestCase):
    def test_width_selection_is_monotone_and_translates_without_rounding(self):
        broad = box(513, 701, 1311, 1399)
        narrow = box(3001, 1001, 10003, 1031)
        source = mvt.encode(
            {"name": "water", "features": [{"geometry": g, "properties": {}} for g in (broad, narrow)]},
            default_options={**OPTIONS, "extents": 16384},
        )
        levels = {}
        for z, x, y, payload in wide_features((7, 6, gzip.compress(source), 12, 5, 0.4)):
            layer = mvt.decode(gzip.decompress(payload), default_options=OPTIONS)["water"]
            step = 1 << (12 - z)
            self.assertEqual(layer["extent"], 16384 * step)
            self.assertEqual((x, y), (7 // step, 6 // step))
            ox, oy = 7 % step * 16384, 6 % step * 16384
            levels[z] = {tuple(v - delta for v, delta in zip(shape(f["geometry"]).bounds, (ox, oy, ox, oy)))
                         for f in layer["features"]}

        self.assertNotIn(5, levels)
        self.assertEqual(levels[7], {broad.bounds})
        self.assertEqual(levels[11], {broad.bounds, narrow.bounds})
        for z in range(6, 11):
            self.assertLessEqual(levels.get(z, set()), levels.get(z + 1, set()))


    def test_coarse_connection_does_not_promote_through_a_narrow_join(self):
        tiles = {(3632, 1608): np.array([5]), (3633, 1608): np.array([11])}
        edges = {
            (3632, 1608): [[], [], [(0., 100, 0)], []],
            (3633, 1608): [[(0., 100, 0)], [], [], []],
        }
        self.assertEqual(connected_levels(tiles, edges, 12, minimum_edge_metres=100), 0)
        self.assertEqual(tiles[3633, 1608][0], 11)

    def test_joined_river_crosses_tiles_without_picking_up_a_narrow_branch(self):
        zoom = 12
        tiles = {(3632, 1608): np.array([5]),
                 (3633, 1608): np.array([9, 11]),
                 (3634, 1608): np.array([11])}
        edges = {
            (3632, 1608): [[], [], [(0., 100., 0)], []],
            (3633, 1608): [[(0., 100., 0), (98., 107., 1)], [], [(200., 300., 0)], []],
            (3634, 1608): [[(200., 300., 0)], [], [], []],
        }
        self.assertEqual(connected_levels(tiles, edges, zoom), 2)
        self.assertEqual(list(tiles[3633, 1608]), [5, 11])
        self.assertEqual(list(tiles[3634, 1608]), [5])

if __name__ == "__main__":
    unittest.main()
