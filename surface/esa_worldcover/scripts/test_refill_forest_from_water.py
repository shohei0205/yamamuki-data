import json
import sqlite3
import unittest

import numpy as np

from refill_forest_from_water import average_quadrant, fill_forest, record_provenance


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

    def test_provenance_updates_existing_source_and_credits_forest_and_water(self):
        with sqlite3.connect(":memory:") as baseline, sqlite3.connect(":memory:") as replacement:
            for conn in (baseline, replacement):
                conn.executescript("""
                    CREATE TABLE datasets (dataset_key INTEGER, metadata_json TEXT, data_version TEXT);
                    CREATE TABLE surface_layers (dataset_key INTEGER, layer_key INTEGER, source_names_json TEXT);
                """)
            original = {"sources": [{"name": "ESA"}, {"name": "GSI", "changes": "旧方式"}]}
            updated = {"sources": [{"name": "GSI", "changes": "z12 で描画"}, {"name": "OSM"}],
                       "waterRaster": {}, "marineWater": {}}
            baseline.execute("INSERT INTO datasets VALUES (1,?,'old')", (json.dumps(original),))
            replacement.execute("INSERT INTO datasets VALUES (1,?,'new')", (json.dumps(updated),))
            baseline.executemany("INSERT INTO surface_layers VALUES (1,?,?)", [(1, '["ESA"]'), (2, '["ESA","GSI"]')])
            replacement.execute("INSERT INTO surface_layers VALUES (1,2,?)", ('["GSI","OSM"]',))

            record_provenance(baseline, replacement, 1, 1, 2, (1, 2), 3)

            metadata, version = baseline.execute("SELECT metadata_json,data_version FROM datasets").fetchone()
            sources = {row["name"]: row for row in json.loads(metadata)["sources"]}
            self.assertEqual(version, "new")
            self.assertEqual(sources["GSI"]["changes"], "z12 で描画")
            self.assertIn("ESA", sources)
            layer_sources = [json.loads(value) for value, in baseline.execute(
                "SELECT source_names_json FROM surface_layers ORDER BY layer_key")]
            self.assertEqual(layer_sources, [["ESA", "GSI", "OSM"]] * 2)
