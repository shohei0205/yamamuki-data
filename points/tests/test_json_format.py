"""項目表の順序、未知の項目、数値・配列の保持を確認する。"""
import json
from pathlib import Path
import re
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "points"))
from json_format import pretty_json, ordered_json


class JsonFormatTests(unittest.TestCase):
    def test_shared_fixture_keeps_values_and_array_order(self):
        fixture = json.loads((ROOT / "schemas/testdata/json-field-order.json").read_bytes())
        actual = pretty_json(fixture["input"], ensure_ascii=False)
        self.assertEqual(actual, fixture["expected"])
        self.assertEqual(json.loads(actual), fixture["input"])
        self.assertEqual(json.loads(actual)["metadata"]["coverage"]["regions"], ["JP", "KR"])

    def test_numeric_pairs_keep_precision_and_strings(self):
        value = {"values": [[122.34375, 23.885837699861998], [-1e-20, 2e20], [1,2,3]],
                 "text": '[\n123,\n456\n]'}
        actual = pretty_json(value, ensure_ascii=False)
        self.assertIn('[122.34375, 23.885837699861998]', actual)
        self.assertEqual(json.loads(actual), value)

    def test_known_field_orders_follow_markdown_tables(self):
        rules = json.loads((ROOT / "formats/json-field-order.json").read_bytes())["orders"]
        for name, context, first in [("formats/manifest.md","manifest","schemaFormat"),
                                      ("formats/metadata.md","metadata","sources"),
                                      ("points/formats/data.md","point","id"),
                                      ("points/formats/supplements-data.md","supplement","id")]:
            text = (ROOT / name).read_text(encoding="utf-8-sig")
            rows = text[text.index('| `' + first + '` |'):].split('\n\n',1)[0]
            fields = [key for line in rows.splitlines() if line.startswith('| `')
                      for key in re.findall(r'`([^`]+)`', line.split('|')[1])]
            self.assertEqual(rules[context], fields, name)

    def test_supplement_fields_and_unknown_objects_have_their_own_order(self):
        value = {"note":"メモ","name":"名前","id":"extra:1","add":True,"latitude":35,"longitude":139}
        self.assertEqual(list(ordered_json(value,"supplement")), ["id","add","latitude","longitude","name","note"])
        self.assertEqual(list(ordered_json({"metadata":{"sources":[],"coverage":{}}})["metadata"]), ["coverage","sources"])

    def test_point_document_keeps_unknown_fields_after_points(self):
        from document_metadata import point_document_json
        point = {"longitude":139,"nameReading":"やま","latitude":35,"name":"山","id":"sample:1"}
        document = {"schemaVersion":6,"extra":True,"points":[point],"schemaFormat":"yamamuki-points"}
        output = point_document_json(document)
        saved = json.loads(output)
        self.assertEqual(list(saved), ["schemaFormat","schemaVersion","points","extra"])
        self.assertEqual(list(saved["points"][0]), ["id","name","nameReading","latitude","longitude"])
        self.assertEqual(saved, document)
        self.assertIn('    {"id":"sample:1","name":"山","nameReading":"やま","latitude":35,"longitude":139}', output)

    def test_catalog_and_history_follow_their_documentation(self):
        value = {"datasets":[{"manifest":{"version":"1","schemaVersion":6,"schemaFormat":"yamamuki-manifest"},"manifestUrl":"url","name":"山","id":"mountains"}],"schemaVersion":2}
        result = json.loads(pretty_json(value))
        self.assertEqual(list(result), ["schemaVersion","datasets"])
        self.assertEqual(list(result["datasets"][0]), ["id","name","manifestUrl","manifest"])
        self.assertEqual(list(result["datasets"][0]["manifest"]), ["schemaFormat","schemaVersion","version"])
        history = ordered_json({"entries":[{"version":"1","publishedAt":None,"kind":"snapshot"}],"schemaVersion":1})
        self.assertEqual(list(history), ["schemaVersion","entries"])
        self.assertEqual(list(history["entries"][0]), ["kind","publishedAt","version"])

    def test_supplement_document_writer_uses_supplement_order(self):
        from document_metadata import point_document_json
        value = {"schemaFormat":"yamamuki-point-supplements","schemaVersion":3,
                 "points":[{"name":"山","add":True,"longitude":139,"id":"extra:1","latitude":35}]}
        saved = json.loads(point_document_json(value))
        self.assertEqual(list(saved["points"][0]), ["id","add","latitude","longitude","name"])
        self.assertEqual(saved, value)
