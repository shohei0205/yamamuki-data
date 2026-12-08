use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, fs, path::Path};
use surface_tool::write_database;
use yamamuki_data_sqlite as db;

const DEM_SOURCE: &str = "国土地理院 標高タイル（DEM10B）";

struct Level<'a> {
    root: &'a Path,
    zoom: u32,
    pixels: u32,
    coordinates: Vec<[u32; 2]>,
    encoding: db::ElevationEncoding,
}

fn read_level(tiles: &Path) -> Result<Level<'_>> {
    let manifest: Value = serde_json::from_slice(&fs::read(tiles)?)?;
    let zoom: u32 = serde_json::from_value(manifest["zoom"].clone())?;
    let pixels: u32 = serde_json::from_value(manifest["pixels"].clone())?;
    let coordinates: Vec<[u32; 2]> = serde_json::from_value(manifest["tiles"].clone())?;
    let encoding = serde_json::from_value::<db::ElevationEncoding>(json!({
        "metersPerCode": manifest["step"],
        "offsetMeters": manifest["offset"],
        "noData": manifest["nodata"],
    }))?
    .validate()?;
    ensure!(
        zoom <= 30 && (1..=4096 - 2 * db::ELEVATION_BORDER).contains(&pixels),
        "標高のタイル寸法・ズームが不正です"
    );
    let side = 1 << zoom;
    let mut unique = HashSet::new();
    ensure!(
        !coordinates.is_empty()
            && coordinates
                .iter()
                .all(|&[x, y]| x < side && y < side && unique.insert([x, y])),
        "標高のタイル座標が空か、範囲外または重複しています"
    );
    let root = tiles.parent().context("標高タイル一覧の場所が不明です")?;
    Ok(Level {
        root,
        zoom,
        pixels,
        coordinates,
        encoding,
    })
}

pub fn pack(input: Option<&Path>, tiles: &[&Path], output: &Path, version: &str) -> Result<()> {
    let levels = tiles
        .iter()
        .map(|tiles| read_level(tiles))
        .collect::<Result<Vec<_>>>()?;
    let encoding = levels
        .first()
        .context("標高タイル一覧を指定してください")?
        .encoding;
    let mut zooms = HashSet::new();
    ensure!(
        levels
            .iter()
            .all(|level| level.encoding == encoding && zooms.insert(level.zoom)),
        "標高の変換設定がレベル間で異なるか、ズームが重複しています"
    );
    ensure!(
        version
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && version
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        "データ版が不正です"
    );
    let source = input.map(db::open).transpose()?;
    if let Some(source) = &source {
        let datasets = db::datasets(source)?;
        let [dataset] = datasets.as_slice() else {
            anyhow::bail!("地表データセットを1件指定してください");
        };
        ensure!(
            dataset.kind == "surface" && dataset.format_version == 1,
            "統合元には版1の地表SQLiteを指定してください"
        );
        ensure!(
            version != dataset.data_version,
            "統合元と異なるデータ版を指定してください"
        );
    }

    write_database(output, true, |destination| {
        if let Some(source) = &source {
            db::merge_from(destination, source)?;
        }
        let transaction = destination.transaction()?;
        if source.is_none() {
            transaction.execute(
                "INSERT INTO datasets VALUES (1,'gsi-elevation-japan','surface',?1,?2,?3,?4)",
                (
                    "国土地理院 全国標高",
                    version,
                    db::SURFACE_ELEVATION_VERSION,
                    json!({"language":"ja","coverage":{"regions":["JP"]}}).to_string(),
                ),
            )?;
        }
        let mut dataset = db::datasets(&transaction)?.remove(0);
        let key = dataset.key;
        let sources = dataset
            .metadata
            .as_object_mut()
            .context("出典のメタデータが不正です")?
            .entry("sources")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .context("出典のメタデータが不正です")?;
        if !sources.iter().any(|source| source["name"] == DEM_SOURCE) {
            sources.push(json!({
                "name": DEM_SOURCE,
                "attribution": "地理院タイル（標高タイル）を加工して作成",
                "source": "https://maps.gsi.go.jp/development/demtile.html",
                "license": "https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html",
                "changes": "DEM10B から標高を間引き・量子化し、可逆 WebP に変換",
            }));
        }
        transaction.execute(
            "UPDATE datasets SET format_version=?1, data_version=?2, metadata_json=?3 WHERE dataset_key=?4",
            (db::SURFACE_ELEVATION_VERSION, version, dataset.metadata.to_string(), key),
        )?;
        // 森林・水域の上に標高の表示を重ねる。
        let (layer, order): (i64, i64) = transaction.query_row(
            "SELECT coalesce(max(layer_key),0)+1, coalesce(max(draw_order),0)+1 FROM surface_layers WHERE dataset_key=?1",
            [key], |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        transaction.execute(
            "INSERT INTO surface_layers VALUES (?1,?2,'elevation','elevation',?3,?4,?5)",
            (
                key,
                layer,
                order,
                json!([DEM_SOURCE]).to_string(),
                serde_json::to_string(&encoding)?,
            ),
        )?;
        for Level {
            root,
            zoom,
            pixels,
            coordinates,
            ..
        } in levels
        {
            transaction.execute(
                "INSERT INTO surface_levels VALUES (?1,?2,?3,?4,?5)",
                (key, layer, zoom, format!("z{zoom}"), pixels),
            )?;
            let mut insert =
                transaction.prepare("INSERT INTO surface_tiles VALUES (?1,?2,?3,?4,?5,2,?6)")?;
            for [x, y] in coordinates {
                let path = root.join(format!("{x}-{y}.webp"));
                let payload = fs::read(&path).with_context(|| path.display().to_string())?;
                db::decode_elevation_tile(2, &payload, pixels)
                    .with_context(|| path.display().to_string())?;
                insert.execute((key, layer, zoom, x, y, payload))?;
            }
        }
        db::recompute_surface_coverage(&transaction, key)?;
        transaction.commit()?;
        Ok(())
    })
}
