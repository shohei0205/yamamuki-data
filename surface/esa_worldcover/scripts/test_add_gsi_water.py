import io
import json
import sqlite3
import unittest
from unittest.mock import patch
import zlib

import numpy as np
from pathlib import Path

import mapbox_vector_tile
from PIL import Image
from pmtiles.tile import Compression, TileType
from shapely.geometry import box

from add_gsi_water import SOURCE, add_water, downsample, output_mask, pyramid, water_tile


class WaterArchive:
    def __init__(self, tiles):
        self.tiles = tiles

    def get(self, z, x, y):
        return self.tiles.get((z, x, y))

    def header(self):
        return {
            "tile_compression": Compression.NONE,
            "tile_type": TileType.MVT,
            "min_zoom": 14,
            "max_zoom": 14,
        }


def mvt_water(geometry):
    return mapbox_vector_tile.encode(
        {"name": "WA", "features": [{"geometry": geometry, "properties": {}}]},
        default_options={"y_coord_down": True},
    )


class WaterMaskTest(unittest.TestCase):
    def test_polygon_crosses_source_tile_boundary(self):
        archive = WaterArchive({
            (14, 0, 0): mvt_water(box(0, 0, 4096, 4096)),
            (14, 1, 0): mvt_water(box(0, 0, 4096, 4096)),
        })
        result = water_tile(archive, Compression.NONE, 10, 0, 0)
        self.assertEqual(result.getbbox(), (0, 0, 64, 32))
        self.assertEqual([result.getpixel((x, 12)) for x in (31, 32)], [255, 255])

    def test_lpf_reads_halo_and_rounds_like_existing_filter(self):
        checker = (np.indices((512, 512)).sum(axis=0) % 2 * 255).astype(np.uint8)
        packed = zlib.compress(checker.tobytes())
        children = {(x, y): packed for x in range(-1, 3) for y in range(-1, 3)}
        self.assertTrue((downsample(children, 0, 0) == 128).all())

    def test_384_packing_uses_existing_area_weights(self):
        image = np.zeros((512, 512), dtype=np.uint8)
        image[:2, :2] = 255
        result = output_mask(image, 384)
        self.assertEqual([result.getpixel((x, 0)) for x in range(3)], [255, 136, 0])

    def test_pyramid_reads_source_only_at_finest_zoom(self):
        fine = Image.new("L", (512, 512), 255)
        candidates = {12: {(0, 0): 384}, 11: {(0, 0): 384}, 10: {(0, 0): 384}, 9: {(0, 0): 512}}
        with patch("add_gsi_water.water_tile", return_value=fine) as source:
            tiles = list(pyramid(None, Compression.NONE, candidates, set()))
        source.assert_called_once_with(None, Compression.NONE, 12, 0, 0)
        self.assertEqual([z for z, *_ in tiles], [12, 11, 10, 9])
        self.assertEqual(tiles[-1][3].getpixel((16, 16)), 255)
        self.assertEqual(tiles[-1][3].getpixel((100, 100)), 0)

    def test_overlay_keeps_existing_water_and_adds_source_once(self):
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        schema = Path(__file__).resolve().parents[2] / "common/src/schema.sql"
        db.executescript(schema.read_text(encoding="utf-8"))
        db.execute("""INSERT INTO datasets VALUES
                   (1, 'esa-worldcover-japan', 'surface', 'ESA', 'version', 1, '{"sources":[]}')""")
        db.execute("""INSERT INTO surface_layers VALUES
                   (1, 2, 'water', 'mask', 20, '[]', '{"sampleBits":4}')""")
        db.execute("INSERT INTO surface_levels VALUES (1, 2, 10, 'z10', 384)")
        image = Image.new("L", (384, 384))
        image.putpixel((10, 200), 170)
        payload = io.BytesIO()
        image.save(payload, "PNG")
        db.execute("INSERT INTO surface_tiles VALUES (1, 2, 10, 0, 0, 1, ?)", (payload.getvalue(),))
        db.commit()

        archive = WaterArchive({(14, 0, 0): mvt_water(box(0, 0, 4096, 4096))})
        self.assertEqual(add_water(db, archive, {(10, 0, 0)}), 1)
        self.assertEqual(add_water(db, archive, {(10, 0, 0)}), 0)
        encoding, payload = db.execute("SELECT encoding, payload FROM surface_tiles").fetchone()
        self.assertEqual(encoding, 2)
        with Image.open(io.BytesIO(payload)) as result:
            gray = result.getchannel("G")
            self.assertEqual(gray.getpixel((10, 10)), 255)
            self.assertEqual(gray.getpixel((10, 200)), 170)
        sources, = db.execute("SELECT source_names_json FROM surface_layers").fetchone()
        self.assertEqual(json.loads(sources), [SOURCE["name"]])


if __name__ == "__main__":
    unittest.main()
