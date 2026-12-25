//! 全国固定曲面の z13 用。標高 PNG は画素中心で扱い、欠損部だけ次の解像度へ戻す。
use super::*;
use std::sync::Mutex;
#[path = "merged_seeds.rs"]
mod seeds;
pub(super) use seeds::merged;
pub use seeds::prepare_seed_tiles;
type Key = (u8, i32, i32);
const SIDE: usize = 256;
const BLEND: f64 = 20.;
const RADIUS: f64 = 5.0;

pub(crate) struct Sources {
    root: PathBuf,
    smoothed: Option<PathBuf>,
    pub(super) seeds: Option<PathBuf>,
    hashes: HashMap<Key, [u8; 32]>,
    // 検査・削減のどのワーカーからも同じ境界を参照する。最大約 576 MiB。
    cache: Mutex<VecDeque<(Key, Arc<Grid>)>>,
    // 周囲 8 枚も読むため、検証・復号した原本を最大 384 MiB 共有する。
    raw: Mutex<VecDeque<(Key, Arc<Vec<f64>>)>>,
}
fn dir(root: &Path, z: u8) -> PathBuf {
    root.join(if z == 17 { "DEM1A/17" } else { "DEM5A/15" })
}
impl Sources {
    pub(crate) fn scan(root: &Path) -> Result<(Self, Value)> {
        let mut hashes = HashMap::new();
        let mut digest = Sha256::new();
        let mut counts = [0usize; 2];
        for (index, z) in [17u8, 15].into_iter().enumerate() {
            let base = dir(root, z);
            if !base.try_exists()? {
                continue;
            }
            let mut columns = Vec::new();
            for column in fs::read_dir(&base)? {
                let column = column?;
                if !column.file_type()?.is_dir() {
                    continue;
                }
                let Ok(x) = column.file_name().to_string_lossy().parse::<i32>() else {
                    continue;
                };
                columns.push((x, column.path()));
            }
            columns.sort_unstable();
            for (x, column) in columns {
                let mut files = Vec::new();
                for entry in fs::read_dir(column)? {
                    let path = entry?.path();
                    if path.extension().and_then(|v| v.to_str()) != Some("png") {
                        continue;
                    }
                    let y = path
                        .file_stem()
                        .and_then(|v| v.to_str())
                        .context("標高PNG名が不正")?
                        .parse::<i32>()?;
                    ensure!(
                        (0..1 << z).contains(&x) && (0..1 << z).contains(&y),
                        "z{z} の座標が範囲外です"
                    );
                    files.push((x, y, path));
                }
                files.sort_unstable();
                counts[index] += files.len();
                // 列ごとに読み込みを並列化する。全体のハッシュには従来と同じ座標順で加える。
                let checked = files
                    .into_par_iter()
                    .map(|(x, y, path)| -> Result<_> {
                        let hash: [u8; 32] = Sha256::digest(
                            fs::read(&path).with_context(|| path.display().to_string())?,
                        )
                        .into();
                        Ok((x, y, hash))
                    })
                    .collect::<Result<Vec<_>>>()?;
                for (x, y, hash) in checked {
                    ensure!(
                        hashes.insert((z, x, y), hash).is_none(),
                        "高精度DEMの座標が重複しています"
                    );
                    digest.update([z]);
                    digest.update(x.to_le_bytes());
                    digest.update(y.to_le_bytes());
                    digest.update(hash);
                }
            }
        }
        ensure!(
            !hashes.is_empty(),
            "DEM1A/17 または DEM5A/15 の PNG がありません"
        );
        let info = json!({"version":1,"horizontalMetres":RADIUS,"blendMetres":BLEND,"dem1aTiles":counts[0],"dem5aTiles":counts[1],"sha256":format!("{:x}",digest.finalize())});
        Ok((
            Self {
                root: root.to_owned(),
                smoothed: None,
                seeds: None,
                hashes,
                cache: Mutex::default(),
                raw: Mutex::default(),
            },
            info,
        ))
    }
    // 区画外から境界処理に使う PNG も含め、存在しない座標への追加も検出する。
    fn tile_hash(&self, x: i32, y: i32) -> String {
        let mut digest = Sha256::new();
        for k in seeds::neighborhood(x, y) {
            if let Some(hash) = self.hashes.get(&k) {
                digest.update([k.0]);
                digest.update(k.1.to_le_bytes());
                digest.update(k.2.to_le_bytes());
                digest.update(hash);
            }
        }
        format!("{:x}", digest.finalize())
    }

    pub(crate) fn tile_index(&self, db: &Connection) -> Result<Vec<u8>> {
        let mut query =
            db.prepare("SELECT x,y FROM inputs WHERE verified=1 AND state='cached' ORDER BY y,x")?;
        let rows = query
            .query_map([], |r| {
                let (x, y) = (r.get::<_, i32>(0)?, r.get::<_, i32>(1)?);
                Ok((x, y, self.tile_hash(x, y)))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(serde_json::to_vec(&rows)?)
    }

    fn check_window(&self, job: &Value, prepared: &Path, inputs: &[Input]) -> Result<()> {
        if let Some(expected) = job["identity"]["detail_index_sha256"].as_str() {
            let db = Connection::open_with_flags(
                prepared.join("inputs.sqlite3"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let data: Vec<u8> =
                db.query_row("SELECT data FROM detail_index WHERE id=1", [], |r| r.get(0))?;
            ensure!(
                natural_inventory::hash(&data) == expected,
                "高精度DEMの区画一覧が破損しています"
            );
            let rows: Vec<(i32, i32, String)> = serde_json::from_slice(&data)?;
            for i in inputs {
                let n = rows
                    .binary_search_by_key(&(i.y, i.x), |&(x, y, _)| (y, x))
                    .ok()
                    .context("高精度DEMの区画がありません")?;
                ensure!(
                    rows[n].2 == self.tile_hash(i.x, i.y),
                    "高精度DEMの原本が変わりました {}/{}",
                    i.x,
                    i.y
                );
            }
        } else {
            // 一覧のない旧世代は、先行生成済みの初期点に記録された照合値を使う。
            let cache = self
                .seeds
                .as_ref()
                .context("地域検証用の原本一覧がありません。固定曲面を再準備してください")?;
            for i in inputs {
                let name = format!("{}-{}.zst", i.y, seeds::fingerprint(self, i.x, i.y)?);
                ensure!(
                    cache.join(i.x.to_string()).join(name).try_exists()?,
                    "原本と一致する初期点がありません {}/{}",
                    i.x,
                    i.y
                );
            }
        }
        Ok(())
    }
    fn read(&self, key: Key) -> Result<Option<Arc<Vec<f64>>>> {
        let Some(hash) = self.hashes.get(&key) else {
            return Ok(None);
        };
        {
            let mut cache = self.raw.lock().unwrap();
            if let Some(i) = cache.iter().position(|v| v.0 == key) {
                let entry = cache.remove(i).unwrap();
                let data = entry.1.clone();
                cache.push_back(entry);
                return Ok(Some(data));
            }
        }
        let (z, x, y) = key;
        let path = dir(&self.root, z)
            .join(x.to_string())
            .join(format!("{y}.png"));
        let data = fs::read(&path).with_context(|| path.display().to_string())?;
        ensure!(
            <[u8; 32]>::from(Sha256::digest(&data)) == *hash,
            "高精度DEMが変更されました {}",
            path.display()
        );
        let data = Arc::new(natural_inventory::decode(&data)?);
        let mut cache = self.raw.lock().unwrap();
        if let Some((_, existing)) = cache.iter().find(|entry| entry.0 == key) {
            return Ok(Some(existing.clone()));
        }
        if cache.len() >= 768 {
            cache.pop_front();
        }
        cache.push_back((key, data.clone()));
        Ok(Some(data))
    }
    // 適合処理中の 1 区画で使う格子を保持し、他の区画とのキャッシュ競合を避ける。
    // 境界の画素を含む原本の読み込みは通常の tile と同じ処理を通す。
    pub(super) fn for_fit(&self, x: i32, y: i32) -> Result<Self> {
        let mut cache = VecDeque::new();
        let mut hashes = HashMap::new();
        for z in [15, 17] {
            let n = 1 << (z - 14);
            for u in x * n..(x + 1) * n {
                for v in y * n..(y + 1) * n {
                    let key = (z, u, v);
                    if let Some(grid) = self.tile(key)? {
                        hashes.insert(key, self.hashes[&key]);
                        cache.push_back((key, grid));
                    }
                }
            }
        }
        Ok(Self {
            root: self.root.clone(),
            smoothed: self.smoothed.clone(),
            seeds: self.seeds.clone(),
            hashes,
            cache: Mutex::new(cache),
            raw: Mutex::default(),
        })
    }
    // 削減候補の直下だけを先に調べる。水平探索と境界混合に必要な余白が
    // 全て同じ原本内で有効なときだけ、隣接 PNG の読み込みを省ける。
    fn interior_cell(&self, key: Key, x: usize, y: usize) -> Result<Option<[[f64; 3]; 64]>> {
        let metres = pixel_metres(key);
        let pad = ((RADIUS + BLEND) / metres).ceil() as usize + 1;
        if x < pad || y < pad || x + 8 + pad > SIDE || y + 8 + pad > SIDE {
            return Ok(None);
        }
        if self.cache.lock().unwrap().iter().any(|v| v.0 == key) {
            return Ok(None);
        }
        let Some(raw) = self.read(key)? else {
            return Ok(None);
        };
        for row in y - pad..y + 8 + pad {
            if !raw[row * SIDE + x - pad..row * SIDE + x + 8 + pad]
                .iter()
                .all(|v| v.is_finite())
            {
                return Ok(None);
            }
        }
        let r = (RADIUS / metres).ceil() as usize;
        let mut cell = std::array::from_fn(|i| [raw[(y + i / 8) * SIDE + x + i % 8]; 3]);
        for dy in 0..=2 * r {
            for dx in 0..=2 * r {
                if (dx.abs_diff(r) as f64).hypot(dy.abs_diff(r) as f64) * metres > RADIUS {
                    continue;
                }
                for (i, sample) in cell.iter_mut().enumerate() {
                    let h = raw[(y + i / 8 + dy - r) * SIDE + x + i % 8 + dx - r];
                    sample[1] = sample[1].min(h);
                    sample[2] = sample[2].max(h);
                }
            }
        }
        Ok(Some(cell))
    }
    fn tile(&self, key: Key) -> Result<Option<Arc<Grid>>> {
        if !self.hashes.contains_key(&key) {
            return Ok(None);
        }
        {
            let mut cache = self.cache.lock().unwrap();
            if let Some(i) = cache.iter().position(|v| v.0 == key) {
                let entry = cache.remove(i).unwrap();
                let g = entry.1.clone();
                cache.push_back(entry);
                return Ok(Some(g));
            }
        }
        let (z, x, y) = key;
        let metres = pixel_metres(key);
        let radius = ((RADIUS + BLEND) / metres).ceil() as usize + 1;
        ensure!(radius < SIDE, "横方向の探索半径がタイルを超えました");
        let width = SIDE + 2 * radius;
        let mut padded = vec![f64::NAN; width * width];
        // タイル内で探索を打ち切ると継ぎ目だけ補点されるため、隣の画素も読む。
        let neighbors = (0i32..9)
            .into_par_iter()
            .map(|n| {
                let (dx, dy) = (n % 3 - 1, n / 3 - 1);
                Ok((dx, dy, self.read((z, x + dx, y + dy))?))
            })
            .collect::<Result<Vec<_>>>()?;
        for (dx, dy, raw) in neighbors {
            let Some(raw) = raw else {
                continue;
            };
            let left = radius as i32 + dx * 256;
            let top = radius as i32 + dy * 256;
            let start = left.max(0) as usize;
            let end = (left + 256).min(width as i32) as usize;
            for row in top.max(0)..(top + 256).min(width as i32) {
                let i = ((row - top) * 256 + start as i32 - left) as usize;
                let dest = row as usize * width + start;
                padded[dest..dest + end - start].copy_from_slice(&raw[i..i + end - start]);
            }
        }
        self.blend(key, &mut padded, radius, metres)?;
        let g = Arc::new(Grid::new(&padded, radius, metres));
        let mut cache = self.cache.lock().unwrap();
        if let Some((_, existing)) = cache.iter().find(|entry| entry.0 == key) {
            return Ok(Some(existing.clone()));
        }
        if cache.len() >= 384 {
            cache.pop_front();
        }
        cache.push_back((key, g.clone()));
        Ok(Some(g))
    }
}
fn pixel_metres((z, _, y): Key) -> f64 {
    let step = STEP / (1 << (z - 14)) as f64;
    let lat = (std::f64::consts::PI * (1. - 2. * (y as f64 + 0.5) / (1u32 << z) as f64))
        .sinh()
        .atan();
    step * lat.cos()
}
struct Grid {
    samples: Vec<[f64; 3]>,
}
impl Grid {
    fn new(padded: &[f64], r: usize, metres: f64) -> Self {
        let stride = SIDE + 2 * r;
        let mut offsets = vec![];
        for dy in 0..=2 * r {
            for dx in 0..=2 * r {
                if (dx.abs_diff(r) as f64).hypot(dy.abs_diff(r) as f64) * metres <= RADIUS {
                    offsets.push(dy * stride + dx)
                }
            }
        }
        // 同じ距離の画素を横一列ずつ比較する。欠損値は比較に含めない。
        let mut samples = Vec::with_capacity(SIDE * SIDE);
        for y in 0..SIDE {
            let center = (y + r) * stride + r;
            let heights = &padded[center..center + SIDE];
            let mut low = [0.; SIDE];
            let mut high = [0.; SIDE];
            low.copy_from_slice(heights);
            high.copy_from_slice(heights);
            for &offset in &offsets {
                let start = y * stride + offset;
                let row = &padded[start..start + SIDE];
                for x in 0..SIDE {
                    let h = row[x];
                    if h < low[x] {
                        low[x] = h;
                    }
                    if h > high[x] {
                        high[x] = h;
                    }
                }
            }
            samples.extend((0..SIDE).map(|x| [heights[x], low[x], high[x]]));
        }
        Self { samples }
    }
}
pub(super) fn attach(job: &Value, inputs: &mut [Input], region: Option<&Path>) -> Result<()> {
    let expected = &job["settings"]["generation"]["z13_detail"];
    ensure!(
        expected == &job["source_smoothing"]["detail"],
        "高精度DEMの設定が一致しません"
    );
    let Some(path) = job["identity"]["detail_root"].as_str() else {
        ensure!(expected.is_null(), "高精度DEMの場所がありません");
        return Ok(());
    };
    let root = Path::new(path);
    let mut source = if region.is_some() {
        let coords = inputs.iter().map(|i| (i.x, i.y)).collect();
        Sources {
            root: root.to_owned(),
            smoothed: None,
            seeds: None,
            hashes: seeds::local_hashes(root, &coords)?,
            cache: Mutex::default(),
            raw: Mutex::default(),
        }
    } else {
        let (source, info) = Sources::scan(root)?;
        ensure!(
            info == job["source_smoothing"]["detail"],
            "高精度DEMの構成が変わりました。新しい生成先を準備してください"
        );
        source
    };
    if job["settings"]["generation"]["seed_mode"] == "merged-dem-v1" {
        source.seeds = Some(
            job["identity"]["seed_cache"]
                .as_str()
                .context("初期点の保存先なし")?
                .into(),
        );
    }
    source.smoothed = job["identity"]["cache"].as_str().map(PathBuf::from);
    let source = Arc::new(source);
    if let Some(prepared) = region {
        source.check_window(job, prepared, inputs)?;
    }
    let covered = source
        .hashes
        .keys()
        .map(|&(z, x, y)| (x >> (z - 14), y >> (z - 14)))
        .collect::<std::collections::HashSet<_>>();
    for i in inputs {
        if covered.contains(&(i.x, i.y)) {
            i.detail = Some(source.clone());
        }
    }
    Ok(())
}

// 同じ倍率の PNG の継ぎ目は混ぜない。欠測境界の内側 20 m だけを
// 一段粗い標高へ滑らかにつなぎ、その後に水平許容範囲を求める。
fn feather(
    grid: &mut [f64],
    side: usize,
    metres: f64,
    mut lower: impl FnMut(usize, usize) -> Result<Option<f64>>,
) -> Result<()> {
    if grid.iter().all(|h| h.is_finite()) {
        return Ok(());
    }
    let mut distance = grid
        .iter()
        .map(|v| if v.is_finite() { f64::INFINITY } else { 0. })
        .collect::<Vec<_>>();
    for reverse in [false, true] {
        for i in 0..grid.len() {
            let k = if reverse { grid.len() - 1 - i } else { i };
            let prev = |n| if reverse { k + n } else { k - n };
            let x = i % side;
            if x > 0 {
                distance[k] = distance[k].min(distance[prev(1)] + 1.);
            }
            if i >= side {
                distance[k] = distance[k].min(distance[prev(side)] + 1.);
                if x > 0 {
                    distance[k] =
                        distance[k].min(distance[prev(side + 1)] + std::f64::consts::SQRT_2);
                }
                if x + 1 < side {
                    distance[k] =
                        distance[k].min(distance[prev(side - 1)] + std::f64::consts::SQRT_2);
                }
            }
        }
    }
    for (i, h) in grid.iter_mut().enumerate() {
        let t = ((distance[i] - 0.5) * metres / BLEND).clamp(0., 1.);
        if h.is_finite()
            && t < 1.
            && let Some(base) = lower(i % side, i / side)?
        {
            *h = base + t * t * (3. - 2. * t) * (*h - base);
        }
    }
    Ok(())
}

impl Sources {
    fn blend(&self, key: Key, padded: &mut [f64], pad: usize, metres: f64) -> Result<()> {
        let Some(path) = &self.smoothed else {
            return Ok(());
        };
        let (z, x, y) = key;
        let mut lower: HashMap<Key, Option<Arc<Vec<f64>>>> = HashMap::new();
        feather(padded, 256 + pad * 2, metres, |u, v| {
            for &level in if z == 17 { &[15, 14][..] } else { &[14][..] } {
                let scale = (1 << (z - level)) as f64;
                let fx = ((x * 256 + u as i32 - pad as i32) as f64 + 0.5) / scale - 0.5;
                let fy = ((y * 256 + v as i32 - pad as i32) as f64 + 0.5) / scale - 0.5;
                let mut total = 0.;
                let mut weight = 0.;
                for j in 0..2 {
                    for i in 0..2 {
                        let px = fx.floor() as i32 + i;
                        let py = fy.floor() as i32 + j;
                        let k = (level, px.div_euclid(256), py.div_euclid(256));
                        if let std::collections::hash_map::Entry::Vacant(e) = lower.entry(k) {
                            let data = if level == 15 {
                                self.read(k)?
                            } else {
                                match crate::national_smoothing::read_tile(path, k.1, k.2) {
                                    Ok((data, _)) => Some(Arc::new(data)),
                                    Err(err)
                                        if matches!(
                                            err.downcast_ref::<rusqlite::Error>(),
                                            Some(rusqlite::Error::QueryReturnedNoRows)
                                        ) =>
                                    {
                                        None
                                    }
                                    Err(err) => return Err(err),
                                }
                            };
                            e.insert(data);
                        }
                        if let Some(tile) = &lower[&k] {
                            let h = tile[(py.rem_euclid(256) * 256 + px.rem_euclid(256)) as usize];
                            if h.is_finite() {
                                let w =
                                    (1. - (px as f64 - fx).abs()) * (1. - (py as f64 - fy).abs());
                                total += w * h;
                                weight += w;
                            }
                        }
                    }
                }
                if weight > 0. {
                    return Ok(Some(total / weight));
                }
            }
            Ok(None)
        })
    }
}

// z14 の一画素を単位に、同じ面積を重複評価しない。z15 の各画素に
// 対応する z17 がすべて欠損なら z15、両方欠損なら平滑化した z14 を使う。
fn visit(
    input: &Input,
    base: &[f64],
    range: [usize; 4],
    sample: impl FnMut([f64; 2], [f64; 3]) -> Result<bool>,
) -> Result<()> {
    visit_samples(input, base, range, false, false, sample)
}
fn visit_samples(
    input: &Input,
    base: &[f64],
    range: [usize; 4],
    sparse: bool,
    probe: bool,
    mut sample: impl FnMut([f64; 2], [f64; 3]) -> Result<bool>,
) -> Result<()> {
    let sources = input.detail.as_ref().context("詳細DEMがありません")?;
    for by in range[1] / 32..range[3].div_ceil(32) {
        for bx in range[0] / 32..range[2].div_ceil(32) {
            let key = (17, input.x * 8 + bx as i32, input.y * 8 + by as i32);
            let cell = if probe && range[0] + 1 == range[2] && range[1] + 1 == range[3] {
                sources.interior_cell(key, range[0] % 32 * 8, range[1] % 32 * 8)?
            } else {
                None
            };
            let fine = if cell.is_none() {
                sources.tile(key)?
            } else {
                None
            };
            // DEM1A で埋まる範囲では DEM5A の読み込みと境界処理を省く。
            let mut medium = None;
            for y in range[1].max(by * 32)..range[3].min(by * 32 + 32) {
                for x in range[0].max(bx * 32)..range[2].min(bx * 32 + 32) {
                    let origin = [
                        (input.x as f64 * 256. + x as f64) * STEP,
                        (input.y as f64 * 256. + y as f64) * STEP,
                    ];
                    if sparse && let Some(grid) = &fine {
                        // 中央寄りの実画素を採用し、位置も許容範囲も本検査とそろえる。
                        let v = grid.samples[(y % 32 * 8 + 3) * 256 + x % 32 * 8 + 3];
                        if v[0].is_finite() {
                            if !sample(
                                [origin[0] + STEP * 3.5 / 8., origin[1] + STEP * 3.5 / 8.],
                                v,
                            )? {
                                return Ok(());
                            }
                            continue;
                        }
                    }
                    let mut covered = 0;
                    for j in 0..2 {
                        for i in 0..2 {
                            let mut count = 0;
                            let pixels = if let Some(local) = &cell {
                                Some((&local[..], 8, 0))
                            } else {
                                fine.as_ref()
                                    .map(|g| (&g.samples[..], SIDE, (y % 32 * SIDE + x % 32) * 8))
                            };
                            if let Some((grid, stride, offset)) = pixels {
                                let u = i * 4;
                                let v = j * 4;
                                for dy in 0..4 {
                                    for dx in 0..4 {
                                        let value = grid[offset + (v + dy) * stride + u + dx];
                                        if value[0].is_finite() {
                                            let q = [
                                                origin[0]
                                                    + (i as f64 * 4. + dx as f64 + 0.5) * STEP / 8.,
                                                origin[1]
                                                    + (j as f64 * 4. + dy as f64 + 0.5) * STEP / 8.,
                                            ];
                                            if !sample(q, value)? {
                                                return Ok(());
                                            }
                                            count += 1;
                                        }
                                    }
                                }
                            }
                            if count > 0 {
                                covered += 1;
                                continue;
                            }
                            if medium.is_none() {
                                medium = Some(sources.tile((
                                    15,
                                    input.x * 2 + (bx / 4) as i32,
                                    input.y * 2 + (by / 4) as i32,
                                ))?);
                            }
                            if let Some(Some(grid)) = &medium {
                                let value = grid.samples[(y % 128 * 2 + j) * 256 + x % 128 * 2 + i];
                                if value[0].is_finite() {
                                    let q = [
                                        origin[0] + (i as f64 + 0.5) * STEP / 2.,
                                        origin[1] + (j as f64 + 0.5) * STEP / 2.,
                                    ];
                                    if !sample(q, value)? {
                                        return Ok(());
                                    }
                                    covered += 1;
                                }
                            }
                        }
                    }
                    let h = base[y * 256 + x];
                    if covered == 0
                        && h.is_finite()
                        && !sample([origin[0] + STEP / 2., origin[1] + STEP / 2.], [h; 3])?
                    {
                        return Ok(());
                    }
                }
            }
        }
    }
    Ok(())
}

fn residual(height: f64, [_, lo, hi]: [f64; 3]) -> f64 {
    height - height.clamp(lo, hi)
}

pub(super) fn audit(
    input: &Input,
    base: &[f64],
    range: [usize; 4],
    limit: f64,
    evaluate: impl FnMut([f64; 2]) -> Result<f64>,
) -> Result<Audit> {
    audit_samples(input, base, range, limit, false, evaluate)
}
pub(super) fn audit_samples(
    input: &Input,
    base: &[f64],
    range: [usize; 4],
    limit: f64,
    sparse: bool,
    mut evaluate: impl FnMut([f64; 2]) -> Result<f64>,
) -> Result<Audit> {
    let mut a = Audit {
        valid: 0,
        up: 0.,
        down: 0.,
        max: 0.,
        candidate: None,
    };
    visit_samples(input, base, range, sparse, false, |q, value| {
        let d = residual(evaluate(q)?, value);
        a.valid += 1;
        a.up = a.up.max(d);
        a.down = a.down.max(-d);
        if d.abs() > a.max {
            a.max = d.abs();
            a.candidate = Some(quant([q[0], q[1], value[0]])?);
        }
        Ok(a.max <= limit)
    })?;
    Ok(a)
}
pub(super) fn has_fine_tile(input: &Input, x: usize, y: usize) -> bool {
    input.detail.as_ref().is_some_and(|src| {
        src.hashes.contains_key(&(
            17,
            input.x * 8 + (x / 32) as i32,
            input.y * 8 + (y / 32) as i32,
        ))
    })
}

pub(super) fn witness(
    p: &Patch,
    input: &Input,
    base: &[f64],
    range: [usize; 4],
    limit: f64,
    mut affected: impl FnMut([f64; 2]) -> bool,
) -> Result<Option<[f64; 3]>> {
    let mut work = Work::at_face(p.hint_face);
    let mut violation = None;
    visit_samples(input, base, range, false, true, |q, value| {
        if affected(q) && residual(p.evaluate(q, &mut work)?, value).abs() > limit {
            violation = Some([q[0], q[1], value[0]]);
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(violation)
}
pub(super) fn summit(input: &Input, base: &[f64]) -> Result<Option<[f64; 3]>> {
    if input.detail.as_ref().is_some_and(|s| s.seeds.is_some()) {
        return Ok(merged(input, base)?.peak);
    }
    let mut highest = None;
    visit(input, base, [0, 0, 256, 256], |q, [h, _, _]| {
        if highest.is_none_or(|old: [f64; 3]| h > old[2]) {
            highest = Some([q[0], q[1], h]);
        }
        Ok(true)
    })?;
    Ok(highest)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn write(
        root: &Path,
        z: u8,
        x: i32,
        y: i32,
        mut pixel: impl FnMut(usize, usize) -> Option<u32>,
    ) -> Result<()> {
        let parent = dir(root, z).join(x.to_string());
        fs::create_dir_all(&parent)?;
        let mut bytes = Vec::new();
        for j in 0..256 {
            for i in 0..256 {
                let code = pixel(i, j).unwrap_or(0x800000);
                bytes.extend_from_slice(&code.to_be_bytes()[1..]);
            }
        }
        let mut encoder =
            png::Encoder::new(fs::File::create(parent.join(format!("{y}.png")))?, 256, 256);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&bytes)?;
        Ok(())
    }
    #[test]
    fn interior_probe_matches_full_grid_and_falls_back_at_edges_and_holes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        for y in [51201, 51200] {
            write(root, 17, 116000, y, |x, v| {
                ((x, v) != (80, 80)).then_some(((v * 307 + x * 17) % 60000) as u32)
            })?;
        }
        let (src, info) = Sources::scan(root)?;
        let mut digest = Sha256::new();
        for y in [51200i32, 51201] {
            digest.update([17]);
            digest.update(116000i32.to_le_bytes());
            digest.update(y.to_le_bytes());
            digest.update(Sha256::digest(fs::read(
                dir(root, 17).join(format!("116000/{y}.png")),
            )?));
        }
        assert_eq!(info["sha256"], format!("{:x}", digest.finalize()));
        let key = (17, 116000, 51200);
        assert!(src.interior_cell(key, 0, 128)?.is_none());
        assert!(src.interior_cell(key, 88, 80)?.is_none());
        let input = Input {
            x: 14500,
            y: 6400,
            sha: String::new(),
            grid_only: false,
            detail: Some(Arc::new(src)),
        };
        let base = vec![0.; 65536];
        let read = |probe| -> Result<Vec<_>> {
            let mut samples = Vec::new();
            visit_samples(&input, &base, [16, 16, 17, 17], false, probe, |q, v| {
                samples.push((q, v));
                Ok(true)
            })?;
            Ok(samples)
        };
        let quick = read(true)?;
        assert_eq!(quick.len(), 64);
        assert!(
            input
                .detail
                .as_ref()
                .unwrap()
                .cache
                .lock()
                .unwrap()
                .is_empty()
        );
        assert_eq!(quick, read(false)?);
        assert_eq!(quick, read(true)?);
        Ok(())
    }
    #[test]
    fn row_extrema_match_circular_scan_with_holes() {
        for metres in [0.89, 1.03, 4.3] {
            let r = 8usize;
            let stride = SIDE + 2 * r;
            let data = (0..stride * stride)
                .map(|i| {
                    if i % 17 == 0 {
                        f64::NAN
                    } else {
                        (i * 73 % 509) as f64 - 250.
                    }
                })
                .collect::<Vec<_>>();
            let grid = Grid::new(&data, r, metres);
            for y in [0, 1, 127, 254, 255] {
                for x in 0..SIDE {
                    let h = data[(y + r) * stride + x + r];
                    let sample = grid.samples[y * SIDE + x];
                    if !h.is_finite() {
                        assert!(sample.iter().all(|v| v.is_nan()));
                        continue;
                    }
                    let (mut lo, mut hi) = (h, h);
                    for v in 0..=2 * r {
                        for u in 0..=2 * r {
                            if (u.abs_diff(r) as f64).hypot(v.abs_diff(r) as f64) * metres <= RADIUS
                            {
                                let other = data[(y + v) * stride + x + u];
                                lo = lo.min(other);
                                hi = hi.max(other);
                            }
                        }
                    }
                    assert_eq!(sample, [h, lo, hi]);
                }
            }
        }
    }
    #[test]
    fn seed_fingerprint_keeps_sparse_neighbors_in_coordinate_order() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        write(tmp.path(), 17, 116000, 51200, |_, _| Some(10000))?;
        let (mut source, _) = Sources::scan(tmp.path())?;
        let path = tmp.path().join("smooth.sqlite3");
        let db = Connection::open(&path)?;
        db.execute_batch("CREATE TABLE tiles(x INTEGER,y INTEGER,sha256 TEXT,PRIMARY KEY(x,y)) WITHOUT ROWID;
            INSERT INTO tiles VALUES (5,8,'b'),(4,6,'a'),(4,9,'excluded'),(6,6,'c'),(7,7,'excluded');")?;
        source.smoothed = Some(path);
        let mut expected = Sha256::new();
        expected.update(b"merged-seed-v1");
        expected.update(BLEND.to_le_bytes());
        expected.update(RADIUS.to_le_bytes());
        for (x, y, h) in [(4i32, 6i32, "a"), (5, 8, "b"), (6, 6, "c")] {
            expected.update(x.to_le_bytes());
            expected.update(y.to_le_bytes());
            expected.update(h.as_bytes());
        }
        assert_eq!(
            seeds::fingerprint(&source, 5, 7)?,
            format!("{:x}", expected.finalize())
        );
        Ok(())
    }
    #[test]
    fn full_fine_tile_reuses_verified_neighbors_and_skips_medium_grid() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        write(root, 17, 116000, 51200, |_, _| Some(10000))?;
        write(root, 15, 29000, 12800, |_, _| Some(2000))?;
        let (sources, _) = Sources::scan(root)?;
        let src = Arc::new(sources);
        let input = Input {
            x: 14500,
            y: 6400,
            sha: String::new(),
            grid_only: false,
            detail: Some(src.clone()),
        };
        let base = vec![10.; 65536];
        let first = src.read((17, 116000, 51200))?.unwrap();
        let result = audit(&input, &base, [0, 0, 1, 1], f64::INFINITY, |_| Ok(0.))?;
        assert_eq!((result.valid, result.max), (64, 100.));
        assert_eq!(src.cache.lock().unwrap().len(), 1);
        assert!(Arc::ptr_eq(
            &first,
            &src.read((17, 116000, 51200))?.unwrap()
        ));
        let hole = audit(&input, &base, [32, 0, 33, 1], f64::INFINITY, |_| Ok(0.))?;
        assert_eq!((hole.valid, hole.max), (4, 20.));
        assert_eq!(src.cache.lock().unwrap().len(), 2);
        Ok(())
    }
    #[test]
    fn priority_holes_and_horizontal_limit_cross_tile_edges() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        write(root, 17, 116000, 51200, |x, _| (x >= 248).then_some(10000))?;
        write(root, 17, 116001, 51200, |x, _| {
            Some(if x < 5 { 12000 } else { 15000 })
        })?;
        write(root, 15, 29000, 12800, |x, _| (x > 1).then_some(2000))?;
        let (sources, info) = Sources::scan(root)?;
        let mut inputs = [Input {
            x: 14500,
            y: 6400,
            sha: String::new(),
            grid_only: false,
            detail: Some(Arc::new(sources)),
        }];
        let input = &inputs[0];
        let base = vec![10.; 65536];
        let at = |x| audit(input, &base, [x, 0, x + 1, 1], f64::INFINITY, |_| Ok(0.));
        assert_eq!(at(0)?.max, 10.);
        assert_eq!(at(1)?.max, 20.);
        let a = at(31)?;
        assert_eq!((a.valid, a.max), (64, 100.));
        let tile = input
            .detail
            .as_ref()
            .unwrap()
            .tile((17, 116000, 51200))?
            .unwrap();
        assert_eq!(tile.samples[255], [100., 100., 120.]);
        let src = input.detail.as_ref().unwrap();
        let pinned = src.for_fit(input.x, input.y)?;
        src.cache.lock().unwrap().clear();
        assert!(Arc::ptr_eq(
            &tile,
            &pinned.tile((17, 116000, 51200))?.unwrap()
        ));
        assert!(pinned.tile((17, 116002, 51200))?.is_none());
        assert_eq!(residual(135.625, tile.samples[255]), FINEST_ERROR);
        assert!(residual(135.626, tile.samples[255]) > FINEST_ERROR);
        assert_eq!(residual(80., tile.samples[255]), -20.);
        assert_eq!(summit(input, &base)?.unwrap()[2], 150.);
        // 初期候補に含まれない画素の誤差も、確定前の全画素走査では拾う。
        let range = [33, 0, 34, 1];
        let model = |q: [f64; 2]| {
            let x = q[0] / STEP - 14500. * 256.;
            Ok(if x > 33.8 { 180. } else { 150. })
        };
        let preview = audit_samples(input, &base, range, f64::INFINITY, true, model)?;
        assert_eq!((preview.valid, preview.max), (1, 0.));
        let full = audit(input, &base, range, f64::INFINITY, model)?;
        assert_eq!((full.valid, full.max), (64, 30.));
        let job = json!({"identity":{"detail_root":root},"source_smoothing":{"detail":info},"settings":{"generation":{"z13_detail":info}}});
        let mut missing = job.clone();
        missing["identity"]["detail_root"] = Value::Null;
        assert!(attach(&missing, &mut inputs, None).is_err());
        attach(&job, &mut inputs, None)?;
        write(root, 15, 29000, 12800, |_, _| Some(0))?;
        assert!(attach(&job, &mut inputs, None).is_err());
        Ok(())
    }
    #[test]
    fn window_checks_only_inputs_and_their_png_halo() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        write(root, 17, 116000, 51200, |_, _| Some(100))?;
        write(root, 15, 28999, 12800, |_, _| Some(100))?;
        write(root, 17, 116009, 51200, |_, _| Some(100))?;
        let (sources, info) = Sources::scan(root)?;
        let db = Connection::open(root.join("inputs.sqlite3"))?;
        db.execute_batch("CREATE TABLE inputs(x,y,verified,state);INSERT INTO inputs VALUES(14500,6400,1,'cached');CREATE TABLE detail_index(id,data);")?;
        let data = sources.tile_index(&db)?;
        db.execute("INSERT INTO detail_index VALUES(1,?)", [&data])?;
        let job = json!({"identity":{"detail_root":root,"detail_index_sha256":natural_inventory::hash(&data)},"source_smoothing":{"detail":info},"settings":{"generation":{"z13_detail":info}}});
        let mut inputs = [Input {
            x: 14500,
            y: 6400,
            sha: String::new(),
            grid_only: false,
            detail: None,
        }];
        fs::remove_file(dir(root, 17).join("116009/51200.png"))?;
        attach(&job, &mut inputs, Some(root))?;
        assert_eq!(inputs[0].detail.as_ref().unwrap().hashes.len(), 2);
        assert!(attach(&job, &mut inputs, None).is_err());
        write(root, 17, 116008, 51200, |_, _| Some(100))?;
        assert!(attach(&job, &mut inputs, Some(root)).is_err());
        fs::remove_file(dir(root, 17).join("116008/51200.png"))?;
        fs::remove_file(dir(root, 15).join("28999/12800.png"))?;
        assert!(attach(&job, &mut inputs, Some(root)).is_err());
        write(root, 15, 28999, 12800, |_, _| Some(100))?;
        attach(&job, &mut inputs, Some(root))?;
        write(root, 17, 116000, 51200, |_, _| Some(200))?;
        assert!(attach(&job, &mut inputs, Some(root)).is_err());
        Ok(())
    }
    #[test]
    fn feather_only_changes_valid_pixels_near_holes() -> Result<()> {
        let mut grid = vec![100.; 64 * 64];
        grid[32 * 64 + 32] = f64::NAN;
        feather(&mut grid, 64, 1., |_, _| Ok(Some(50.)))?;
        let k = 32 * 64 + 32;
        assert!(grid[k].is_nan());
        assert!(grid[k + 1] > 50. && grid[k + 1] < 51.);
        assert!(grid[k + 10] > grid[k + 1] && grid[k + 10] < 100.);
        assert_eq!(grid[k + 21], 100.);
        assert_eq!(grid[k - 10], grid[k + 10]);
        Ok(())
    }
    #[test]
    fn merged_seed_tracks_neighbor_changes_and_runs_without_seed_sqlite() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let raw = root.join("raw");
        super::super::tests::fixture(&raw)?;
        let cache = root.join("smooth");
        crate::national_smoothing::prepare(&raw, &cache)?;
        let db = cache.join("smoothed-dem.work.sqlite3");
        let tiles = root.join("tiles.json");
        fs::write(&tiles, "[[14500,6400]]")?;
        let seeds = root.join("seeds");
        let files = || fs::read_dir(seeds.join("14500")).unwrap().count();
        write(root, 17, 116000, 51200, |x, y| {
            // 標高 0 m の DEM10B にない山。z12 で基準を戻すと 37.5 m を超える。
            let r = (x as f64 - 128.).hypot(y as f64 - 128.);
            Some((6400. * (-r * r / 3200.).exp()).round() as u32)
        })?;
        prepare_seed_tiles(root, &db, &tiles, &seeds)?;
        prepare_seed_tiles(root, &db, &tiles, &seeds)?;
        assert_eq!(files(), 1);
        // 西隣のデータが後から加わると、境界を含む初期点を再計算する。
        write(root, 15, 28999, 12800, |_, _| Some(0))?;
        prepare_seed_tiles(root, &db, &tiles, &seeds)?;
        assert_eq!(files(), 2);
        let fixed = root.join("fixed");
        crate::national_smoothing::prepare_generation(
            &raw,
            &db,
            None,
            Some(&seeds),
            &fixed,
            Some(root),
        )?;
        let job: Value = serde_json::from_slice(&fs::read(fixed.join("job.json"))?)?;
        assert!(job["identity"]["seed_database"].is_null());
        assert_eq!(job["settings"]["generation"]["seed_mode"], "merged-dem-v1");
        execute(&fixed, 131072, "run", vec![14500, 6400, 14504, 6402])?;
        execute(&fixed, 131072, "verify", vec![])?;
        assert_eq!(files(), 2);
        let work = Connection::open(fixed.join("work.sqlite3"))?;
        let h: i32 = work.query_row(
            "SELECT max(p.h) FROM active a JOIN points p ON a.id=p.id WHERE a.z=13 AND p.guard=2",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(h, 64 * 8);
        let max_error: f64 = work.query_row(
            "SELECT max(max(up,down)) FROM audit WHERE z=12",
            [],
            |row| row.get(0),
        )?;
        assert!(max_error <= 37.5);
        let mut distribution = Connection::open(root.join("merged.sqlite3"))?;
        yamamuki_data_sqlite::initialize(&distribution)?;
        yamamuki_terrain::import::import_shared(
            &mut distribution,
            &fixed.join("terrain-shared.sqlite3"),
            "merged",
        )?;
        for z in 6..=13 {
            let settings: String = distribution.query_row(
                "SELECT settings_json FROM terrain_levels WHERE z=?",
                [z],
                |r| r.get(0),
            )?;
            let settings: Value = serde_json::from_str(&settings)?;
            assert_eq!(
                settings["errorReference"],
                if z == 13 {
                    "multi-resolution-dem"
                } else {
                    "merged-grid-v1"
                }
            );
            assert_eq!(settings["horizontalToleranceMetres"].is_number(), z == 13);
        }
        Ok(())
    }
    #[test]
    fn national_generation_uses_detail_only_at_z13() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let raw = root.join("raw");
        super::super::tests::fixture(&raw)?;
        let window = vec![14500, 6400, 14504, 6402];
        execute(&raw, 131072, "run", window.clone())?;
        let seed_path = root.join("seed.sqlite3");
        let mut seed = Connection::open(&seed_path)?;
        yamamuki_data_sqlite::initialize(&seed)?;
        yamamuki_terrain::import::import_shared(
            &mut seed,
            &raw.join("terrain-shared.sqlite3"),
            "seed",
        )?;
        drop(seed);
        let cache = root.join("smooth");
        crate::national_smoothing::prepare(&raw, &cache)?;
        let fixed = root.join("fixed");
        write(root, 17, 116003, 51203, |x, y| {
            let r = (x as f64 - 125.).hypot(y as f64 - 130.);
            Some((2400. * (-r * r / 3200.).exp()).round() as u32)
        })?;
        // 最高点の保護だけでは再現できない離れた山も、誤差判定で追加する。
        write(root, 17, 116006, 51206, |x, y| {
            let r = (x as f64 - 125.).hypot(y as f64 - 130.);
            Some((2100. * (-r * r / 3200.).exp()).round() as u32)
        })?;
        crate::national_smoothing::prepare_fixed_with_detail(
            &raw,
            &cache.join("smoothed-dem.work.sqlite3"),
            &seed_path,
            &fixed,
            Some(root),
        )?;
        execute(&fixed, 131072, "run", window)?;
        execute(&fixed, 131072, "verify", vec![])?;
        let mut db = Connection::open(root.join("distribution.sqlite3"))?;
        yamamuki_data_sqlite::initialize(&db)?;
        yamamuki_terrain::import::import_shared(
            &mut db,
            &fixed.join("terrain-shared.sqlite3"),
            "detail",
        )?;
        for z in [12, 13] {
            let settings: String = db.query_row(
                "SELECT settings_json FROM terrain_levels WHERE z=?",
                [z],
                |row| row.get(0),
            )?;
            let settings: Value = serde_json::from_str(&settings)?;
            assert_eq!(
                settings["horizontalToleranceMetres"],
                if z == 13 { json!(5.) } else { Value::Null }
            );
        }
        let work = Connection::open(fixed.join("work.sqlite3"))?;
        // 窓の外に補間用の点もあるので、それぞれの山のタイル内で調べる。
        for (x, y, height) in [(116003, 51203, 24), (116006, 51206, 21)] {
            let side = STEP * 32. * 16.;
            let highest: i32 = work.query_row(
                "SELECT max(p.h) FROM active a JOIN points p ON a.id=p.id
                 WHERE a.z=13 AND p.x BETWEEN ?1 AND ?2 AND p.y BETWEEN ?3 AND ?4",
                params![
                    x as f64 * side,
                    (x + 1) as f64 * side,
                    y as f64 * side,
                    (y + 1) as f64 * side
                ],
                |r| r.get(0),
            )?;
            assert_eq!(highest, height * 8);
        }
        Ok(())
    }
}
