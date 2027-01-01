# 山域の開発ガイド

[山域の README](../README.md) · [地点の開発ガイド](../../docs/development.md)

## 原本の編集

[山域の原本](../mountain-areas.json)を直接編集する。初版で参考にした山頂の原本は `metadata.sources` の URL から取得できる。参照した資料が変わったら出典も更新する。

- ID は `mountain-areas:` に小文字の英数字とハイフンで短い名前を付ける。山域名や親を変えても ID は維持する。
- 最上位の `parentId` は `null` にする。子には親の ID を指定する。階層の深さに制限はない。
- 境界は GeoJSON の Polygon または MultiPolygon で、座標は経度、緯度の順に書く。各リングの始点と終点をそろえる。隣り合う山域で境界を共有するときは座標を合わせる。
- 表示位置は山域の内側に置く。優先して表示したい山域ほど `priority` を大きくする。件数を変えたら `metadata.pointCount` と所属のテストも見直す。

## テスト

リポジトリのルートで Python 3.12 を使う。原本と[山域用スキーマ](../../schemas/mountain-areas-v6.schema.json)を照合し、親の参照切れや循環、親からのはみ出し、同じ階層で親が共通する山域の重なりを検査する。最上位の山域同士も検査する。

```bash
python -m pip install -r points/mountain-areas/requirements.txt
python -m unittest discover -s points/mountain-areas/tests -v
```

## 生成と公開

次の例では、公開せずに `points/mountain-areas/dist/` に `mountain-areas.json.gz`、`manifest.json`、`LICENSE.txt` を作る。

```bash
GH_REPO=shohei0205/yamamuki-data python -m points.mountain-areas.scripts.release_mountain_areas prepare --version 20270101T000000Z-1-1
```

[生成 Action](../../../.github/workflows/release-mountain-areas.yml) を手動で実行すると、作業ブランチでは生成物を 7 日間保存し、main では下書き Release を作る。境界と出典を確認してから[共通の公開手順](../../../docs/publishing.md#確認済みデータの公開)に従う。
