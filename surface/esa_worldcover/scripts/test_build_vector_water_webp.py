import unittest

import numpy as np
from pmtiles.tile import Compression
import shapely
from shapely.geometry import box

from build_vector_water_webp import vector_seed
from water_ocean_geometry import WORLD


class VectorWaterSeedTest(unittest.TestCase):
    def test_offshore_coverage_does_not_require_an_offshore_gsi_tile(self):
        extent = WORLD >> 12
        ocean = shapely.STRtree([box(0, 0, extent, extent)])
        result = vector_seed(None, Compression.GZIP, ocean, 0, 0)
        self.assertEqual(result.shape, (512, 512))
        self.assertTrue(np.all(result == 255))

    def test_coast_is_rasterized_without_filling_land(self):
        extent = WORLD >> 12
        ocean = shapely.STRtree([box(0, 0, extent / 2, extent)])

        class Reader:
            def get(self, z, x, y):
                return None

        result = vector_seed(Reader(), Compression.GZIP, ocean, 0, 0)
        self.assertEqual(result[250, 100], 255)
        self.assertEqual(result[250, 400], 0)
