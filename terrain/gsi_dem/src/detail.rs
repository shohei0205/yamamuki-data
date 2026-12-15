//! 全国固定曲面の z13 用。標高 PNG は画素中心で扱い、欠損部だけ次の解像度へ戻す。
use super::*;
use std::sync::Mutex;
type Key = (u8, i32, i32);
const SIDE: usize = 256;
const BLEND: f64 = 20.;
const RADIUS: f64 = 5.0;

pub(crate) struct Sources {
    root: PathBuf,
    smoothed: Option<PathBuf>,
    hashes: HashMap<Key, [u8; 32]>,
    // 検査・削減のどのワーカーからも同じ境界を参照する。最大約 192 MiB。
    cache: Mutex<VecDeque<(Key, Arc<Grid>)>>,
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
                for (x, y, path) in files {
                    let hash: [u8; 32] = Sha256::digest(
                        fs::read(&path).with_context(|| path.display().to_string())?,
                    )
                    .into();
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
                hashes,
                cache: Mutex::default(),
            },
            info,
        ))
    }
    fn read(&self, key: Key) -> Result<Option<Vec<f64>>> {
        let Some(hash) = self.hashes.get(&key) else {
            return Ok(None);
        };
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
        Ok(Some(natural_inventory::decode(&data)?))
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
        let step = STEP / (1 << (z - 14)) as f64;
        let lat = (std::f64::consts::PI * (1. - 2. * (y as f64 + 0.5) / (1u32 << z) as f64))
            .sinh()
            .atan();
        let metres = step * lat.cos();
        let radius = ((RADIUS + BLEND) / metres).ceil() as usize + 1;
        ensure!(radius < SIDE, "横方向の探索半径がタイルを超えました");
        let width = SIDE + 2 * radius;
        let mut padded = vec![f64::NAN; width * width];
        // タイル内で探索を打ち切ると継ぎ目だけ補点されるため、隣の画素も読む。
        for dy in -1..=1 {
            for dx in -1..=1 {
                let Some(raw) = self.read((z, x + dx, y + dy))? else {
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
        }
        self.blend(key, &mut padded, radius, metres)?;
        let g = Arc::new(Grid::new(&padded, radius, metres));
        let mut cache = self.cache.lock().unwrap();
        if let Some((_, existing)) = cache.iter().find(|entry| entry.0 == key) {
            return Ok(Some(existing.clone()));
        }
        if cache.len() >= 128 {
            cache.pop_front();
        }
        cache.push_back((key, g.clone()));
        Ok(Some(g))
    }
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
        let samples = (0..SIDE * SIDE)
            .map(|i| {
                let k = i / SIDE * stride + i % SIDE;
                let h = padded[k + r * stride + r];
                if !h.is_finite() {
                    return [f64::NAN; 3];
                }
                let (mut lo, mut hi) = (h, h);
                for &d in &offsets {
                    let v = padded[k + d];
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
                [h, lo, hi]
            })
            .collect();
        Self { samples }
    }
}
pub(super) fn attach(job: &Value, inputs: &mut [Input]) -> Result<()> {
    let expected = &job["settings"]["generation"]["z13_detail"];
    ensure!(
        expected == &job["source_smoothing"]["detail"],
        "高精度DEMの設定が一致しません"
    );
    let Some(path) = job["identity"]["detail_root"].as_str() else {
        ensure!(expected.is_null(), "高精度DEMの場所がありません");
        return Ok(());
    };
    let (mut source, info) = Sources::scan(Path::new(path))?;
    ensure!(
        info == job["source_smoothing"]["detail"],
        "高精度DEMの構成が変わりました。新しい生成先を準備してください"
    );
    source.smoothed = job["identity"]["cache"].as_str().map(PathBuf::from);
    let source = Arc::new(source);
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
        let mut lower: HashMap<Key, Option<Vec<f64>>> = HashMap::new();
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
                                    Ok((data, _)) => Some(data),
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
    mut sample: impl FnMut([f64; 2], [f64; 3]) -> Result<bool>,
) -> Result<()> {
    let sources = input.detail.as_ref().context("詳細DEMがありません")?;
    for by in range[1] / 32..range[3].div_ceil(32) {
        for bx in range[0] / 32..range[2].div_ceil(32) {
            let fine = sources.tile((17, input.x * 8 + bx as i32, input.y * 8 + by as i32))?;
            let medium = sources.tile((
                15,
                input.x * 2 + (bx / 4) as i32,
                input.y * 2 + (by / 4) as i32,
            ))?;
            for y in range[1].max(by * 32)..range[3].min(by * 32 + 32) {
                for x in range[0].max(bx * 32)..range[2].min(bx * 32 + 32) {
                    let origin = [
                        (input.x as f64 * 256. + x as f64) * STEP,
                        (input.y as f64 * 256. + y as f64) * STEP,
                    ];
                    let mut covered = 0;
                    for j in 0..2 {
                        for i in 0..2 {
                            let mut count = 0;
                            if let Some(grid) = &fine {
                                let u = x % 32 * 8 + i * 4;
                                let v = y % 32 * 8 + j * 4;
                                for dy in 0..4 {
                                    for dx in 0..4 {
                                        let value = grid.samples[(v + dy) * 256 + u + dx];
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
                            if let Some(grid) = &medium {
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
    mut evaluate: impl FnMut([f64; 2]) -> Result<f64>,
) -> Result<Audit> {
    let mut a = Audit {
        valid: 0,
        up: 0.,
        down: 0.,
        max: 0.,
        candidate: None,
    };
    visit(input, base, range, |q, value| {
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
    visit(input, base, range, |q, value| {
        if affected(q) && residual(p.evaluate(q, &mut work)?, value).abs() > limit {
            violation = Some([q[0], q[1], value[0]]);
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(violation)
}
pub(super) fn summit(input: &Input, base: &[f64]) -> Result<Option<[f64; 3]>> {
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
        assert_eq!(residual(135.625, tile.samples[255]), FINEST_ERROR);
        assert!(residual(135.626, tile.samples[255]) > FINEST_ERROR);
        assert_eq!(residual(80., tile.samples[255]), -20.);
        assert_eq!(summit(input, &base)?.unwrap()[2], 150.);
        let job = json!({"identity":{"detail_root":root},"source_smoothing":{"detail":info},"settings":{"generation":{"z13_detail":info}}});
        let mut missing = job.clone();
        missing["identity"]["detail_root"] = Value::Null;
        assert!(attach(&missing, &mut inputs).is_err());
        attach(&job, &mut inputs)?;
        write(root, 15, 29000, 12800, |_, _| Some(0))?;
        assert!(attach(&job, &mut inputs).is_err());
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
