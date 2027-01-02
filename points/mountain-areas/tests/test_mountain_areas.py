"""山域の所属と配布ファイルを通信なしで確認する。"""

import gzip
from importlib import import_module
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from jsonschema import ValidationError
from shapely.geometry import Point, shape

release = import_module("points.mountain-areas.scripts.release_mountain_areas")


class MountainAreasTest(unittest.TestCase):
    def setUp(self):
        self.body = json.loads(release.DATA.read_bytes())
        areas = {p["name"]: p for p in self.body["points"]}
        self.root = areas["北アルプス"]
        self.hotaka = areas["穂高連峰"]
        self.yari = areas["槍ヶ岳周辺"]

    def test_field_sources(self):
        areas = {p["name"]: p for p in self.body["points"]}
        for name in ("富岡アルプス", "沼津アルプス"):
            source = areas[name]["provenance"]
            fields = source["fieldSources"]
            self.assertTrue(set(source["localSourceUrls"]) <= set(fields["name"]["urls"]))
            self.assertEqual(fields["tags"]["urls"], source["localSourceUrls"])
        fields = areas["富岡アルプス"]["provenance"]["fieldSources"]
        self.assertEqual(fields["labelPosition"]["method"], "terrainAnchor")
        self.assertIn("神成山九連峰", fields["aliases"])
        self.assertNotIn(areas["富岡アルプス"]["provenance"]["wikipediaRevisionUrl"],
                         fields["name"]["urls"])

    def test_missing_field_sources(self):
        source = self.root["provenance"]
        fields = source["fieldSources"]
        for target, changes in [
            (source, {"wikipediaRevisionUrl": "https://ja.wikipedia.org/w/index.php?oldid=1"}),
            (fields, {"aliases": {}}),
            (fields["name"], {"urls": []}),
            (fields["boundary"], {"urls": ["https://"]}),
            (fields["nameReading"], {"method": "paired", "urls": []}),
        ]:
            with self.subTest(changes=changes), patch.dict(target, changes), self.assertRaises(ValueError):
                release.check_field_sources(self.root, {})

    def test_reading_evidence(self):
        fields = self.root["provenance"]["fieldSources"]
        urls = ["https://ja.wikipedia.org/w/index.php?oldid=123"]
        for entry in [
            {"method": "unverified"},
            {"method": "searchResult", "urls": urls},
            {"method": "derived", "urls": urls},
            {"method": "composed", "note": "表記から推定"},
            {"method": "derived", "urls": ["https://ja.wikipedia.org/wiki/山"], "note": "地名から推定"},
            {"method": "paired", "urls": urls},
        ]:
            with self.subTest(entry=entry), patch.dict(fields, nameReading=entry), self.assertRaises(ValueError):
                release.check_field_sources(self.root, {})
        with patch.dict(fields, nameReading={"method": "derived", "urls": urls, "note": "地名から推定"}):
            release.check_field_sources(self.root, {})

    def test_alias_reading_evidence(self):
        aliases = self.root["provenance"]["fieldSources"]["aliases"]
        reading = aliases["飛騨山脈"]["nameReading"]
        with patch.dict(reading, urls=[]), self.assertRaises(ValueError):
            release.check_field_sources(self.root, {})

    def test_label_source_must_match_coordinates(self):
        area = next(p for p in self.body["points"] if p["name"] == "利尻山")
        ref = area["provenance"]["fieldSources"]["labelPosition"]["peakId"]
        with self.assertRaisesRegex(ValueError, "表示位置"):
            release.check_field_sources(area, {ref: {"longitude": 0, "latitude": 0}})

    def test_area_and_alias_readings(self):
        for area in self.body["points"]:
            for entry in [area, *area.get("aliases", [])]:
                with self.subTest(area=area["name"], name=entry["name"]):
                    self.assertRegex(entry["nameReading"], r"^[ぁ-ゖー]+(?:・[ぁ-ゖー]+)*$")

    def test_alps_aliases(self):
        areas = {p["name"]: p for p in self.body["points"]}
        for name, alias, reading in [
            ("北アルプス", "飛騨山脈", "ひださんみゃく"),
            ("北アルプス", "飛驒山脈", "ひださんみゃく"),
            ("中央アルプス", "木曽山脈", "きそさんみゃく"),
            ("南アルプス", "赤石山脈", "あかいしさんみゃく"),
        ]:
            with self.subTest(area=name, alias=alias):
                self.assertIn({"name": alias, "nameReading": reading}, areas[name]["aliases"])

    def test_area_names_and_aliases(self):
        areas = {p["id"]: p for p in self.body["points"]}
        for key, name, aliases in [
            ("asahi", "朝日連峰", {"朝日山地"}),
            ("iide", "飯豊連峰", {"飯豊山地"}),
            ("hiba", "比婆山連峰", {"比婆山周辺"}),
            ("azumaya", "四阿山・根子岳", {"四阿山周辺"}),
            ("shari", "斜里岳", {"斜里岳周辺"}),
            ("rokko", "六甲山地", {"六甲山系"}),
            ("hira", "比良山地", {"比良山系"}),
            ("tanzawa", "丹沢山地", {"丹沢", "丹沢山塊"}),
            ("okuchichibu", "奥秩父山塊", {"奥秩父"}),
            ("daisetsu", "大雪山", {"大雪山系"}),
            ("suzuka", "鈴鹿山脈", {"鈴鹿山系"}),
            ("ishizuchi", "石鎚山脈", {"石鎚山系"}),
            ("tsurugi", "剣山地", {"剣山系"}),
        ]:
            with self.subTest(area=name):
                area = areas["mountain-areas:" + key]
                self.assertEqual(area["name"], name)
                self.assertTrue(aliases <= {a["name"] for a in area["aliases"]})

    def test_peaks(self):
        release.validate(self.body)
        path = release.ROOT.parent / "gsi-peaks/gsi-peaks-source.json"
        peaks = json.loads(path.read_bytes())["points"]
        for area, names in [
            (self.hotaka, ["奥穂高岳", "北穂高岳", "前穂高岳", "西穂高岳"]),
            (self.yari, ["槍ヶ岳", "大喰岳", "南岳"]),
            (self.root, ["白馬岳", "立山", "乗鞍岳"]),
        ]:
            region = shape(area["boundary"])
            for name in names:
                self.assertTrue(any(p["name"] == name and region.contains(
                    Point(p["longitude"], p["latitude"])) for p in peaks), name)

    def test_membership_across_japan(self):
        path = release.ROOT.parent / "gsi-peaks/gsi-peaks-source.json"
        peaks = {p["id"]: p for p in json.loads(path.read_bytes())["points"]}
        regions = {p["name"]: shape(p["boundary"]) for p in self.body["points"]}
        self.assertEqual(len(regions), len(self.body["points"]))
        # 同名の天狗岳や剣ヶ峯を区別するため国土地理院の ID で調べる。
        for number, names in {
            "70": {"日高山脈"},
            "141": {"北上山地"},
            "163": {"奥羽山脈", "岩手山"},
            "177": {"出羽山地", "鳥海山"},  # 新山
            "212": {"奥羽山脈", "磐梯山"},
            "275": {"越後山脈", "尾瀬"},  # 燧ヶ岳の柴安嵓
            "276": {"越後山脈", "尾瀬"},  # 至仏山
            "335": {"関東山地", "奥武蔵"},  # 武甲山
            "336": {"関東山地", "奥武蔵", "飯能アルプス"},  # 伊豆ヶ岳
            "411": {"筑摩山地", "美ヶ原"},  # 王ヶ頭
            "413": {"筑摩山地", "霧ヶ峰"},  # 車山
            "514": {"北アルプス", "乗鞍岳"},  # 剣ヶ峰
            "350": {"関東山地", "高尾・陣馬"},  # 陣馬山
            "351": {"関東山地", "高尾・陣馬"},  # 高尾山
            "361-1": {"丹沢山地"},
            "417": {"八ヶ岳連峰", "北八ヶ岳"},
            "434": {"北アルプス", "後立山連峰", "白馬連峰"},
            "555": {"南アルプス", "白峰三山"},
            "718": {"紀伊山地", "大峰山脈"},
            "773": {"中国山地"},
            "888": {"四国山地", "石鎚山脈"},
            "967-1": {"霧島山"},
            "998": {"やんばる"},
            "1002": {"西表島"},
            "17": {"利尻山"},
            "86": {"余市三山"},  # 余市岳
            "88": set(),  # 無意根山
            "974": set(),  # 薩摩半島の熊ヶ岳
            "100": {"羊蹄山"},
            "166": {"岩木山"},
            "277": {"武尊山"},
            "368": {"富士山"},  # 剣ヶ峯
            "977": {"開聞岳"},
            "101": set(),  # 尻別岳は羊蹄山に含めない
        }.items():
            peak = peaks["gsi-mountain-list:" + number]
            location = Point(peak["longitude"], peak["latitude"])
            with self.subTest(peak=peak["name"], number=number):
                self.assertEqual(names, {k for k, region in regions.items() if region.covers(location)})

    def test_local_ranges(self):
        path = release.ROOT.parent / "gsi-peaks/gsi-peaks-source.json"
        peaks = {p["id"]: Point(p["longitude"], p["latitude"])
                 for p in json.loads(path.read_bytes())["points"]}
        regions = {a["name"]: shape(a["boundary"]) for a in self.body["points"]}
        for key, expected in [
            ("89b27152d3d214ee85704ffa", {"余市三山"}),  # 朝里岳
            ("b5ef8d4d27e19596ac592268", {"余市三山"}),  # 白井岳
            ("120e3c72655b74e19adadfeb", {"丹沢山地"}),  # 経ヶ岳
            ("d3951fa671b516eab54a0b4d", {"丹沢山地"}),  # 仏果山
            ("cfa1d51a754f2988a1db083a", {"沼津アルプス"}),  # 香貫山
            ("086b52d85d4cd9f00f063d0e", {"沼津アルプス"}),  # 鷲頭山
            ("a9cf3d0788faf8a46a6110de", {"沼津アルプス"}),  # 大平山
            ("1e223322f8f705fb15dd292b", set()),  # 葛城山
            ("cdecf8d7068178f4829b24ae", set()),  # 大野岳
        ]:
            with self.subTest(key=key):
                point = peaks["gsi-vector:" + key]
                self.assertEqual(expected, {n for n, g in regions.items() if g.covers(point)})

    def test_izu_islands(self):
        parent = "mountain-areas:izu-islands"
        children = {p["name"]: p for p in self.body["points"] if p["parentId"] == parent}
        path = release.ROOT.parent / "gsi-peaks/gsi-peaks-source.json"
        peaks = {p["id"]: p for p in json.loads(path.read_bytes())["points"]}
        # 島名で二つの三原山を区別し、八丈島の東山と西山を別々に表示する。
        for key, name in [
            ("gsi-vector:f71e1c5b897f43870602c21f", "三原山（伊豆大島）"),
            ("gsi-mountain-list:378", "三原山（伊豆大島）"),
            ("gsi-mountain-list:380", "天上山"),
            ("gsi-mountain-list:381", "雄山"),
            ("gsi-mountain-list:383", "八丈富士"),
            ("gsi-vector:aa55684dacb62ed170462382", "三原山（八丈島）"),
        ]:
            with self.subTest(peak=key):
                peak = peaks[key]
                location = Point(peak["longitude"], peak["latitude"])
                self.assertTrue(shape(children[name]["boundary"]).contains(location))
        for name, alias in [("八丈富士", "西山"), ("三原山（八丈島）", "東山")]:
            self.assertIn(alias, {item["name"] for item in children[name]["aliases"]})

    def test_all_hundred_mountains_have_an_area(self):
        directory = release.ROOT.parent / "gsi-peaks"
        supplements = json.loads((directory / "supplements.json").read_bytes())["points"]
        ids = {p["id"] for p in supplements if "日本百名山" in p.get("tags", [])}
        self.assertEqual(len(ids), 100)
        peaks = json.loads((directory / "gsi-peaks-source.json").read_bytes())["points"]
        locations = {p["id"]: Point(p["longitude"], p["latitude"]) for p in peaks if p["id"] in ids}
        roots = [shape(p["boundary"]) for p in self.body["points"] if p["parentId"] is None]
        for key in sorted(ids):
            with self.subTest(peak=key):
                self.assertTrue(any(region.covers(locations[key]) for region in roots))

    def test_source_and_peak_ids(self):
        source = self.root["provenance"]
        doc = {"points": [self.root]}
        with patch.dict(source, revisionId=0), self.assertRaisesRegex(ValueError, "版番号"):
            release.check_references(doc, {})
        with self.assertRaisesRegex(ValueError, "見つかりません"):
            release.check_references(doc, {})
        with patch.dict(source, referencePeakIds=["test"]), self.assertRaisesRegex(ValueError, "内側"):
            release.check_references(doc, {"test": {"name": "富士山", "longitude": 138.73, "latitude": 35.36}})

    def test_local_alps_tags(self):
        primary = "ご当地アルプス"
        alias = "ご当地アルプス（別名）"
        readings = {t["name"]: t["nameReading"] for t in self.body["metadata"]["tags"]}
        self.assertEqual(readings[primary], "ごとうちあるぷす")
        self.assertEqual(readings[alias], "ごとうちあるぷす・べつめい")
        tags = {p["name"]: set(p.get("tags") or []) for p in self.body["points"]}
        direct = {name for name, values in tags.items() if primary in values}
        aliases = {name for name, values in tags.items() if alias in values}
        self.assertEqual(len(direct), 33)
        self.assertTrue({"富岡アルプス", "沼津アルプス", "播磨アルプス"} <= direct)
        self.assertEqual(aliases, {"神室連峰", "頸城山塊", "屋久島"})
        self.assertTrue(direct.isdisjoint(aliases))
        self.assertTrue(direct.isdisjoint({"北アルプス", "中央アルプス", "南アルプス"}))

    def test_local_alps(self):
        areas = {a["name"]: a for a in self.body["points"]}
        self.assertNotIn("富津アルプス", areas)
        for name, parent, x, y in [
            ("富岡アルプス", "関東山地", 138.83264, 36.24728),
            ("房州アルプス", "房総丘陵", 139.90681, 35.16472),
            ("飯能アルプス", "奥武蔵", 139.308, 35.862),
            ("三浦アルプス", "三浦丘陵", 139.583, 35.277),
            ("東温アルプス", "石鎚山脈", 132.8944, 33.7175),
            ("観海アルプス", "天草諸島", 130.4417, 32.5226),
        ]:
            with self.subTest(name=name):
                area = areas[name]
                self.assertEqual(area["parentId"], areas[parent]["id"])
                self.assertTrue(shape(area["boundary"]).contains(Point(x, y)))
                self.assertTrue(area["provenance"]["localSourceUrls"])
        self.assertIn("神成山九連峰", {a["name"] for a in areas["富岡アルプス"]["aliases"]})
        self.assertIn("播州アルプス", {a["name"] for a in areas["播磨アルプス"]["aliases"]})
        self.assertNotIn("播州アルプス", areas)

    def test_terrain_anchors(self):
        area = next(a for a in self.body["points"] if a["name"] == "富岡アルプス")
        doc = {"points": [area]}
        source = area["provenance"]
        release.check_references(doc, {})
        first = source["terrainAnchors"][0]
        for invalid in [
            {"terrainAnchors": []}, {"terrainAnchors": [first, first]},
            {"terrainAnchors": [first, {"longitude": 139, "latitude": 36}]},
            {"terrainAnchors": [first, None]}, {"localSourceUrls": []},
            {"localSourceUrls": ["https://"]}, {"radiusKm": 3},
        ]:
            with self.subTest(invalid=invalid), patch.dict(source, invalid), self.assertRaises(ValueError):
                release.check_references(doc, {})
        with patch.dict(self.root["provenance"], referencePeakIds=[]), self.assertRaises(ValueError):
            release.check_references({"points": [self.root]}, {})

    def test_terrain_adjustment(self):
        builder = import_module("points.mountain-areas.scripts.suggest_boundaries")
        # 東側だけが低地。標高が欠けた西側は基準半径を維持する。
        ring = builder.extent(Point(0, 0), 10, 1000, lambda x, y: 0 if x > 0.01 else None)
        self.assertEqual(ring.bounds, (-10, -10, 6.5, 10))

    def test_missing_parent(self):
        self.hotaka["parentId"] = "mountain-areas:missing"
        with self.assertRaisesRegex(ValueError, "親山域がありません"):
            release.validate(self.body)

    def test_cycle(self):
        self.root["parentId"] = self.hotaka["id"]
        with self.assertRaisesRegex(ValueError, "循環"):
            release.validate(self.body)

    def test_duplicate(self):
        self.hotaka["id"] = self.yari["id"]
        with self.assertRaisesRegex(ValueError, "重複"):
            release.validate(self.body)

    def test_outside_parent(self):
        self.hotaka["parentId"] = self.yari["id"]
        with self.assertRaisesRegex(ValueError, "はみ出し"):
            release.validate(self.body)

    def test_overlap(self):
        self.yari["boundary"]["coordinates"][0][1][1] -= 0.005
        with self.assertRaisesRegex(ValueError, "重なって"):
            release.validate(self.body)

    def test_open_ring(self):
        self.hotaka["boundary"]["coordinates"][0].pop()
        with self.assertRaisesRegex(ValueError, "閉じて"):
            release.validate(self.body)

    def test_invalid_shape(self):
        ring = self.hotaka["boundary"]["coordinates"][0]
        ring[1], ring[2] = ring[2], ring[1]
        with self.assertRaisesRegex(ValueError, "境界が不正"):
            release.validate(self.body)

    def test_multipolygon_and_hole(self):
        rings = self.hotaka["boundary"]["coordinates"]
        self.hotaka["boundary"] = {"type": "MultiPolygon", "coordinates": [rings]}
        release.validate(self.body)
        rings.append([[137.64, 36.28], [137.64, 36.29], [137.65, 36.29],
                      [137.65, 36.28], [137.64, 36.28]])
        with self.assertRaisesRegex(ValueError, "表示位置"):
            release.validate(self.body)

    def test_required_fields(self):
        for field in ["nameReading", "parentId", "priority", "boundary"]:
            with self.subTest(field=field), patch.dict(self.hotaka):
                del self.hotaka[field]
                with self.assertRaises(ValidationError):
                    release.validate(self.body)

    @patch.dict(os.environ, GH_REPO="test/repo")
    def test_prepare(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            version = "20270101T000000Z-1-1"
            tag, manifest = release.prepare(version, output)
            self.assertEqual(tag, "mountain-areas-" + version)
            self.assertEqual(manifest["name"], "山域")
            archive = output / "mountain-areas.json.gz"
            body = json.loads(gzip.decompress(archive.read_bytes()))
            self.assertEqual(body["points"], self.body["points"])
            self.assertEqual(body["metadata"], manifest["metadata"])
            self.assertIn("国土地理院", (output / "LICENSE.txt").read_text(encoding="utf-8"))
