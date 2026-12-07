import io
import unittest
from unittest.mock import patch

import numpy as np
from PIL import Image
from pmtiles.tile import Compression

from build_vector_water_webp import vector_seed


def baseline(values):
    output = io.BytesIO()
    Image.fromarray(values).save(output, "WEBP", lossless=True)
    return output.getvalue()


class VectorWaterSeedTest(unittest.TestCase):
    def test_preserves_open_sea_without_requesting_gsi(self):
        sea = baseline(np.full((384, 384), 255, dtype=np.uint8))
        result = vector_seed(None, Compression.GZIP, 0, 0, sea)
        self.assertEqual(result.shape, (512, 512))
        self.assertTrue(np.all(result == 255))

    def test_combines_gsi_water_with_existing_coastal_water(self):
        original = np.zeros((512, 512), dtype=np.uint8)
        original[:, :100] = 255
        gsi = Image.new("L", (512, 512))
        gsi.paste(255, (300, 200, 400, 300))
        with patch("build_vector_water_webp.water_tile", return_value=gsi):
            result = vector_seed(None, Compression.GZIP, 0, 0, baseline(original))
        self.assertEqual(result[250, 50], 255)
        self.assertEqual(result[250, 350], 255)
        self.assertEqual(result[250, 250], 0)
