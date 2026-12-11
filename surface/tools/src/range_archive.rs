use anyhow::{Result, ensure};
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
};
use tempfile::{NamedTempFile, tempdir};

pub type Region = (u32, u32, u32);

#[derive(Clone, Copy)]
pub enum SectionEncoding {
    Sqlite,
    Gzip,
}

pub fn section((z, x, y): Region) -> Region {
    let zoom = if z < 9 { 5 } else { 9 };
    let shift = z - zoom;
    (zoom, x >> shift, y >> shift)
}

fn morton((z, x, y): Region) -> u32 {
    (0..z).rev().fold(0, |order, bit| {
        (order << 2) | ((x >> bit) & 1) | (((y >> bit) & 1) << 1)
    })
}

pub fn write<T>(
    archive: &Path,
    manifest: &Path,
    mut header: serde_json::Value,
    metadata: serde_json::Value,
    timestamp: &str,
    section_encoding: SectionEncoding,
    mut groups: Vec<(Region, T)>,
    mut write_section: impl FnMut(&Path, Region, T) -> Result<BTreeSet<u32>>,
) -> Result<()> {
    ensure!(
        !archive.exists() && !manifest.exists(),
        "出力先が既に存在します"
    );
    ensure!(!groups.is_empty(), "配布する区画がありません");
    fn directory(path: &Path) -> &Path {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    }

    let file_name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.ends_with(".range.bin") && !name.contains(char::is_whitespace))
        .ok_or_else(|| anyhow::anyhow!("配布アーカイブのファイル名が不正です"))?;
    let workspace = tempdir()?;
    let scratch = workspace.path().join("section.sqlite3");
    let mut archive_temp = NamedTempFile::new_in(directory(archive))?;
    let mut manifest_temp = NamedTempFile::new_in(directory(manifest))?;
    let mut section_groups = BTreeMap::<_, Vec<_>>::new();
    let mut offset = 0u64;
    let mut digest = Sha256::new();
    groups.sort_by_key(|(key, _)| (key.0, morton(*key)));
    for (region @ (z, x, y), group) in groups {
        let levels = write_section(&scratch, region, group)?;
        let bytes = fs::read(&scratch)?;
        fs::remove_file(&scratch)?;
        let stored = match section_encoding {
            SectionEncoding::Sqlite => Cow::Borrowed(bytes.as_slice()),
            SectionEncoding::Gzip => {
                let mut gzip = GzEncoder::new(Vec::new(), Compression::new(6));
                gzip.write_all(&bytes)?;
                Cow::Owned(gzip.finish()?)
            }
        };
        archive_temp.write_all(&stored)?;
        digest.update(&stored);
        let mut section = serde_json::json!({
            "x": x, "y": y, "offset": offset, "sizeBytes": stored.len(),
            "sha256": format!("{:x}", Sha256::digest(&stored)),
        });
        if matches!(section_encoding, SectionEncoding::Gzip) {
            section["uncompressedSizeBytes"] = bytes.len().into();
            section["uncompressedSha256"] = format!("{:x}", Sha256::digest(&bytes)).into();
        }
        section_groups.entry((z, levels)).or_default().push(section);
        offset += stored.len() as u64;
    }
    let encoding = match section_encoding {
        SectionEncoding::Sqlite => "raw",
        SectionEncoding::Gzip => "gzip",
    };
    header["schemaVersion"] = 1.into();
    header["rangeSectionGroups"] = section_groups
        .into_iter()
        .map(|((z, levels), sections)| {
            serde_json::json!({
                "z": z, "levels": levels, "encoding": encoding, "sections": sections
            })
        })
        .collect::<Vec<_>>()
        .into();
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    serde_json::to_writer(&mut encoder, &header)?;
    let embedded = encoder.finish()?;
    let range_index = serde_json::json!({
        "offset": offset,
        "sizeBytes": embedded.len(),
        "sha256": format!("{:x}", Sha256::digest(&embedded)),
        "encoding": "gzip",
    });
    // ファイル単体でも、末尾の長さと識別子から圧縮した区画索引を取得できる。
    let length = (embedded.len() as u64).to_le_bytes();
    for bytes in [embedded.as_slice(), length.as_slice(), b"YMRANGE1"] {
        archive_temp.write_all(bytes)?;
        digest.update(bytes);
        offset += bytes.len() as u64;
    }
    let mut external = serde_json::json!({
        "schemaFormat": "yamamuki-manifest",
        "schemaVersion": 6,
        "dataSchemaFormat": header["schemaFormat"],
        "dataSchemaVersion": header["schemaVersion"],
        "name": header["title"],
        "version": header["version"],
        "downloadUrl": header["downloadUrl"],
        "fileName": file_name,
        "sha256": format!("{:x}", digest.finalize()),
        "sizeBytes": offset,
        "uncompressedSizeBytes": offset,
        "dataTimestamp": timestamp,
        "metadata": metadata,
        "datasetId": header["datasetId"],
        "rangeIndex": range_index,
    });
    if let Some(layers) = header.get("surface_layers") {
        external["surface_layers"] = layers.clone();
    }
    writeln!(
        manifest_temp,
        "{}",
        yamamuki_data_sqlite::pretty_json(&external)?
    )?;
    archive_temp.persist_noclobber(archive)?;
    manifest_temp.persist_noclobber(manifest)?;
    Ok(())
}
