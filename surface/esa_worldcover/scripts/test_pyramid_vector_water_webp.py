import unittest
import zlib

import numpy as np

from add_gsi_water import WORK_PIXELS, downsample
from pyramid_vector_water_webp import retain_outside_finest


class VectorWaterPyramidTest(unittest.TestCase):
    def test_only_missing_finest_coverage_uses_direct_rasterization(self):
        filtered = np.full((WORK_PIXELS, WORK_PIXELS), 27, dtype=np.uint8)
        fallback = np.full_like(filtered, 190)
        result = retain_outside_finest(filtered, fallback, [(1, 0)], 2)
        np.testing.assert_array_equal(result[:256, 256:], 27)
        np.testing.assert_array_equal(result[:256, :256], 190)
        np.testing.assert_array_equal(result[256:], 190)

    def test_filter_uses_the_neighbor_across_the_parent_edge(self):
        flat = np.full((WORK_PIXELS, WORK_PIXELS), 255, dtype=np.uint8)
        neighbor = zlib.compress(flat.tobytes())
        result = downsample({(2, 0): neighbor, (2, 1): neighbor}, 0, 0)
        self.assertTrue(np.all(result[:, :-2] == 0))
        self.assertGreater(int(result[30, -1]), 0)
