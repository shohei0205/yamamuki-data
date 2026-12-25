"""生成した湖沼とダムを検査し、配布ファイルを作る。"""

import argparse
import json
from pathlib import Path

import shapely as shp
from shapely.geometry import shape

from release_tools import landmark_release
from .generate import ROOT, SOURCE
from . import snapshot

DATASET = "gsi-lakes-dams"
NAME = "国土地理院の湖沼・ダム"
DATA = ROOT / snapshot.FILENAME


def validate(body, areas):
    if isinstance(areas, dict):
        from . import national
        return national.validate(body, areas)
    expected = {}
    sources = [SOURCE]
    for area in areas:
        for site in area["sites"]:
            expected[site["id"]] = ("lake", site["name"], None, area["bounds"])
            if dam := site.get("dam"):
                expected[dam["id"]] = ("dam", dam["name"], dam["crestM"], area["bounds"])
                sources.append({"name": dam["name"] + "（天端標高）", "source": dam["source"]})
    if body["metadata"]["sources"] != sources or body["metadata"]["pointCount"] != len(expected):
        raise ValueError("出典または地点数が収録対象と一致しません")
    heights = {row["id"]: row["elevationM"] for row in body["points"]}
    for area in areas:
        for site in area["sites"]:
            if dam := site.get("dam"):
                if heights.get(DATASET + ":" + site["id"], float("inf")) >= dam["crestM"]:
                    raise ValueError("ダム湖の標高を確認してください")
    for row in body["points"]:
        key = row["id"].removeprefix(DATASET + ":")
        if key not in expected:
            raise ValueError(f"対象外または重複した ID: {key}")
        kind, name, crest, bounds = expected.pop(key)
        if (row["type"], row["name"]) != (kind, name) or (crest is not None and row["elevationM"] != crest):
            raise ValueError(f"{key} の種別、名前または天端標高が異なります")
        geom = shape(row["labelGeometry"])
        pos = shp.Point(row["longitude"], row["latitude"])
        if (not geom.is_valid or not geom.is_simple or geom.is_empty
                or not shp.box(*bounds).covers(geom)
                or (not geom.contains(pos) if kind == "lake" else geom.distance(pos) > 1e-7)):
            raise ValueError(f"{name} の表示範囲または代表点が不正です")
    if expected:
        raise ValueError("収録対象が不足しています")


def prepare(version, directory):
    body = snapshot.verify(DATA.read_bytes(), json.loads((ROOT / "snapshot.json").read_bytes()),
                           (ROOT / "sites.json").read_bytes())
    return landmark_release.prepare(version, directory, DATASET, NAME, body)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "draft"))
    parser.add_argument("--version", required=True)
    parser.add_argument("--directory", type=Path, default=ROOT / "dist")
    args = parser.parse_args()
    if args.command == "draft":
        landmark_release.create_draft(args.version, args.directory, prepare,
                                      "湖沼とダムの代表点、標高、名称の表示範囲を収録しています。")
    else:
        prepare(args.version, args.directory)
