"""全国版の原本と出典要約を作成・検証し、更新内容を比較する。"""

import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import json
import sys
from pathlib import Path

from . import national
from .download import LAYERS
from .generate import ROOT

sys.path.insert(0, str(ROOT.parent))
from document_metadata import point_document_json

FILENAME = "gsi-lakes-dams-source.json"
VECTOR = "https://cyberjapandata.gsi.go.jp/xyz/optimal_bvmap-v1/optimal_bvmap-v1.pmtiles"


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def counts(body):
    return dict(sorted(Counter(p["type"] for p in body["points"]).items()))


def write(body, rows, directory):
    raw = point_document_json(body).encode("utf-8")
    included = {p["id"] for p in body["points"]}
    inferred = sum(r.get("inferred", False) and "gsi-lakes-dams:"+r["key"] in included for r in rows)
    summary = {
        "generatedAt": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "sourceDate": None,
        "sources": body["metadata"]["sources"],
        "vector": {"url": VECTOR, "zoom": 14, "annotationCodes": [321, 521]},
        "elevationTiles": [f"https://cyberjapandata.gsi.go.jp/xyz/{name}/{z}/{{x}}/{{y}}.png"
                           for name, z in LAYERS.values()],
        "method": "標高が定まらないダム湖は高精細標高タイルまたは管理者の公表水位で再判定。堤体に接する湖の水域を標高差と幅で補完。島を除いた湖面積と最小外接矩形の長辺・短辺を求めて湖岸線を簡略化し、堤体の面から線を取得できない場合は湖岸と標高断面から堤頂を推定。",
        "inputSha256": digest(raw),
        "sitesSha256": digest((ROOT / "sites.json").read_bytes()),
        "candidateCount": len(rows),
        "pointCount": len(included),
        "counts": counts(body),
        "demCrestCount": inferred,
    }
    verify(raw, summary, (ROOT / "sites.json").read_bytes())
    (directory / FILENAME).write_bytes(raw)
    (directory / "snapshot.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2)+"\n",
                                             encoding="utf-8", newline="\n")


def verify(raw, summary, rules):
    if digest(raw) != summary["inputSha256"] or digest(rules) != summary["sitesSha256"]:
        raise ValueError("原本または収録条件の SHA-256 が出典要約と異なります")
    body = json.loads(raw)
    points = body["points"]
    if (body["schemaFormat"] != "yamamuki-points" or body["schemaVersion"] != 6
            or body["metadata"]["sources"] != summary["sources"]
            or len(points) != summary["pointCount"] or counts(body) != summary["counts"]
            or not 0 <= summary["demCrestCount"] <= summary["counts"]["dam"]
            or summary["candidateCount"] < len(points)):
        raise ValueError("原本の形式・出典・件数が出典要約と一致しません")
    if [p["id"] for p in points] != sorted(p["id"] for p in points):
        raise ValueError("原本を地点 ID 順に並べてください")
    national.validate(body, national.all_sites(points, json.loads(rules)))
    return body


def changes(previous, current):
    old = {p["id"]: p for p in previous["points"]}
    new = {p["id"]: p for p in current["points"]}
    common = old.keys() & new.keys()
    result = {"追加": len(new.keys()-old.keys()), "削除": len(old.keys()-new.keys())}
    for field, name in (("name", "名称"), ("elevationM", "標高"), ("labelGeometry", "形状")):
        result[name+"変更"] = sum(old[k][field] != new[k][field] for k in common)
    result["湖面の面積・寸法変更"] = sum(
        any(old[k].get(f) != new[k].get(f) for f in ("areaM2", "boundingBoxWidthM", "boundingBoxDepthM"))
        for k in common)
    result["代表点変更"] = sum(any(old[k][f] != new[k][f] for f in ("latitude", "longitude"))
                           for k in common)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    args = parser.parse_args()
    before = json.loads(args.previous.read_bytes()) if args.previous.exists() else {"points": []}
    diff = changes(before, json.loads((ROOT / FILENAME).read_bytes()))
    print("### 国土地理院の湖沼・ダムの原本の差分\n")
    for name, count in diff.items():
        print(f"- {name} {count} 件")
