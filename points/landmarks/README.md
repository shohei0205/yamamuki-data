# ランドマーク

[地点データの一覧](../README.md)に戻る

山から街を眺めるときの目印を [landmarks.json](landmarks.json) に収録する。山頂データの選択にかかわらず同じ目印を使えるように、`gsi-peaks`・`osm-peaks` とは別に管理する。

## 使い方

[リリース一覧の「地点」](https://shohei0205.github.io/yamamuki-data/releases/?group=points)で「ランドマーク」を選び、[地点データの取得手順](../README.md#データを取得して利用する)に従う。正式公開後は [地点カタログ](https://shohei0205.github.io/yamamuki-data/points/catalog.json) で ID が `landmarks` の項目を使う。

[共通ビューア](../viewer.html) の「地点 JSON ファイルを開く」で、未圧縮の原本か配布用の `landmarks.json.gz` を指定する。地図か一覧で施設を選ぶと、詳細に地盤標高・地上高・頂部の標高・上下の近似直径が出る。

- `type` は `landmark`。施設を識別するときは `id` 全体を使う。例は `landmarks:tokyo-skytree`。
- 2D のアイコンはアプリ側で決める。データに `icon` や `graphic` は含めない。
- 3D では地盤の標高 `elevationM` から地上高 `heightM` だけ上に伸びる円錐台を描く。下側の直径は `baseDiameterM`、上側は `topDiameterM`。頂部の標高は `elevationM + heightM` で求める。例えば東京スカイツリーは 1.9 + 634 = 635.9 m。

## 収録地点と測り方

遠方から見分けやすく、円錐台 1 つで外形を近似できる施設を手作業で選んだ。橋は主塔だけを描くと実際の景観と大きく異なるため、対象から外した。[選定の経緯と見送った案](https://github.com/shohei0205/yamamuki-data/issues/141)も参照。

| 施設（地理院地図） | 標高タイル | 地盤標高 | 地上高 | 下側直径 | 上側直径 |
|---|---|---:|---:|---:|---:|
| [東京スカイツリー](https://maps.gsi.go.jp/#18/35.710045/139.810714/) | DEM1A | 1.9 m | 634 m | 65 m | 6 m |
| [あべのハルカス](https://maps.gsi.go.jp/#18/34.646007/135.513504/) | DEM5A | 16.2 m | 300 m | 88 m | 48 m |
| [横浜ランドマークタワー](https://maps.gsi.go.jp/#18/35.454601/139.631467/) | DEM1A | 4.4 m | 296 m | 78 m | 48 m |

緯度・経度は国土地理院の標準地図（ズーム 18）で塔本体の中心を読み取った概略位置。地盤標高はその地点の標高タイルの値を 0.1 m 単位に丸めた推定値で、設計上の地盤高とは異なる場合がある。

地点ごとの `provenance.dataSource` は `gsi_std`（国土地理院の標準地図）、`elevationSource` は `dem1a_png`（DEM1A）か `dem5a_png`（DEM5A）。元資料の分類は使わないため `classification` は省略する。

直径は遠景を描くための近似値。段差や展望台の張り出しは省略した。

- **東京スカイツリー**　[公式の寸法](https://www.tokyo-skytree.jp/about/outline/)から、足元の正三角形の平均投影幅（3 × 68 m ÷ π）を求めた。上側は[ゲイン塔の一般部分の直径](https://www.obayashi.co.jp/solution_technology/detail/skytree23.html)を使った。
- **あべのハルカス**　[公式の地上高](https://www.abenoharukas-300.jp/about/outline.html)を採用した。[構造設計資料の表 1、図 1・3](https://www.jstage.jst.go.jp/article/jawe/38/3/38_280/_pdf/-char/ja)をもとに、タワー館の建築面積約 6,100 m² と上部の推定断面約 70 m × 26 m を、それぞれ同じ面積の円に換算した。
- **横浜ランドマークタワー**　[公式の地上高](https://yokohama-landmark.jp/about/)を採用した。下側は標準地図で読み取った塔の面積約 4,760 m² を同じ面積の円に換算し、上側は[耐震設計資料の図 1・10 と写真 3](https://www.adep.jp/public/img/17.pdf#page=50)から推定した。

## 更新手順

1. 標準地図と標高タイル、施設の公式資料や設計図で位置と寸法を調べ、`landmarks.json` の `points` を直接編集する。手元で確認する場合は原本をそのまま開ける。
2. 新しい施設には `landmarks:` に英小文字・数字をハイフンで区切った識別子を続ける。施設名が変わっても ID は変えず、廃止した ID は別の施設に使わない。
3. `metadata.pointCount` と `metadata.sources`、この文書の表と算出根拠、テストの期待値を更新する。出典に変更があれば[リポジトリの出典一覧](../../README.md#配布データと補足)も更新する。

## テスト

リポジトリ直下で Python 3.12 を使う。共通の読み込み処理と[専用スキーマ](../schemas/landmarks-v6.schema.json)で原本を検証し、ID の重複、地点数、座標、寸法、国土地理院の出典表示、アイコンを含まないことを確かめる。

```bash
python -m pip install -r points/requirements-geometry.txt -r points/landmarks/requirements.txt
python -m unittest discover -s points/landmarks/tests -v
```

## 配布ファイルの生成と公開

[テスト](#テスト)と同じ環境で次のコマンドを実行すると、公開せずに `points/landmarks/dist/` へ配布ファイルを作れる。版は例。

```bash
GH_REPO=shohei0205/yamamuki-data python -m points.landmarks.scripts.release_landmarks prepare --version 20261225T000000Z-1-1
```

- `landmarks.json.gz` は原本の共通情報に作成者を加え、gzip で圧縮した[地点 JSON 版 6](../formats/data.md)。
- `manifest.json` は取得 URL・SHA-256・圧縮前後のサイズ・地点数・出典を含む[版 6 の manifest](../../formats/manifest.md)。生成時に共通の公開処理で内容を照合する。
- `LICENSE.txt` には出典・利用条件・作成者を記載する。

[生成 Action](../../.github/workflows/release-landmarks.yml) は手動で実行する。作業ブランチでは上記 3 ファイルを artifact に 7 日間保存する。`main` では同じファイルを下書き Release に添付し、再取得して照合する。施設名の利用条件と内容を確認したら、[共通の公開手順](../../README.md#確認済みデータの公開)で試用公開し、確認後に正式公開する。正式版の manifest は `points/landmarks/manifest.json` に掲載する。

## 出典とライセンス

出典：国土地理院（標準地図・標高タイル）を加工して作成。[地理院タイル一覧](https://maps.gsi.go.jp/development/ichiran.html)と[国土地理院コンテンツ利用規約](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0）を参照。

施設の高さと形状は上記の施設・施工者の資料や論文を参照した。各資料の図面・写真・ロゴは収録していない。国土地理院の利用条件はこれらの資料には適用されない。施設名の利用については、公開前に[東京スカイツリーのライセンス案内](https://www.tokyo-skytree.jp/business/property/)などで許諾の要否を確認する。
