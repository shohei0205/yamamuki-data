use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use surface_tool::range_archive::{self, section};
use yamamuki_data_sqlite::{self as container, rusqlite::params};
use yamamuki_terrain::sqlite::{Database, ENCODING, Key};

pub fn write(
    input: &Path,
    archive: &Path,
    manifest: &Path,
    url: &str,
    timestamp: &str,
) -> Result<()> {
    ensure!(
        !archive.exists() && !manifest.exists(),
        "出力先が既に存在します"
    );
    let source = Database::open(input)?;
    let (id, title, version, format, metadata): (String, String, String, i64, String) =
        source.connection.query_row(
            "SELECT id,title,data_version,format_version,metadata_json FROM datasets WHERE dataset_key=?1",
            [source.dataset],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    let mut query = source
        .connection
        .prepare("SELECT z,settings_json FROM terrain_levels WHERE dataset_key=?1 ORDER BY z")?;
    let settings = query
        .query_map([source.dataset], |r| {
            Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    ensure!(
        settings.keys().all(|&z| (6..=13).contains(&z)),
        "範囲配布は z6〜z13 の地形に対応しています"
    );
    let mut groups = BTreeMap::<Key, BTreeSet<Key>>::new();
    for &key in source.catalog.keys() {
        groups.entry(section(key)).or_default().insert(key);
    }
    ensure!(!groups.is_empty(), "配布する地形タイルがありません");

    let header = serde_json::json!({
        "schemaFormat":"yamamuki-terrain-range", "datasetId":id, "version":version, "downloadUrl":url, "title":title
    });
    range_archive::write(
        archive,
        manifest,
        header,
        serde_json::from_str(&metadata)?,
        timestamp,
        range_archive::SectionEncoding::Gzip,
        groups.into_iter().collect(),
        |scratch, region, mut keys| {
            let (z, _, _) = region;
            // 粗い区画には、従来の圧縮データから必要な親だけを追加する。
            let mut pending = keys.iter().copied().collect::<Vec<_>>();
            while let Some(key) = pending.pop() {
                for parent in source.tile(key)?.parents {
                    ensure!(
                        z == 5 || section(parent) == region,
                        "詳細区画外への親参照があります。地形の圧縮をやり直してください: {key:?} -> {parent:?}"
                    );
                    ensure!(
                        parent.0 < key.0 && source.catalog.contains_key(&parent),
                        "親タイルが不正です: {parent:?}"
                    );
                    if keys.insert(parent) {
                        pending.push(parent);
                    }
                }
            }
            let levels = keys.iter().map(|key| key.0).collect::<BTreeSet<_>>();
            surface_tool::write_database(scratch, true, |db| {
                let tx = db.transaction()?;
                tx.execute("INSERT INTO datasets(id,kind,title,data_version,format_version,metadata_json) VALUES(?1,'terrain',?2,?3,?4,?5)",
                params![id,title,version,format,metadata])?;
                let dataset = tx.last_insert_rowid();
                for &level in &levels {
                    tx.execute(
                        "INSERT INTO terrain_levels VALUES(?1,?2,?2,?3)",
                        params![dataset, level, settings[&level]],
                    )?;
                }
                for &(level, tile_x, tile_y) in &keys {
                    let payload = source.tile((level, tile_x, tile_y))?.encode()?;
                    tx.execute(
                        "INSERT INTO terrain_tiles VALUES(?1,?2,?3,?4,?5,?6)",
                        params![dataset, level, tile_x, tile_y, ENCODING, payload],
                    )?;
                }
                container::recompute_terrain_coverage(&tx, dataset)?;
                tx.commit()?;
                Ok(())
            })?;
            Database::open(scratch)?.validate_all()?;
            Ok(levels)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;
    use tempfile::tempdir;
    #[test]
    fn sections_are_contiguous_standalone_sqlite_files() -> Result<()> {
        let dir = tempdir()?;
        let input = dir.path().join("input.sqlite3");
        let archive = dir.path().join("archive.range.bin");
        let manifest = dir.path().join("manifest.json");
        surface_tool::write_database(&input, true, yamamuki_terrain::fixture::create)?;
        write(
            &input,
            &archive,
            &manifest,
            "https://example.com/archive.range.bin",
            "2000-01-01T00:00:00Z",
        )?;
        let index: serde_json::Value = serde_json::from_slice(&fs::read(manifest)?)?;
        let data = fs::read(archive)?;
        assert_eq!(index["dataSchemaVersion"], 1);
        assert!(index.get("rangeSectionGroups").is_none());
        assert_eq!(&data[data.len() - 8..], b"YMRANGE1");
        let length = u64::from_le_bytes(data[data.len() - 16..data.len() - 8].try_into()?) as usize;
        let index_start = data.len() - 16 - length;
        let compressed = &data[index_start..data.len() - 16];
        assert_eq!(index["rangeIndex"]["encoding"], "gzip");
        assert_eq!(index["rangeIndex"]["offset"], index_start);
        assert_eq!(index["rangeIndex"]["sizeBytes"], length);
        assert_eq!(
            index["rangeIndex"]["sha256"],
            format!("{:x}", Sha256::digest(compressed))
        );
        let embedded: serde_json::Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(compressed))?;
        let groups = embedded["rangeSectionGroups"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        let mut offset = 0;
        for (group, zoom) in groups.iter().zip([5, 9]) {
            assert_eq!(group["z"], zoom);
            assert_eq!(group["encoding"], "gzip");
            let sections = group["sections"].as_array().unwrap();
            assert_eq!(sections.len(), 1);
            let part = &sections[0];
            assert_eq!(part["offset"], offset);
            let end = offset + part["sizeBytes"].as_u64().unwrap() as usize;
            assert_eq!(part["sha256"], format!("{:x}", Sha256::digest(&data[offset..end])));
            let path = dir.path().join("extracted.sqlite3");
            let mut restored = Vec::new();
            use std::io::Read;
            flate2::read::GzDecoder::new(&data[offset..end]).read_to_end(&mut restored)?;
            assert_eq!(part["uncompressedSizeBytes"], restored.len());
            assert_eq!(part["uncompressedSha256"], format!("{:x}", Sha256::digest(&restored)));
            fs::write(&path, &restored)?;
            assert_eq!(
                Database::open(&path)?.validate_all()?,
                if zoom == 5 { 3 } else { 5 }
            );
            offset = end;
        }
        assert_eq!(offset, index_start);
        assert_eq!(index["sha256"], format!("{:x}", Sha256::digest(&data)));
        Ok(())
    }
}
