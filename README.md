# yamamuki-data

[山むきアプリ](https://github.com/shohei0205/yamamuki)でも使っている、日本の山頂や地表、地形のデータを配布している。

[リリース一覧](https://shohei0205.github.io/yamamuki-data/releases/)から、データセットごとの最新の正式版をダウンロードできる。過去の版や試用版は、公開状態や名前、タグで絞り込んで探せる。絞り込み条件は URL に残る。

## データの種類

種類名をクリックすると、各データの収録内容と取得・利用手順をまとめた README が開く。

| 種類 | 収録内容 | 形式 | ダウンロード |
|---|---|---|---|
| [地点データ](points/README.md) | 山頂、山域、ランドマーク、湖沼・ダムの名前や位置、標高など | JSON | [地点の一覧](https://shohei0205.github.io/yamamuki-data/releases/?group=points) |
| [地表データ](surface/README.md) | 森林・水域・陰影・写真の画像タイルと、標高を記録したタイル | SQLite | [地表の一覧](https://shohei0205.github.io/yamamuki-data/releases/?group=surface) |
| [地形データ](terrain/README.md) | 山の起伏を 3D で再現するための制御点の位置と標高 | SQLite | [地形の一覧](https://shohei0205.github.io/yamamuki-data/releases/?group=terrain) |

## 地図で見る

- Windows・macOS（Apple Silicon）では、[データビューワをダウンロード](https://shohei0205.github.io/yamamuki-data/releases/?group=viewer)して[起動](viewer/README.md#起動)すると、地点や地表を地図に重ねたり、地形を 3D で表示したりできる。地表・地形は[必要な範囲だけダウンロード](viewer/README.md#地表地形の範囲ダウンロード)することもできる。
- ブラウザでは、[地点データビューア](points/README.md#地点データをブラウザで確認する)で地点 JSON を開き、一覧と地図で確認できる。

## アプリで使う

データの種類ごとに公開時期が異なるため、リポジトリ全体の `releases/latest` は使わない。特定の版を使い続ける場合は、選んだ Release の添付ファイル（Assets）にある manifest の URL を保存する。

manifest にはデータ本体の取得先、サイズ、ハッシュ、出典が記載されている。地点は `manifest.json`、地表・地形は対象の SQLite に対応する `.manifest.json` を使う。ダウンロード後の検証方法は[データの種類](#データの種類)から各 READMEを参照する。

- [manifest の項目と読み込み方法](formats/manifest.md)
- [提供範囲・言語・出典などの共通情報](formats/metadata.md)
- [正式版の地点カタログと旧開発版の扱い](points/README.md#公開データのカタログ)

## データを作成・公開する方へ

[開発ガイド](docs/development.md)に生成手順へのリンクとテスト方法を、[公開ガイド](docs/publishing.md)に下書きの準備から試用公開・正式公開、復旧までの手順をまとめている。

## ライセンス

配布データの利用条件は出典ごとに異なる。利用する Release の manifest と、各データセットの「出典とライセンス」を確認する。補足適用後のデータを使う場合は、元データと補足の両方の出典・利用条件を確認する。

### 配布データと補足

| 対象 | 出典・帰属表示 | 利用条件 | 詳細 |
|---|---|---|---|
| OpenStreetMap 由来の地点データ | © OpenStreetMap contributors | [ODbL 1.0](https://opendatacommons.org/licenses/odbl/1-0/) | [OSM 山頂の出典とライセンス](points/osm-peaks/README.md#出典とライセンス)。補足適用前の原本と旧形式のデータも含む |
| 国土地理院由来の地点データ・OSM版の地点照合と補正に用いた情報 | 出典：国土地理院。資料名と加工内容を記録する | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [GSI 山頂](points/gsi-peaks/README.md#出典とライセンス)・[OSM 山頂](points/osm-peaks/README.md#出典とライセンス) の出典とライセンス |
| 山域 | Wikipedia 日本語版の各記事の執筆者、Wikidata。出典：国土地理院（最適化ベクトルタイル・日本の主な山岳標高一覧・自然地名・標高タイル）を加工して作成 | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)・[CC0](https://creativecommons.org/publicdomain/zero/1.0/)・[PDL-1.0](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html) | [山域の出典とライセンス](points/mountain-areas/README.md#出典とライセンス) |
| ランドマーク | 出典：国土地理院（標準地図・標高タイル）を加工して作成。高さと直径は各施設の公式資料や構造設計資料を参照 | 地図・標高は [PDL-1.0](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)。施設の資料は各提供元の条件に従う | [ランドマークの出典とライセンス](points/landmarks/README.md#出典とライセンス) |
| 国土地理院の湖沼・ダム | 出典：国土地理院（最適化ベクトルタイル・標高タイル）を加工して作成。堤頂線の一部とダムの天端標高は標高タイルから推定。一部の湖面標高にはダム管理者の公表水位を使用 | 国土地理院は [PDL-1.0](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html) | [国土地理院の湖沼・ダムの出典](points/gsi-lakes-dams/README.md#出典とライセンス) |
| GSI 山頂データの概略提供範囲 | 出典：「日本の領海等概念図」（海上保安庁海洋情報部）を加工して作成 | [海洋情報部ホームページ利用ルール](https://www1.kaiho.mlit.go.jp/copyright.html)（政府標準利用規約第2.0版準拠） | [提供範囲の作成方法](points/gsi-peaks/docs/development.md#提供範囲の更新)。公式概念図から陸域・領海・EEZ を含む概略ポリゴンを作成。加工した範囲を公式の境界として扱わない |
| GSI の概略提供範囲の位置合わせに用いた情報 | 出典：地球地図日本 第2.1版（国土地理院）を加工して作成 | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [地球地図日本](https://www.gsi.go.jp/kankyochiri/gm_jpn.html)。6島の陸域重心を位置合わせに使用 |
| ESA WorldCover 由来の地表データ（森林・水域） | © ESA WorldCover project 2021 / Contains modified Copernicus Sentinel data (2021) processed by ESA WorldCover consortium | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) | [ESA WorldCover の出典とライセンス](surface/esa_worldcover/README.md#出典とライセンス)。分類・穴埋め・ノイズ除去・縮小を行って作成 |
| 国土地理院の標高タイル由来の陰影・地表分類の補助情報 | 地理院タイル（標高タイル）を加工して作成 | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [ESA WorldCover の出典とライセンス](surface/esa_worldcover/README.md#出典とライセンス)。DEM10Bから陰影を生成し、地表分類の補助判定にも使用 |
| 国土地理院の写真（衛星画像） | 地理院タイル（写真）。世界衛星モザイク画像（NASA LP DAAC・USGS EROS）、Landsat8 画像（GSI・TSIC・GEO Grid/AIST・USGS）、海底地形（GEBCO） | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)と[写真の出所表示](https://maps.gsi.go.jp/development/ichiran.html) | [写真の出典とライセンス](surface/gsi_photo/README.md#出典とライセンス)。日本周辺の JPEG を非可逆 WebP に変換して収録 |
| 国土地理院の標高タイル由来の地表データ（標高） | 地理院タイル（標高タイル）を加工して作成 | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [標高データの出典とライセンス](surface/gsi_elevation/README.md#出典とライセンス)。DEM10B の標高を量子化し、可逆 WebP で収録 |
| 国土地理院の標高タイル由来の地形 | 地理院タイル（標高タイル）を加工して作成 | [公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)（PDL-1.0） | [国土地理院DEMの出典とライセンス](terrain/gsi_dem/README.md#出典とライセンス)。山頂・稜線を保つ平滑化（最大15m）を行い、標高を自由配置の制御点へ適合し、上下の許容誤差で削減・差分圧縮 |
| 日本百名山の山名一覧 | Wikipedia「日本百名山」の投稿者 | [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/) | [GSI 山頂](points/gsi-peaks/README.md#出典とライセンス)・[OSM 山頂](points/osm-peaks/README.md#出典とライセンス) |
| 公開済みの動作確認用地点データ | このリポジトリで作成 | [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/) | [開発版カタログ](https://shohei0205.github.io/yamamuki-data/points/catalog-dev.json) の `testdata` |

地点に追加する画像は、画像ごとの出典・利用条件を各データセットの文書で確認する。

### 配布データの作成者と利用条件のファイル

配布データは、上の表の元データを [The yamamuki Authors](AUTHORS.md) が選び、照合・補正・加工して作っている。作成者は manifest の `metadata.authors` に記録し、元データの作者とは分けて扱う。元データの出典・利用条件・帰属表示は、これまでどおり `metadata.sources` に記録する。

各 Release には、そのデータの利用条件をまとめた `LICENSE.txt` を添付し、manifest の `licenseUrl` から参照できるようにする。`LICENSE.txt` には、データ全体のライセンス、出典ごとの利用条件と帰属表示、作成者、表示のお願いを記載する。OpenStreetMap 由来のデータは ODbL 1.0 の派生データベースとして配るため、本文 `ODbL-1.0.txt`（[LICENSES/ODbL-1.0.txt](LICENSES/ODbL-1.0.txt) の写し）も添付する。国土地理院由来のデータは、データ全体に一つのライセンスを定めず、出典ごとの利用条件に従う。

元データのライセンスが求める表示に加えて、できれば作成者も表示してほしい。表示の例は次のとおり。この表示はお願いで、義務ではない。

```text
山データ：yamamuki-data（The yamamuki Authors）
```

### ビューアーが利用する外部データ

ビューアーが実行時に取得する背景地図・行政区域の境界データは、配布する地点データ・地表SQLite・補足には収録しない。ローカルで開くデータの出典と利用条件は、上の「配布データと補足」と各ファイルの出典メタデータを参照する。

#### ブラウザー版

[地点データビューアー](points/viewer.html) は、背景地図と所在地判定用の境界データを取得する。

| 用途 | 出典 | 利用条件・詳細 |
|---|---|---|
| 背景地図 | 地理院タイル | [地理院タイルの案内](https://maps.gsi.go.jp/development/ichiran.html) |
| 所在地判定 | 共同通信社の [japan-choropleth](https://github.com/kyodo-official/japan-choropleth) が加工した国土交通省「国土数値情報 行政区域データ 2025 年版」 | CC BY 4.0。[ビューアーの説明](points/README.md#地点データをブラウザで確認する) |

#### ネイティブ版

[データビューワ](viewer/README.md) は、選択したオンライン地図の表示範囲のタイルを取得する。地表SQLiteだけを表示する場合、背景地図の取得は不要。地点の所在地を座標から判定するときは、市区町村の行政区域を表す境界データを取得する。境界データは所在地の参考判定に使い、地形・地表や海岸線の描画には使わない。

| 用途 | 出典 | 利用条件・詳細 |
|---|---|---|
| 背景地図（標準地図・淡色地図・白地図・写真・色別標高図・陰影起伏図・傾斜量図） | 地理院タイル | [地理院タイルの案内](https://maps.gsi.go.jp/development/ichiran.html)。種類やズームに応じた追加の出典も画面に表示する |
| 背景地図（OpenStreetMap標準） | © OpenStreetMap contributors | [著作権・ライセンス](https://www.openstreetmap.org/copyright)・[タイル利用方針](https://operations.osmfoundation.org/policies/tiles/) |
| 背景地図（OpenTopoMap） | OpenStreetMap、標高：SRTM・Sonny、© OpenTopoMap | [OpenTopoMapの出典とライセンス](https://opentopomap.org/about) |
| 背景地図（CyclOSM） | OpenStreetMap・CyclOSM、配信：OpenStreetMap France | [CyclOSM](https://www.cyclosm.org/)・[配信元の利用方針](https://www.openstreetmap.fr/usage/) |
| 背景地図（HOT） | OpenStreetMap・Humanitarian OpenStreetMap Team、配信：OpenStreetMap France | [HOT](https://www.hotosm.org/)・[配信元の利用方針](https://www.openstreetmap.fr/usage/) |
| 所在地判定 | 共同通信社の [japan-choropleth](https://github.com/kyodo-official/japan-choropleth#行政区域) が加工した国土交通省の行政区域データ | CC BY 4.0。[ネイティブ版の説明](viewer/README.md#地点一覧と詳細) |

### コード・文書

リポジトリのコード・文書全体に適用するライセンスファイルは置いていない。配布データの利用条件を、コードや文書全体のライセンスとして扱わない。

ネイティブビューワの輪郭優先補間は AMD FidelityFX FSR 1 EASU を基にした WGSL 実装を含む。該当部分は MIT License。[著作権表示と利用条件](viewer/THIRD_PARTY_NOTICES.txt)を配布物にも同梱する。
