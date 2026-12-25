"""全国の注記から、湖面・堤頂線と標高を抽出する。"""

from concurrent.futures import ProcessPoolExecutor
import json

from . import national
from .archive import Archive, scan


def key(site):
    code, _, x, y = site
    kind = "lake" if code == 321 else "dam"
    return f"{kind}-{x}-{y}"


def extract_all(archive, dem, config, workers, directory, fetch=False):
    directory.mkdir(parents=True, exist_ok=True)
    sites = scan(Archive(archive))
    names = {key(site): site[1] for site in sites}
    if len(names) != len(sites):
        raise ValueError("同じ地点 ID に複数の名称があります")
    for k, name in config["include"].items():
        if names.get(k) != name:
            raise ValueError(f"優先地点の注記が見つかりません: {k} {name}")
    print(f"注記 {len(sites)} 件", flush=True)
    # 従来の広域探索が必要な湖と、地図上の注記を含む小水域を分けて処理する。
    rows = []
    for small in (False, True):
        jobs = [s for s in sites if (key(s) not in config["include"]) == small]
        flags = [small or key(s) in config["reservoirs"] for s in jobs]
        with ProcessPoolExecutor(workers, initializer=national.init,
                                 initargs=(archive, dem, small, fetch)) as pool:
            for row in pool.map(national.extract, jobs, flags, chunksize=8):
                rows.append(row)
                if len(rows) % 500 == 0:
                    print(f"抽出 {len(rows)} / {len(sites)}", flush=True)
    (directory / "candidates.json").write_text(json.dumps(rows, ensure_ascii=False), encoding="utf-8")
    return rows


def complete_dams(rows, archive, dem, workers, fetch=False):
    from .dam import infer
    indices = [i for i, row in enumerate(rows)
               if row.get("error") == "ダム面と湖面を対応付けられません"]
    with ProcessPoolExecutor(workers, initializer=national.init,
                             initargs=(archive, dem, True, fetch)) as pool:
        for i, row in zip(indices, pool.map(infer, [rows[i] for i in indices])):
            rows[i] = row
    return rows


if __name__ == "__main__":
    import argparse
    from pathlib import Path
    from .generate import ROOT

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--dem", type=Path, required=True)
    parser.add_argument("--workers", default=4, type=int)
    parser.add_argument("--directory", type=Path, default=ROOT / "build")
    options = parser.parse_args()
    extract_all(options.archive, options.dem, json.loads((ROOT / "sites.json").read_bytes()),
                options.workers, options.directory)
