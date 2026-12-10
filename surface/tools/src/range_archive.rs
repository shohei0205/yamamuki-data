use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, io::Write, path::Path};
use tempfile::{NamedTempFile, tempdir};

pub type Region = (u32, u32, u32);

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

    let workspace = tempdir()?;
    let scratch = workspace.path().join("section.sqlite3");
    let mut archive_temp = NamedTempFile::new_in(directory(archive))?;
    let mut manifest_temp = NamedTempFile::new_in(directory(manifest))?;
    let mut index = Vec::new();
    let mut offset = 0u64;
    let mut digest = Sha256::new();
    groups.sort_by_key(|(key, _)| (key.0, morton(*key)));
    for (region @ (z, x, y), group) in groups {
        let levels = write_section(&scratch, region, group)?;
        let bytes = fs::read(&scratch)?;
        fs::remove_file(&scratch)?;
        archive_temp.write_all(&bytes)?;
        digest.update(&bytes);
        index.push(serde_json::json!({
            "z":z, "x":x, "y":y, "levels":levels, "offset":offset,
            "sizeBytes":bytes.len(), "sha256":format!("{:x}",Sha256::digest(&bytes))
        }));
        offset += bytes.len() as u64;
    }
    header["schemaVersion"] = 1.into();
    header["sections"] = index.into();
    // ファイル単体でも、末尾の長さと識別子から区画索引を取得できる。
    let embedded = serde_json::to_vec(&header)?;
    let length = (embedded.len() as u64).to_le_bytes();
    for bytes in [embedded.as_slice(), length.as_slice(), b"YMRANGE1"] {
        archive_temp.write_all(bytes)?;
        digest.update(bytes);
        offset += bytes.len() as u64;
    }
    header["sizeBytes"] = offset.into();
    header["sha256"] = format!("{:x}", digest.finalize()).into();
    serde_json::to_writer_pretty(&mut manifest_temp, &header)?;
    manifest_temp.write_all(b"\n")?;
    archive_temp.persist_noclobber(archive)?;
    manifest_temp.persist_noclobber(manifest)?;
    Ok(())
}
