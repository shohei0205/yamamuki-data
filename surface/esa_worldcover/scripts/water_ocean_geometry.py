"""海域シェープファイルを地表タイルの座標へ変換する。"""

import math
import struct
from zipfile import ZipFile

import numpy as np
import shapefile
import shapely
from shapely import affinity
from shapely.geometry import box, shape

WORLD = 1 << 26
MERCATOR_HALF = math.pi * 6378137
OCEAN_SOURCE = "https://osmdata.openstreetmap.de/data/water-polygons.html"
OCEAN_NAME = "OpenStreetMap 海域ポリゴン"


def polygons(geometry):
    if geometry.geom_type == "Polygon":
        if not geometry.is_empty:
            yield geometry
    elif hasattr(geometry, "geoms"):
        for part in geometry.geoms:
            yield from polygons(part)


def source_ocean(archive, bounds):
    with ZipFile(archive) as source:
        file, = [name for name in source.namelist() if name.endswith(".shp")]
        with source.open(file) as stream:
            stream.read(100)
            while header := stream.read(8):
                _, words = struct.unpack(">2i", header)
                data = stream.read(words * 2)
                kind, = struct.unpack_from("<i", data)
                if kind == 0:
                    continue
                if kind != shapefile.POLYGON:
                    raise ValueError("海域データにはポリゴンのシェープファイルが必要です")
                xmin, ymin, xmax, ymax, part_count, point_count = struct.unpack_from("<4d2i", data, 4)
                left, top, right, bottom = bounds
                scale = WORLD / (2 * MERCATOR_HALF)
                if (xmax * scale + WORLD / 2 < left or xmin * scale + WORLD / 2 > right
                        or WORLD / 2 - ymin * scale < top or WORLD / 2 - ymax * scale > bottom):
                    continue
                parts = np.frombuffer(data, "<i4", part_count, 44)
                points = np.frombuffer(data, "<f8", 2 * point_count, 44 + 4 * part_count).reshape(-1, 2)
                # 向きが反転する前にシェープファイルの外周と穴を組み立てる。
                geometry = shape(shapefile.Shape(shapefile.POLYGON, points.tolist(), parts.tolist()).__geo_interface__)
                geometry = affinity.affine_transform(geometry, (scale, 0, 0, -scale, WORLD / 2, WORLD / 2))
                clipped = shapely.make_valid(geometry).intersection(box(*bounds))
                yield from polygons(clipped)


def ocean_at(index, frame):
    candidates = index.geometries[index.query(frame)]
    if shapely.covers(candidates, frame).any():
        return frame
    return shapely.union_all(shapely.intersection(candidates, frame))
