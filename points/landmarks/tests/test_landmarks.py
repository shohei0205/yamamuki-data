"""ランドマークの原本を共通の読み込み処理と専用スキーマで検証する。"""

import json
from pathlib import Path
import sys
import unittest

from jsonschema import Draft202012Validator
from referencing import Registry, Resource

POINTS = Path(__file__).resolve().parents[2]
DATA = POINTS / "landmarks/landmarks.json"
sys.path.insert(0, str(POINTS))
from all_points_io import read_points
from document_metadata import point_document_json


class LandmarkTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = json.loads(DATA.read_bytes())
        # 共通スキーマの相対参照もリポジトリ内で解決する。
        schema = POINTS / "schemas/landmarks-v6.schema.json"
        registry = Registry()
        for path in (schema, POINTS / "schemas/data-v6.schema.json",
                     POINTS / "schemas/point-common-v1.schema.json",
                     POINTS.parent / "schemas/metadata-v1.schema.json"):
            definition = json.loads(path.read_bytes())
            Draft202012Validator.check_schema(definition)
            registry = registry.with_resource(path.as_uri(), Resource.from_contents(definition))
        cls.validator = Draft202012Validator({"$ref": schema.as_uri()}, registry=registry)

    def test_document(self):
        self.validator.validate(self.data)
        points = list(read_points(DATA))
        self.assertEqual(points, self.data["points"])
        self.assertEqual(len(points), len({point["id"] for point in points}))
        self.assertEqual(self.data["metadata"]["pointCount"], len(points))
        self.assertEqual(DATA.read_text(encoding="utf-8"), point_document_json(self.data))
        self.assertTrue(any("国土地理院" in source.get("attribution", "")
                            for source in self.data["metadata"]["sources"]))

    def test_landmarks(self):
        by_id = {point["id"]: point for point in self.data["points"]}
        for key, name, lat, lon, ground, height, base, top in [
            ("tokyo-skytree", "東京スカイツリー", 35.710045, 139.810714, 1.9, 634, 65, 6),
            ("abeno-harukas", "あべのハルカス", 34.646007, 135.513504, 16.2, 300, 88, 48),
            ("yokohama-landmark-tower", "横浜ランドマークタワー", 35.454601, 139.631467, 4.4, 296, 78, 48),
        ]:
            with self.subTest(key=key):
                point = by_id["landmarks:" + key]
                self.assertEqual((point["name"], point["latitude"], point["longitude"]), (name, lat, lon))
                self.assertEqual((point["elevationM"], point["heightM"]), (ground, height))
                self.assertEqual((point["baseDiameterM"], point["topDiameterM"]), (base, top))

    def test_landmark_constraints(self):
        point = self.data["points"][0]
        def document(first):
            return {**self.data, "points": [first, *self.data["points"][1:]]}

        for key, value in [
            ("id", "tokyo-skytree"), ("id", "landmarks:"), ("type", "peak"),
            ("elevationM", None), ("heightM", 0), ("baseDiameterM", 0),
            ("topDiameterM", -1), ("icon", "tower"), ("graphic", {"svg": "<svg/>"}),
            ("latitude", 91),
        ]:
            with self.subTest(key=key, value=value):
                self.assertFalse(self.validator.is_valid(document({**point, key: value})))
        for key in ("elevationM", "heightM", "baseDiameterM", "topDiameterM"):
            with self.subTest(missing=key):
                incomplete = point.copy()
                del incomplete[key]
                self.assertFalse(self.validator.is_valid(document(incomplete)))
        for diameter in (0, point["baseDiameterM"]):
            self.validator.validate(document({**point, "topDiameterM": diameter}))
