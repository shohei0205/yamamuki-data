"""地表 SQLite の標高 WebP を可逆のグレースケール PNG に変換する。"""

import argparse
from concurrent.futures import ProcessPoolExecutor
import io
import json
import os
from pathlib import Path
import sqlite3
import tempfile

from PIL import Image, ImageChops


def encode(row):
    dataset, layer, zoom, x, y, payload = row
    with Image.open(io.BytesIO(payload)) as original:
        gray = original.convert("L")
    with io.BytesIO() as output:
        gray.save(output, format="PNG", compress_level=9)
        data = output.getvalue()
    with Image.open(io.BytesIO(data)) as decoded:
        if decoded.mode != "L" or ImageChops.difference(gray, decoded).getbbox():
            raise ValueError(f"標高の画素値が変わりました: {zoom}/{x}/{y}")
    return data, dataset, layer, zoom, x, y


def convert(source, output, version, jobs):
    if output.exists():
        raise FileExistsError(output)
    uri = source.resolve().as_uri() + "?mode=ro"
    with tempfile.TemporaryDirectory(prefix=".elevation-png-", dir=output.parent) as tmp:
        candidate = Path(tmp) / output.name
        original = sqlite3.connect(uri, uri=True)
        db = sqlite3.connect(candidate)
        try:
            original.backup(db)
            db.execute("PRAGMA foreign_keys=ON")
            layers = db.execute("""SELECT dataset_key, layer_key FROM surface_layers
                                   WHERE id='elevation' AND role='elevation'""").fetchall()
            if not layers:
                raise ValueError("標高レイヤーがありません")
            predicate = """FROM surface_tiles JOIN surface_layers USING (dataset_key,layer_key)
                           WHERE id='elevation' AND role='elevation'"""
            source_counts = dict(original.execute(f"SELECT z,count(*) {predicate} GROUP BY z"))
            rows = original.execute(
                f"SELECT dataset_key,layer_key,z,x,y,payload {predicate} AND encoding=2 ORDER BY z,x,y"
            )
            with ProcessPoolExecutor(max_workers=jobs) as pool:
                while batch := rows.fetchmany(256):
                    encoded = pool.map(encode, batch, chunksize=8)
                    db.executemany("""UPDATE surface_tiles SET encoding=1,payload=?
                                      WHERE dataset_key=? AND layer_key=? AND z=? AND x=? AND y=?""", encoded)
                    if db.total_changes % 1024 == 0 or len(batch) < 256:
                        print(f"{db.total_changes:,} tiles converted", flush=True)
            if db.total_changes != sum(source_counts.values()):
                raise ValueError("すべての標高タイルが可逆 WebP である必要があります")
            datasets = {dataset for dataset, _ in layers}
            for dataset in datasets:
                db.execute("UPDATE datasets SET data_version=? WHERE dataset_key=?", (version, dataset))
            db.commit()
            db.execute("VACUUM")
            if db.execute("PRAGMA quick_check").fetchone() != ("ok",) or db.execute("PRAGMA foreign_key_check").fetchone():
                raise ValueError("SQLite の整合性検査に失敗しました")
            sizes = db.execute(f"SELECT z,count(*),sum(length(payload)) {predicate} GROUP BY z ORDER BY z").fetchall()
            if {z: count for z, count, _ in sizes} != source_counts:
                raise ValueError("レベル別のタイル数が変わりました")
            print(json.dumps(sizes), flush=True)
        finally:
            db.close()
            original.close()
        # 出力先が準備中に作られていた場合も、既存ファイルを保護する。
        if os.name == "nt":
            candidate.rename(output)
        else:
            os.link(candidate, output)
    print(f"{output.stat().st_size:,} bytes", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("data_version")
    parser.add_argument("--jobs", type=int, default=1)
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("並列数は 1 以上を指定してください")
    convert(args.source, args.output, args.data_version, args.jobs)
