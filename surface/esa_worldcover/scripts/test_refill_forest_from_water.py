import unittest

import numpy as np

from refill_forest_from_water import average_quadrant, fill_forest


class ForestRefillTest(unittest.TestCase):
    def test_new_water_and_old_holes_are_filled_from_connected_forest_only(self):
        forest = np.zeros((24, 24), dtype=np.uint8)
        forest[:, :10] = 255
        forest[:, 12:] = 255
        forest[10, 10] = 0
        old = np.zeros_like(forest)
        old[10, 10] = 255
        water = np.zeros_like(forest)
        water[11, 10] = 255
        water[12, 10] = 255
        sea = np.zeros_like(forest, dtype=bool)
        sea[12, 10] = True
        result = fill_forest(forest, old, water, sea, vote_radius=3, reach=2)
        self.assertEqual(result[10, 10], 255)
        self.assertEqual(result[11, 10], 255)
        self.assertEqual(result[12, 10], 0)
        self.assertEqual(result[11, 11], 0)

    def test_old_fill_without_a_forest_bank_is_removed(self):
        forest = np.zeros((24, 24), dtype=np.uint8)
        forest[12, 12] = 255
        old = forest.copy()
        result = fill_forest(forest, old, np.zeros_like(old), np.zeros_like(old, dtype=bool))
        self.assertFalse(result.any())

    def test_forest_downsampling_matches_existing_area_weights(self):
        child = np.zeros((384, 384), dtype=np.uint8)
        child[0, 0] = child[0, 2] = child[1, 2] = 255
        actual = average_quadrant(child, 512)
        self.assertEqual(actual[0, 0], 7 * 17)
        self.assertEqual(actual[0, 1], 10 * 17)
        self.assertEqual(actual[1, 1], 3 * 17)
