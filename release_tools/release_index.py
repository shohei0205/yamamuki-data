"""公開リリースだけを取得し、Pages 用の一覧を生成する。"""

import argparse
import json
from pathlib import Path
from shutil import copytree
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4

from release_tools.release_data import output, pages_url, read_catalog, write_site


def public_releases(repository):
    items = []
    page = 1
    while True:
        url = f"https://api.github.com/repos/{repository}/releases?per_page=100&page={page}"
        request = Request(url, headers={
            "Accept": "application/vnd.github+json",
            "User-Agent": "yamamuki-data-release-index",
        })
        with urlopen(request, timeout=30) as response:
            for release in json.load(response):
                if release["draft"] or not release["published_at"]:
                    continue
                item = {key: release[key] for key in ("tag_name", "name", "published_at", "prerelease")}
                item["assets"] = [
                    {"name": asset["name"], "size": asset["size"]}
                    for asset in release["assets"] if asset["state"] == "uploaded"
                ]
                items.append(item)
            if 'rel="next"' not in response.headers.get("Link", ""):
                break
        page += 1
    return sorted(items, key=lambda item: (item["published_at"], item["tag_name"]), reverse=True)


def index_matches(items):
    request = Request(f"{pages_url()}/releases/releases.json?update={uuid4().hex}",
                      headers={"Cache-Control": "no-cache", "User-Agent": "yamamuki-data-release-index"})
    try:
        with urlopen(request, timeout=30) as response:
            return json.load(response) == items
    except HTTPError as exc:
        if exc.code != 404:
            raise
        return False


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--repository", required=True)
    parser.add_argument("--directory", type=Path, required=True)
    parser.add_argument("--restore-catalog", action="store_true")
    parser.add_argument("--skip-unchanged", action="store_true")
    args = parser.parse_args()
    items = public_releases(args.repository)
    if args.skip_unchanged and index_matches(items):
        return
    if args.restore_catalog:
        catalog = read_catalog()
        if catalog is None:
            raise ValueError("既存の配布カタログを取得できません")
        write_site(catalog, catalog.histories, destination=args.directory)
    source = Path(__file__).resolve().parents[1] / "site/releases"
    destination = args.directory / "releases"
    copytree(source, destination)
    (destination / "releases.json").write_text(
        json.dumps(items, ensure_ascii=False, separators=(",", ":")) + "\n", encoding="utf-8",
    )
    output(pages_ready="true")


if __name__ == "__main__":
    main()
