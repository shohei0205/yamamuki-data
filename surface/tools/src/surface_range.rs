use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use surface_tool::{
    range_archive::{self, Region, section},
    write_database,
};
use yamamuki_data_sqlite::{self as container, rusqlite::params};

pub fn write(
    input: &Path,
    archive: &Path,
    manifest: &Path,
    url: &str,
    timestamp: &str,
) -> Result<()> {
    let source = container::open(input)?;
    let datasets = container::datasets(&source)?;
    ensure!(
        datasets.len() == 1 && datasets[0].kind == "surface",
        "地表データセットを一つ収録した SQLite が必要です"
    );
    let dataset = &datasets[0];
    let mut tiles =
        source.prepare("SELECT layer_key,z,x,y FROM surface_tiles WHERE dataset_key=?1")?;
    let mut rows = tiles.query([dataset.key])?;
    let mut groups = BTreeMap::<Region, BTreeSet<(i64, u32)>>::new();
    while let Some(tile) = rows.next()? {
        let z = tile.get::<_, u32>(1)?;
        ensure!(
            (5..=13).contains(&z),
            "地表の範囲配布は z5〜z13 に対応しています"
        );
        groups
            .entry(section((z, tile.get(2)?, tile.get(3)?)))
            .or_default()
            .insert((tile.get(0)?, z));
    }
    let input = std::path::absolute(input)?;
    // ATTACH した原本も書き込み不可で開く。
    let source_url = format!(
        "file:{}?mode=ro",
        input
            .to_string_lossy()
            .replace('\\', "/")
            .replace('%', "%25")
            .replace('#', "%23")
            .replace('?', "%3F")
    );
    let layers: Vec<_> = container::surface_layers(&source, dataset.key)?
        .into_iter()
        .filter(|layer| {
            groups
                .values()
                .any(|group| group.iter().any(|(key, _)| *key == layer.key))
        })
        .map(|layer| serde_json::json!({"id":layer.id, "role":layer.role}))
        .collect();
    let header = serde_json::json!({
        "schemaFormat":"yamamuki-surface-range", "datasetId":dataset.id,
        "version":dataset.data_version, "downloadUrl":url, "title":dataset.title, "surface_layers":layers
    });
    range_archive::write(
        archive,
        manifest,
        header,
        dataset.metadata.clone(),
        timestamp,
        range_archive::SectionEncoding::Sqlite,
        groups.into_iter().collect(),
        |scratch, (z, x, y), layers| {
            write_database(scratch, true, |db| {
                db.execute("ATTACH DATABASE ?1 AS input", [&source_url])?;
                let tx = db.transaction()?;
                tx.execute(
                    "INSERT INTO datasets SELECT * FROM input.datasets WHERE dataset_key=?1",
                    [dataset.key],
                )?;
                for &(layer, zoom) in &layers {
                    tx.execute("INSERT OR IGNORE INTO surface_layers SELECT * FROM input.surface_layers WHERE dataset_key=?1 AND layer_key=?2",params![dataset.key,layer])?;
                    tx.execute("INSERT INTO surface_levels SELECT * FROM input.surface_levels WHERE dataset_key=?1 AND layer_key=?2 AND z=?3",params![dataset.key,layer,zoom])?;
                    let shift = zoom - z;
                    tx.execute("INSERT INTO surface_tiles SELECT * FROM input.surface_tiles WHERE dataset_key=?1 AND layer_key=?2 AND z=?3 AND x>=?4 AND x<?5 AND y>=?6 AND y<?7 ORDER BY x,y",
                    params![dataset.key,layer,zoom,x<<shift,(x+1)<<shift,y<<shift,(y+1)<<shift])?;
                }
                container::recompute_surface_coverage(&tx, dataset.key)?;
                tx.commit()?;
                db.execute_batch("DETACH DATABASE input")?;
                Ok(())
            })?;
            Ok(layers.into_iter().map(|(_, zoom)| zoom).collect())
        },
    )
}
