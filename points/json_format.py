"""配布 JSON を仕様書の項目順に並べ、数値座標を1組1行にする。"""

import json
import re
from pathlib import Path

_RULES = json.loads((Path(__file__).resolve().parents[1] / "formats/json-field-order.json").read_bytes())

_NUMBER = r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?"
_PAIR = re.compile(r"\[\n[ \t]*(" + _NUMBER + r"),\n[ \t]*(" + _NUMBER + r")\n[ \t]*\]")


def context_of(value):
    if not isinstance(value, dict):
        return ""
    kind = value.get("schemaFormat")
    if kind == "yamamuki-manifest": return "manifest"
    if kind == "yamamuki-points": return "document"
    if kind == "yamamuki-point-supplements": return "supplements"
    if "schemaVersion" in value:
        if "manifests" in value: return "siteCatalog"
        if "entries" in value: return "history"
        if "datasets" in value: return "pointCatalog"
    if value.get("type") in ("Polygon", "MultiPolygon", "Point", "MultiPoint", "LineString", "MultiLineString") and "coordinates" in value:
        return "geometry"
    if any(key in value for key in ("sources", "coverage", "pointCount", "authors")):
        return "metadata"
    return ""


def ordered_json(value, context=None):
    if context is None:
        context = context_of(value)
    if isinstance(value, list):
        return [ordered_json(item, context) for item in value]
    if not isinstance(value, dict):
        return value
    known = _RULES["orders"].get(context, [])
    keys = [key for key in known if key in value] + sorted(value.keys() - set(known))
    return {key: ordered_json(value[key], _RULES["children"].get(context + "." + key, _RULES["children"].get(context + ".*", ""))) for key in keys}


def pretty_json(value, *, context=None, **kwargs):
    # 既存の呼び出しが sort_keys を渡しても、仕様書の順序を優先する。
    kwargs.pop("sort_keys", None)
    text = json.dumps(ordered_json(value, context), indent=2, **kwargs)
    return _PAIR.sub(r"[\1, \2]", text)
