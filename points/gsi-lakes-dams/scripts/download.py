"""全国抽出で参照した標高タイルだけを保存する。"""

from time import sleep
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from .generate import read_dem

LAYERS = {"DEM10B": ("dem_png", 14), "DEM5A": ("dem5a_png", 15), "DEM1A": ("dem1a_png", 17)}


def tile_path(root, layer, x, y, fetch=False):
    name, zoom = LAYERS[layer]
    path = root / layer / str(zoom) / str(x) / f"{y}.png"
    missing = path.with_suffix(".missing")
    if not fetch or path.exists() or missing.exists():
        return path
    url = f"https://cyberjapandata.gsi.go.jp/xyz/{name}/{zoom}/{x}/{y}.png"
    request = Request(url, headers={"User-Agent": "yamamuki-data/1 (+https://github.com/shohei0205/yamamuki-data)"})
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(".part")
    sleep(.2)
    try:
        with urlopen(request, timeout=60) as response:
            temporary.write_bytes(response.read())
        read_dem(temporary)
        temporary.replace(path)
    except HTTPError as error:
        if error.code != 404:
            raise
        missing.touch()
    except ValueError as error:
        raise OSError(f"標高タイルを検証できません: {url}") from error
    return path
