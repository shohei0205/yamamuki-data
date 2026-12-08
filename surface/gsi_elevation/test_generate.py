import gzip
import io
import struct
import unittest
from pathlib import Path
from unittest.mock import patch

import numpy as np
from PIL import Image

import generate
import pyramid


class ElevationTest(unittest.TestCase):
    def test_lower_lod_averages_only_known_elevation_codes(self):
        data = np.array([
            [2, 4, 255, 255],
            [6, 255, 255, 255],
            [0, 1, 255, 11],
            [255, 255, 20, 255],
        ], dtype=np.uint8)
        np.testing.assert_array_equal(pyramid.downsample(data), [[4, 255], [1, 16]])

    def test_lossless_codes_and_nodata(self):
        heights = np.array([[-50, -25, 0, 100, 500, 6300, 6400, np.nan]])
        for step, expected in (
            (25, [0, 1, 2, 6, 22, 254, 254, 255]),
            (50, [0, 1, 1, 3, 11, 127, 129, 255]),
            (100, [1, 1, 1, 2, 6, 64, 65, 255]),
        ):
            with self.subTest(step=step):
                with Image.open(io.BytesIO(generate.elevation_webp(heights, step))) as image:
                    self.assertEqual(np.asarray(image.convert("L")).tolist(), [expected])

    def test_neighboring_tiles_share_halo_samples(self):
        def source(path, samples):
            x, y = int(path.parent.name), int(path.stem)
            return np.arange(samples ** 2).reshape((samples, -1)) + 1024 * x + y

        with patch.object(generate, "read_dem", side_effect=source):
            for zoom in (10, 12):
                with self.subTest(zoom=zoom):
                    left = generate.read_tile(Path("dem"), 20, 50, zoom)
                    right = generate.read_tile(Path("dem"), 21, 50, zoom)
                    below = generate.read_tile(Path("dem"), 20, 51, zoom)
                    np.testing.assert_array_equal(left[:, -2:], right[:, :2])
                    np.testing.assert_array_equal(left[-2:, :], below[:2, :])

    def test_contours_follow_known_heights(self):
        tile = np.tile([25, 125, 225], (3, 1))
        low = list(generate.isolines(tile, 100))
        high = list(generate.isolines(tile, 200))
        self.assertEqual(len(low), 1)
        self.assertEqual(len(high), 1)
        self.assertEqual({x for x, _ in low[0]}, {0.25})
        self.assertEqual({x for x, _ in high[0]}, {1.25})
        tile = tile.astype(float)
        tile[:, 1] = np.nan
        self.assertEqual(list(generate.isolines(tile, 100)), [])

    def test_contours_cross_tile_boundary_at_same_position(self):
        size = generate.PIXELS + 2
        rows, columns = np.indices((size, size))
        left, right = (rows * 0.5 + (columns + offset) * 0.1 for offset in (0, generate.PIXELS))

        def intersections(tile, boundary):
            lines = list(generate.isolines(tile, 100))
            crossings = []
            for chain in lines:
                chain = generate.simplify_inside_tile(chain, 1)
                for (x0, y0), (x1, y1) in zip(chain, chain[1:]):
                    if min(x0, x1) < boundary < max(x0, x1):
                        crossings.append(y0 + (y1 - y0) * (boundary - x0) / (x1 - x0))
            return crossings

        left_crossing = intersections(left, generate.PIXELS)
        right_crossing = intersections(right, 0)
        self.assertEqual(len(left_crossing), 1)
        np.testing.assert_allclose(left_crossing, right_crossing)

    def test_vector_payload_records_level_and_coordinates(self):
        tile = np.tile([25, 125], (2, 1))
        data = gzip.decompress(generate.contour_data(tile, 0))
        height, count = struct.unpack_from("<hI", data)
        self.assertEqual((height, count), (100, 2))
        # (0.25, -0.5) から (0.25, 0.5) までを 1/16 画素の差分で収録する。
        self.assertEqual(list(data[6:]), [8, 15, 0, 32])


if __name__ == "__main__":
    unittest.main()
