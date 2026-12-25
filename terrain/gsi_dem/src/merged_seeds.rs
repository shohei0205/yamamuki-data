//! 周囲の取得が完了した区画から、全国の曲面に渡す初期点と地形保護用の格子を作る。
use super::*;
use std::io::Write;

pub struct Seed {
    pub heights: Vec<f64>,
    pub peak: Option<[f64; 3]>,
}

// 合成に使う高精度 PNG は、境界処理のために隣接する 1 枚まで含める。
pub(super) fn neighborhood(x: i32, y: i32) -> impl Iterator<Item = Key> {
    [15, 17].into_iter().flat_map(move |z| {
        let n = 1 << (z - 14);
        (y * n - 1..=(y + 1) * n)
            .flat_map(move |v| (x * n - 1..=(x + 1) * n).map(move |u| (z, u, v)))
    })
}

pub(super) fn fingerprint(source: &Sources, x: i32, y: i32) -> Result<String> {
    let mut digest = Sha256::new();
    digest.update(b"merged-seed-v1");
    digest.update(BLEND.to_le_bytes());
    digest.update(RADIUS.to_le_bytes());
    for k in neighborhood(x, y) {
        if let Some(hash) = source.hashes.get(&k) {
            digest.update([k.0]);
            digest.update(k.1.to_le_bytes());
            digest.update(k.2.to_le_bytes());
            digest.update(hash);
        }
    }
    let db = Connection::open_with_flags(
        source.smoothed.as_ref().context("平滑化DEMがありません")?,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    // 複合主キーの両方を指定し、同じ x の全国分の標高データを走査しない。
    let mut query = db.prepare(
        "SELECT x,y,sha256 FROM tiles WHERE x IN (?1,?2,?3) AND y IN (?4,?5,?6) ORDER BY x,y",
    )?;
    let mut rows = query.query(params![x - 1, x, x + 1, y - 1, y, y + 1])?;
    while let Some(row) = rows.next()? {
        digest.update(row.get::<_, i32>(0)?.to_le_bytes());
        digest.update(row.get::<_, i32>(1)?.to_le_bytes());
        digest.update(row.get::<_, String>(2)?.as_bytes());
    }
    Ok(format!("{:x}", digest.finalize()))
}

// 保護する起伏を調べる格子には各セル中心に最も近い有効な標高を使う。
// 最高点と誤差判定には格子へ丸める前の元の画素位置を使う。
pub fn merged(i: &Input, base: &[f64]) -> Result<Seed> {
    let src = i.detail.as_ref().context("合成用のDEMがありません")?;
    let root = src.seeds.as_ref().context("合成標高の保存先がありません")?;
    let dir = root.join(i.x.to_string());
    let path = dir.join(format!("{}-{}.zst", i.y, fingerprint(src, i.x, i.y)?));
    if path.try_exists()? {
        let bytes = fs::read(&path)?;
        let len = (65536 + 3) * 8;
        let raw = zstd::bulk::decompress(&bytes, len + 32)?;
        ensure!(
            raw.len() == len + 32 && Sha256::digest(&raw[..len])[..] == raw[len..],
            "合成標高が破損しています {}",
            path.display()
        );
        let mut values = raw[..len]
            .chunks_exact(8)
            .map(|v| f64::from_le_bytes(v.try_into().unwrap()));
        let peak: [f64; 3] = std::array::from_fn(|_| values.next().unwrap());
        return Ok(Seed {
            peak: peak[2].is_finite().then_some(peak),
            heights: values.collect(),
        });
    }
    let mut peak = None;
    let mut heights = vec![f64::NAN; 65536];
    let mut distance = vec![f64::INFINITY; 65536];
    visit(i, base, [0, 0, 256, 256], |q, [h, _, _]| {
        let x = q[0] / STEP - i.x as f64 * 256.;
        let y = q[1] / STEP - i.y as f64 * 256.;
        let k = y as usize * 256 + x as usize;
        let d = (x.fract() - 0.5).powi(2) + (y.fract() - 0.5).powi(2);
        if d < distance[k] {
            heights[k] = h;
            distance[k] = d;
        }
        if peak.is_none_or(|v: [f64; 3]| h > v[2]) {
            peak = Some([q[0], q[1], h]);
        }
        Ok(true)
    })?;
    let mut raw = Vec::with_capacity(65539 * 8 + 32);
    for v in peak
        .unwrap_or([f64::NAN; 3])
        .into_iter()
        .chain(heights.iter().copied())
    {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    raw.extend_from_slice(&Sha256::digest(&raw));
    fs::create_dir_all(&dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&zstd::bulk::compress(&raw, 3)?)?;
    tmp.persist(&path)?;
    Ok(Seed { heights, peak })
}

/// 確定した z14 区画の座標一覧だけを先行処理する。後から隣接 PNG が
/// 追加された場合は全国生成時のハッシュが変わり、当該区画を再計算する。
pub fn prepare_seed_tiles(root: &Path, smoothed: &Path, tiles: &Path, output: &Path) -> Result<()> {
    let coords: BTreeSet<(i32, i32)> = serde_json::from_slice(&fs::read(tiles)?)?;
    ensure!(!coords.is_empty(), "対象区画がありません");
    let src = Arc::new(Sources {
        root: root.to_owned(),
        smoothed: Some(smoothed.to_owned()),
        seeds: Some(output.to_owned()),
        hashes: local_hashes(root, &coords)?,
        cache: Mutex::default(),
        raw: Mutex::default(),
    });
    for (x, y) in coords {
        let input = Input {
            x,
            y,
            sha: String::new(),
            grid_only: false,
            detail: Some(src.clone()),
        };
        let (base, _) = crate::national_smoothing::read_tile(smoothed, x, y)?;
        merged(&input, &base)?;
    }
    Ok(())
}

pub(super) fn local_hashes(
    root: &Path,
    coords: &BTreeSet<(i32, i32)>,
) -> Result<HashMap<Key, [u8; 32]>> {
    let mut hashes = HashMap::new();
    for &(x, y) in coords {
        ensure!(
            (0..16384).contains(&x) && (0..16384).contains(&y),
            "z14 の範囲外です"
        );
        for k in neighborhood(x, y) {
            if hashes.contains_key(&k) {
                continue;
            }
            let path = dir(root, k.0)
                .join(k.1.to_string())
                .join(format!("{}.png", k.2));
            if path.try_exists()? {
                hashes.insert(k, Sha256::digest(fs::read(path)?).into());
            }
        }
    }
    Ok(hashes)
}
