#[path = "natural_shared_reduction.rs"]
mod reduction;
#[path = "natural_saved_identity.rs"]
mod saved_identity;
#[path = "detail.rs"]
pub(crate) mod detail;
pub use detail::prepare_seed_tiles;
pub use reduction::{prepare_shape_reduction, resume_shape_reduction_copy};
#[path = "natural_shared_fit_cache.rs"]
mod fit_cache;
#[path = "natural_fixed_shape.rs"]
mod fixed_shape;
#[path = "natural_shared_prune.rs"]
mod parallel_prune;
use crate::{
    natural_codec, natural_inventory,
    natural_regional_surface::Work,
    natural_shared_store::{Patch, Store},
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
const WORLD: f64 = 40075016.68557849;
const STEP: f64 = WORLD / 4194304.;
// 設定・配布形式と同じ上下対称の許容誤差を使う。生成順だけを反転する。
const LEVELS: [(i64, f64); 8] = {
    let mut levels = [(0, 0.); 8];
    let mut i = 0;
    while i < 8 {
        let (z, error) = yamamuki_terrain::sqlite::LEVELS[7 - i];
        levels[i] = (z as i64, error);
        i += 1;
    }
    levels
};
const FINEST_ERROR: f64 = LEVELS[0].1;
const PROFILE: &str = "sibson-shared-no-lpf-z6-z13-symmetric-v2";
const FIXED_PROFILE: &str = "local-hermite-smoothed-z6-z13-lod-v3";
fn fully_inside(key: (u32, u32, u32), window: &[u32]) -> bool {
    if window.is_empty() {
        return true;
    }
    if key.0 > 14 {
        return false;
    }
    let width = 1u32 << (14 - key.0);
    key.1 * width >= window[0]
        && (key.1 + 1) * width <= window[2]
        && key.2 * width >= window[1]
        && (key.2 + 1) * width <= window[3]
}

fn fixed_job(job: &Value) -> bool {
    job["settings"]["profile"] == FIXED_PROFILE
}

#[derive(Clone)]
struct Input {
    // 合成標高の読み出し元は共通。粗いレベルだけ z14 の代表格子で検証する。
    grid_only: bool,
    detail: Option<Arc<detail::Sources>>,
    x: i32,
    y: i32,
    sha: String,
}
impl Input {
    fn native_detail(&self) -> bool {
        !self.grid_only && self.detail.is_some()
    }
}
fn use_coarse_reference(job: &Value, inputs: &mut [Input], dem: &mut Dem) {
    if job["source_smoothing"]["coarseReference"] == "merged-grid-v1" {
        for input in inputs {
            input.grid_only = true;
        }
    } else {
        // 既存の作業領域は生成時に記録した基準を維持する。
        dem.cache.clear();
        dem.order.clear();
        for input in inputs {
            input.detail = None;
        }
    }
}
static DEM_CACHE_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DEM_CACHE_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DEM_READ_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
// 既定は約2GiB。地域生成では全入力を収められるよう約4GiBまで明示設定できる。
// プロセス全体の常駐8GiB・private10GiBの実測制限は別に維持する。
fn configured_dem_cache_limit(value: Option<&str>) -> usize {
    value
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(4096)
        .clamp(128, 8192)
}
fn dem_cache_limit() -> usize {
    configured_dem_cache_limit(std::env::var("TERRAIN_DEM_CACHE_TILES").ok().as_deref())
}
fn dem_profile() -> Value {
    use std::sync::atomic::Ordering::Relaxed;
    json!({"hits":DEM_CACHE_HITS.load(Relaxed),"misses":DEM_CACHE_MISSES.load(Relaxed),"read_decode_seconds":DEM_READ_NS.load(Relaxed) as f64/1e9,"tile_limit":dem_cache_limit()})
}
struct Dem {
    root: PathBuf,
    cache: HashMap<(i32, i32), Arc<Vec<f64>>>,
    order: VecDeque<(i32, i32)>,
}
impl Dem {
    // 一括要求で再利用したタイルを後ろへ移し、新規読み込み時の追い出しから守る。
    // キュー全体を一度だけ走査するため、タイルごとの線形検索は不要。
    fn touch_cached(&mut self, inputs: &[Input]) {
        let mut touched = std::collections::HashSet::new();
        let keys = inputs
            .iter()
            .map(|i| (i.x, i.y))
            .filter(|key| self.cache.contains_key(key) && touched.insert(*key))
            .collect::<Vec<_>>();
        self.order.retain(|key| !touched.contains(key));
        self.order.extend(keys);
    }
    fn insert_cached(&mut self, key: (i32, i32), a: Arc<Vec<f64>>, limit: usize) {
        if self.cache.contains_key(&key) {
            return;
        }
        while self.cache.len() >= limit {
            if let Some(old) = self.order.pop_front() {
                self.cache.remove(&old);
            } else {
                break;
            }
        }
        self.cache.insert(key, a);
        self.order.push_back(key);
    }
    // 全レーンの不足PNGを一回の並列読み込みへ集約し、重なる画素配列は共有する。
    fn read_groups(&mut self, groups: &[Vec<Input>]) -> Result<Vec<Vec<(Input, Arc<Vec<f64>>)>>> {
        let mut unique = BTreeMap::new();
        for i in groups.iter().flatten() {
            if let Some(old) = unique.insert((i.x, i.y), i.clone()) {
                ensure!(
                    old.sha == i.sha,
                    "同じDEM座標に異なる原本ハッシュがあります"
                );
            }
        }
        let requested = unique.into_values().collect::<Vec<_>>();
        let arrays = self.read_many(&requested)?;
        let loaded = requested
            .iter()
            .zip(arrays)
            .map(|(i, a)| ((i.x, i.y), a))
            .collect::<HashMap<_, _>>();
        Ok(groups
            .iter()
            .map(|g| {
                g.iter()
                    .map(|i| (i.clone(), loaded[&(i.x, i.y)].clone()))
                    .collect()
            })
            .collect())
    }
    fn read_many(&mut self, inputs: &[Input]) -> Result<Vec<Arc<Vec<f64>>>> {
        let mut result = vec![None; inputs.len()];
        let mut missing = Vec::new();
        for (k, i) in inputs.iter().enumerate() {
            if let Some(a) = self.cache.get(&(i.x, i.y)) {
                DEM_CACHE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                result[k] = Some(a.clone());
            } else {
                missing.push((k, i.clone()));
            }
        }
        self.touch_cached(inputs);
        let root = self.root.clone();
        // 原本の種類は一括要求につき一度だけ確認する。
        let sqlite = root.is_file();
        let loaded = missing
            .into_par_iter()
            .map(|(k, i)| -> Result<_> {
                let mut reader = Dem {
                    root: root.clone(),
                    cache: HashMap::new(),
                    order: VecDeque::new(),
                };
                let a = reader.read_uncached(&i, sqlite)?;
                Ok((k, i, a))
            })
            .collect::<Result<Vec<_>>>()?;
        let limit = dem_cache_limit();
        for (k, i, a) in loaded {
            let key = (i.x, i.y);
            self.insert_cached(key, a.clone(), limit);
            result[k] = Some(a);
        }
        Ok(result.into_iter().map(Option::unwrap).collect())
    }
    fn read(&mut self, i: &Input) -> Result<Arc<Vec<f64>>> {
        let key = (i.x, i.y);
        if let Some(v) = self.cache.get(&key) {
            DEM_CACHE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(v.clone());
        }
        self.read_uncached(i, self.root.is_file())
    }
    fn read_uncached(&mut self, i: &Input, sqlite: bool) -> Result<Arc<Vec<f64>>> {
        let key = (i.x, i.y);
        DEM_CACHE_MISSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let read_started = Instant::now();
        if sqlite {
            let base = crate::national_smoothing::read_tile(&self.root, i.x, i.y)?.0;
            let a = Arc::new(if i.detail.as_ref().is_some_and(|src| src.seeds.is_some()) {
                detail::merged(i, &base)?.heights
            } else {
                base
            });
            self.insert_cached(key, a.clone(), dem_cache_limit());
            DEM_READ_NS.fetch_add(
                read_started.elapsed().as_nanos() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
            return Ok(a);
        }
        let path = self
            .root
            .join("14")
            .join(i.x.to_string())
            .join(format!("{}.png", i.y));
        let bytes = fs::read(&path).with_context(|| format!("PNG読込 {}", path.display()))?;
        ensure!(
            natural_inventory::hash(&bytes) == i.sha,
            "固定済みPNGが変更されました"
        );
        let a = Arc::new(natural_inventory::decode(&bytes)?);
        DEM_READ_NS.fetch_add(
            read_started.elapsed().as_nanos() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        self.insert_cached(key, a.clone(), dem_cache_limit());
        Ok(a)
    }
}
fn rect(i: &Input) -> [f64; 4] {
    let side = WORLD / 16384.;
    [
        i.x as f64 * side,
        i.y as f64 * side,
        (i.x + 1) as f64 * side,
        (i.y + 1) as f64 * side,
    ]
}
fn quant(q: [f64; 3]) -> Result<[i32; 3]> {
    let a = [
        (q[0] * 16. + 0.5).floor(),
        (q[1] * 16. + 0.5).floor(),
        (q[2] * 8. + 0.5).floor(),
    ];
    ensure!(
        a.iter()
            .all(|&v| v >= i32::MIN as f64 && v <= i32::MAX as f64),
        "整数座標が範囲外"
    );
    Ok(a.map(|v| v as i32))
}
fn score(delta: f64) -> f64 {
    delta.abs()
}
#[derive(Clone)]
struct InputBox {
    index: usize,
    bounds: rstar::AABB<[f64; 2]>,
}
impl rstar::RTreeObject for InputBox {
    type Envelope = rstar::AABB<[f64; 2]>;
    fn envelope(&self) -> Self::Envelope {
        self.bounds
    }
}
impl rstar::PointDistance for InputBox {
    fn distance_2(&self, p: &[f64; 2]) -> f64 {
        let lo = self.bounds.lower();
        let hi = self.bounds.upper();
        let x = p[0].clamp(lo[0], hi[0]);
        let y = p[1].clamp(lo[1], hi[1]);
        (p[0] - x).powi(2) + (p[1] - y).powi(2)
    }
}
fn input_index(inputs: &[Input]) -> rstar::RTree<InputBox> {
    rstar::RTree::bulk_load(
        inputs
            .iter()
            .enumerate()
            .map(|(index, i)| {
                let b = rect(i);
                InputBox {
                    index,
                    bounds: rstar::AABB::from_corners([b[0], b[1]], [b[2], b[3]]),
                }
            })
            .collect(),
    )
}
fn affected_inputs(inputs: &[Input], index: &rstar::RTree<InputBox>, b: [f64; 4]) -> Vec<Input> {
    let envelope = rstar::AABB::from_corners([b[0], b[1]], [b[2], b[3]]);
    let mut ids = index
        .locate_in_envelope_intersecting(&envelope)
        .map(|v| v.index)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids.into_iter().map(|i| inputs[i].clone()).collect()
}
fn nearest_fine(s: &Store, z: i64, q: [f64; 2]) -> Result<Option<i64>> {
    let max_radius = q[0].abs() + q[1].abs() + WORLD * 2.;
    let mut radius = STEP * 2.;
    let mut st=s.db.prepare("SELECT p.id,((p.x-?7)*(p.x-?7)+(p.y-?8)*(p.y-?8))/256. FROM point_index i CROSS JOIN points p ON p.id=i.id CROSS JOIN active a ON a.id=p.id AND a.z=?1 WHERE i.x1>=?3 AND i.y1>=?4 AND i.x0<=?5 AND i.y0<=?6 AND p.guard<>1 AND NOT EXISTS(SELECT 1 FROM active b WHERE b.z=?2 AND b.id=p.id) ORDER BY 2,p.id LIMIT 1")?;
    loop {
        let found = st
            .query_row(
                params![
                    z + 1,
                    z,
                    (q[0] - radius) * 16.,
                    (q[1] - radius) * 16.,
                    (q[0] + radius) * 16.,
                    (q[1] + radius) * 16.,
                    q[0] * 16.,
                    q[1] * 16.
                ],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)),
            )
            .optional()?;
        if let Some((id, distance)) = found {
            if distance.sqrt() <= radius {
                return Ok(Some(id));
            }
        }
        if radius >= max_radius {
            return Ok(None);
        }
        radius = (radius * 2.).min(max_radius);
    }
}
fn state(s: &Store, k: &str) -> Result<Option<Value>> {
    Ok(s.db
        .query_row(
            "SELECT details FROM stages WHERE name=? AND state='done'",
            [k],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|v| serde_json::from_str(&v))
        .transpose()?)
}
fn done(s: &Store, k: &str, v: Value) -> Result<()> {
    s.db.execute(
        "INSERT OR REPLACE INTO stages VALUES(?,'done',?)",
        params![k, v.to_string()],
    )?;
    Ok(())
}
thread_local! {
    static SHAPE_PROGRESS: std::cell::Cell<Option<(i64,u64)>> = const { std::cell::Cell::new(None) };
}
struct ShapeProgress(Option<(i64, u64)>);
impl ShapeProgress {
    fn enter(z: i64, pass: u64) -> Self {
        Self(SHAPE_PROGRESS.with(|state| state.replace(Some((z, pass)))))
    }
}
impl Drop for ShapeProgress {
    fn drop(&mut self) {
        SHAPE_PROGRESS.with(|state| state.set(self.0));
    }
}
fn annotate_progress(v: &mut Value) {
    SHAPE_PROGRESS.with(|state| {
        if let Some((z, pass)) = state.get() {
            if v["z"].as_i64() == Some(z) {
                v["phase"] = json!("fixed-shape");
                v["shape_pass"] = json!(pass);
            }
        }
    });
}
fn progress(root: &Path, mut v: Value) -> Result<()> {
    ensure!(
        !root.join("stop-requested").exists(),
        "停止要求を受けました。保存済み点・削減候補から再開できます"
    );
    #[cfg(not(test))]
    crate::natural_shared_resources::check(
        root,
        crate::natural_shared_resources::MIN_FREE_DISK_BYTES,
    )?;
    annotate_progress(&mut v);
    v["resources"] = crate::natural_shared_resources::report();
    natural_inventory::progress(root, v)
}
fn initialize(root: &Path, limit: usize, window: &[u32]) -> Result<(Store, Value, Vec<Input>)> {
    initialize_internal(root, limit, window, false)
}
fn initialize_internal(
    root: &Path,
    limit: usize,
    window: &[u32],
    allow_benchmark: bool,
) -> Result<(Store, Value, Vec<Input>)> {
    let job: Value = serde_json::from_slice(&fs::read(root.join("job.json"))?)?;
    ensure!(
        job["format"] == "national-shared-prepared-v1" && job["inputs_verified"] == true,
        "入力の全件検証が必要です"
    );
    let config = &job["settings"];
    ensure!(
        (config["profile"] == PROFILE || config["profile"] == FIXED_PROFILE)
            && config["generation"]["lpf"] == false,
        "旧設定との混在です"
    );
    ensure!(
        window.is_empty()
            || window.len() == 4
                && window[0] < window[2]
                && window[1] < window[3]
                && window[2] <= 16384
                && window[3] <= 16384,
        "z14窓は左上・右下の半開区間です"
    );
    let configured = config["levels"].as_array().context("品質表がありません")?;
    ensure!(configured.len() == 8, "品質数が違います");
    for &(z, e) in &LEVELS {
        let level = configured
            .iter()
            .find(|v| v["z"].as_i64() == Some(z))
            .context("品質が不足")?;
        ensure!(
            level["error_down_m"].as_f64() == Some(e)
                && level["error_up_m"].as_f64() == Some(e)
                && level["anchor"].as_bool() == Some([6, 9, 12].contains(&z)),
            "品質表がエンジンと不一致 z{z}"
        );
    }
    ensure!(
        config["codec"]["integer_profile"] == "rice-hybrid-v1"
            && config["codec"]["xy_step_m"] == 0.0625
            && config["codec"]["z_step_m"] == 0.125
            && config["codec"]["outer_zlib"] == false,
        "整数形式がエンジンと不一致"
    );
    let s = Store::open(&root.join("work.sqlite3"), limit)?;
    ensure!(
        allow_benchmark
            || s.db
                .query_row(
                    "SELECT value FROM meta WHERE key='benchmark_only'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .optional()?
                .is_none(),
        "性能試験用DBを全国本番へ流用できません"
    );
    if fixed_job(&job) {
        ensure!(
            config["generation"]["slope_mode"] == "local-hermite-v1"
                && config["generation"]["error_evaluation_multiplier"] == 1,
            "固定係数1の設定が不正です"
        );
        s.db.execute("INSERT OR REPLACE INTO meta VALUES('fixed-slope','1')", [])?;
        if config["generation"]["lod_feature_policy"]["broadShapeAnchor"]["coarseRetention"]
            == "quality-tests-only"
        {
            s.db.execute(
                "INSERT OR REPLACE INTO meta VALUES('removable-shape-anchors-v1','true')",
                [],
            )?;
        }
    }
    let identity = json!({"generation":job["generation_id"],"window":window,"algorithm":if fixed_job(&job){"shared-fixed-hermite-smoothed-v1"}else{"shared-certified-symmetric-v2"}});
    if let Some(old) =
        s.db.query_row("SELECT value FROM meta WHERE key='identity'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    {
        ensure!(
            serde_json::from_str::<Value>(&old)? == identity,
            "異なる作業範囲・世代では再開できません"
        );
    } else {
        s.db.execute(
            "INSERT INTO meta VALUES('identity',?)",
            [identity.to_string()],
        )?;
    }
    let c = Connection::open_with_flags(
        root.join("inputs.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut st = c.prepare(
        "SELECT x,y,sha256 FROM inputs WHERE state='cached' AND verified=1 ORDER BY y,x",
    )?;
    let inputs = st
        .query_map([], |r| {
            Ok(Input {
                grid_only: false,
                detail: None,
                x: r.get(0)?,
                y: r.get(1)?,
                sha: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|i| {
            window.is_empty()
                || i.x >= window[0] as i32
                    && i.x < (window[2] as i32)
                    && i.y >= window[1] as i32
                    && i.y < (window[3] as i32)
        })
        .collect::<Vec<_>>();
    ensure!(!inputs.is_empty(), "有効な入力候補がありません");
    if state(&s, "guards")?.is_none() {
        for p in [
            [0., 0., 0.],
            [WORLD, 0., 0.],
            [WORLD, WORLD, 0.],
            [0., WORLD, 0.],
        ] {
            s.insert(13, quant(p)?, true)?;
        }
        done(&s, "guards", json!({"count":4}))?;
    }
    Ok((s, job, inputs))
}
struct Audit {
    max: f64,
    up: f64,
    down: f64,
    valid: u64,
    candidate: Option<[i32; 3]>,
}
fn audit_patch(p: &Patch, i: &Input, raster: &[f64]) -> Result<Audit> {
    let blocks = (0..16)
        .into_par_iter()
        .map(|k| audit_region(p, i, raster, [0, k * 16, 256, (k + 1) * 16]))
        .collect::<Result<Vec<_>>>()?;
    let mut out = Audit {
        max: 0.,
        up: 0.,
        down: 0.,
        valid: 0,
        candidate: None,
    };
    for a in blocks {
        out.valid += a.valid;
        out.up = out.up.max(a.up);
        out.down = out.down.max(a.down);
        if a.max > out.max {
            out.max = a.max;
            out.candidate = a.candidate;
        }
    }
    Ok(out)
}
fn audit_region(p: &Patch, i: &Input, raster: &[f64], range: [usize; 4]) -> Result<Audit> {
    audit_region_until(p, i, raster, range, f64::INFINITY)
}
fn audit_region_until(
    p: &Patch,
    i: &Input,
    raster: &[f64],
    range: [usize; 4],
    limit: f64,
) -> Result<Audit> {
    if i.native_detail() {
        let mut work = Work::at_face(p.hint_face);
        return detail::audit(i, raster, range, limit, |q| p.evaluate(q, &mut work));
    }
    let mut w = Work::at_face(p.hint_face);
    let mut a = Audit {
        max: 0.,
        up: 0.,
        down: 0.,
        valid: 0,
        candidate: None,
    };
    for y in range[1]..range[3] {
        for x in range[0]..range[2] {
            let index = y * 256 + x;
            let h = raster[index];
            if !h.is_finite() {
                continue;
            }
            let q = [
                (i.x as f64 * 256. + (index % 256) as f64 + 0.5) * STEP,
                (i.y as f64 * 256. + (index / 256) as f64 + 0.5) * STEP,
            ];
            let delta = p.evaluate(q, &mut w)? - h;
            a.valid += 1;
            a.up = a.up.max(delta);
            a.down = a.down.max(-delta);
            let v = score(delta);
            if v > a.max {
                a.max = v;
                a.candidate = Some(quant([q[0], q[1], h])?);
            }
            if a.max > limit {
                return Ok(a);
            }
        }
    }
    Ok(a)
}
fn region_bound(
    p: &Patch,
    i: &Input,
    raster: &[f64],
    range: [usize; 4],
) -> Result<Option<(f64, u64)>> {
    let mut count = 0u64;
    let samples = (range[1]..range[3])
        .flat_map(|y| (range[0]..range[2]).map(move |x| (x, y)))
        .filter_map(|(x, y)| {
            let h = raster[y * 256 + x];
            h.is_finite().then_some((
                [
                    (i.x as f64 * 256. + x as f64 + 0.5) * STEP - p.origin[0],
                    (i.y as f64 * 256. + y as f64 + 0.5) * STEP - p.origin[1],
                ],
                h,
            ))
        });
    for y in range[1]..range[3] {
        for x in range[0]..range[2] {
            count += u64::from(raster[y * 256 + x].is_finite());
        }
    }
    if count == 0 {
        return Ok(None);
    }
    let b = p.local_rect([
        (i.x as f64 * 256. + range[0] as f64) * STEP,
        (i.y as f64 * 256. + range[1] as f64) * STEP,
        (i.x as f64 * 256. + range[2] as f64) * STEP,
        (i.y as f64 * 256. + range[3] as f64) * STEP,
    ]);
    let [up, down] = p.model.affine_error_bounds_from(b, samples, p.hint_face)?;
    Ok(Some((up.max(down), count)))
}
fn audit_fit_region(p: &Patch, i: &Input, raster: &[f64], range: [usize; 4]) -> Result<Audit> {
    if i.native_detail() {
        return audit_region(p, i, raster, range);
    }
    match region_bound(p, i, raster, range)? {
        None => Ok(Audit {
            max: 0.,
            up: 0.,
            down: 0.,
            valid: 0,
            candidate: None,
        }),
        Some((bound, count)) if bound <= FINEST_ERROR => Ok(Audit {
            max: bound,
            up: bound,
            down: bound,
            valid: count,
            candidate: None,
        }),
        _ => audit_region(p, i, raster, range),
    }
}
fn region_within_error(
    p: &Patch,
    i: &Input,
    raster: &[f64],
    range: [usize; 4],
    error: f64,
) -> Result<Option<[f64; 3]>> {
    if i.native_detail() {
        return detail::witness(p, i, raster, range, error, |_| true);
    }
    for y in (range[1]..range[3]).step_by(16) {
        for x in (range[0]..range[2]).step_by(16) {
            let r = [x, y, (x + 16).min(range[2]), (y + 16).min(range[3])];
            if region_bound(p, i, raster, r)?.is_none_or(|(b, _)| b <= error) {
                continue;
            }
            let a = audit_region_until(p, i, raster, r, error)?;
            if a.max > error {
                let q = a.candidate.context("反例画素がありません")?;
                let gx = (q[0] as f64 / 16. / STEP - 0.5).round() as i32;
                let gy = (q[1] as f64 / 16. / STEP - 0.5).round() as i32;
                let h = raster[(gy.rem_euclid(256) * 256 + gx.rem_euclid(256)) as usize];
                return Ok(Some([
                    (gx as f64 + 0.5) * STEP,
                    (gy as f64 + 0.5) * STEP,
                    h,
                ]));
            }
        }
    }
    Ok(None)
}
fn remember_witness(points: &mut Vec<[f64; 3]>, p: [f64; 3]) {
    // z15、z17 の画素は周囲の標高範囲で判定する。中心の標高だけを
    // 再利用すると削除できる点まで残るため、z14 の画素中心だけ覚える。
    if p[..2].iter().any(|v| ((v / STEP).fract() - 0.5).abs() > 1e-7) {
        return;
    }
    if points.len() >= 64 {
        points.remove(0);
    }
    points.push(p);
}
fn audit_all(
    s: &Store,
    z: i64,
    error: f64,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
    save: bool,
) -> Result<(bool, f64, u64)> {
    audit_all_policy(s, z, error, inputs, dem, root, save, !save)
}
fn audit_all_policy(
    s: &Store,
    z: i64,
    error: f64,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
    save: bool,
    stop_on_error: bool,
) -> Result<(bool, f64, u64)> {
    let audit_signature = fit_cache::Verified::signature(s, inputs, "audit-values:v1")?;
    let signature_key = format!("audit-signature-{z}");
    let old_signature =
        s.db.query_row(
            "SELECT value FROM meta WHERE key=?",
            [&signature_key],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if old_signature.as_deref() != Some(&audit_signature) {
        let tx = s.db.unchecked_transaction()?;
        tx.execute("DELETE FROM audit WHERE z=?", [z])?;
        tx.execute(
            "INSERT OR REPLACE INTO meta VALUES(?,?)",
            params![signature_key, audit_signature],
        )?;
        tx.commit()?;
    }
    let mut reused_proofs = fit_cache::Verified::load_shared(s, z, inputs, "error:symmetric:v1")?;
    let error_limit = LEVELS
        .iter()
        .find(|v| v.0 == z)
        .context("監査品質がありません")?
        .1;
    let epoch = s.epoch(z)?;
    let mut good = true;
    let mut maximum = 0f64;
    let mut valid = 0u64;
    let mut reused = 0usize;
    let workers = rayon::current_num_threads().clamp(1, 10);
    let started = Instant::now();
    let mut prepare_seconds = 0.;
    let mut evaluate_seconds = 0.;
    let mut save_seconds = 0.;
    for (batch, group) in inputs.chunks(workers).enumerate() {
        let start = batch * workers;
        let phase = Instant::now();
        ensure!(
            !root.join("stop-requested").exists(),
            "監査を停止。保存済みの同世代監査は再利用できます"
        );
        let rasters = dem.read_many(group)?;
        let cached = {
            let mut stmt = s.db.prepare_cached(
                "SELECT valid,up,down,epoch FROM audit WHERE z=? AND x=? AND y=?",
            )?;
            group
                .iter()
                .enumerate()
                .map(|(k, i)| {
                    let row = stmt
                        .query_row(params![z, i.x, i.y], |r| {
                            Ok((
                                r.get::<_, u64>(0)?,
                                r.get::<_, f64>(1)?,
                                r.get::<_, f64>(2)?,
                                r.get::<_, i64>(3)?,
                            ))
                        })
                        .optional()?;
                    Ok(row.and_then(|(valid, up, down, old)| {
                        (old == epoch || (error == error_limit && reused_proofs.has(start + k)))
                            .then_some((valid, up, down))
                    }))
                })
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let missing = cached
            .iter()
            .enumerate()
            .filter_map(|(k, v)| v.is_none().then_some(k))
            .collect::<Vec<_>>();
        let patches = s.patches(
            z,
            &missing.iter().map(|&k| rect(&group[k])).collect::<Vec<_>>(),
        )?;
        prepare_seconds += phase.elapsed().as_secs_f64();
        let phase = Instant::now();
        let computed = missing
            .into_par_iter()
            .zip(patches.into_par_iter())
            .map(|(k, p)| Ok((k, audit_patch(&p, &group[k], &rasters[k])?)))
            .collect::<Result<Vec<_>>>()?;
        evaluate_seconds += phase.elapsed().as_secs_f64();
        ensure!(s.epoch(z)? == epoch, "監査中に点集合が変わりました");
        let mut results = cached
            .iter()
            .map(|v| {
                v.map(|(valid, up, down)| Audit {
                    max: up.max(down),
                    up,
                    down,
                    valid,
                    candidate: None,
                })
            })
            .collect::<Vec<_>>();
        for (k, a) in computed {
            results[k] = Some(a);
        }
        let phase = Instant::now();
        if save {
            let tx = s.db.unchecked_transaction()?;
            {
                let mut stmt =
                    tx.prepare_cached("INSERT OR REPLACE INTO audit VALUES(?,?,?,?,?,?,?)")?;
                for (k, i) in group.iter().enumerate() {
                    if cached[k].is_none() {
                        let a = results[k].as_ref().context("監査結果なし")?;
                        stmt.execute(params![z, i.x, i.y, epoch, a.valid, a.up, a.down])?;
                    }
                }
            }
            tx.commit()?;
        }
        save_seconds += phase.elapsed().as_secs_f64();
        for (k, a) in results.into_iter().enumerate() {
            let a = a.context("監査結果なし")?;
            maximum = maximum.max(a.max);
            valid += a.valid;
            reused += usize::from(cached[k].is_some());
            good &= a.max <= error + 1e-8;
            if save && error == error_limit && a.max <= error + 1e-8 {
                reused_proofs.mark(&group[k]);
            }
            if stop_on_error && !good {
                if save {
                    reused_proofs.save_shared(s)?;
                }
                progress(
                    root,
                    json!({"stage":"audit","z":z,"done":start+k+1,"total":inputs.len(),"maximum_directional_error":maximum,"valid_pixels":valid,"reused_inputs":reused,"fresh_inputs":start+k+1-reused,"early_failure":true,"workers":workers,"complete":false}),
                )?;
                return Ok((false, maximum, valid));
            }
        }
        if save && batch % 32 == 0 {
            reused_proofs.save_shared(s)?;
        }
        if batch % 4 == 0 || start + group.len() == inputs.len() {
            progress(
                root,
                json!({"stage":"audit","z":z,"done":start+group.len(),"total":inputs.len(),"maximum_directional_error":maximum,"valid_pixels":valid,"reused_inputs":reused,"fresh_inputs":start+group.len()-reused,"workers":workers,"profile":{"prepare_seconds":prepare_seconds,"evaluate_seconds":evaluate_seconds,"save_seconds":save_seconds,"elapsed_seconds":started.elapsed().as_secs_f64()},"complete":false}),
            )?;
        }
    }
    if save {
        reused_proofs.save_shared(s)?;
    }
    Ok((good, maximum, valid))
}
#[cfg(test)]
fn audit_all_serial_reference(
    s: &Store,
    z: i64,
    error: f64,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
    save: bool,
) -> Result<(bool, f64, u64)> {
    let mut good = true;
    let mut maximum = 0f64;
    let mut valid = 0;
    let mut reused = 0u64;
    let epoch = s.epoch(z)?;
    for (n, i) in inputs.iter().enumerate() {
        // 元PNGの検証は省略しない。同じ点集合の世代で計測済みなら数値だけ再利用する。
        let r = dem.read(i)?;
        let cached =
            s.db.query_row(
                "SELECT valid,up,down FROM audit WHERE z=? AND x=? AND y=? AND epoch=?",
                params![z, i.x, i.y, epoch],
                |r| {
                    Ok((
                        r.get::<_, u64>(0)?,
                        r.get::<_, f64>(1)?,
                        r.get::<_, f64>(2)?,
                    ))
                },
            )
            .optional()?;
        let a = if let Some((valid, up, down)) = cached {
            reused += 1;
            Audit {
                max: up.max(down),
                up,
                down,
                valid,
                candidate: None,
            }
        } else {
            let p = s.patch(z, rect(i))?;
            audit_patch(&p, i, &r)?
        };
        maximum = maximum.max(a.max);
        valid += a.valid;
        good &= a.max <= error + 1e-8;
        if save && cached.is_none() {
            s.db.execute(
                "INSERT OR REPLACE INTO audit VALUES(?,?,?,?,?,?,?)",
                params![z, i.x, i.y, epoch, a.valid, a.up, a.down],
            )?;
        }
        if n % 32 == 0 || n + 1 == inputs.len() {
            progress(
                root,
                json!({"stage":"audit","z":z,"done":n+1,"total":inputs.len(),"maximum_directional_error":maximum,"valid_pixels":valid,"reused_inputs":reused,"fresh_inputs":n+1-reused as usize,"complete":false}),
            )?;
        }
        if !save && !good {
            return Ok((false, maximum, valid));
        }
    }
    Ok((good, maximum, valid))
}
fn audit_affected_cached(
    s: &Store,
    z: i64,
    error: f64,
    inputs: &[Input],
    dem: &mut Dem,
    influence: [f64; 4],
    cached: Option<&Patch>,
    mut witnesses: Option<&mut Vec<[f64; 3]>>,
) -> Result<bool> {
    for input in inputs {
        let range = [
            ((influence[0] / STEP - input.x as f64 * 256. - 1.)
                .floor()
                .clamp(0., 256.)) as usize,
            ((influence[1] / STEP - input.y as f64 * 256. - 1.)
                .floor()
                .clamp(0., 256.)) as usize,
            ((influence[2] / STEP - input.x as f64 * 256. + 1.)
                .ceil()
                .clamp(0., 256.)) as usize,
            ((influence[3] / STEP - input.y as f64 * 256. + 1.)
                .ceil()
                .clamp(0., 256.)) as usize,
        ];
        if range[0] >= range[2] || range[1] >= range[3] {
            continue;
        }
        let b = [
            (input.x as f64 * 256. + range[0] as f64) * STEP,
            (input.y as f64 * 256. + range[1] as f64) * STEP,
            (input.x as f64 * 256. + range[2] as f64) * STEP,
            (input.y as f64 * 256. + range[3] as f64) * STEP,
        ];
        let local;
        let p = if let Some(p) = cached.filter(|p| {
            p.epoch == s.epoch(z).unwrap_or(-1)
                && b[0] >= p.certified_bounds[0]
                && b[1] >= p.certified_bounds[1]
                && b[2] <= p.certified_bounds[2]
                && b[3] <= p.certified_bounds[3]
        }) {
            p
        } else {
            local = s.patch(z, b)?;
            &local
        };
        let raster = dem.read(input)?;
        if let Some(q) = region_within_error(p, input, &raster, range, error + 1e-8)? {
            if let Some(w) = witnesses.as_mut() {
                remember_witness(w, q);
            }
            return Ok(false);
        }
    }
    Ok(true)
}
/// 未生成地域の巨大な空円を避ける初期点。各PNGの実在する最高点を一つ置く。
/// 初期点は固定せず、通常の誤差条件による削減対象とする。
fn seed_fixed_features(s: &Store, inputs: &[Input], dem: &mut Dem, root: &Path) -> Result<()> {
    let stage = "seed-fixed-features-lod-v2";
    if state(s, stage)?.is_some() {
        return Ok(());
    }
    let lookup = inputs
        .iter()
        .map(|i| ((i.x, i.y), i))
        .collect::<HashMap<_, _>>();
    let cursor =
        s.db.query_row(
            "SELECT value FROM meta WHERE key='seed-feature-lod-cursor'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|v| v.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    for (n, input) in inputs.iter().enumerate().skip(cursor) {
        let (_, mask) = crate::national_smoothing::read_tile(&dem.root, input.x, input.y)?;
        let center = dem.read(input)?;
        let mut neighbors = HashMap::new();
        for dy in -1..=1 {
            for dx in -1..=1 {
                if let Some(i) = lookup.get(&(input.x + dx, input.y + dy)) {
                    neighbors.insert((dx, dy), dem.read(i)?);
                }
            }
        }
        let field = crate::natural_lod_policy::Field::new(&neighbors);
        let get = |x: i32, y: i32| -> Option<f64> {
            neighbors
                .get(&(x.div_euclid(256), y.div_euclid(256)))
                .map(|a| a[(y.rem_euclid(256) * 256 + x.rem_euclid(256)) as usize])
                .filter(|v| v.is_finite())
        };
        let mut anchors = Vec::new();
        for k in 0..65536 {
            if mask[k] == 0 || !center[k].is_finite() {
                continue;
            }
            let (x, y) = ((k % 256) as i32, (k / 256) as i32);
            let h = center[k];
            let (mut peak, mut pit) = (true, true);
            // 同高の平坦域は座標順で代表を一つにし、平地の全画素を固定しない。
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    if let Some(v) = get(x + dx, y + dy) {
                        let tie = v == h && (dy < 0 || dy == 0 && dx < 0);
                        peak &= v <= h && !tie;
                        pit &= v >= h && !tie;
                    } else {
                        peak = false;
                        pit = false;
                    }
                }
            }
            if !peak && !pit {
                continue;
            }
            if let Some((min_z, relief)) = field.minimum_level(x, y, h, peak, pit) {
                anchors.push((
                    quant([
                        (input.x as f64 * 256. + x as f64 + 0.5) * STEP,
                        (input.y as f64 * 256. + y as f64 + 0.5) * STEP,
                        h,
                    ])?,
                    min_z,
                    if peak { "peak" } else { "pit" },
                    relief,
                ));
            }
        }
        // 広い斜面の形を支える点は、2.4km四方に最大1点だけ残す。
        // 細かな極値の全点固定を戻さず、強い起伏がある領域の高さを保持する。
        let h = center[128 * 256 + 128];
        let [low, high] = field.range(128, 128, 128);
        if h.is_finite() && high - low >= 78.125 {
            anchors.push((
                quant([
                    (input.x as f64 * 256. + 128.5) * STEP,
                    (input.y as f64 * 256. + 128.5) * STEP,
                    h,
                ])?,
                13,
                "shape",
                high - low,
            ));
        }
        if input.detail.is_some()
            && let Some(peak) = detail::summit(input, &center)?
            && peak[2] > low + 1.
        {
            anchors.push((quant(peak)?, 13, "peak", peak[2] - low));
        }
        if !anchors.is_empty() {
            // 既存のXYは、画素中心そのものの保護標高へ揃えてから追加する。
            let tx = s.db.unchecked_transaction()?;
            for (q, _, _, _) in &anchors {
                tx.execute(
                    "UPDATE points SET h=?3 WHERE x=?1 AND y=?2 AND guard<>1",
                    params![q[0], q[1], q[2]],
                )?;
            }
            tx.commit()?;
            s.bump(13)?;
            s.insert_batch(13, &anchors.iter().map(|a| a.0).collect::<Vec<_>>())?;
            let tx = s.db.unchecked_transaction()?;
            for (q, min_z, kind, relief) in &anchors {
                tx.execute("INSERT INTO feature_min_levels SELECT id,?3,?4,?5 FROM points WHERE x=?1 AND y=?2 ON CONFLICT(id) DO UPDATE SET min_z=min(min_z,excluded.min_z),relief=max(relief,excluded.relief)",params![q[0],q[1],min_z,kind,relief])?;
                tx.execute(
                    "UPDATE points SET guard=2 WHERE x=?1 AND y=?2 AND guard=0",
                    params![q[0], q[1]],
                )?;
            }
            tx.commit()?;
        }
        s.db.execute(
            "INSERT OR REPLACE INTO meta VALUES('seed-feature-lod-cursor',?1)",
            [(n + 1).to_string()],
        )?;
        if n % 32 == 0 || n + 1 == inputs.len() {
            progress(
                root,
                json!({"stage":"seed-fixed-features","done":n+1,"total":inputs.len(),"complete":false}),
            )?;
        }
    }
    done(
        s,
        stage,
        json!({"policy":crate::natural_lod_policy::descriptor(),"epoch":s.epoch(13)?}),
    )?;
    Ok(())
}
fn seed_reference(
    s: &Store,
    job: &Value,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
    window: &[u32],
) -> Result<()> {
    if state(s, "seed-global-v1")?.is_some() {
        return Ok(());
    }
    let path = Path::new(
        job["identity"]["seed_database"]
            .as_str()
            .context("初期点SQLiteがありません")?,
    );
    ensure!(
        natural_inventory::hash_file(path)?
            == job["identity"]["seed_database_sha256"]
                .as_str()
                .context("初期点SHA256がありません")?,
        "初期点SQLiteが変更されています"
    );
    let mut db = yamamuki_terrain::sqlite::Database::open(path)?;
    let mut keys = db
        .catalog
        .keys()
        .copied()
        .filter(|k| k.0 == 13 && (window.is_empty() || fully_inside(*k, window)))
        .collect::<Vec<_>>();
    keys.sort_unstable();
    let source = inputs
        .iter()
        .map(|i| ((i.x, i.y), i))
        .collect::<HashMap<_, _>>();
    let mut next =
        s.db.query_row(
            "SELECT value FROM meta WHERE key='seed-reference-cursor'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|v| v.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    while next < keys.len() {
        let key = keys[next];
        let mut points = Vec::new();
        for p in db.points(key)?.iter() {
            let px = f64::from(p[0]) / 16. / STEP - 0.5;
            let py = f64::from(p[1]) / 16. / STEP - 0.5;
            let x = px.floor() as i32;
            let y = py.floor() as i32;
            let mut weight = 0.;
            let mut h = 0.;
            for (dx, dy, w) in [
                (0, 0, (1. - px.fract()) * (1. - py.fract())),
                (1, 0, px.fract() * (1. - py.fract())),
                (0, 1, (1. - px.fract()) * py.fract()),
                (1, 1, px.fract() * py.fract()),
            ] {
                if w <= 1e-15 {
                    continue;
                }
                let gx = x + dx;
                let gy = y + dy;
                if let Some(i) = source.get(&(gx.div_euclid(256), gy.div_euclid(256))) {
                    let v = dem.read(i)?[(gy.rem_euclid(256) * 256 + gx.rem_euclid(256)) as usize];
                    if v.is_finite() {
                        h += v * w;
                        weight += w;
                    }
                }
            }
            let gx = px.round() as i32;
            let gy = py.round() as i32;
            let expected = quant([(gx as f64 + 0.5) * STEP, (gy as f64 + 0.5) * STEP, 0.])?;
            if expected[0] == p[0] && expected[1] == p[1] {
                if let Some(input) = source.get(&(gx.div_euclid(256), gy.div_euclid(256))) {
                    let v =
                        dem.read(input)?[(gy.rem_euclid(256) * 256 + gx.rem_euclid(256)) as usize];
                    if v.is_finite() {
                        h = v;
                        weight = 1.;
                    }
                }
            }
            points.push([
                p[0],
                p[1],
                if weight > 0.999 {
                    (h / weight * 8.).round() as i32
                } else {
                    p[2]
                },
            ]);
        }
        s.insert_batch(13, &points)?;
        db.clear_decoded_cache();
        next += 1;
        s.db.execute(
            "INSERT OR REPLACE INTO meta VALUES('seed-reference-cursor',?1)",
            [next.to_string()],
        )?;
        if next % 16 == 0 || next == keys.len() {
            progress(
                root,
                json!({"stage":"seed-fixed-reference","done":next,"total":keys.len(),"complete":false}),
            )?;
        }
    }
    done(
        s,
        "seed-global-v1",
        json!({"policy":"existing finest XY seeds; heights refitted to smoothed DEM; all output audited again","tiles":keys.len(),"epoch":s.epoch(13)?}),
    )?;
    Ok(())
}
fn seed_global(s: &Store, inputs: &[Input], dem: &Dem, root: &Path) -> Result<()> {
    if state(s, "seed-global-v1")?.is_some() {
        return Ok(());
    }
    let mut cursor =
        s.db.query_row(
            "SELECT value FROM meta WHERE key='seed-global-cursor'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| "0".into())
        .parse::<usize>()?;
    let mut added = 0;
    let cache_root = dem.root.clone();
    while cursor < inputs.len() {
        let end = (cursor + 128).min(inputs.len());
        let points = inputs[cursor..end]
            .par_iter()
            .map(|i| -> Result<Option<[i32; 3]>> {
                let mut local = Dem {
                    root: cache_root.clone(),
                    cache: HashMap::new(),
                    order: VecDeque::new(),
                };
                if i.detail.as_ref().is_some_and(|src| src.seeds.is_some()) {
                    let (base, _) = crate::national_smoothing::read_tile(&cache_root, i.x, i.y)?;
                    return detail::merged(i, &base)?.peak.map(quant).transpose();
                }
                let raster = local.read(i)?;
                let mut best = None;
                for (k, &h) in raster.iter().enumerate() {
                    if h.is_finite() && best.is_none_or(|(_, old)| h > old) {
                        best = Some((k, h));
                    }
                }
                best.map(|(k, h)| {
                    quant([
                        (i.x as f64 * 256. + (k % 256) as f64 + 0.5) * STEP,
                        (i.y as f64 * 256. + (k / 256) as f64 + 0.5) * STEP,
                        h,
                    ])
                })
                .transpose()
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        added += s.insert_batch(13, &points)?;
        cursor = end;
        s.db.execute(
            "INSERT OR REPLACE INTO meta VALUES('seed-global-cursor',?)",
            [cursor.to_string()],
        )?;
        progress(
            root,
            json!({"stage":"seed-global","done":cursor,"total":inputs.len(),"added_this_run":added,"complete":false}),
        )?;
    }
    done(
        s,
        "seed-global-v1",
        json!({"inputs":inputs.len(),"added_this_run":added,"epoch":s.epoch(13)?,"policy":"one actual highest DEM pixel per input; removable"}),
    )
}
struct FitProposal {
    input: Input,
    bounds: [f64; 4],
    points: Vec<[i32; 3]>,
    circles: Vec<[f64; 3]>,
}
fn fit_bounds(i: &Input) -> [f64; 4] {
    let b = rect(i);
    [
        b[0] - STEP * 2.,
        b[1] - STEP * 2.,
        b[2] + STEP * 2.,
        b[3] + STEP * 2.,
    ]
}
fn circle_hits(c: [f64; 3], b: [f64; 4]) -> bool {
    let x = c[0].clamp(b[0], b[2]);
    let y = c[1].clamp(b[1], b[3]);
    (c[0] - x).powi(2) + (c[1] - y).powi(2) <= c[2] * (1. + 1e-12) + 1e-8
}
fn proposal_insert(
    q: [i32; 3],
    p: &mut Patch,
    points: &mut Vec<[i32; 3]>,
    circles: &mut Vec<[f64; 3]>,
    known: &mut HashMap<[i32; 2], i32>,
) -> Result<bool> {
    if let Some(&h) = known.get(&[q[0], q[1]]) {
        ensure!(h == q[2], "提案内の同じXYで標高が不一致です");
        return Ok(false);
    }
    let xy = [q[0] as f64 / 16., q[1] as f64 / 16.];
    let b = p.certified_bounds;
    ensure!(
        xy[0] >= b[0] && xy[1] >= b[1] && xy[0] <= b[2] && xy[1] <= b[3],
        "適合提案が証明範囲外へはみ出しました"
    );
    ensure!(
        p.ids.len() < p.point_limit,
        "適合提案の局所点数予算を超過しました"
    );
    let local = [xy[0] - p.origin[0], xy[1] - p.origin[1]];
    let mut affected = BTreeSet::new();
    for face in p.model.base.faces_for_point(local)? {
        affected.insert(face);
        if p.model.is_fixed_slope() {
            for &id in &p.model.base.topology.triangles[face * 3..face * 3 + 3] {
                affected.extend(p.model.influence_faces(id));
            }
        }
    }
    for face in affected {
        let mut c = p.model.base.circles[face];
        c[0] += p.origin[0];
        c[1] += p.origin[1];
        circles.push(c);
    }
    p.model
        .insert_local_from([local[0], local[1], q[2] as f64 / 8.], p.hint_face)?;
    let inserted = p.model.base.points.len() - 1;
    for face in p.model.influence_faces(inserted) {
        let mut c = p.model.base.circles[face];
        c[0] += p.origin[0];
        c[1] += p.origin[1];
        circles.push(c);
    }
    p.hint_face = *p
        .model
        .base
        .incident
        .last()
        .and_then(|v| v.first())
        .context("適合提案の挿入面がありません")?;
    p.id_index.take();
    p.ids.push(-1 - points.len() as i64);
    p.epoch += 1;
    points.push(q);
    known.insert([q[0], q[1]], q[2]);
    Ok(true)
}
fn fit_proposal(
    mut p: Patch,
    i: &Input,
    raster: &[f64],
    source: &HashMap<(i32, i32), &Input>,
    dem: &mut Dem,
    root: &Path,
) -> Result<FitProposal> {
    let mut additions = Vec::new();
    let mut circles = Vec::new();
    let mut known = HashMap::new();
    let mut added = 0;
    for k in 0..p.ids.len() {
        let q = quant(p.point(k))?;
        known.insert([q[0], q[1]], q[2]);
    }
    let ranges = (0..256)
        .map(|k| {
            [
                (k % 16) * 16,
                (k / 16) * 16,
                (k % 16 + 1) * 16,
                (k / 16 + 1) * 16,
            ]
        })
        .collect::<Vec<_>>();
    // 最初の候補選びだけは、合成した各セルの中央付近を先に調べる。
    // 粗い候補が尽きたら全領域を元解像度で調べ直してから確定する。
    let mut sparse = i.detail.as_ref().is_some_and(|src| src.seeds.is_some());
    let mut local = i.clone();
    if let Some(src) = &i.detail {
        local.detail = Some(Arc::new(src.for_fit(i.x, i.y)?));
    }
    let check = |patch: &Patch, range, sparse| {
        let i = &local;
        if sparse {
            let mut work = Work::at_face(patch.hint_face);
            detail::audit_samples(i, raster, range, f64::INFINITY, true, |q| {
                patch.evaluate(q, &mut work)
            })
        } else {
            audit_fit_region(patch, i, raster, range)
        }
    };
    let mut blocks = ranges
        .par_iter()
        .map(|&r| check(&p, r, sparse))
        .collect::<Result<Vec<_>>>()?;
    // 追加点の影響が重なる間は再計算をまとめる。候補の採用前と終了前に
    // 必ず最新の曲面で確認し、元解像度での検査も省略しない。
    let mut dirty = vec![false; blocks.len()];
    loop {
        let index = (0..blocks.len())
            .max_by(|&a, &b| blocks[a].max.total_cmp(&blocks[b].max))
            .unwrap();
        if blocks[index].max <= FINEST_ERROR + 1e-8 && dirty.iter().any(|&v| v) {
            blocks
                .par_iter_mut()
                .enumerate()
                .try_for_each(|(k, a)| -> Result<()> {
                    if dirty[k] {
                        *a = check(&p, ranges[k], sparse)?;
                    }
                    Ok(())
                })?;
            dirty.fill(false);
            continue;
        }
        if dirty[index] {
            blocks[index] = check(&p, ranges[index], sparse)?;
            dirty[index] = false;
            continue;
        }
        let a = &blocks[index];
        if a.max <= FINEST_ERROR + 1e-8 {
            if sparse {
                sparse = false;
                blocks = ranges
                    .par_iter()
                    .map(|&r| check(&p, r, false))
                    .collect::<Result<Vec<_>>>()?;
                continue;
            }
            break;
        }
        if a.max > FINEST_ERROR + 1e-8 {
            let q = a.candidate.context("違反画素がありません")?;
            let local = [
                q[0] as f64 / 16. - p.origin[0],
                q[1] as f64 / 16. - p.origin[1],
            ];
            let changed_box = p.model.insertion_box(local);
            let mut influence = [
                changed_box[0] + p.origin[0],
                changed_box[1] + p.origin[1],
                changed_box[2] + p.origin[0],
                changed_box[3] + p.origin[1],
            ];
            if proposal_insert(q, &mut p, &mut additions, &mut circles, &mut known)? {
                added += 1;
            } else {
                influence = rect(i);
                // 量子化点の外側へ元画素中心がわずかにはみ出すと、遠い外周支持点が
                // 自然近傍の重みに入る。元DEMの端を一画素だけ延長し、0mを捏造しない。

                let gx = (q[0] as f64 / 16. / STEP - 0.5).round() as i32;
                let gy = (q[1] as f64 / 16. / STEP - 0.5).round() as i32;
                let mut padded = 0;
                for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                    let (x, y) = (gx + dx, gy + dy);
                    let nearest =
                        if let Some(input) = source.get(&(x.div_euclid(256), y.div_euclid(256))) {
                            dem.read(input)?[(y.rem_euclid(256) * 256 + x.rem_euclid(256)) as usize]
                        } else {
                            f64::NAN
                        };
                    let h = if nearest.is_finite() {
                        nearest
                    } else {
                        q[2] as f64 / 8.
                    };
                    if proposal_insert(
                        quant([(x as f64 + 0.5) * STEP, (y as f64 + 0.5) * STEP, h])?,
                        &mut p,
                        &mut additions,
                        &mut circles,
                        &mut known,
                    )? {
                        padded += 1;
                    }
                }
                ensure!(
                    padded > 0,
                    "量子化後の元画素誤差を解消できません: {}/{} score={}",
                    i.x,
                    i.y,
                    a.max
                );
                added += padded;
            }
            if added % 32 == 0 {
                ensure!(
                    !root.join("stop-requested").exists(),
                    "停止要求を受けました。確定済み提案は保存済みです"
                );
            }
            for (k, r) in ranges.iter().copied().enumerate() {
                let b = [
                    (i.x as f64 * 256. + r[0] as f64) * STEP,
                    (i.y as f64 * 256. + r[1] as f64) * STEP,
                    (i.x as f64 * 256. + r[2] as f64) * STEP,
                    (i.y as f64 * 256. + r[3] as f64) * STEP,
                ];
                if b[0] <= influence[2]
                    && b[1] <= influence[3]
                    && b[2] >= influence[0]
                    && b[3] >= influence[1]
                {
                    dirty[k] = true;
                }
            }
        }
    }
    Ok(FitProposal {
        input: i.clone(),
        bounds: p.certified_bounds,
        points: additions,
        circles,
    })
}
fn fit_finest(s: &Store, inputs: &[Input], dem: &mut Dem, root: &Path) -> Result<()> {
    // 処理帯の数は再開位置を決める。実行スレッド数を下げても保存時の帯を維持する。
    let cursor =
        s.db.query_row(
            "SELECT value FROM meta WHERE key='fit-cursor-v1'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let workers = cursor
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v["workers"].as_u64())
        .filter(|&n| n > 0 && n <= inputs.len() as u64)
        .map_or_else(
            || {
                if inputs.len() < 512 {
                    1
                } else {
                    rayon::current_num_threads()
                }
            },
            |n| n as usize,
        );
    fit_finest_workers(s, inputs, dem, root, workers)
}
fn fit_finest_workers(
    s: &Store,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
    workers: usize,
) -> Result<()> {
    fit_finest_budget(s, inputs, dem, root, workers, None)
}
fn fit_finest_budget(
    s: &Store,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
    workers: usize,
    batches: Option<usize>,
) -> Result<()> {
    if state(s, "fit-13")?.is_some_and(|v| v["epoch"].as_i64() == Some(s.epoch(13).unwrap_or(-1))) {
        return Ok(());
    }
    let source = inputs
        .iter()
        .map(|i| ((i.x, i.y), i))
        .collect::<HashMap<_, _>>();
    s.cache_level(13)?;
    let mut index_base = s.cached_points(13).unwrap_or(0);
    let mut index_rebuilds = 0usize;
    // 小範囲の試験は順次処理。全国では緯度方向の離れた帯を同じバッチへ置く。
    let workers = workers.max(1).min(inputs.len());
    let mut total_fallback = 0;
    let stride = inputs.len().div_ceil(workers);
    let mut signature = Sha256::new();
    for i in inputs {
        signature.update(i.x.to_le_bytes());
        signature.update(i.y.to_le_bytes());
        signature.update(i.sha.as_bytes());
    }
    let signature = signature
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let mut resume = if batches.is_none() {
        s.db.query_row(
            "SELECT value FROM meta WHERE key='fit-cursor-v1'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|v| serde_json::from_str::<Value>(&v))
        .transpose()?
    } else {
        None
    };
    if resume.as_ref().is_some_and(|v| {
        v["signature"] != signature
            || v["total"].as_u64() != Some(inputs.len() as u64)
            || v["workers"].as_u64() != Some(workers as u64)
            || v["epoch"].as_i64() != Some(s.epoch(13).unwrap_or(-1))
    }) {
        eprintln!("適合カーソルの世代・入力・並列数が変わったため、全域の確認走査から再開します");
        resume = None;
    }
    if batches.is_some() {
        let offset =
            s.db.query_row(
                "SELECT value FROM meta WHERE key='benchmark_start_offset'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_else(|| "0".into())
            .parse::<usize>()?;
        resume = Some(
            json!({"pass":1,"next_offset":offset,"completed":0,"added":0,"fallback":0,"elapsed_seconds":0.}),
        );
    }
    let serial_prepare=s.db.query_row("SELECT 1 FROM meta WHERE key='benchmark_serial_fit_prepare' AND EXISTS(SELECT 1 FROM meta WHERE key='benchmark_only')",[],|_|Ok(())).optional()?.is_some();
    let mut verified = fit_cache::Verified::load(s, inputs, &signature)?;
    let repair_active =
        s.db.query_row(
            "SELECT 1 FROM meta WHERE key='certify-repair-fit-13-v1'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if verified.enabled && verified.count() == 0 && repair_active && batches.is_none() {
        progress(
            root,
            json!({"stage":"fit-verify-seed","z":13,"total":inputs.len(),"note":"全画素の実測で、再利用できる適合済み領域を分類","complete":false}),
        )?;
        let (ok, max, valid) = audit_all(s, 13, FINEST_ERROR, inputs, dem, root, true)?;
        verified.seed_from_audit(s)?;
        verified.save(s, &signature)?;
        if ok {
            done(
                s,
                "fit-13",
                json!({"epoch":s.epoch(13)?,"max":max,"valid":valid,"workers":workers,"verified_seed_complete":true}),
            )?;
            s.db.execute("DELETE FROM meta WHERE key='fit-cursor-v1'", [])?;
            return Ok(());
        }
    }
    let mut reused_total = 0usize;
    let mut pass = resume
        .as_ref()
        .and_then(|v| v["pass"].as_u64())
        .unwrap_or(1)
        - 1;
    loop {
        pass += 1;
        let saved = resume.take();
        let offset_start = saved
            .as_ref()
            .and_then(|v| v["next_offset"].as_u64())
            .unwrap_or(0) as usize;
        ensure!(offset_start <= stride, "適合カーソルが走査範囲外です");
        let mut added = saved
            .as_ref()
            .and_then(|v| v["added"].as_u64())
            .unwrap_or(0) as usize;
        let mut completed = saved
            .as_ref()
            .and_then(|v| v["completed"].as_u64())
            .unwrap_or(0) as usize;
        let resumed_completed = completed;
        let elapsed_before = saved
            .as_ref()
            .and_then(|v| v["elapsed_seconds"].as_f64())
            .unwrap_or(0.);
        let mut fallback = saved
            .as_ref()
            .and_then(|v| v["fallback"].as_u64())
            .unwrap_or(0) as usize;
        let started = Instant::now();
        let mut prepare_seconds = 0.;
        let mut proposal_seconds = 0.;
        let mut commit_seconds = 0.;
        let mut last_report = 0.;
        for offset in offset_start..stride {
            let indices = (0..workers)
                .map(|w| w * stride + offset)
                .filter(|&k| k < inputs.len())
                .collect::<Vec<_>>();
            ensure!(
                !root.join("stop-requested").exists(),
                "停止要求を受けました。確定済みバッチ位置から再開できます"
            );
            let prepare_started = Instant::now();
            let mut pending = Vec::new();
            for &k in &indices {
                let i = &inputs[k];
                let raster = dem.read(i)?;
                if verified.has(k) {
                    reused_total += 1;
                    continue;
                }
                if i.native_detail() || raster.iter().any(|h| h.is_finite()) {
                    pending.push((i.clone(), raster));
                } else {
                    verified.mark(i);
                }
            }
            let dem_root = dem.root.clone();
            let use_fused =
                !serial_prepare && std::env::var_os("TERRAIN_SEPARATE_FIT_STAGES").is_none();
            let proposals = if use_fused {
                let snapshot = s.read_snapshot(13)?;
                if let Some(snapshot) = snapshot {
                    // 同世代の準備と適合を一仕事にする。遅い準備の完了待ちで全CPUを止めない。
                    let result = pending
                        .into_par_iter()
                        .map(|(i, raster)| {
                            let local_store = snapshot.open()?;
                            let support_started = Instant::now();
                            let patch = local_store.patch(13, fit_bounds(&i))?;
                            let support_seconds = support_started.elapsed().as_secs_f64();
                            let fit_started = Instant::now();
                            let mut local_dem = Dem {
                                root: dem_root.clone(),
                                cache: HashMap::new(),
                                order: VecDeque::new(),
                            };
                            let result =
                                fit_proposal(patch, &i, &raster, &source, &mut local_dem, root);
                            if std::env::var_os("TERRAIN_FIT_PROFILE").is_some() {
                                eprintln!(
                                    "fit-profile {}/{} support={:.6} fit={:.6}",
                                    i.x,
                                    i.y,
                                    support_seconds,
                                    fit_started.elapsed().as_secs_f64()
                                );
                            }
                            result
                        })
                        .collect::<Result<Vec<_>>>()?;
                    prepare_seconds += prepare_started.elapsed().as_secs_f64();
                    result
                } else {
                    let mut result = Vec::new();
                    for (i, raster) in pending {
                        let patch = s.patch(13, fit_bounds(&i))?;
                        result.push(fit_proposal(patch, &i, &raster, &source, dem, root)?);
                    }
                    prepare_seconds += prepare_started.elapsed().as_secs_f64();
                    result
                }
            } else {
                let patches = if serial_prepare {
                    pending
                        .iter()
                        .map(|(i, _)| s.patch(13, fit_bounds(i)))
                        .collect::<Result<Vec<_>>>()?
                } else {
                    s.patches(
                        13,
                        &pending
                            .iter()
                            .map(|(i, _)| fit_bounds(i))
                            .collect::<Vec<_>>(),
                    )?
                };
                let jobs = pending
                    .into_iter()
                    .zip(patches)
                    .map(|((i, raster), patch)| (i, patch, raster))
                    .collect::<Vec<_>>();
                prepare_seconds += prepare_started.elapsed().as_secs_f64();
                let proposal_started = Instant::now();
                let dem_root = dem.root.clone();
                let proposals = jobs
                    .into_par_iter()
                    .map(|(i, p, raster)| {
                        let mut local = Dem {
                            root: dem_root.clone(),
                            cache: HashMap::new(),
                            order: VecDeque::new(),
                        };
                        fit_proposal(p, &i, &raster, &source, &mut local, root)
                    })
                    .collect::<Result<Vec<_>>>()?;
                proposal_seconds += proposal_started.elapsed().as_secs_f64();
                proposals
            };
            let commit_started = Instant::now();
            let mut committed = Vec::<[f64; 3]>::new();
            for mut proposal in proposals {
                // 先行する提案の影響円が届く場合だけ、現在の全国点集合から再計算する。
                if committed.iter().any(|&c| circle_hits(c, proposal.bounds)) {
                    fallback += 1;
                    total_fallback += 1;
                    let i = &proposal.input;
                    let raster = dem.read(i)?;
                    proposal =
                        fit_proposal(s.patch(13, fit_bounds(i))?, i, &raster, &source, dem, root)?;
                }
                let n = s.insert_batch(13, &proposal.points)?;
                ensure!(
                    n == proposal.points.len(),
                    "確定前の提案点集合が変化しました"
                );
                added += n;
                verified.invalidate(&proposal.circles);
                if n == 0 {
                    verified.mark(&proposal.input);
                }
                committed.extend(proposal.circles);
            }
            commit_seconds += commit_started.elapsed().as_secs_f64();
            completed += indices.len();
            if batches.is_none() {
                let cursor = json!({"format":"fit-cursor-v1","signature":signature,"total":inputs.len(),"workers":workers,"pass":pass,"next_offset":offset+1,"completed":completed,"added":added,"fallback":fallback,"elapsed_seconds":elapsed_before+started.elapsed().as_secs_f64(),"epoch":s.epoch(13)?});
                let tx = s.db.unchecked_transaction()?;
                s.db.execute(
                    "INSERT OR REPLACE INTO meta VALUES('fit-cursor-v1',?)",
                    [cursor.to_string()],
                )?;
                verified.save(s, &signature)?;
                tx.commit()?;
            }
            if batches.is_some() {
                verified.save(s, &signature)?;
            }
            if index_base > 0
                && s.cached_points(13)
                    .is_some_and(|n| n >= index_base + index_base.div_ceil(4))
            {
                s.rebuild_cache(13)?;
                index_base = s.cached_points(13).unwrap_or(0);
                index_rebuilds += 1;
            }
            if offset % 8 == 0
                || offset + 1 == stride
                || elapsed_before + started.elapsed().as_secs_f64() - last_report >= 30.
            {
                last_report = elapsed_before + started.elapsed().as_secs_f64();
                progress(
                    root,
                    json!({"stage":"fit-batch","z":13,"pass":pass,"done":completed,"total":inputs.len(),"workers":workers,"fallback_tiles":fallback,"added_this_pass":added,"pass_seconds":elapsed_before+started.elapsed().as_secs_f64(),"resumed_completed_inputs":resumed_completed,"inputs_this_run":completed-resumed_completed,"run_seconds":started.elapsed().as_secs_f64(),"index_rebuilds_this_run":index_rebuilds,"verified_inputs_reused":reused_total,"profile":{"prepare_seconds":prepare_seconds,"proposal_seconds":proposal_seconds,"commit_seconds":commit_seconds},"complete":false}),
                )?;
            }
            if batches.is_some_and(|n| offset - offset_start + 1 >= n) {
                let report = json!({"scope":"fit-only / national snapshot","processed_inputs":completed,"input_offset":offset_start,"total_inputs":inputs.len(),"workers":workers,"seconds":started.elapsed().as_secs_f64(),"conflicting_proposals_recomputed":fallback,"added_points":added,"verified_inputs_reused":reused_total,"inputs_per_second":completed as f64/started.elapsed().as_secs_f64(),"preparation_seconds":prepare_seconds,"proposal_seconds":proposal_seconds,"commit_seconds":commit_seconds,"national_complete":false,"distributable":false});
                fs::write(
                    root.join("benchmark-fit.json"),
                    serde_json::to_vec_pretty(&report)?,
                )?;
                progress(
                    root,
                    json!({"stage":"benchmark-complete","complete":false,"benchmark":report}),
                )?;
                return Ok(());
            }
        }
        if added == 0 {
            let (ok, max, valid) = audit_all(s, 13, FINEST_ERROR, inputs, dem, root, true)?;
            if !ok {
                s.db.execute("DELETE FROM fit_verified", [])?;
            }
            ensure!(ok, "最終監査に失敗。適合領域キャッシュは破棄しました");
            done(
                s,
                "fit-13",
                json!({"epoch":s.epoch(13)?,"max":max,"valid":valid,"passes":pass,"workers":workers,"conflicting_proposals_recomputed":total_fallback,"resumed_completed_inputs":resumed_completed,"verified_inputs_reused":reused_total}),
            )?;
            s.db.execute("DELETE FROM meta WHERE key='fit-cursor-v1'", [])?;
            break;
        }
        if batches.is_none() {
            let cursor = json!({"format":"fit-cursor-v1","signature":signature,"total":inputs.len(),"workers":workers,"pass":pass+1,"next_offset":0,"completed":0,"added":0,"fallback":0,"elapsed_seconds":0.,"epoch":s.epoch(13)?});
            s.db.execute(
                "INSERT OR REPLACE INTO meta VALUES('fit-cursor-v1',?)",
                [cursor.to_string()],
            )?;
        }
    }
    Ok(())
}
// z13 は原本から再適合する。粗いレベルでは一段細かいレベルから点を戻し、
// 境界を越える影響も含めて同じ許容値で再検査する。
fn audit_pruned(
    s: &Store,
    z: i64,
    error: f64,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
) -> Result<(f64, u64)> {
    let (ok, max, valid) = audit_all(s, z, error, inputs, dem, root, true)?;
    if ok {
        return Ok((max, valid));
    }
    let epoch = s.epoch(z)?;
    let mut pass = 0;
    let repaired = loop {
        pass += 1;
        if z == 13 {
            ensure!(error == FINEST_ERROR, "z13 の許容値が不正です");
            repair_certify_fit(s, inputs, dem, root)?;
        } else {
            restore_pruned_points(s, z, error, inputs, dem, root, pass)?;
        }
        let (ok, after, count) = audit_all(s, z, error, inputs, dem, root, true)?;
        ensure!(
            count == valid,
            "z{z} 削減後の再検査で有効画素数が変わりました {count} / {valid}"
        );
        if ok {
            break after;
        }
        ensure!(
            z < 13,
            "z13 再適合後も最大誤差 {after} m が許容値を超えています"
        );
    };
    done(
        s,
        &format!("prune-repair-{z}"),
        json!({"before":max,"after":repaired,"valid":valid,"epoch":s.epoch(z)?,"added":s.epoch(z)?-epoch,"passes":pass}),
    )?;
    Ok((repaired, valid))
}

fn restore_pruned_points(
    s: &Store,
    z: i64,
    error: f64,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
    pass: usize,
) -> Result<()> {
    let limit = error + 1e-8;
    let failed =
        s.db.prepare("SELECT x,y FROM audit WHERE z=?1 AND max(up,down)>?2")?
            .query_map(params![z, limit], |r| {
                Ok((r.get::<_, i32>(0)?, r.get::<_, i32>(1)?))
            })?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let mut restored = 0usize;
    for i in inputs.iter().filter(|i| failed.contains(&(i.x, i.y))) {
        let raster = dem.read(i)?;
        loop {
            ensure!(
                !root.join("stop-requested").exists(),
                "誤差修復を停止。復帰済み点は保存されています"
            );
            // 隣の区画で戻した点も反映してから、最大誤差の画素を選び直す。
            let audit = audit_patch(&s.patch(z, rect(i))?, i, &raster)?;
            if audit.max <= limit {
                break;
            }
            let q = audit.candidate.context("誤差超過の画素がありません")?;
            let point = coarse_repair_point(s, z, i, q, limit)?;
            ensure!(
                s.insert(z, point, false)?,
                "z{z} の制御点 {point:?} を復帰できません"
            );
            restored += 1;
            if restored == 1 || restored % 32 == 0 {
                progress(
                    root,
                    json!({"stage":"prune-repair","z":z,"pass":pass,"restored":restored,"complete":false}),
                )?;
            }
        }
    }
    ensure!(restored > 0, "z{z} 削減後の誤差超過を再現できません");
    Ok(())
}

fn coarse_repair_point(
    s: &Store,
    z: i64,
    input: &Input,
    q: [i32; 3],
    limit: f64,
) -> Result<[i32; 3]> {
    let xy = [q[0] as f64 / 16., q[1] as f64 / 16.];
    // z13 は水平許容範囲付きの原画素、z12 は合成格子の中心で検査する。
    // z13 自体が格子上で超過している場合、遠方の点を復帰しても解消しない。
    if z == 12 && input.grid_only {
        let fine = s.patch(13, rect(input))?;
        let center = xy.map(|v| (v / STEP).floor() * STEP + 0.5 * STEP);
        let height = fine.evaluate(center, &mut Work::at_face(fine.hint_face))?;
        if (height - q[2] as f64 / 8.).abs() > limit {
            // 既存の共通点の標高は上書きしない。新しい格子点は両レベルで共有する。
            let existing =
                s.db.query_row(
                    "SELECT h FROM points WHERE x=? AND y=?",
                    params![q[0], q[1]],
                    |r| r.get::<_, i32>(0),
                )
                .optional()?;
            let point = [q[0], q[1], existing.unwrap_or(q[2])];
            s.insert(13, point, false)?;
            return Ok(point);
        }
    }
    let id = nearest_fine(s, z, xy)?.with_context(|| {
        format!(
            "z{z} 区画 {}/{} の修復に使える細かいレベルの点がありません",
            input.x, input.y
        )
    })?;
    quant(s.point(id)?)
}

fn prune(
    s: &Store,
    z: i64,
    fine: i64,
    error: f64,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
) -> Result<()> {
    // 完成済みレベルへの追加削減では配布仕様の許容誤差を使う。
    // 初回削減用の余裕分まで既存完成物に要求せず、品質保証値は維持する。
    let inherited = state(s, &format!("prune-queue-{z}"))?
        .is_some_and(|v| v.get("additionalShapeCandidates").is_some());
    let error = if inherited && z < 13 {
        reduction::sync_coarse_supports(s, z, fine)?;
        let nominal = LEVELS.iter().find(|v| v.0 == z).context("品質表なし")?.1;
        // 精細側から消えた点を同期した場合も、削減前に誤差と突起を修復する。
        certify(s, z, inputs, dem, root)?;
        fixed_shape::certify(s, z, inputs, dem, root)?;
        nominal
    } else {
        error
    };
    if inputs.len() > 1 {
        parallel_prune::run(
            s,
            z,
            fine,
            error,
            inputs,
            dem,
            root,
            rayon::current_num_threads().min(inputs.len()),
        )
    } else {
        prune_serial(s, z, fine, error, inputs, dem, root)
    }
}
fn prune_serial(
    s: &Store,
    z: i64,
    fine: i64,
    error: f64,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
) -> Result<()> {
    let source = inputs
        .iter()
        .map(|i| ((i.x, i.y), i))
        .collect::<HashMap<_, _>>();
    let spatial_inputs = input_index(inputs);
    let name = format!("prune-{z}");
    if state(s, &name)?.is_some() {
        return Ok(());
    }
    let seed = format!("seed-{z}");
    if z != fine && state(s, &seed)?.is_none() {
        let tx = s.db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO active SELECT ?,id FROM active WHERE z=?",
            params![z, fine],
        )?;
        tx.execute("INSERT OR REPLACE INTO epochs VALUES(?,1)", [z])?;
        tx.execute(
            "INSERT OR REPLACE INTO stages VALUES(?,'done','{}')",
            [seed],
        )?;
        tx.commit()?;
    }
    s.cache_level(z)?;
    // 再開時は未確定の削除をDBトランザクションが戻す。試行済みの候補は保持する。
    let cursor_key = format!("cursor-{z}");
    let mut cursor =
        s.db.query_row("SELECT value FROM meta WHERE key=?", [&cursor_key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .unwrap_or_else(|| "0".into())
        .parse::<i64>()?;
    let mut patch_cache: Option<Patch> = None;
    let mut witnesses = Vec::new();
    loop {
        let id=s.db.query_row("SELECT a.id FROM active a JOIN points p ON p.id=a.id WHERE a.z=? AND a.id>? AND p.guard<>1 AND (p.guard=0 OR (?1<13 AND NOT EXISTS(SELECT 1 FROM feature_min_levels f WHERE f.id=p.id AND f.min_z<=?1))) ORDER BY a.id LIMIT 1",params![z,cursor],|r|r.get::<_,i64>(0)).optional()?;
        let Some(id) = id else { break };
        let q = s.point(id)?;
        let refresh = patch_cache.as_ref().is_none_or(|p| {
            p.epoch != s.epoch(z).unwrap_or(-1)
                || q[0] < p.certified_bounds[0]
                || q[1] < p.certified_bounds[1]
                || q[0] > p.certified_bounds[2]
                || q[1] > p.certified_bounds[3]
        });
        if refresh {
            let side = STEP * 256.;
            let x = (q[0] / side).floor() * side;
            let y = (q[1] / side).floor() * side;
            patch_cache = Some(s.patch(
                z,
                [
                    x - STEP * 2.,
                    y - STEP * 2.,
                    x + side + STEP * 2.,
                    y + side + STEP * 2.,
                ],
            )?);
        }
        let before = patch_cache.as_mut().unwrap();
        let local_id = before
            .ids
            .iter()
            .position(|&v| v == id)
            .context("削除点の接続がありません")?;
        if before.model.base.topology.hull.contains(&local_id) {
            cursor = id;
            continue;
        }
        let influence = before.deletion_box(local_id, STEP * 2.);
        let affected = affected_inputs(inputs, &spatial_inputs, influence);
        let old_hint = before.hint_face;
        let undo = before.model.remove_local(local_id)?;
        before.hint_face = undo.start_face;
        before.ids[local_id] = 0;
        before.epoch += 1;
        let mut witness_failed = false;
        let bounds = before.certified_bounds;
        let mut hint = Work::at_face(before.hint_face);
        for q in &witnesses {
            let q: &[f64; 3] = q;
            if q[0] >= influence[0]
                && q[1] >= influence[1]
                && q[0] <= influence[2]
                && q[1] <= influence[3]
                && q[0] >= bounds[0]
                && q[1] >= bounds[1]
                && q[0] <= bounds[2]
                && q[1] <= bounds[3]
                && score(before.evaluate([q[0], q[1]], &mut hint)? - q[2]) > error + 1e-8
            {
                witness_failed = true;
                break;
            }
        }
        if witness_failed {
            before.model.undo_remove_local(undo);
            before.hint_face = old_hint;
            before.restore_id(local_id, id);
            before.epoch -= 1;
            cursor = id;
            continue;
        }
        // 削除点の元画素だけでも違反する場合、周囲を監査する必要はない。
        let gx = (q[0] / STEP - 0.5).round() as i32;
        let gy = (q[1] / STEP - 0.5).round() as i32;
        if let Some(input) = source.get(&(gx.div_euclid(256), gy.div_euclid(256)))
            && !input.native_detail()
        {
            let h = dem.read(input)?[(gy.rem_euclid(256) * 256 + gx.rem_euclid(256)) as usize];
            if h.is_finite() {
                let at = [(gx as f64 + 0.5) * STEP, (gy as f64 + 0.5) * STEP];
                if score(before.evaluate(at, &mut Work::at_face(before.hint_face))? - h)
                    > error + 1e-8
                {
                    remember_witness(&mut witnesses, [at[0], at[1], h]);
                    before.model.undo_remove_local(undo);
                    before.hint_face = old_hint;
                    before.restore_id(local_id, id);
                    before.epoch -= 1;
                    cursor = id;
                    if cursor % 64 == 0 {
                        s.db.execute(
                            "INSERT OR REPLACE INTO meta VALUES(?,?)",
                            params![cursor_key, cursor.to_string()],
                        )?;
                    }
                    continue;
                }
            }
        }
        // 点を削除した旧外接円の領域だけが自然近傍へ影響する。全日本を毎点再走査しない。
        s.db.execute_batch("SAVEPOINT removal")?;
        s.db.execute("DELETE FROM active WHERE z=? AND id=?", params![z, id])?;
        s.bump(z)?;
        s.refresh_cached_point(z, id)?;
        let result = audit_affected_cached(
            s,
            z,
            error,
            &affected,
            dem,
            influence,
            Some(before),
            Some(&mut witnesses),
        );
        match result {
            Ok(true) => {
                s.db.execute("INSERT OR IGNORE INTO removed VALUES(?,?)", params![z, id])?;
                s.db.execute_batch("RELEASE removal")?;
            }
            Ok(false) => {
                s.db.execute_batch("ROLLBACK TO removal;RELEASE removal")?;
                s.refresh_cached_point(z, id)?;
                before.model.undo_remove_local(undo);
                before.hint_face = old_hint;
                before.restore_id(local_id, id);
                before.epoch -= 1;
            }
            Err(e) => {
                s.db.execute_batch("ROLLBACK TO removal;RELEASE removal")?;
                s.refresh_cached_point(z, id)?;
                before.model.undo_remove_local(undo);
                before.hint_face = old_hint;
                before.restore_id(local_id, id);
                before.epoch -= 1;
                return Err(e);
            }
        }
        cursor = id;
        s.db.execute(
            "INSERT OR REPLACE INTO meta VALUES(?,?)",
            params![cursor_key, cursor.to_string()],
        )?;
    }
    let (max, valid) = audit_pruned(s, z, error, inputs, dem, root)?;
    done(
        s,
        &name,
        json!({"max":max,"valid":valid,"epoch":s.epoch(z)?}),
    )?;
    Ok(())
}
fn triangle_intersects(v: &[[f64; 3]], b: [f64; 4]) -> bool {
    let r = [[b[0], b[1]], [b[2], b[1]], [b[2], b[3]], [b[0], b[3]]];
    let mut axes = vec![[1., 0.], [0., 1.]];
    for k in 0..3 {
        axes.push([v[(k + 1) % 3][1] - v[k][1], v[k][0] - v[(k + 1) % 3][0]]);
    }
    for a in axes {
        let projection = |x: f64, y: f64| a[0] * x + a[1] * y;
        let lo = v
            .iter()
            .map(|p| projection(p[0], p[1]))
            .fold(f64::INFINITY, f64::min);
        let hi = v
            .iter()
            .map(|p| projection(p[0], p[1]))
            .fold(f64::NEG_INFINITY, f64::max);
        let rlo = r
            .iter()
            .map(|p| projection(p[0], p[1]))
            .fold(f64::INFINITY, f64::min);
        let rhi = r
            .iter()
            .map(|p| projection(p[0], p[1]))
            .fold(f64::NEG_INFINITY, f64::max);
        if hi < rlo || rhi < lo {
            return false;
        }
    }
    true
}
fn minimum_angle(p: &Patch, b: [f64; 4]) -> f64 {
    minimum_angle_surface(&p.model.base, p.local_rect(b))
}
// 三角形に接する外接円は矩形に必ず接する。索引の再構築なしで完全探索する。
fn worst_angle_surface(
    surface: &crate::natural_surface::Surface,
    b: [f64; 4],
    origin: [f64; 2],
) -> (f64, Option<[[f64; 3]; 3]>) {
    let local = [
        b[0] - origin[0],
        b[1] - origin[1],
        b[2] - origin[0],
        b[3] - origin[1],
    ];
    let mut faces = surface
        .faces_for_rect_walk(local)
        .unwrap_or_else(|_| (0..surface.circles.len()).collect());
    faces.sort_unstable();
    faces.dedup();
    let mut maximum = -1f64;
    let mut worst = None;
    for face in faces {
        let t = &surface.topology.triangles[face * 3..face * 3 + 3];
        let v = [t[0], t[1], t[2]].map(|k| {
            let p = surface.points[k];
            [p[0] + origin[0], p[1] + origin[1], p[2]]
        });
        if !triangle_intersects(&v, b) {
            continue;
        }
        for k in 0..3 {
            let a = [v[(k + 1) % 3][0] - v[k][0], v[(k + 1) % 3][1] - v[k][1]];
            let c = [v[(k + 2) % 3][0] - v[k][0], v[(k + 2) % 3][1] - v[k][1]];
            let dot = ((a[0] * c[0] + a[1] * c[1]) / (a[0].hypot(a[1]) * c[0].hypot(c[1])))
                .clamp(-1., 1.);
            if dot > maximum {
                maximum = dot;
                worst = Some(v);
            }
        }
    }
    (maximum.acos().to_degrees(), worst)
}
fn minimum_angle_surface(surface: &crate::natural_surface::Surface, b: [f64; 4]) -> f64 {
    worst_angle_surface(surface, b, [0., 0.]).0
}
#[cfg(test)]
fn minimum_angle_surface_reference(surface: &crate::natural_surface::Surface, b: [f64; 4]) -> f64 {
    let mut minimum = 180f64;
    for t in surface.topology.triangles.chunks_exact(3) {
        let v = [
            surface.points[t[0]],
            surface.points[t[1]],
            surface.points[t[2]],
        ];
        if !triangle_intersects(&v, b) {
            continue;
        }
        for k in 0..3 {
            let a = [v[(k + 1) % 3][0] - v[k][0], v[(k + 1) % 3][1] - v[k][1]];
            let c = [v[(k + 2) % 3][0] - v[k][0], v[(k + 2) % 3][1] - v[k][1]];
            let dot = (a[0] * c[0] + a[1] * c[1]) / (a[0].hypot(a[1]) * c[0].hypot(c[1]));
            minimum = minimum.min(dot.clamp(-1., 1.).acos().to_degrees());
        }
    }
    minimum
}
fn certify_cursor(s: &Store, z: i64, inputs: usize) -> Result<Option<Value>> {
    let value =
        s.db.query_row(
            "SELECT value FROM meta WHERE key=?",
            [format!("certify-cursor-{z}-v1")],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let Some(value) = value else {
        return Ok(None);
    };
    let mut v: Value = serde_json::from_str(&value)?;
    ensure!(
        v["inputs"].as_u64() == Some(inputs as u64),
        "角度補修カーソルの入力数が異なります"
    );
    ensure!(
        v["next_input"].as_u64().is_some_and(|n| n <= inputs as u64),
        "角度補修カーソルの位置が不正です"
    );
    let saved = v["epoch"].as_i64().context("補修カーソル世代なし")?;
    ensure!(saved <= s.epoch(z)?, "補修カーソルが点集合より新しいです");
    if saved < s.epoch(z)? {
        v["changes"] = json!(v["changes"].as_u64().unwrap_or(0).max(1));
    }
    Ok(Some(v))
}
fn save_certify_cursor(
    s: &Store,
    z: i64,
    inputs: usize,
    pass: u64,
    next: usize,
    changes: u64,
    min: f64,
) -> Result<()> {
    s.db.execute("INSERT OR REPLACE INTO meta VALUES(?,?)",params![format!("certify-cursor-{z}-v1"),json!({"inputs":inputs,"pass":pass,"next_input":next,"changes":changes,"minimum_angle":min,"epoch":s.epoch(z)?}).to_string()])?;
    Ok(())
}
fn repair_certify_fit(s: &Store, inputs: &[Input], dem: &mut Dem, root: &Path) -> Result<()> {
    s.db.execute(
        "INSERT OR REPLACE INTO meta VALUES('certify-repair-fit-13-v1',?)",
        [json!({"inputs":inputs.len(),"epoch":s.epoch(13)?}).to_string()],
    )?;
    fit_finest(s, inputs, dem, root)?;
    s.db.execute("DELETE FROM meta WHERE key='certify-repair-fit-13-v1'", [])?;
    Ok(())
}
// 挿入空洞とその頂点の一周近傍を含め、傾き復元が変わる範囲も無効化する。
fn repair_support_circles(p: &Patch, xy: [f64; 2]) -> Result<Vec<[f64; 3]>> {
    p.change_support_circles(xy)
}
fn repair_insert(
    s: &Store,
    z: i64,
    q: [i32; 3],
    p: &mut Patch,
    angles: &mut fit_cache::Verified,
    errors: &mut fit_cache::Verified,
) -> Result<bool> {
    let xy = [q[0] as f64 / 16., q[1] as f64 / 16.];
    let mut circles = repair_support_circles(p, xy)?;
    let changed = s.insert_cached(z, q, p)?;
    if changed {
        circles.extend(repair_support_circles(p, xy)?);
        angles.invalidate(&circles);
        errors.invalidate(&circles);
        angles.refresh_shared(s)?;
        errors.refresh_shared(s)?;
    }
    Ok(changed)
}
fn certify(s: &Store, z: i64, inputs: &[Input], dem: &mut Dem, root: &Path) -> Result<()> {
    s.cache_level(z)?;
    if z == 13
        && s.db
            .query_row(
                "SELECT 1 FROM meta WHERE key='certify-repair-fit-13-v1'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
    {
        repair_certify_fit(s, inputs, dem, root)?;
    }
    let spatial_inputs = input_index(inputs);
    let local_checks = std::env::var_os("TERRAIN_FULL_CERTIFY").is_none();
    let mut angle_proofs = fit_cache::Verified::load_shared(s, z, inputs, "angle:10deg:v1")?;
    let mut error_proofs = fit_cache::Verified::load_shared(s, z, inputs, "error:symmetric:v1")?;
    let key = format!("certify-{z}");
    if state(s, &key)?.is_some_and(|v| v["epoch"].as_i64() == Some(s.epoch(z).unwrap_or(-1))) {
        return Ok(());
    }
    let source = inputs
        .iter()
        .map(|i| ((i.x, i.y), i))
        .collect::<HashMap<_, _>>();
    let fine = if z < 13 { Some(z + 1) } else { None };
    let mut resume = certify_cursor(s, z, inputs.len())?;
    let mut pass = resume
        .as_ref()
        .and_then(|v| v["pass"].as_u64())
        .unwrap_or(1)
        - 1;
    let virtual_delete = std::env::var_os("TERRAIN_ANGLE_LEGACY_DELETE").is_none();
    let mut virtual_checks = 0u64;
    let mut recertifications = 0u64;
    let mut recertification_changes = 0u64;
    let prefetch_limit = std::thread::available_parallelism()
        .map(|n| (n.get() / 2).max(1).min(10))
        .unwrap_or(1);
    loop {
        pass += 1;
        let cursor = resume.take();
        let mut changes = cursor
            .as_ref()
            .and_then(|v| v["changes"].as_u64())
            .unwrap_or(0);
        let mut min = cursor
            .as_ref()
            .and_then(|v| v["minimum_angle"].as_f64())
            .unwrap_or(180.);
        let repair_key = format!("certify-repair-{z}");
        let repairing = z < 13
            && s.db
                .query_row("SELECT 1 FROM meta WHERE key=?", [&repair_key], |_| Ok(()))
                .optional()?
                .is_some();
        let next = if repairing {
            changes = 0;
            inputs.len()
        } else {
            cursor
                .as_ref()
                .and_then(|v| v["next_input"].as_u64())
                .unwrap_or(0) as usize
        };
        save_certify_cursor(s, z, inputs.len(), pass, next, changes, min)?;
        let mut prefetched = VecDeque::new();
        let mut unchanged_streak = 0usize;
        for (n, i) in inputs.iter().enumerate().skip(next) {
            angle_proofs.refresh_shared(s)?;
            error_proofs.refresh_shared(s)?;
            if local_checks && angle_proofs.has(n) {
                continue;
            }
            let input_epoch = s.epoch(z)?;
            let before = changes;
            if prefetched.is_empty() && unchanged_streak >= 8 && prefetch_limit > 1 {
                let selected = inputs
                    .iter()
                    .enumerate()
                    .skip(n)
                    .filter(|(k, _)| !local_checks || !angle_proofs.has(*k))
                    .take(prefetch_limit)
                    .map(|(k, i)| (k, rect(i)))
                    .collect::<Vec<_>>();
                let patches = s.patches(z, &selected.iter().map(|v| v.1).collect::<Vec<_>>())?;
                prefetched = selected.into_iter().map(|v| v.0).zip(patches).collect();
            }
            while prefetched.front().is_some_and(|(k, _)| *k < n) {
                prefetched.pop_front();
            }
            let mut p = if prefetched.front().is_some_and(|(k, _)| *k == n) {
                prefetched.pop_front().unwrap().1
            } else {
                s.patch(z, rect(i))?
            };
            let mut rebuilt_at = changes;
            loop {
                // 長い差分挿入列は正本点集合から再構築して接続を再認証する。
                if changes.saturating_sub(rebuilt_at) >= 32 {
                    let before_angle = minimum_angle(&p, rect(i));
                    let rebuilt = s.patch(z, rect(i))?;
                    let after_angle = minimum_angle(&rebuilt, rect(i));
                    recertifications += 1;
                    if (before_angle - after_angle).abs() > 1e-7 {
                        recertification_changes += 1;
                        angle_proofs.clear();
                        error_proofs.clear();
                        s.invalidate_validation(z)?;
                    }
                    p = rebuilt;
                    rebuilt_at = changes;
                    prefetched.clear();
                    progress(
                        root,
                        json!({"stage":"certify-local","z":z,"pass":pass,
                        "input":n+1,"inputs":inputs.len(),"changes":changes,
                        "recertifications":recertifications,"recertification_changes":recertification_changes,
                        "angle_before_rebuild":before_angle,"angle_after_rebuild":after_angle,
                        "note":"正本の点集合から局所接続を再構築して角度を再認証","complete":false}),
                    )?;
                }
                if p.epoch != s.epoch(z)? {
                    p = s.patch(z, rect(i))?;
                }
                let (angle, worst) = worst_angle_surface(&p.model.base, rect(i), p.origin);
                min = min.min(angle);
                if angle >= 10. - 1e-8 {
                    break;
                }
                if angle < 10. - 1e-8 {
                    // 最悪三角形の最長辺を細分化する。粗品質は細品質の点を戻すだけ。
                    let b = rect(i);
                    let value = angle;
                    let v = worst.context("鋭角面が見つかりません")?;
                    // 密集した同高の冗長点が鋭角を作る場合は、誤差を守れる削除を先に試す。
                    let mut deleted = false;
                    for vertex in v.into_iter().filter(|_| z == 13) {
                        let qp = quant(vertex)?;
                        let id =
                            s.db.query_row(
                                "SELECT id FROM points WHERE x=? AND y=? AND guard=0 AND NOT EXISTS(SELECT 1 FROM angle_banned b WHERE b.z=? AND b.id=points.id) AND NOT EXISTS(SELECT 1 FROM active a WHERE a.z=12 AND a.id=points.id)",
                                params![qp[0], qp[1], z],
                                |r| r.get::<_, i64>(0),
                            )
                            .optional()?;
                        let Some(id) = id else { continue };
                        let idx = p
                            .ids
                            .iter()
                            .position(|&v| v == id)
                            .context("接続点がありません")?;
                        let influence = p.deletion_box(idx, STEP * 2.);
                        let affected = affected_inputs(inputs, &spatial_inputs, influence);
                        let local = vertex[0] >= b[0]
                            && vertex[1] >= b[1]
                            && vertex[0] <= b[2]
                            && vertex[1] <= b[3];
                        let old_hint = p.hint_face;
                        let undo = if local {
                            let u = p.model.remove_local(idx)?;
                            p.hint_face = u.start_face;
                            p.ids[idx] = 0;
                            p.epoch += 1;
                            Some(u)
                        } else {
                            None
                        };
                        // 旧影響域と照会画素の余裕まで証明済みなら、DBを試行変更する必要はない。
                        let cb = p.certified_bounds;
                        let contained = local
                            && influence[0] - STEP * 2. >= cb[0]
                            && influence[1] - STEP * 2. >= cb[1]
                            && influence[2] + STEP * 2. <= cb[2]
                            && influence[3] + STEP * 2. <= cb[3];
                        if virtual_delete && contained {
                            virtual_checks += 1;
                            let tested = (|| -> Result<bool> {
                                if minimum_angle(&p, b) <= value + 1e-7 {
                                    return Ok(false);
                                }
                                let error = LEVELS.iter().find(|v| v.0 == z).unwrap().1;
                                for input in &affected {
                                    let range = parallel_prune::sample_range(input, influence);
                                    if range[0] >= range[2] || range[1] >= range[3] {
                                        continue;
                                    }
                                    // 変更円だけには限定しない。旧経路と同じ矩形の全有効画素を確認する。
                                    let raster = dem.read(input)?;
                                    if region_within_error(&p, input, &raster, range, error + 1e-8)?
                                        .is_some()
                                    {
                                        return Ok(false);
                                    }
                                }
                                Ok(true)
                            })();
                            if matches!(tested, Ok(true)) {
                                let tx = s.db.unchecked_transaction()?;
                                ensure!(
                                    tx.execute(
                                        "DELETE FROM active WHERE z=? AND id=?",
                                        params![z, id]
                                    )? == 1,
                                    "角度削減点がありません"
                                );
                                s.bump(z)?;
                                tx.execute(
                                    "INSERT OR IGNORE INTO angle_banned VALUES(?,?)",
                                    params![z, id],
                                )?;
                                tx.commit()?;
                                s.refresh_cached_point(z, id)?;
                                deleted = true;
                                break;
                            }
                            if let Some(u) = undo {
                                p.model.undo_remove_local(u);
                                p.hint_face = old_hint;
                                p.restore_id(idx, id);
                                p.epoch -= 1;
                            }
                            tested?;
                            continue;
                        }
                        s.db.execute_batch("SAVEPOINT angle_delete")?;
                        s.db.execute("DELETE FROM active WHERE z=? AND id=?", params![z, id])?;
                        s.bump(z)?;
                        s.refresh_cached_point(z, id)?;
                        let tested = (|| -> Result<bool> {
                            let external;
                            let after = if local {
                                &p
                            } else {
                                external = s.patch(z, b)?;
                                &external
                            };
                            if minimum_angle(after, b) <= value + 1e-7 {
                                return Ok(false);
                            }
                            let error = LEVELS.iter().find(|v| v.0 == z).unwrap().1;
                            audit_affected_cached(
                                s,
                                z,
                                error,
                                &affected,
                                dem,
                                influence,
                                Some(after),
                                None,
                            )
                        })();
                        match tested {
                            Ok(true) => {
                                s.db.execute(
                                    "INSERT OR IGNORE INTO angle_banned VALUES(?,?)",
                                    params![z, id],
                                )?;
                                s.db.execute_batch("RELEASE angle_delete")?;
                                if !local {
                                    p = s.patch(z, b)?;
                                }
                                deleted = true;
                                break;
                            }
                            Ok(false) => {
                                s.db.execute_batch(
                                    "ROLLBACK TO angle_delete;RELEASE angle_delete",
                                )?;
                                s.refresh_cached_point(z, id)?;
                                if let Some(u) = undo {
                                    p.model.undo_remove_local(u);
                                    p.hint_face = old_hint;
                                    p.restore_id(idx, id);
                                    p.epoch -= 1;
                                }
                            }
                            Err(e) => {
                                s.db.execute_batch(
                                    "ROLLBACK TO angle_delete;RELEASE angle_delete",
                                )?;
                                s.refresh_cached_point(z, id)?;
                                if let Some(u) = undo {
                                    p.model.undo_remove_local(u);
                                    p.hint_face = old_hint;
                                    p.restore_id(idx, id);
                                    p.epoch -= 1;
                                }
                                return Err(e);
                            }
                        }
                    }
                    if deleted {
                        changes += 1;
                        progress(
                            root,
                            json!({"stage":"angle-prune","z":z,"pass":pass,"input":n+1,"inputs":inputs.len(),"changes":changes,"virtual_checks":virtual_checks,"recertifications":recertifications,"recertification_changes":recertification_changes,"complete":false}),
                        )?;
                        continue;
                    }
                    let a = [v[1][0] - v[0][0], v[1][1] - v[0][1]];
                    let d = [v[2][0] - v[0][0], v[2][1] - v[0][1]];
                    let det = 2. * (a[0] * d[1] - a[1] * d[0]);
                    let aa = a[0] * a[0] + a[1] * a[1];
                    let dd = d[0] * d[0] + d[1] * d[1];
                    let center = [
                        v[0][0] + (aa * d[1] - dd * a[1]) / det,
                        v[0][1] + (a[0] * dd - d[0] * aa) / det,
                    ];
                    let mut candidates = vec![center];
                    for edge in 0..3 {
                        for weight in [0.5, 0.25, 0.75] {
                            candidates.push([
                                v[edge][0] * weight + v[(edge + 1) % 3][0] * (1. - weight),
                                v[edge][1] * weight + v[(edge + 1) % 3][1] * (1. - weight),
                            ]);
                        }
                    }
                    candidates.push([
                        (v[0][0] + v[1][0] + v[2][0]) / 3.,
                        (v[0][1] + v[1][1] + v[2][1]) / 3.,
                    ]);
                    let mut chosen = None;
                    for q in candidates {
                        if !q.iter().all(|&v| v >= 0. && v <= WORLD) {
                            continue;
                        }
                        let key = quant([q[0], q[1], 0.])?;
                        let exists=s.db.query_row("SELECT 1 FROM points p WHERE p.x=? AND p.y=? AND EXISTS(SELECT 1 FROM active a WHERE a.z=? AND a.id=p.id)",params![key[0],key[1],z],|r|r.get::<_,i64>(0)).optional()?.is_some();
                        if !exists {
                            chosen = Some([key[0] as f64 / 16., key[1] as f64 / 16.]);
                            break;
                        }
                    }
                    let q = if fine.is_some() {
                        if center.iter().all(|v| v.is_finite()) {
                            center
                        } else {
                            [
                                (v[0][0] + v[1][0] + v[2][0]) / 3.,
                                (v[0][1] + v[1][1] + v[2][1]) / 3.,
                            ]
                        }
                    } else {
                        chosen
                            .with_context(|| format!("角度補修の候補を使い切りました。量子化精度を維持して停止: z={z} source={}/{} angle={value} triangle={v:?}", i.x, i.y))?
                    };
                    if fine.is_some() {
                        let id = nearest_fine(s, z, q)?
                            .context("細品質に角度補修候補がありません。品質を緩めず停止")?;
                        repair_insert(
                            s,
                            z,
                            quant(s.point(id)?)?,
                            &mut p,
                            &mut angle_proofs,
                            &mut error_proofs,
                        )?;
                    } else {
                        let px = q[0] / STEP - 0.5;
                        let py = q[1] / STEP - 0.5;
                        let x = px.floor() as i32;
                        let y = py.floor() as i32;
                        let mut h = 0.;
                        for (dx, dy, w) in [
                            (0, 0, (1. - px.fract()) * (1. - py.fract())),
                            (1, 0, px.fract() * (1. - py.fract())),
                            (0, 1, (1. - px.fract()) * py.fract()),
                            (1, 1, px.fract() * py.fract()),
                        ] {
                            if w <= 1e-15 {
                                continue;
                            }
                            let (xx, yy) = (x + dx, y + dy);
                            let value = if let Some(input) =
                                source.get(&(xx.div_euclid(256), yy.div_euclid(256)))
                            {
                                let raster = dem.read(input)?;
                                raster[(yy.rem_euclid(256) * 256 + xx.rem_euclid(256)) as usize]
                            } else {
                                f64::NAN
                            };
                            if value.is_finite() {
                                h += value * w;
                            } else {
                                // 欠損を0mとして追加しない。幾何補助点には現在の曲面値を引き継ぐ。
                                h += p.evaluate(q, &mut Work::default())? * w;
                            }
                        }
                        let mut point = quant([q[0], q[1], h])?;
                        // 過去の幾何補助点を復帰させる場合も、全国共通のXYZは動かさない。
                        if let Some(h) =
                            s.db.query_row(
                                "SELECT h FROM points WHERE x=? AND y=?",
                                params![point[0], point[1]],
                                |r| r.get::<_, i32>(0),
                            )
                            .optional()?
                        {
                            point[2] = h;
                        }
                        ensure!(
                            s.insert_cached(z, point, &mut p)?,
                            "角度補修が量子化限界に達しました: q={q:?} angle={value} triangle={v:?}"
                        );
                    }
                    changes += 1;
                    if changes % 32 == 0 {
                        progress(
                            root,
                            json!({"stage":"certify-local","z":z,"pass":pass,"input":n+1,"inputs":inputs.len(),"changes":changes,"virtual_checks":virtual_checks,"recertifications":recertifications,"recertification_changes":recertification_changes,"complete":false}),
                        )?;
                    }
                }
            }
            if local_checks && input_epoch == s.epoch(z)? {
                angle_proofs.refresh_shared(s)?;
                angle_proofs.mark(i);
            }
            if changes == before {
                unchanged_streak += 1;
            } else {
                unchanged_streak = 0;
                prefetched.clear();
            }
            if n % 32 == 0 || n + 1 == inputs.len() {
                angle_proofs.save_shared(s)?;
                error_proofs.save_shared(s)?;
                save_certify_cursor(s, z, inputs.len(), pass, n + 1, changes, min)?;
            }
            if n % 32 == 0 {
                progress(
                    root,
                    json!({"stage":"certify","z":z,"pass":pass,"done":n+1,"total":inputs.len(),"minimum_angle":min,"added":changes,"angle_verified":angle_proofs.count(),"error_verified":error_proofs.count(),"complete":false}),
                )?;
            }
        }
        if changes == 0 && local_checks && angle_proofs.count() < inputs.len() {
            // 中断カーソルが先へ進んでいても、未証明の領域を残して完了しない。
            continue;
        }
        if changes == 0 {
            let error = LEVELS.iter().find(|v| v.0 == z).unwrap().1;
            angle_proofs.save_shared(s)?;
            error_proofs.save_shared(s)?;
            let (ok, max, valid) = audit_all_policy(s, z, error, inputs, dem, root, true, true)?;
            error_proofs = fit_cache::Verified::load_shared(s, z, inputs, "error:symmetric:v1")?;
            if !ok {
                if z == 13 {
                    repair_certify_fit(s, inputs, dem, root)?;
                    continue;
                }
                if local_checks && error_proofs.count() == inputs.len() {
                    error_proofs.clear();
                }
                s.db.execute(
                    "INSERT OR REPLACE INTO meta VALUES(?,?)",
                    params![&repair_key, s.epoch(z)?.to_string()],
                )?;
                let mut repaired = false;
                let started = Instant::now();
                let mut restored = 0usize;
                for (batch, group) in inputs.chunks(prefetch_limit).enumerate() {
                    ensure!(
                        !root.join("stop-requested").exists(),
                        "誤差修復を停止。復帰済み点は保存されています"
                    );
                    let selected = group
                        .iter()
                        .enumerate()
                        .filter(|(offset, _)| {
                            !local_checks || !error_proofs.has(batch * prefetch_limit + offset)
                        })
                        .map(|(_, input)| input.clone())
                        .collect::<Vec<_>>();
                    let group = selected.as_slice();
                    let patches = s.patches(z, &group.iter().map(rect).collect::<Vec<_>>())?;
                    let rasters = group
                        .iter()
                        .map(|input| dem.read(input))
                        .collect::<Result<Vec<_>>>()?;
                    let audits = patches
                        .par_iter()
                        .zip(group)
                        .zip(&rasters)
                        .map(|((patch, input), raster)| audit_patch(patch, input, raster))
                        .collect::<Result<Vec<_>>>()?;
                    for (((input, patch), raster), audit) in
                        group.iter().zip(&patches).zip(&rasters).zip(audits)
                    {
                        // 先行する復帰で変わった曲面は、現世代で評価し直してから点を選ぶ。
                        let audit = if patch.epoch != s.epoch(z)? {
                            audit_patch(&s.patch(z, rect(input))?, input, raster)?
                        } else {
                            audit
                        };
                        if audit.max <= error {
                            if local_checks {
                                error_proofs.refresh_shared(s)?;
                                s.db.execute(
                                    "INSERT OR REPLACE INTO audit VALUES(?,?,?,?,?,?,?)",
                                    params![
                                        z,
                                        input.x,
                                        input.y,
                                        s.epoch(z)?,
                                        audit.valid,
                                        audit.up,
                                        audit.down
                                    ],
                                )?;
                                error_proofs.mark(input);
                            }
                            continue;
                        }
                        let q = audit.candidate.context("誤差補修点なし")?;
                        let id = nearest_fine(s, z, [q[0] as f64 / 16., q[1] as f64 / 16.])?
                            .context("誤差補修の細品質点がありません")?;
                        let mut current = s.patch(z, rect(input))?;
                        repair_insert(
                            s,
                            z,
                            quant(s.point(id)?)?,
                            &mut current,
                            &mut angle_proofs,
                            &mut error_proofs,
                        )?;
                        restored += 1;
                        repaired = true;
                    }
                    angle_proofs.save_shared(s)?;
                    error_proofs.save_shared(s)?;
                    progress(
                        root,
                        json!({"stage":"certify-repair","z":z,"pass":pass,
                        "done":((batch+1)*prefetch_limit).min(inputs.len()),"total":inputs.len(),
                        "angle_verified":angle_proofs.count(),"error_verified":error_proofs.count(),
                        "restored":restored,"workers":prefetch_limit,
                        "elapsed_seconds":started.elapsed().as_secs_f64(),"complete":false}),
                    )?;
                }
                ensure!(
                    repaired || (local_checks && error_proofs.count() == inputs.len()),
                    "角度補修後の誤差を解消できません"
                );
                s.db.execute("DELETE FROM meta WHERE key=?", [&repair_key])?;
                continue;
            }
            s.db.execute("DELETE FROM meta WHERE key=?", [&repair_key])?;
            let page_workers = rayon::current_num_threads().clamp(1, 10);
            for (batch, group) in inputs.chunks(page_workers).enumerate() {
                let patches = s.patches(z, &group.iter().map(rect).collect::<Vec<_>>())?;
                s.persist_patches(
                    z,
                    &group
                        .iter()
                        .map(|i| format!("{}/{}", i.x, i.y))
                        .collect::<Vec<_>>(),
                    &patches,
                )?;
                if batch % 4 == 0 || (batch + 1) * page_workers >= inputs.len() {
                    progress(
                        root,
                        json!({"stage":"certify-pages","z":z,"done":batch*page_workers+group.len(),"total":inputs.len(),"workers":page_workers,"complete":false}),
                    )?;
                }
            }
            angle_proofs.save_shared(s)?;
            error_proofs.save_shared(s)?;
            done(
                s,
                &key,
                json!({"minimum_angle":min,"epoch":s.epoch(z)?,"maximum_directional_error":max,"valid":valid,"passes":pass,"virtual_checks":virtual_checks}),
            )?;
            s.db.execute(
                "DELETE FROM meta WHERE key=?",
                [format!("certify-cursor-{z}-v1")],
            )?;
            return Ok(());
        }
    }
}
#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq, Debug)]
struct Key(i64, i64, i64);
fn restore(
    db: &Connection,
    key: Key,
    cache: &mut BTreeMap<Key, Vec<[i32; 3]>>,
    stack: &mut BTreeSet<Key>,
) -> Result<Vec<[i32; 3]>> {
    if let Some(p) = cache.get(&key) {
        return Ok(p.clone());
    }
    ensure!(
        stack.len() < 3 && stack.insert(key),
        "親参照が循環または深さ超過"
    );
    let (ox, oy, blob): (i32, i32, Vec<u8>) = db.query_row(
        "SELECT origin_x,origin_y,payload FROM tiles WHERE z=? AND x=? AND y=?",
        params![key.0, key.1, key.2],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let parents = {
        let mut st=db.prepare("SELECT parent_z,parent_x,parent_y FROM parents WHERE z=? AND x=? AND y=? ORDER BY slot")?;
        st.query_map(params![key.0, key.1, key.2], |r| {
            Ok(Key(r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    ensure!(parents.len() <= 4, "直接親の上限超過");
    let p = parents
        .iter()
        .map(|&k| restore(db, k, cache, stack))
        .collect::<Result<Vec<_>>>()?;
    let points = natural_codec::decode_global(&blob, [ox, oy], &p)?;
    ensure!(
        u32::try_from(points.len()).is_ok(),
        "復元点数が形式のu32範囲を超過"
    );
    stack.remove(&key);
    cache.insert(key, points.clone());
    ensure!(cache.len() <= 16, "推移依存上限超過");
    Ok(points)
}
const DETAIL_REGION_ZOOM: i64 = 9;

fn allows_packing_parent(tile: Key, parent: Key) -> bool {
    let Key(z, x, y) = tile;
    let Key(parent_z, parent_x, parent_y) = parent;
    z < DETAIL_REGION_ZOOM
        || (parent_z >= DETAIL_REGION_ZOOM
            && x >> (z - DETAIL_REGION_ZOOM) == parent_x >> (parent_z - DETAIL_REGION_ZOOM)
            && y >> (z - DETAIL_REGION_ZOOM) == parent_y >> (parent_z - DETAIL_REGION_ZOOM))
}

fn check_packing_regions(c: &Connection) -> Result<()> {
    let mut query =
        c.prepare("SELECT z,x,y,parent_z,parent_x,parent_y FROM parents WHERE z>=?1")?;
    for pair in query.query_map([DETAIL_REGION_ZOOM], |r| {
        Ok((
            Key(r.get(0)?, r.get(1)?, r.get(2)?),
            Key(r.get(3)?, r.get(4)?, r.get(5)?),
        ))
    })? {
        let (tile, parent) = pair?;
        ensure!(
            allows_packing_parent(tile, parent),
            "z9 区画の外を参照する既存の圧縮結果があります。新しい出力先で圧縮してください"
        );
    }
    Ok(())
}

fn distribution(path: &Path, generation: &Value) -> Result<Connection> {
    let c = Connection::open(path)?;
    c.execute_batch("PRAGMA page_size=512;PRAGMA journal_mode=WAL;PRAGMA synchronous=FULL;PRAGMA cache_size=-65536;
 CREATE TABLE IF NOT EXISTS metadata(key TEXT PRIMARY KEY,value TEXT) WITHOUT ROWID;
 CREATE TABLE IF NOT EXISTS tiles(z INTEGER NOT NULL,x INTEGER NOT NULL,y INTEGER NOT NULL,origin_x INTEGER,origin_y INTEGER,kind TEXT,points INTEGER,xyz_sha256 TEXT,payload BLOB,depth INTEGER,PRIMARY KEY(z,x,y));
 CREATE TABLE IF NOT EXISTS parents(z INTEGER,x INTEGER,y INTEGER,slot INTEGER,parent_z INTEGER,parent_x INTEGER,parent_y INTEGER,PRIMARY KEY(z,x,y,slot)) WITHOUT ROWID;")?;
    let id = generation.to_string();
    let previous = c
        .query_row(
            "SELECT value FROM metadata WHERE key='generation_id'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    ensure!(
        previous.as_ref().is_none_or(|v| v == &id),
        "異世代の配布DBです"
    );
    c.execute(
        "INSERT OR IGNORE INTO metadata VALUES('generation_id',?)",
        [id],
    )?;
    Ok(c)
}
fn point_digest(p: &[[i32; 3]]) -> String {
    let mut h = Sha256::new();
    for p in p {
        for v in p {
            h.update(v.to_le_bytes());
        }
    }
    h.finalize().iter().map(|v| format!("{v:02x}")).collect()
}
fn pack(s: &Store, job: &Value, inputs: &[Input], root: &Path, window: &[u32]) -> Result<()> {
    pack_levels(s, job, inputs, root, window, &LEVELS)
}
fn pack_levels(
    s: &Store,
    job: &Value,
    inputs: &[Input],
    root: &Path,
    window: &[u32],
    levels: &[(i64, f64)],
) -> Result<()> {
    pack_levels_with_workers(s, job, inputs, root, window, levels, 1)
}
type PackedGeometry = (Vec<i64>, Vec<[i32; 3]>, String, [i32; 3]);
fn packed_geometry(s: &Store, z: i64, x: i64, y: i64) -> Result<PackedGeometry> {
    let side = WORLD / 2f64.powi(z as i32);
    let b = [
        x as f64 * side,
        y as f64 * side,
        (x + 1) as f64 * side,
        (y + 1) as f64 * side,
    ];
    let patch = s.patch(z, b)?;
    let selected = patch
        .model
        .base
        .support_vertices(patch.local_rect(b))
        .into_iter()
        .flat_map(|i| std::iter::once(i).chain(patch.model.base.neighbors[i].iter().copied()))
        .collect::<BTreeSet<_>>();
    ensure!(
        u32::try_from(selected.len()).is_ok(),
        "タイル支持点数が上限超過。支持点を省略しません"
    );
    let ids = selected.iter().map(|&i| patch.ids[i]).collect::<Vec<_>>();
    let points = selected
        .iter()
        .map(|&i| quant(patch.point(i)))
        .collect::<Result<Vec<_>>>()?;
    let hash = point_digest(&points);
    let origin = quant([b[0], b[1], 0.])?;
    Ok((ids, points, hash, origin))
}
fn pack_levels_with_workers(
    s: &Store,
    job: &Value,
    inputs: &[Input],
    root: &Path,
    window: &[u32],
    levels: &[(i64, f64)],
    workers: usize,
) -> Result<()> {
    let out = root.join("terrain-shared.partial.sqlite3");
    let c = distribution(&out, &job["generation_id"])?;
    check_packing_regions(&c)?;
    // 圧縮専用索引を分離し、生成中の作業DBを読み取り専用でも参照できるようにする。
    let index = Connection::open(root.join("packing-index.sqlite3"))?;
    index.execute_batch("PRAGMA journal_mode=WAL;PRAGMA synchronous=NORMAL;PRAGMA cache_size=-65536;CREATE TABLE IF NOT EXISTS packed_points(z INTEGER,x INTEGER,y INTEGER,id INTEGER,idx INTEGER,PRIMARY KEY(z,x,y,id)) WITHOUT ROWID;CREATE INDEX IF NOT EXISTS packed_id ON packed_points(z,id);CREATE TABLE IF NOT EXISTS packing_sentinels(id INTEGER PRIMARY KEY);")?;
    {
        let mut query = s.db.prepare("SELECT id FROM points WHERE guard=1")?;
        let tx = index.unchecked_transaction()?;
        for id in query.query_map([], |r| r.get::<_, i64>(0))? {
            tx.execute("INSERT OR IGNORE INTO packing_sentinels VALUES(?)", [id?])?;
        }
        tx.commit()?;
    }
    for &(z, _) in levels.iter().rev() {
        s.cache_level(z)?;
        let mut sums=s.db.prepare("SELECT (x >> ?2),(y >> ?2),sum(valid) FROM audit WHERE z=?1 GROUP BY (x >> ?2),(y >> ?2)")?;
        let valid_counts = sums
            .query_map(params![z, 14 - z], |r| {
                Ok((
                    (r.get::<_, i64>(0)?, r.get::<_, i64>(1)?),
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        let coords = inputs
            .iter()
            .map(|i| ((i.x as i64) >> (14 - z), (i.y as i64) >> (14 - z)))
            .collect::<BTreeSet<_>>();
        let coords = coords.into_iter().collect::<Vec<_>>();
        let snapshot = if workers > 1 {
            s.read_snapshot(z)?
        } else {
            None
        };
        let mut prefetched = VecDeque::new();
        for (n, (x, y)) in coords.iter().copied().enumerate() {
            let valid = valid_counts.get(&(x, y)).copied().unwrap_or(0);
            if valid == 0 {
                continue;
            }
            if prefetched.is_empty() {
                let requests = coords[n..]
                    .iter()
                    .copied()
                    .filter(|p| valid_counts.get(p).copied().unwrap_or(0) > 0)
                    .take(workers.max(1))
                    .collect::<Vec<_>>();
                let ready = if let Some(snapshot) = snapshot.as_ref() {
                    requests
                        .par_iter()
                        .map(|&(x, y)| -> Result<_> {
                            let reader = snapshot.open()?;
                            Ok(((x, y), packed_geometry(&reader, z, x, y)?))
                        })
                        .collect::<Result<Vec<_>>>()?
                } else {
                    requests
                        .iter()
                        .map(|&(x, y)| Ok(((x, y), packed_geometry(s, z, x, y)?)))
                        .collect::<Result<Vec<_>>>()?
                };
                prefetched.extend(ready);
            }
            let (key, (ids, points, hash, origin)) =
                prefetched.pop_front().context("圧縮点の準備がありません")?;
            ensure!(key == (x, y), "圧縮タイルの準備順序が異なります");
            if let Some(old) = c
                .query_row(
                    "SELECT xyz_sha256 FROM tiles WHERE z=? AND x=? AND y=?",
                    params![z, x, y],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                ensure!(old == hash, "既存パックの点集合が変化しました");
            } else {
                let local = points
                    .iter()
                    .map(|p| [p[0] - origin[0], p[1] - origin[1], p[2]])
                    .collect::<Vec<_>>();
                let mut blob = natural_codec::independent(&local)?;
                let mut kind = if blob.starts_with(b"NQZ1") {
                    "NQZ1"
                } else {
                    "NQC1"
                };
                let mut parent_keys = Vec::new();
                let mut depth = 0;
                if ![4, 6, 9, 12].contains(&z) {
                    let mut counts = BTreeMap::<Key, usize>::new();
                    if c.query_row(
                        "SELECT 1 FROM tiles WHERE z=? AND x=? AND y=?",
                        params![z - 1, x / 2, y / 2],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                    .is_some()
                    {
                        counts.insert(Key(z - 1, x / 2, y / 2), 0);
                    }
                    let mut lookup=index.prepare("SELECT x,y FROM packed_points WHERE z=? AND id=? AND NOT EXISTS(SELECT 1 FROM packing_sentinels p WHERE p.id=packed_points.id) ORDER BY y,x")?;
                    for &id in &ids {
                        for row in lookup.query_map(params![z - 1, id], |r| {
                            Ok(Key(z - 1, r.get(0)?, r.get(1)?))
                        })? {
                            let parent = row?;
                            if allows_packing_parent(Key(z, x, y), parent) {
                                *counts.entry(parent).or_default() += 1;
                            }
                        }
                    }
                    let mut ranked = counts.into_iter().collect::<Vec<_>>();
                    ranked.sort_by_key(|(k, count)| (std::cmp::Reverse(*count), *k));
                    let candidates = ranked.into_iter().take(4).map(|v| v.0).collect::<Vec<_>>();
                    let mut cache = BTreeMap::new();
                    let mut parents = Vec::new();
                    let mut parent_depth = 0;
                    for &k in &candidates {
                        let mut one = BTreeMap::new();
                        let decoded = restore(&c, k, &mut one, &mut BTreeSet::new())?;
                        cache.extend(one);
                        if cache.len() >= 16 {
                            parents.clear();
                            break;
                        }
                        parents.push(decoded);
                        let d: i64 = c.query_row(
                            "SELECT depth FROM tiles WHERE z=? AND x=? AND y=?",
                            params![k.0, k.1, k.2],
                            |r| r.get(0),
                        )?;
                        parent_depth = parent_depth.max(d + 1);
                    }
                    if !parents.is_empty() && cache.len() < 16 && parent_depth < 3 {
                        let indices = parents
                            .iter()
                            .map(|p| {
                                p.iter()
                                    .enumerate()
                                    .map(|(i, p)| ((p[0], p[1]), i))
                                    .collect::<HashMap<_, _>>()
                            })
                            .collect::<Vec<_>>();
                        let refs = points
                            .iter()
                            .map(|p| {
                                indices
                                    .iter()
                                    .enumerate()
                                    .find_map(|(slot, m)| m.get(&(p[0], p[1])).map(|&i| (slot, i)))
                            })
                            .collect::<Vec<_>>();
                        let delta = natural_codec::delta(&local, &refs, &parents)?;
                        ensure!(
                            natural_codec::decode_global(&delta, [origin[0], origin[1]], &parents)?
                                == points,
                            "差分復号不一致"
                        );
                        if delta.len() + candidates.len() * 24 < blob.len() {
                            kind = if delta.starts_with(b"NDZ1") {
                                "NDZ1"
                            } else {
                                "NDC1"
                            };
                            blob = delta;
                            parent_keys = candidates;
                            depth = parent_depth;
                        }
                    }
                }
                if kind == "NQC1" || kind == "NQZ1" {
                    ensure!(
                        natural_codec::decode_global(&blob, [origin[0], origin[1]], &[])? == points,
                        "独立復号不一致"
                    );
                }
                let tx = c.unchecked_transaction()?;
                tx.execute(
                    "INSERT INTO tiles VALUES(?,?,?,?,?,?,?,?,?,?)",
                    params![
                        z,
                        x,
                        y,
                        origin[0],
                        origin[1],
                        kind,
                        points.len(),
                        hash,
                        blob,
                        depth
                    ],
                )?;
                for (slot, k) in parent_keys.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO parents VALUES(?,?,?,?,?,?,?)",
                        params![z, x, y, slot, k.0, k.1, k.2],
                    )?;
                }
                tx.commit()?;
            }
            // 次のレベルが参照しない最詳細レベルの親索引は作らない。
            if levels.iter().any(|&(child, _)| child == z + 1) {
                // 配布DBのcommit後に停止しても、再開時に同じハッシュから検索表を再構築する。
                let tx = index.unchecked_transaction()?;
                {
                    let mut insert = tx
                        .prepare_cached("INSERT OR REPLACE INTO packed_points VALUES(?,?,?,?,?)")?;
                    for (idx, id) in ids.iter().enumerate() {
                        insert.execute(params![z, x, y, id, idx])?;
                    }
                }
                tx.commit()?;
            }
            if n % 8 == 0 {
                progress(
                    root,
                    json!({"stage":"pack","z":z,"done":n+1,"total":coords.len(),"complete":false}),
                )?;
            }
        }
    }
    if fixed_job(job) {
        c.execute("INSERT OR REPLACE INTO metadata VALUES('fixed_slope_generation',?1)",[json!({"slopeMode":"local-hermite-v1","errorEvaluationMultiplier":1,"sourceSmoothing":job["source_smoothing"],"fixedSlopeAdjustment":{"mode":"local-hermite-v1","certifiedMultiplier":1,"lodFeaturePolicy":crate::natural_lod_policy::descriptor(),"storedCoefficientBytes":0}}).to_string()])?;
    }
    for (k, v) in [
        ("format", json!("national-shared-xyz-v1")),
        ("algorithm", json!("shared-certified-local-v1")),
        ("crs", json!("EPSG:3857")),
        ("world_width_m", json!(WORLD)),
        ("common_origin_epsg3857", json!([-WORLD / 2., WORLD / 2.])),
        ("axes", json!(["east", "south", "up"])),
        (
            "quantization",
            json!({"xy_step_m":0.0625,"z_step_m":0.125,"rounding":"floor(v/step+0.5)"}),
        ),
        ("levels", job["settings"]["levels"].clone()),
        ("tile_scheme", json!("XYZ")),
        ("settings", job["settings"].clone()),
        ("source_window_z14", json!(window)),
        (
            "error_domain",
            json!(if fixed_job(job) {
                "valid smoothed DEM pixel centers; local-hermite-v1; fixed multiplier 1"
            } else {
                "valid original DEM pixel centers; base Sibson; display C1 excluded"
            }),
        ),
        (
            "scope",
            json!(if window.is_empty() {
                "national"
            } else {
                "window-test"
            }),
        ),
        ("complete", json!(false)),
        ("gpu_auxiliary_in_distribution", json!(false)),
    ] {
        c.execute(
            "INSERT OR REPLACE INTO metadata VALUES(?,?)",
            params![k, v.to_string()],
        )?;
    }
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    Ok(())
}
/// 完了・検証済みレベルだけを、全国生成を変更せず容量比較用に圧縮する。
pub fn pack_completed(source: &Path, output: &Path, zooms: &[i64]) -> Result<()> {
    let selected = zooms.iter().copied().collect::<BTreeSet<_>>();
    ensure!(
        !selected.is_empty()
            && selected.len() == zooms.len()
            && selected.iter().all(|z| (6..=13).contains(z)),
        "収録レベルが空・重複・範囲外です"
    );
    let source = source.canonicalize()?;
    let s = Store::open_read_only(&source.join("work.sqlite3"), usize::MAX)?;
    let mut job: Value = serde_json::from_slice(&fs::read(source.join("job.json"))?)?;
    ensure!(
        job["format"] == "national-shared-prepared-v1"
            && job["inputs_verified"] == true
            && (job["settings"]["profile"] == PROFILE || fixed_job(&job)),
        "未対応または未検証の入力設定です"
    );
    let identity: Value = serde_json::from_str(&s.db.query_row(
        "SELECT value FROM meta WHERE key='identity'",
        [],
        |r| r.get::<_, String>(0),
    )?)?;
    ensure!(
        identity["generation"] == job["generation_id"],
        "作業DBと設定の世代が不一致です"
    );
    let window: Vec<u32> = serde_json::from_value(identity["window"].clone())?;
    let mut checks = BTreeMap::new();
    for &z in &selected {
        let epoch = s.epoch(z)?;
        let certified = state(&s, &format!("certify-{z}"))?.context("未検証のレベルです")?;
        ensure!(
            certified["epoch"].as_i64() == Some(epoch),
            "検証後にレベルが変更されています: z{z}"
        );
        let shape = if fixed_job(&job) {
            let v = state(&s, &format!("shape-{z}"))?.context("形状監査が未完了です")?;
            ensure!(
                v["epoch"].as_i64() == Some(epoch) && v["newSharpPeaks"] == 0,
                "形状監査後にレベルが変更されています: z{z}"
            );
            v
        } else {
            Value::Null
        };
        checks.insert(
            z,
            json!({"epoch":epoch,"certified":certified,"shape":shape}),
        );
    }
    let stamp = json!({"source":source,"generationId":job["generation_id"],"levels":zooms,"sourceChecks":checks,"purpose":"capacity-comparison","detailRegionZoom":DETAIL_REGION_ZOOM,"postPackFullPixelAudit":false});
    let stamp_path = output.join("completed-level-export.json");
    if output.exists() {
        let old: Value = serde_json::from_slice(
            &fs::read(&stamp_path).context("既存の無関係な出力先は使いません")?,
        )?;
        ensure!(old == stamp, "出力先の世代・レベル・検証結果が異なります");
    } else {
        fs::create_dir_all(output)?;
        fs::write(&stamp_path, serde_json::to_vec_pretty(&stamp)?)?;
    }
    let inputs_db = Connection::open_with_flags(
        source.join("inputs.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut q = inputs_db.prepare(
        "SELECT x,y,sha256 FROM inputs WHERE state='cached' AND verified=1 ORDER BY y,x",
    )?;
    let inputs = q
        .query_map([], |r| {
            Ok(Input {
                grid_only: false,
                detail: None,
                x: r.get(0)?,
                y: r.get(1)?,
                sha: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|i| {
            window.is_empty()
                || i.x >= window[0] as i32
                    && i.x < window[2] as i32
                    && i.y >= window[1] as i32
                    && i.y < window[3] as i32
        })
        .collect::<Vec<_>>();
    ensure!(!inputs.is_empty(), "入力範囲が空です");
    job["settings"]["levels"]
        .as_array_mut()
        .context("品質表がありません")?
        .retain(|l| l["z"].as_i64().is_some_and(|z| selected.contains(&z)));
    let levels = LEVELS
        .iter()
        .copied()
        .filter(|(z, _)| selected.contains(z))
        .collect::<Vec<_>>();
    ensure!(levels.len() == selected.len(), "品質表にないレベルです");
    if !output.join("terrain-shared.sqlite3").exists() {
        let workers = std::env::var("TERRAIN_PACK_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(4)
            .clamp(1, 8);
        pack_levels_with_workers(&s, &job, &inputs, output, &window, &levels, workers)?;
        for (&z, v) in &checks {
            ensure!(
                s.epoch(z)? == v["epoch"].as_i64().unwrap(),
                "圧縮中に元レベルが変更されました: z{z}"
            );
        }
        let roundtrip = verify_distribution(output)?;
        let report = json!({"integer_roundtrip":roundtrip,"completedLevelExport":stamp});
        finalize(output, &window, &report)?;
        fs::write(
            output.join("verify.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
    }
    progress(
        output,
        json!({"stage":"complete","complete":true,"scope":"completed-level-comparison","levels":zooms}),
    )?;
    Ok(())
}

fn distribution_path(root: &Path) -> PathBuf {
    let partial = root.join("terrain-shared.partial.sqlite3");
    if partial.exists() {
        partial
    } else {
        root.join("terrain-shared.sqlite3")
    }
}
fn finalize(root: &Path, window: &[u32], report: &Value) -> Result<()> {
    let partial = root.join("terrain-shared.partial.sqlite3");
    let target = root.join("terrain-shared.sqlite3");
    ensure!(!target.exists(), "完成SQLiteを上書きしません");
    {
        let c = Connection::open(&partial)?;
        let tx = c.unchecked_transaction()?;
        for (k, v) in [
            ("complete", json!(true)),
            ("national_complete", json!(window.is_empty())),
            ("verification", report.clone()),
        ] {
            tx.execute(
                "INSERT OR REPLACE INTO metadata VALUES(?,?)",
                params![k, v.to_string()],
            )?;
        }
        tx.commit()?;
        c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);PRAGMA journal_mode=DELETE")?;
    }
    for attempt in 0..40 {
        match fs::rename(&partial, &target) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 39 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!()
}
fn verify_distribution(root: &Path) -> Result<Value> {
    let c = Connection::open_with_flags(
        distribution_path(root),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    ensure!(
        c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))? == "ok",
        "配布DBが破損"
    );
    let mut st = c.prepare("SELECT z,x,y,xyz_sha256 FROM tiles ORDER BY z,y,x")?;
    let mut rows = st.query([])?;
    let mut count = 0;
    let mut max_deps = 0;
    while let Some(r) = rows.next()? {
        let k = Key(r.get(0)?, r.get(1)?, r.get(2)?);
        let expected: String = r.get(3)?;
        let mut cache = BTreeMap::new();
        let p = restore(&c, k, &mut cache, &mut BTreeSet::new())?;
        ensure!(
            point_digest(&p) == expected,
            "整数復号ハッシュ不一致: {k:?}"
        );
        max_deps = max_deps.max(cache.len());
        count += 1;
    }
    Ok(json!({"tiles":count,"maximum_dependency_tiles":max_deps,"integer_roundtrip":true}))
}
#[cfg(test)]
fn audit_saved(root: &Path, inputs: &[Input], dem: &mut Dem) -> Result<Value> {
    audit_saved_levels(root, inputs, dem, &LEVELS)
}
#[cfg(test)]
fn audit_saved_levels(
    root: &Path,
    inputs: &[Input],
    dem: &mut Dem,
    levels: &[(i64, f64)],
) -> Result<Value> {
    let c = Connection::open_with_flags(
        distribution_path(root),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let work = Connection::open(root.join("verified.sqlite3"))?;
    work.execute_batch("CREATE TABLE IF NOT EXISTS audits(z INTEGER,x INTEGER,y INTEGER,hash TEXT,valid INTEGER,up REAL,down REAL,PRIMARY KEY(z,x,y)) WITHOUT ROWID")?;
    let source = inputs
        .iter()
        .map(|i| ((i.x, i.y), i))
        .collect::<HashMap<_, _>>();
    let mut shape_pixels = 0u64;
    let mut tested = 0u64;
    let mut maximum_up = 0f64;
    let mut maximum_down = 0f64;
    for &(z, error) in levels.iter().rev() {
        let mut curves: BTreeMap<Key, crate::natural_regional_surface::Fast> = BTreeMap::new();
        let mut curve_order = VecDeque::new();
        let mut curve_points = 0usize;
        for (n, i) in inputs.iter().enumerate() {
            let key = Key(z, (i.x as i64) >> (14 - z), (i.y as i64) >> (14 - z));
            let checksum = c
                .query_row(
                    "SELECT xyz_sha256 FROM tiles WHERE z=? AND x=? AND y=?",
                    params![key.0, key.1, key.2],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            let Some(checksum) = checksum else {
                ensure!(
                    dem.read(i)?.iter().all(|v| !v.is_finite()),
                    "有効画素を含む保存タイルがありません"
                );
                continue;
            };
            let audit_key = format!(
                "direct-certified-angle-v6:fixed={}:E{error}:guard{}:{checksum}",
                dem.root.is_file(),
                fixed_shape::peak_guard(z)
            );
            if let Some(old) = work
                .query_row(
                    "SELECT hash FROM audits WHERE z=? AND x=? AND y=?",
                    params![z, i.x, i.y],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                if old == audit_key {
                    continue;
                }
            }
            if !curves.contains_key(&key) {
                let p = restore(&c, key, &mut BTreeMap::new(), &mut BTreeSet::new())?;
                let side = WORLD / 2f64.powi(key.0 as i32);
                let points = p
                    .into_iter()
                    .map(|p| {
                        [
                            p[0] as f64 / 16. - key.1 as f64 * side,
                            p[1] as f64 / 16. - key.2 as f64 * side,
                            p[2] as f64 / 8.,
                        ]
                    })
                    .collect();
                let model = crate::natural_regional_surface::Fast::certified(points)?
                    .with_fixed_slope(dem.root.is_file());
                while curve_points + model.base.points.len() > 500_000 && !curves.is_empty() {
                    if let Some(old) = curve_order.pop_front() {
                        if let Some(m) = curves.remove(&old) {
                            curve_points -= m.base.points.len();
                        }
                    }
                }
                curve_points += model.base.points.len();
                curves.insert(key, model);
                curve_order.push_back(key);
            }
            let model = &curves[&key];
            let side = WORLD / 2f64.powi(z as i32);
            let b = rect(i);
            let local = [
                b[0] - key.1 as f64 * side,
                b[1] - key.2 as f64 * side,
                b[2] - key.1 as f64 * side,
                b[3] - key.2 as f64 * side,
            ];
            ensure!(
                minimum_angle_surface(&model.base, local) >= 10. - 1e-7,
                "保存後の最小角監査が未達 z{z}"
            );
            let raster = dem.read(i)?;
            let blocks = (0..16)
                .into_par_iter()
                .map(|block| -> Result<(f64, f64, u64)> {
                    if z == 13 && i.native_detail() {
                        let mut w = Work::default();
                        let a = detail::audit(i, &raster, [0, block * 16, 256, (block + 1) * 16], f64::INFINITY, |q| {
                            model.evaluate([q[0] - key.1 as f64 * side, q[1] - key.2 as f64 * side], &mut w)
                        })?;
                        return Ok((a.up, a.down, a.valid));
                    }
                    let mut w = Work::default();
                    let mut up = 0f64;
                    let mut down = 0f64;
                    let mut valid = 0;
                    for index in block * 4096..(block + 1) * 4096 {
                        let h = raster[index];
                        if !h.is_finite() {
                            continue;
                        }
                        let q = [
                            (i.x as f64 * 256. + (index % 256) as f64 + 0.5) * STEP,
                            (i.y as f64 * 256. + (index / 256) as f64 + 0.5) * STEP,
                        ];
                        let delta = model.evaluate(
                            [q[0] - key.1 as f64 * side, q[1] - key.2 as f64 * side],
                            &mut w,
                        )? - h;
                        up = up.max(delta);
                        down = down.max(-delta);
                        valid += 1;
                    }
                    Ok((up, down, valid))
                })
                .collect::<Result<Vec<_>>>()?;
            if model.is_fixed_slope() {
                shape_pixels += fixed_shape::audit_saved(
                    model,
                    [key.1 as f64 * side, key.2 as f64 * side],
                    i,
                    &source,
                    dem,
                    z,
                )?;
            }
            let up = blocks.iter().map(|v| v.0).fold(0f64, f64::max);
            let down = blocks.iter().map(|v| v.1).fold(0f64, f64::max);
            let valid: u64 = blocks.iter().map(|v| v.2).sum();
            ensure!(
                up <= error + 1e-7 && down <= error + 1e-7,
                "保存後の全画素監査未達 z{z} {}/{} up={up} down={down}",
                i.x,
                i.y
            );
            work.execute(
                "INSERT OR REPLACE INTO audits VALUES(?,?,?,?,?,?,?)",
                params![z, i.x, i.y, audit_key, valid, up, down],
            )?;
            tested += valid;
            maximum_up = maximum_up.max(up);
            maximum_down = maximum_down.max(down);
            if n % 8 == 0 {
                progress(
                    root,
                    json!({"stage":"verify-saved-dem","z":z,"done":n+1,"total":inputs.len(),"pixels_this_run":tested,"complete":false}),
                )?;
            }
        }
    }
    let(count,total,up,down):(i64,i64,f64,f64)=work.query_row("SELECT count(*),coalesce(sum(valid),0),coalesce(max(up),0),coalesce(max(down),0) FROM audits",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    Ok(
        json!({"audit_blocks":count,"total_audited_pixels":total,"maximum_up":up,"maximum_down":down,"newly_tested_pixels":tested,"maximum_up_this_run":maximum_up,"maximum_down_this_run":maximum_down,"evaluator":if dem.root.is_file(){"local-hermite-v1 multiplier 1 / decoded-distribution-XYZ"}else{"direct-Sibson / decoded-distribution-XYZ"},"shape_audited_pixels_this_run":shape_pixels,"new_sharp_peaks":if dem.root.is_file(){Some(0)}else{None},"peak_guard_metres_by_zoom":if dem.root.is_file(){Some(crate::natural_lod_policy::descriptor())}else{None},"all_valid_pixels":true}),
    )
}
fn verify_seams(root: &Path) -> Result<Value> {
    let job: Value = serde_json::from_slice(&fs::read(root.join("job.json"))?)?;
    let slope_fixed = fixed_job(&job);

    let c = Connection::open_with_flags(
        distribution_path(root),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut st = c.prepare("SELECT z,x,y FROM tiles ORDER BY z,y,x")?;
    let keys = st
        .query_map([], |r| Ok(Key(r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let mut maximum_h = 0f64;
    let mut maximum_g = 0f64;
    let mut checked = 0;
    for &key in &keys {
        for axis in [0, 1] {
            let other = Key(
                key.0,
                key.1 + if axis == 0 { 1 } else { 0 },
                key.2 + if axis == 1 { 1 } else { 0 },
            );
            if !keys.contains(&other) {
                continue;
            }
            let side = WORLD / 2f64.powi(key.0 as i32);
            let origin = [key.1 as f64 * side, key.2 as f64 * side];
            let models = [key, other].map(|k| -> Result<_> {
                let points = restore(&c, k, &mut BTreeMap::new(), &mut BTreeSet::new())?
                    .iter()
                    .map(|p| {
                        [
                            p[0] as f64 / 16. - origin[0],
                            p[1] as f64 / 16. - origin[1],
                            p[2] as f64 / 8.,
                        ]
                    })
                    .collect();
                crate::natural_regional_surface::Fast::certified(points)
                    .map(|m| m.with_fixed_slope(slope_fixed))
            });
            let [a, b] = models;
            let (a, b) = (a?, b?);
            let (ag, bg) = (
                crate::natural_local_gradient::local_gradients(&a),
                crate::natural_local_gradient::local_gradients(&b),
            );
            let mut aw = Work::default();
            let mut bw = Work::default();
            let side = WORLD / 2f64.powi(key.0 as i32);
            for n in 0..=16 {
                let u = n as f64 / 16.;
                let q = if axis == 0 {
                    [(key.1 + 1) as f64 * side, (key.2 as f64 + u) * side]
                } else {
                    [(key.1 as f64 + u) * side, (key.2 + 1) as f64 * side]
                };
                let q = [q[0] - origin[0], q[1] - origin[1]];
                maximum_h =
                    maximum_h.max((a.evaluate(q, &mut aw)? - b.evaluate(q, &mut bw)?).abs());
                let mut grad = [[0.; 2]; 2];
                for (k, (m, g, w)) in [(&a, &ag, &mut aw), (&b, &bg, &mut bw)]
                    .into_iter()
                    .enumerate()
                {
                    for (i, weight) in m.basis(q, w)? {
                        for axis in 0..2 {
                            grad[k][axis] += weight * g[i][axis];
                        }
                    }
                }
                maximum_g = maximum_g
                    .max((grad[0][0] - grad[1][0]).abs())
                    .max((grad[0][1] - grad[1][1]).abs());
                checked += 1;
            }
        }
    }
    ensure!(
        maximum_h < 1e-6 && maximum_g < 1e-6,
        "同品質の保存境界が不一致: height={maximum_h} gradient={maximum_g}"
    );
    Ok(
        json!({"samples":checked,"maximum_height_difference":maximum_h,"maximum_gradient_difference":maximum_g,"scope":"same-quality / decoded-XYZ"}),
    )
}
/// 保存済み全国キューの先頭だけを複製環境で測る。元キューは別名で保持する。
fn timed<T>(root: &Path, name: &str, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    let result = operation();
    let path = root.join("timings.json");
    let mut values: Value = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(json!({}));
    let seconds = start.elapsed().as_secs_f64();
    let previous = values[name]["accumulated_seconds"]
        .as_f64()
        .or_else(|| values[name]["seconds"].as_f64())
        .unwrap_or(0.);
    values[name] =
        json!({"seconds":seconds,"accumulated_seconds":previous+seconds,"ok":result.is_ok()});
    fs::write(path, serde_json::to_vec_pretty(&values)?)?;
    result
}
// 削減キューは誤差適合の完了後にだけ確定する。初期再開では適合を繰り返さない。
// certify中に監査違反を検出した場合の明示的fit_finest呼出しは、この判定を通らない。
fn initial_fit_required(s: &Store) -> Result<bool> {
    Ok(state(s, "fit-13")?.is_none()
        || (state(s, "prune-queue-13")?.is_none() && state(s, "prune-13")?.is_none()))
}
fn configured_threads(default: usize) -> usize {
    let available = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    std::env::var("TERRAIN_PRUNE_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
        .clamp(1, available)
}
/// 性能試験用コピーで、同世代の形状検出を変更せず比較する。
pub fn benchmark_shape(
    root: &Path,
    z: i64,
    start: usize,
    count: usize,
    output: &Path,
) -> Result<()> {
    ensure!(
        (6..=13).contains(&z) && count > 0 && count <= 1024,
        "比較範囲が不正です"
    );
    let probe = Connection::open_with_flags(
        root.join("work.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    ensure!(
        probe
            .query_row(
                "SELECT value FROM meta WHERE key='benchmark_only'",
                [],
                |r| r.get::<_, String>(0)
            )
            .optional()?
            .as_deref()
            == Some("true"),
        "性能試験用コピーだけを指定できます"
    );
    drop(probe);
    let s = Store::open(&root.join("work.sqlite3"), usize::MAX)?;
    let job: Value = serde_json::from_slice(&fs::read(root.join("job.json"))?)?;
    let c = Connection::open_with_flags(
        root.join("inputs.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut stmt = c.prepare(
        "SELECT x,y,sha256 FROM inputs WHERE state='cached' AND verified=1 ORDER BY y,x",
    )?;
    let inputs = stmt
        .query_map([], |r| {
            Ok(Input {
                grid_only: false,
                detail: None,
                x: r.get(0)?,
                y: r.get(1)?,
                sha: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(!inputs.is_empty(), "比較対象の原本がありません");
    s.cache_level(z)?;
    let mut dem = Dem {
        root: job["identity"]["cache"]
            .as_str()
            .context("元DEMキャッシュなし")?
            .into(),
        cache: HashMap::new(),
        order: VecDeque::new(),
    };
    let result = fixed_shape::benchmark(&s, z, &inputs, &mut dem, start, count)?;
    fs::write(output, serde_json::to_vec_pretty(&result)?)?;
    Ok(())
}
/// 本番と分離した限定キューで、同じ削減・誤差証明を計測する。配布物は作らない。
pub fn benchmark_prune(root: &Path, z: i64, limit: usize) -> Result<()> {
    ensure!((6..=13).contains(&z), "比較対象のzは6〜13です");
    let probe = Connection::open_with_flags(
        root.join("work.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    for key in ["benchmark_only", "benchmark_prune_only"] {
        ensure!(
            probe
                .query_row("SELECT value FROM meta WHERE key=?", [key], |r| r
                    .get::<_, String>(0))
                .optional()?
                .as_deref()
                == Some("true"),
            "性能試験用コピーだけを指定できます: {key}"
        );
    }
    let count: u64 = probe.query_row("SELECT count(*) FROM prune_queue WHERE z=?", [z], |r| {
        r.get(0)
    })?;
    ensure!(
        count > 0 && count <= 100000,
        "性能試験のキューは1〜100000候補です"
    );
    drop(probe);
    let lock = Connection::open(root.join("engine-lock.sqlite3"))?;
    lock.busy_timeout(std::time::Duration::ZERO)?;
    lock.execute_batch("CREATE TABLE IF NOT EXISTS lock(id INTEGER); BEGIN EXCLUSIVE")?;
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(configured_threads(12))
        .build_global();
    let (s, job, mut inputs) = initialize_internal(root, limit, &[], true)?;
    if z == 13 || job["source_smoothing"]["coarseReference"] == "merged-grid-v1" {
        detail::attach(&job, &mut inputs, None)?;
        for input in &mut inputs {
            input.grid_only = z != 13;
        }
    }
    let mut dem = Dem {
        root: job["identity"]["cache"]
            .as_str()
            .context("元DEMキャッシュなし")?
            .into(),
        cache: HashMap::new(),
        order: VecDeque::new(),
    };
    let error = LEVELS.iter().find(|v| v.0 == z).unwrap().1;
    parallel_prune::run(
        &s,
        z,
        if z == 13 { 13 } else { z + 1 },
        error,
        &inputs,
        &mut dem,
        root,
        rayon::current_num_threads().min(inputs.len()),
    )
}
fn finalize_saved_checkpoint(
    s: &Store,
    job: &Value,
    inputs: &[Input],
    root: &Path,
    window: &[u32],
) -> Result<()> {
    ensure!(
        !root.join("terrain-shared.sqlite3").exists(),
        "完成SQLiteを上書きしません"
    );
    let started = Instant::now();
    let seams = verify_seams(root)?;
    fs::write(root.join("seams.json"), serde_json::to_vec_pretty(&seams)?)?;
    progress(
        root,
        json!({"stage":"verify-saved-identity","phase":"integer-roundtrip","complete":false,"note":"整数XYZ・SHA-256・親参照を照合中"}),
    )?;
    let report = verify_distribution(root)?;
    let saved_audit = timed(root, "verify-saved-identity", || {
        saved_identity::verify(s, job, inputs, root)
    })?;
    fs::write(
        root.join("saved-audit.json"),
        serde_json::to_vec_pretty(&saved_audit)?,
    )?;
    fs::write(
        root.join("verify.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    let verification = json!({"engine_sha256":natural_inventory::hash_file(&std::env::current_exe()?)?,"generation_id":job["generation_id"],"window":window,"integer_roundtrip":report,"saved_dem":saved_audit,"same_quality_seams":seams,"minimum_angle_degrees":10,"support_certified":true});
    finalize(root, &window, &verification)?;
    progress(
        root,
        json!({"stage":"complete","scope":if window.is_empty(){"national"}else{"window-test"},"seconds":started.elapsed().as_secs_f64(),"complete":true,"national_complete":window.is_empty(),"distributable":true,"verification":verification}),
    )?;
    Ok(())
}
pub fn execute(root: &Path, limit: usize, mode: &str, window: Vec<u32>) -> Result<()> {
    let workers = std::thread::available_parallelism()
        .map(|v| (v.get() / 2).max(1))
        .unwrap_or(1);
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(configured_threads(workers))
        .build_global();
    if (mode == "run" || mode == "finalize-saved") && window.is_empty() {
        let proof: Value = serde_json::from_slice(
            &fs::read(root.join("ready.json"))
                .context("全国実行の事前検証が必要です: terrain-gsi-dem qualify")?,
        )?;
        let job: Value = serde_json::from_slice(&fs::read(root.join("job.json"))?)?;
        ensure!(
            proof["ready_to_generate"] == true
                && job["ready_to_generate"] == true
                && proof["generation_id"] == job["generation_id"],
            "全国実行の検証世代が違います"
        );
        let hash = natural_inventory::hash_file(&std::env::current_exe()?)?;
        ensure!(
            proof["engine_sha256"] == hash,
            "検証後に生成器が変化しました。事前検証を再実行してください"
        );
    }
    let lock = Connection::open(root.join("engine-lock.sqlite3"))?;
    lock.busy_timeout(std::time::Duration::ZERO)?;
    lock.execute_batch("CREATE TABLE IF NOT EXISTS lock(id INTEGER);BEGIN EXCLUSIVE")?;
    let window = if (mode == "verify" || mode == "finalize-saved") && window.is_empty() {
        let c = Connection::open_with_flags(
            root.join("work.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let raw: String = c.query_row("SELECT value FROM meta WHERE key='identity'", [], |r| {
            r.get(0)
        })?;
        let v: Value = serde_json::from_str(&raw)?;
        serde_json::from_value(v["window"].clone())?
    } else {
        window
    };
    let result = (|| -> Result<()> {
        let (s, job, mut inputs) = initialize(root, limit, &window)?;
        if mode == "finalize-saved" {
            return finalize_saved_checkpoint(&s, &job, &inputs, root, &window);
        }
        detail::attach(&job, &mut inputs, (!window.is_empty()).then_some(root))?;
        if mode == "init" {
            progress(
                root,
                json!({"stage":"initialized","inputs":inputs.len(),"complete":false}),
            )?;
            return Ok(());
        }
        let cache = job["identity"]["cache"]
            .as_str()
            .context("元DEMキャッシュなし")?;
        let mut dem = Dem {
            root: cache.into(),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        if fixed_job(&job) {
            let raw_root = Path::new(
                job["identity"]["raw_cache"]
                    .as_str()
                    .context("原DEMキャッシュなし")?,
            );
            for (batch, group) in inputs.chunks(128).enumerate() {
                group.par_iter().try_for_each(|i| -> Result<()> {
                    let p = raw_root
                        .join("14")
                        .join(i.x.to_string())
                        .join(format!("{}.png", i.y));
                    ensure!(
                        natural_inventory::hash_file(&p)? == i.sha,
                        "原DEMが変更されています {}/{}",
                        i.x,
                        i.y
                    );
                    Ok(())
                })?;
                if batch % 8 == 0 {
                    progress(
                        root,
                        json!({"stage":"check-raw-dem","done":((batch+1)*128).min(inputs.len()),"total":inputs.len(),"complete":false}),
                    )?;
                }
            }
        }
        // 初期点準備もPNG原本のSHA256と復号を全件検査する。
        let seeding = mode == "run"
            && !root.join("terrain-shared.sqlite3").exists()
            && state(&s, "seed-global-v1")?.is_none()
            && state(&s, "fit-13")?.is_none();
        if seeding {
            if fixed_job(&job) && job["settings"]["generation"]["seed_mode"] != "merged-dem-v1" {
                timed(root, "seed-fixed-reference", || {
                    seed_reference(&s, &job, &inputs, &mut dem, root, &window)
                })?;
            } else {
                timed(root, "seed-global", || seed_global(&s, &inputs, &dem, root))?;
            }
        }
        if fixed_job(&job) && state(&s, "fit-13")?.is_none() {
            timed(root, "seed-fixed-features", || {
                seed_fixed_features(&s, &inputs, &mut dem, root)
            })?;
        }
        // 再開時も原本変更を見逃さない。前回の監査結果だけで入力を信用しない。
        for (batch, group) in inputs.chunks(128).enumerate().filter(|_| !seeding) {
            // 検査内容は保ち、復号と原本照合を独立タイルごとに並列化する。
            dem.read_many(group)?;
            progress(
                root,
                json!({"stage":"check-inputs","done":((batch+1)*128).min(inputs.len()),"total":inputs.len(),"complete":false}),
            )?;
        }
        if mode == "verify" || root.join("terrain-shared.sqlite3").exists() {
            let report = verify_distribution(root)?;
            let audit = saved_identity::verify(&s, &job, &inputs, root)?;
            let seams = verify_seams(root)?;
            let result = json!({"integers":report,"saved_dem":audit,"seams":seams});
            fs::write(
                root.join("verify.json"),
                serde_json::to_vec_pretty(&result)?,
            )?;
            progress(
                root,
                json!({"stage":"complete","scope":if window.is_empty(){"national"}else{"window-test"},"complete":true,"national_complete":window.is_empty(),"verification":result}),
            )?;
            return Ok(());
        }
        if initial_fit_required(&s)? {
            timed(root, "fit-13", || fit_finest(&s, &inputs, &mut dem, root))?;
        }
        timed(root, "prune-13", || {
            prune(&s, 13, 13, FINEST_ERROR, &inputs, &mut dem, root)
        })?;
        timed(root, "certify-13", || {
            certify(&s, 13, &inputs, &mut dem, root)
        })?;
        timed(root, "fixed-shape-13", || {
            fixed_shape::certify(&s, 13, &inputs, &mut dem, root)
        })?;
        use_coarse_reference(&job, &mut inputs, &mut dem);
        for pair in LEVELS.windows(2) {
            let (fine, _) = pair[0];
            let (z, e) = pair[1];
            let finer_epoch = s.epoch(fine)?;
            timed(root, &format!("prune-{z}"), || {
                prune(
                    &s,
                    z,
                    fine,
                    if fixed_job(&job) {
                        crate::natural_lod_policy::prune_target(z, e)
                    } else {
                        e
                    },
                    &inputs,
                    &mut dem,
                    root,
                )
            })?;
            if z == 12 && s.epoch(13)? != finer_epoch {
                // 共通点を追加した場合は z13 の誤差、角度、形状を元の基準で再確認する。
                let mut native = inputs.clone();
                for input in &mut native {
                    input.grid_only = false;
                }
                certify(&s, 13, &native, &mut dem, root)?;
                fixed_shape::certify(&s, 13, &native, &mut dem, root)?;
            }
            timed(root, &format!("certify-{z}"), || {
                certify(&s, z, &inputs, &mut dem, root)
            })?;
            timed(root, &format!("fixed-shape-{z}"), || {
                fixed_shape::certify(&s, z, &inputs, &mut dem, root)
            })?;
        }
        for &(z, _) in &LEVELS {
            if z == 13 {
                continue;
            }
            let missing:i64=s.db.query_row("SELECT count(*) FROM active a WHERE a.z=? AND NOT EXISTS(SELECT 1 FROM active b WHERE b.z=? AND b.id=a.id)",params![z,z+1],|r|r.get(0))?;
            ensure!(missing == 0, "粗品質の点が細品質に含まれていません: z{z}");
        }
        timed(root, "pack", || pack(&s, &job, &inputs, root, &window))?;
        finalize_saved_checkpoint(&s, &job, &inputs, root, &window)
    })();
    if let Err(e) = &result {
        let _ = natural_inventory::progress(
            root,
            json!({"stage":"paused-error","error":format!("{e:#}"),"complete":false,"distributable":false,"checkpoint":"work.sqlite3"}),
        );
    }
    result
}
#[cfg(test)]
mod tests {
    #[test]
    fn packing_parents_stay_in_the_same_z9_region() -> anyhow::Result<()> {
        use super::{Key, allows_packing_parent, check_packing_regions, distribution};

        assert!(allows_packing_parent(Key(8, 8, 8), Key(7, 3, 4)));
        assert!(allows_packing_parent(Key(10, 10, 12), Key(9, 5, 6)));
        assert!(!allows_packing_parent(Key(10, 10, 12), Key(9, 4, 6)));
        assert!(!allows_packing_parent(Key(10, 10, 12), Key(9, 5, 5)));
        assert!(!allows_packing_parent(Key(9, 5, 6), Key(8, 2, 3)));
        assert!(allows_packing_parent(Key(13, 95, 111), Key(12, 40, 48)));
        assert!(!allows_packing_parent(Key(13, 95, 111), Key(12, 48, 48)));

        let c = distribution(
            std::path::Path::new(":memory:"),
            &serde_json::json!("packing-regions"),
        )?;
        c.execute("INSERT INTO parents VALUES(10,10,12,0,9,5,6)", [])?;
        check_packing_regions(&c)?;
        c.execute("INSERT INTO parents VALUES(10,10,12,1,9,4,6)", [])?;
        assert!(check_packing_regions(&c).is_err());
        Ok(())
    }

    #[test]
    fn shape_progress_preserves_parent_pass_across_nested_certification() {
        let mut initial = serde_json::json!({"stage":"certify","z":13,"pass":1});
        super::annotate_progress(&mut initial);
        assert!(initial.get("shape_pass").is_none());
        {
            let _outer = super::ShapeProgress::enter(13, 7);
            let mut nested = initial.clone();
            super::annotate_progress(&mut nested);
            assert_eq!(nested["pass"], 1);
            assert_eq!(nested["shape_pass"], 7);
            assert_eq!(nested["phase"], "fixed-shape");
            {
                let _inner = super::ShapeProgress::enter(12, 3);
                let mut other = serde_json::json!({"z":12,"pass":2});
                super::annotate_progress(&mut other);
                assert_eq!(other["shape_pass"], 3);
            }
            let mut restored = initial.clone();
            super::annotate_progress(&mut restored);
            assert_eq!(restored["shape_pass"], 7);
            let mut other = serde_json::json!({"z":12,"pass":1});
            super::annotate_progress(&mut other);
            assert!(other.get("phase").is_none());
        }
        super::annotate_progress(&mut initial);
        assert!(initial.get("shape_pass").is_none());
    }
    use super::*;
    fn temporary() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "natural-pipeline-{}-{}-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }
    pub(super) fn fixture(root: &Path) -> Result<()> {
        fs::create_dir_all(root.join("cache/14/14500"))?;
        let mut raw = Vec::new();
        {
            let mut e = png::Encoder::new(&mut raw, 256, 256);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            e.write_header()?
                .write_image_data(&vec![0; 256 * 256 * 3])?;
        }
        fs::write(root.join("cache/14/14500/6400.png"), &raw)?;
        let job = json!({"format":"national-shared-prepared-v1","inputs_verified":true,"generation_id":"test","settings":serde_json::from_str::<Value>(include_str!("../settings.json"))?,"identity":{"cache":root.join("cache").to_string_lossy()}});
        fs::write(root.join("job.json"), serde_json::to_vec(&job)?)?;
        let c = Connection::open(root.join("inputs.sqlite3"))?;
        c.execute_batch(
            "CREATE TABLE inputs(x INTEGER,y INTEGER,state TEXT,sha256 TEXT,verified INTEGER)",
        )?;
        c.execute(
            "INSERT INTO inputs VALUES(14500,6400,'cached',?,1)",
            [natural_inventory::hash(&raw)],
        )?;
        fs::create_dir_all(root.join("cache/14/14502"))?;
        fs::write(root.join("cache/14/14502/6400.png"), &raw)?;
        c.execute(
            "INSERT INTO inputs VALUES(14502,6400,'cached',?,1)",
            [natural_inventory::hash(&raw)],
        )?;
        Ok(())
    }
    #[test]
    fn fixed_national_pipeline_uses_smoothed_surface_for_every_level_and_import() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let raw = temp.path().join("raw");
        fixture(&raw)?;
        let window = vec![14500, 6400, 14504, 6402];
        execute(&raw, 131072, "run", window.clone())?;
        let seed_path = temp.path().join("seed.sqlite3");
        let mut seed = Connection::open(&seed_path)?;
        yamamuki_data_sqlite::initialize(&seed)?;
        yamamuki_terrain::import::import_shared(
            &mut seed,
            &raw.join("terrain-shared.sqlite3"),
            "test-source",
        )?;
        drop(seed);
        // 初期XYが平坦な配置でも、山頂を保護した非平坦な基準へ再適合する。
        let inventory = Connection::open(raw.join("inputs.sqlite3"))?;
        for tx in [14500, 14502] {
            let mut image = Vec::with_capacity(256 * 256 * 3);
            for y in 0..256 {
                for x in 0..256 {
                    let dx = x as f64 - 127.;
                    let dy = y as f64 - 131.;
                    let h = 180. * (-(dx * dx + dy * dy) / (2. * 32f64.powi(2))).exp();
                    let cm = (h * 100.).round() as u32;
                    image.extend([(cm >> 16) as u8, (cm >> 8) as u8, cm as u8]);
                }
            }
            let mut png = Vec::new();
            let mut encoder = png::Encoder::new(&mut png, 256, 256);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header()?.write_image_data(&image)?;
            fs::write(raw.join(format!("cache/14/{tx}/6400.png")), &png)?;
            inventory.execute(
                "UPDATE inputs SET sha256=?2 WHERE x=?1",
                params![tx, natural_inventory::hash(&png)],
            )?;
        }
        drop(inventory);
        let cache = temp.path().join("smooth");
        crate::national_smoothing::prepare(&raw, &cache)?;
        let fixed = temp.path().join("fixed");
        crate::national_smoothing::prepare_fixed(
            &raw,
            &cache.join("smoothed-dem.work.sqlite3"),
            &seed_path,
            &fixed,
        )?;
        execute(&fixed, 131072, "run", window)?;
        execute(&fixed, 131072, "verify", vec![])?;
        let target = temp.path().join("fixed.sqlite3");
        let mut target_db = Connection::open(&target)?;
        yamamuki_data_sqlite::initialize(&target_db)?;
        yamamuki_terrain::import::import_shared(
            &mut target_db,
            &fixed.join("terrain-shared.sqlite3"),
            "test-fixed",
        )?;
        let settings = target_db
            .prepare("SELECT z,settings_json FROM terrain_levels ORDER BY z")?
            .query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            settings.iter().map(|v| v.0).collect::<Vec<_>>(),
            (6..=13).collect::<Vec<_>>()
        );
        for (_, raw) in settings {
            let v: Value = serde_json::from_str(&raw)?;
            assert_eq!(v["slopeMode"], "local-hermite-v1");
            assert_eq!(v["errorReference"], "smoothed-dem");
        }
        let meta: Value = serde_json::from_str(&target_db.query_row(
            "SELECT metadata_json FROM datasets",
            [],
            |r| r.get::<_, String>(0),
        )?)?;
        assert_eq!(meta["generation"]["errorEvaluationMultiplier"], 1);
        assert_eq!(
            meta["generation"]["sourceSmoothing"]["mode"],
            "ridge-preserving-gaussian-v2"
        );
        fs::write(raw.join("cache/14/14500/6400.png"), b"changed")?;
        assert!(execute(&fixed, 131072, "verify", vec![]).is_err());
        Ok(())
    }
    #[test]
    fn regional_dem_cache_can_hold_the_whole_input_with_bounded_memory() {
        assert_eq!(configured_dem_cache_limit(None), 4096);
        assert_eq!(configured_dem_cache_limit(Some("4726")), 4726);
        assert_eq!(configured_dem_cache_limit(Some("999999")), 8192);
        assert_eq!(configured_dem_cache_limit(Some("0")), 128);
        assert_eq!(configured_dem_cache_limit(Some("-1")), 4096);
        assert_eq!(configured_dem_cache_limit(Some("invalid")), 4096);
    }
    #[test]
    fn symmetric_quality_accepts_equal_rises_and_drops_and_rejects_old_jobs() -> Result<()> {
        for &(_, e) in &LEVELS {
            assert_eq!(score(e), e);
            assert_eq!(score(-e), e);
            assert!(score(e + 0.125) > e);
            assert!(score(-e - 0.125) > e);
        }
        let root = temporary();
        fixture(&root)?;
        let mut job: Value = serde_json::from_slice(&fs::read(root.join("job.json"))?)?;
        job["settings"]["profile"] = json!("sibson-shared-no-lpf-z6-z13");
        fs::write(root.join("job.json"), serde_json::to_vec(&job)?)?;
        assert!(initialize(&root, 4096, &[14500, 6400, 14503, 6401]).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn symmetric_audit_and_fast_bound_treat_equal_offsets_identically() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, _, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let i = &inputs[0];
        let b = rect(i);
        let mut p = s.patch(13, b)?;
        let raster = vec![100.; 65536];
        for offset in [FINEST_ERROR - 0.125, FINEST_ERROR + 0.125] {
            let mut measured = Vec::new();
            for sign in [-1., 1.] {
                let points = p
                    .model
                    .base
                    .points
                    .iter()
                    .map(|v| [v[0], v[1], 100. + sign * offset])
                    .collect();
                p.model = crate::natural_regional_surface::Fast::certified(points)?;
                let a = audit_region(&p, i, &raster, [0, 0, 256, 256])?;
                let bound = region_bound(&p, i, &raster, [0, 0, 256, 256])?.unwrap().0;
                assert!((a.max - offset).abs() < 1e-7);
                assert!(bound + 1e-7 >= offset, "bound={bound} offset={offset}");
                assert_eq!(
                    bound <= FINEST_ERROR,
                    offset <= FINEST_ERROR,
                    "bound={bound} offset={offset}"
                );
                measured.push(a.max <= FINEST_ERROR);
            }
            assert_eq!(measured, [offset <= FINEST_ERROR; 2]);
        }
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn distribution_uses_compact_rowid_layout_without_changing_keys() -> Result<()> {
        let root = temporary();
        fs::create_dir_all(&root)?;
        let path = root.join("layout.sqlite3");
        let c = distribution(&path, &json!("layout-test"))?;
        assert_eq!(
            c.query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))?,
            512
        );
        let ddl: String = c.query_row(
            "SELECT sql FROM sqlite_master WHERE name='tiles'",
            [],
            |r| r.get(0),
        )?;
        assert!(!ddl.contains("WITHOUT ROWID"));
        let blob = vec![7u8; 6000];
        c.execute(
            "INSERT INTO tiles VALUES(6,1,2,0,0,'NQC1',4,'hash',?,0)",
            [&blob],
        )?;
        assert_eq!(
            c.query_row(
                "SELECT payload FROM tiles WHERE z=6 AND x=1 AND y=2",
                [],
                |r| r.get::<_, Vec<u8>>(0)
            )?,
            blob
        );
        assert!(
            c.execute(
                "INSERT INTO tiles VALUES(6,1,2,0,0,'NQC1',4,'hash',NULL,0)",
                []
            )
            .is_err()
        );
        assert!(
            c.execute(
                "INSERT INTO tiles VALUES(NULL,1,2,0,0,'NQC1',4,'hash',NULL,0)",
                []
            )
            .is_err()
        );
        drop(c);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn parallel_proposals_recompute_interfering_input() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let mut bytes = Vec::new();
        {
            let mut e = png::Encoder::new(&mut bytes, 256, 256);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            e.write_header()?
                .write_image_data(&[0u8, 78, 32].repeat(256 * 256))?;
        }
        for x in [14500, 14502] {
            fs::write(root.join(format!("cache/14/{x}/6400.png")), &bytes)?;
        }
        {
            let c = Connection::open(root.join("inputs.sqlite3"))?;
            c.execute(
                "UPDATE inputs SET sha256=?",
                [natural_inventory::hash(&bytes)],
            )?;
        }
        let (s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        fit_finest_workers(&s, &inputs, &mut dem, &root, 2)?;
        let report = state(&s, "fit-13")?.unwrap();
        assert_eq!(report["workers"], 2);
        assert!(report["conflicting_proposals_recomputed"].as_u64().unwrap() > 0);
        assert!(audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, false)?.0);
        parallel_prune::run(&s, 12, 13, 60., &inputs, &mut dem, &root, 2)?;
        assert!(audit_all(&s, 12, 60., &inputs, &mut dem, &root, false)?.0);
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn parallel_pruning_commits_disjoint_jobs_and_resumes() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        for i in &inputs {
            let b = rect(i);
            for y in 0..9 {
                for x in 0..9 {
                    let q = quant([
                        b[0] + STEP * (60. + x as f64 * 16.),
                        b[1] + STEP * (60. + y as f64 * 16.),
                        0.,
                    ])?;
                    s.insert(13, q, x == 0 || y == 0 || x == 8 || y == 8)?;
                }
            }
        }
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        parallel_prune::run(&s, 12, 13, 60., &inputs, &mut dem, &root, 2)?;
        let report = state(&s, "prune-12")?.unwrap();
        // 領域が重なると、複数の一候補評価より一つのまとめ評価を優先する。
        assert!(report["maximum_parallel_jobs"].as_u64().unwrap() >= 1);
        assert!(
            report["maximum_parallel_jobs"].as_u64().unwrap() > 1
                || report["block_candidates"].as_u64().unwrap() > 1
        );
        assert!(audit_all(&s, 12, 60., &inputs, &mut dem, &root, false)?.0);
        let epoch = s.epoch(12)?;
        // 再開時の評価スレッド変更で、保存済みキューと点集合を作り直さない。
        parallel_prune::run(&s, 12, 13, 60., &inputs, &mut dem, &root, 4)?;
        assert_eq!(state(&s, "prune-queue-12")?.unwrap()["workers"], 2);
        assert_eq!(epoch, s.epoch(12)?);
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn batch_insert_rolls_back_conflicting_height() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), 4096)?;
        s.insert_batch(13, &[[0, 0, 0], [160, 0, 80], [0, 160, 0]])?;
        let epoch = s.epoch(13)?;
        s.cache_level(13)?;
        assert!(s.insert_batch(13, &[[32, 32, 8], [160, 0, 81]]).is_err());
        assert_eq!(s.epoch(13)?, epoch);
        let n: i64 =
            s.db.query_row("SELECT count(*) FROM points WHERE x=32 AND y=32", [], |r| {
                r.get(0)
            })?;
        assert_eq!(n, 0);
        assert_eq!(s.insert_batch(13, &[[32, 32, 8], [64, 64, 16]])?, 2);
        assert_eq!(s.epoch(13)?, epoch + 2);
        Ok(())
    }
    #[test]
    fn proposal_circle_conflict_checks_exact_distance() {
        assert!(circle_hits([0., 0., 4.], [-0.1, -0.1, 0.1, 0.1]));
        assert!(!circle_hits([0., 0., 4.], [1.8, 1.8, 2., 2.]));
        assert!(circle_hits([0., 0., 4.], [2., 0., 3., 1.]));
    }
    #[test]
    fn benchmark_prune_refuses_a_normal_work_database() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (store, _, _) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let before = store.epoch(11)?;
        let error = benchmark_prune(&root, 11, 4096).unwrap_err();
        assert!(format!("{error:#}").contains("性能試験用コピーだけ"));
        assert_eq!(store.epoch(11)?, before);
        drop(store);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn batched_dem_hits_survive_new_tile_admission() {
        let mut dem = Dem {
            root: PathBuf::new(),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        for x in 0..3 {
            dem.insert_cached((x, 0), Arc::new(vec![x as f64]), 3);
        }
        let input = |x| Input {
            grid_only: false,
            detail: None,
            x,
            y: 0,
            sha: String::new(),
        };
        let oldest = dem.cache[&(0, 0)].clone();
        dem.touch_cached(&[input(0), input(0), input(2)]);
        dem.insert_cached((3, 0), Arc::new(vec![3.]), 3);
        assert!(Arc::ptr_eq(&oldest, &dem.cache[&(0, 0)]));
        assert!(!dem.cache.contains_key(&(1, 0)));
        assert_eq!(dem.order.len(), 3);
        assert_eq!(dem.cache.len(), 3);
    }
    #[test]
    fn grouped_dem_requests_keep_order_share_pixels_and_check_hashes() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (_s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let mut dem = Dem {
            root: job["identity"]["cache"].as_str().unwrap().into(),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        let groups = vec![
            vec![inputs[0].clone(), inputs[1].clone()],
            vec![inputs[1].clone(), inputs[0].clone()],
            Vec::new(),
        ];
        let got = dem.read_groups(&groups)?;
        assert!(got[2].is_empty());
        assert!(Arc::ptr_eq(&got[0][0].1, &got[1][1].1));
        assert!(Arc::ptr_eq(&got[0][1].1, &got[1][0].1));
        for (group, actual) in groups.iter().zip(&got) {
            for (expected, (input, pixels)) in group.iter().zip(actual) {
                assert_eq!((expected.x, expected.y), (input.x, input.y));
                let reference = dem.read(expected)?;
                assert!(
                    reference
                        .iter()
                        .zip(pixels.iter())
                        .all(|(a, b)| a.to_bits() == b.to_bits())
                );
            }
        }
        let mut changed = inputs[0].clone();
        changed.sha = "wrong".into();
        assert!(
            dem.read_groups(&[vec![inputs[0].clone()], vec![changed]])
                .is_err()
        );
        drop(_s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn batched_dem_decode_is_bit_exact_and_reuses_cache() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (_s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let path = PathBuf::from(job["identity"]["cache"].as_str().unwrap());
        let mut serial = Dem {
            root: path.clone(),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        let mut parallel = Dem {
            root: path,
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        let expected = inputs
            .iter()
            .map(|i| serial.read(i))
            .collect::<Result<Vec<_>>>()?;
        let actual = parallel.read_many(&inputs)?;
        let cached = parallel.read_many(&inputs)?;
        for ((a, b), c) in expected.iter().zip(&actual).zip(&cached) {
            assert!(
                a.iter()
                    .zip(b.iter())
                    .all(|(x, y)| x.to_bits() == y.to_bits())
            );
            assert!(Arc::ptr_eq(b, c));
        }
        drop(_s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn prune_resume_skips_initial_fit_but_not_unfitted_input() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), 4096)?;
        assert!(initial_fit_required(&s)?);
        done(&s, "fit-13", json!({"epoch":0}))?;
        assert!(initial_fit_required(&s)?);
        done(&s, "prune-queue-13", json!({"workers":10,"candidates":100}))?;
        assert!(!initial_fit_required(&s)?);
        s.bump(13)?;
        assert!(!initial_fit_required(&s)?);
        s.db.execute("DELETE FROM stages WHERE name='fit-13'", [])?;
        assert!(initial_fit_required(&s)?);
        Ok(())
    }
    #[test]
    fn completed_level_export_is_read_only_resumable_and_matches_normal_packing() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let output = root.join("selected");
        assert!(pack_completed(&root, &output, &[12, 13]).is_err());
        assert!(!output.exists());
        execute(&root, 4096, "run", vec![14500, 6400, 14503, 6401])?;
        let source = Store::open_read_only(&root.join("work.sqlite3"), 4096)?;
        assert!(source.db.execute("CREATE TABLE forbidden(x)", []).is_err());
        let epochs = [source.epoch(12)?, source.epoch(13)?];
        pack_completed(&root, &output, &[12, 13])?;
        let read = |path: PathBuf| -> Result<Vec<(i64, i64, i64, String, Vec<u8>)>> {
            let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            Ok(c.prepare(
                "SELECT z,x,y,xyz_sha256,payload FROM tiles WHERE z IN(12,13) ORDER BY z,y,x",
            )?
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
        };
        assert_eq!(
            read(distribution_path(&root))?,
            read(distribution_path(&output))?
        );
        assert_eq!(epochs, [source.epoch(12)?, source.epoch(13)?]);
        pack_completed(&root, &output, &[12, 13])?;
        assert!(pack_completed(&root, &output, &[13]).is_err());
        assert!(!output.join("work.sqlite3").exists());
        let raw: String = Connection::open(distribution_path(&output))?.query_row(
            "SELECT value FROM metadata WHERE key='levels'",
            [],
            |r| r.get(0),
        )?;
        let levels: Value = serde_json::from_str(&raw)?;
        assert_eq!(levels.as_array().unwrap().len(), 2);
        drop(source);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn all_levels_roundtrip_and_resume() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let w = vec![14500, 6400, 14503, 6401];
        execute(&root, 4096, "run", w.clone())?;
        let first = verify_distribution(&root)?;
        assert_eq!(first["tiles"], 9);
        assert!(verify_seams(&root)?["samples"].as_u64().unwrap() > 0);
        assert!(first["maximum_dependency_tiles"].as_u64().unwrap() <= 3);
        let (s, job, inputs) = initialize(&root, 4096, &w)?;
        let mut dem = Dem {
            root: job["identity"]["cache"].as_str().unwrap().into(),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        // 小さいfixtureでは従来の全画素監査とも照合する。
        assert_eq!(
            audit_saved(&root, &inputs, &mut dem)?["all_valid_pixels"],
            true
        );
        let inherited = saved_identity::verify(&s, &job, &inputs, &root)?;
        assert_eq!(inherited["newly_tested_pixels"], 0);
        assert!(inherited["reused_tiles"].as_u64().unwrap() > 0);
        s.db.execute_batch("SAVEPOINT stale_test")?;
        s.bump(12)?;
        assert!(saved_identity::verify(&s, &job, &inputs, &root).is_err());
        s.db.execute_batch("ROLLBACK TO stale_test;RELEASE stale_test")?;
        let mut wrong_job = job.clone();
        wrong_job["generation_id"] = json!("wrong-generation");
        assert!(saved_identity::verify(&s, &wrong_job, &inputs, &root).is_err());
        let c = Connection::open(distribution_path(&root))?;
        let key: Key = c.query_row("SELECT z,x,y FROM tiles WHERE z=13 LIMIT 1", [], |r| {
            Ok(Key(r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        let mut wrong = restore(&c, key, &mut BTreeMap::new(), &mut BTreeSet::new())?;
        wrong[0][2] += 1;
        let local = wrong.clone();
        c.execute_batch("BEGIN")?;
        c.execute("UPDATE tiles SET origin_x=0,origin_y=0,payload=?1,xyz_sha256=?2,kind='NQC1',depth=0 WHERE z=?3 AND x=?4 AND y=?5",params![natural_codec::independent(&local)?,point_digest(&wrong),key.0,key.1,key.2])?;
        c.execute(
            "DELETE FROM parents WHERE z=? AND x=? AND y=?",
            params![key.0, key.1, key.2],
        )?;
        // 自己整合した別の点集合を作っても生成監査の継承は拒否する。
        c.execute_batch("COMMIT")?;
        assert!(verify_distribution(&root).is_ok());
        assert!(saved_identity::verify(&s, &job, &inputs, &root).is_err());
        drop(c);
        drop(s);
        // この後の再開試験では正しいパックを復元する。
        fs::remove_file(distribution_path(&root))?;
        let (s, job, inputs) = initialize(&root, 4096, &w)?;
        pack(&s, &job, &inputs, &root, &w)?;
        drop(s);

        execute(&root, 4096, "run", w)?;
        assert_eq!(first, verify_distribution(&root)?);
        fs::rename(
            root.join("terrain-shared.sqlite3"),
            root.join("terrain-shared.partial.sqlite3"),
        )?;
        fs::rename(root.join("cache"), root.join("cache-offline"))?;
        execute(
            &root,
            4096,
            "finalize-saved",
            vec![14500, 6400, 14503, 6401],
        )?;
        fs::rename(root.join("cache-offline"), root.join("cache"))?;
        let finalized: Value = serde_json::from_slice(&fs::read(root.join("saved-audit.json"))?)?;
        assert_eq!(
            finalized["method"],
            "generation-audits-and-saved-field-identity-v1"
        );
        assert_eq!(finalized["dem_retested_after_packing"], false);
        let path = root.join("cache/14/14500/6400.png");
        let original = fs::read(&path)?;
        let mut changed = original.clone();
        changed[40] ^= 1;
        fs::write(&path, changed)?;
        assert!(execute(&root, 4096, "verify", Vec::new()).is_err());
        fs::write(path, original)?;
        {
            let c = Connection::open(distribution_path(&root))?;
            c.execute("UPDATE tiles SET xyz_sha256='bad' WHERE z=13", [])?;
        }
        assert!(verify_distribution(&root).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn committed_fit_cursor_resumes_and_rejects_wrong_epoch() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        let mut hash = Sha256::new();
        for i in &inputs {
            hash.update(i.x.to_le_bytes());
            hash.update(i.y.to_le_bytes());
            hash.update(i.sha.as_bytes());
        }
        let signature = hash
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let mut cursor = json!({"format":"fit-cursor-v1","signature":signature,"total":inputs.len(),"workers":2,"pass":1,"next_offset":1,"completed":2,"added":0,"fallback":0,"elapsed_seconds":0.,"epoch":s.epoch(13)?});
        s.db.execute(
            "INSERT INTO meta VALUES('fit-cursor-v1',?)",
            [cursor.to_string()],
        )?;
        fit_finest(&s, &inputs, &mut dem, &root)?;
        assert_eq!(
            state(&s, "fit-13")?.unwrap()["resumed_completed_inputs"].as_u64(),
            Some(2)
        );
        assert!(
            s.db.query_row(
                "SELECT value FROM meta WHERE key='fit-cursor-v1'",
                [],
                |r| r.get::<_, String>(0)
            )
            .optional()?
            .is_none()
        );
        s.db.execute("DELETE FROM stages WHERE name='fit-13'", [])?;
        cursor["epoch"] = json!(-1);
        s.db.execute(
            "INSERT INTO meta VALUES('fit-cursor-v1',?)",
            [cursor.to_string()],
        )?;
        fit_finest_workers(&s, &inputs, &mut dem, &root, 2)?;
        assert_eq!(
            state(&s, "fit-13")?.unwrap()["resumed_completed_inputs"].as_u64(),
            Some(0)
        );
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn audit_reuse_requires_same_epoch_and_valid_source() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        let first = audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true)?;
        assert!(first.0);
        assert_eq!(
            first,
            audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true)?
        );
        let progress: Value = serde_json::from_slice(&fs::read(root.join("progress.json"))?)?;
        assert_eq!(
            progress["reused_inputs"].as_u64(),
            Some(inputs.len() as u64)
        );
        let i = &inputs[0];
        s.insert(
            13,
            quant([
                (i.x as f64 * 256. + 128.5) * STEP,
                (i.y as f64 * 256. + 128.5) * STEP,
                1000.,
            ])?,
            false,
        )?;
        assert!(!audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, false)?.0);
        let path = dem
            .root
            .join("14")
            .join(i.x.to_string())
            .join(format!("{}.png", i.y));
        let mut bytes = fs::read(&path)?;
        bytes[40] ^= 1;
        fs::write(&path, bytes)?;
        dem.cache.clear();
        dem.order.clear();
        assert!(audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true).is_err());
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn interrupted_delete_rolls_back() -> Result<()> {
        let root = temporary();
        fs::create_dir_all(&root)?;
        let path = root.join("work.sqlite3");
        {
            let s = Store::open(&path, 32)?;
            s.insert(13, [0, 0, 0], true)?;
            s.db.execute_batch("SAVEPOINT interrupted;DELETE FROM active")?;
        }
        {
            let s = Store::open(&path, 32)?;
            assert_eq!(
                s.db.query_row("SELECT count(*) FROM active", [], |r| r.get::<_, i64>(0))?,
                1
            );
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn indexed_fine_candidate_matches_nearest_and_excludes_existing() -> Result<()> {
        let root = temporary();
        fs::create_dir_all(&root)?;
        let store = Store::open(&root.join("work.sqlite3"), 256)?;
        for p in [[0, 0, 0], [1600, 0, 0], [0, 16000, 0]] {
            store.insert(13, p, false)?;
        }
        let id: i64 = store
            .db
            .query_row("SELECT id FROM points WHERE x=0 AND y=0", [], |r| r.get(0))?;
        store.set_active(12, id, true)?;
        let expected: i64 = store
            .db
            .query_row("SELECT id FROM points WHERE x=1600", [], |r| r.get(0))?;
        assert_eq!(nearest_fine(&store, 12, [40., 0.])?, Some(expected));
        store.db.execute(
            "INSERT OR IGNORE INTO active SELECT 12,id FROM active WHERE z=13",
            [],
        )?;
        assert!(nearest_fine(&store, 12, [40., 0.])?.is_none());
        drop(store);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn angular_walk_matches_full_scan_at_world_offsets() -> Result<()> {
        for origin in [[0., 0.], [35000000., 14000000.]] {
            let mut points = vec![
                [-5000., -5000., 0.],
                [5000., -5000., 0.],
                [5000., 5000., 0.],
                [-5000., 5000., 0.],
            ];
            for y in 0..32 {
                for x in 0..32 {
                    points.push([
                        x as f64 * 17. + ((x * 3 + y * 7) % 11) as f64 * 0.0625,
                        y as f64 * 19. + ((x * 5 + y * 3) % 13) as f64 * 0.0625,
                        0.,
                    ]);
                }
            }
            for p in &mut points {
                p[0] += origin[0];
                p[1] += origin[1];
            }
            let model = crate::natural_regional_surface::Fast::certified(points)?;
            for size in [1., 25., 140., 800.] {
                for k in 0..16 {
                    let x = origin[0] + k as f64 * 31.;
                    let y = origin[1] + k as f64 * 23.;
                    let b = [x - size, y - size, x + size, y + size];
                    let fast = worst_angle_surface(&model.base, b, [0., 0.]).0;
                    let reference = minimum_angle_surface_reference(&model.base, b);
                    assert!(
                        (fast - reference).abs() < 1e-12,
                        "fast={fast} reference={reference} bounds={b:?}"
                    );
                }
            }
        }
        Ok(())
    }
    #[test]
    fn certify_resume_repeats_partial_input_and_forces_full_followup() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), 8192)?;
        s.insert(13, [0, 0, 0], true)?;
        save_certify_cursor(&s, 13, 100, 2, 32, 0, 10.)?;
        let v = certify_cursor(&s, 13, 100)?.unwrap();
        assert_eq!(v["next_input"], 32);
        assert_eq!(v["changes"], 0);
        s.insert(13, [16, 16, 8], false)?;
        let v = certify_cursor(&s, 13, 100)?.unwrap();
        assert_eq!(v["next_input"], 32);
        assert_eq!(v["changes"], 1);
        assert!(certify_cursor(&s, 13, 101).is_err());
        assert!(state(&s, "certify-13")?.is_none());
        Ok(())
    }

    #[test]
    fn parallel_audit_matches_serial_cache_and_repair_failure() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        s.cache_level(13)?;
        let serial =
            audit_all_serial_reference(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true)?;
        let rows = |s: &Store| -> Result<Vec<(i64, i64, i64, u64, f64, f64)>> {
            Ok(s.db
                .prepare("SELECT x,y,epoch,valid,up,down FROM audit WHERE z=13 ORDER BY y,x")?
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        };
        let expected = rows(&s)?;
        s.db.execute("DELETE FROM audit WHERE z=13", [])?;
        assert_eq!(
            serial,
            audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true)?
        );
        assert_eq!(rows(&s)?, expected);
        assert_eq!(
            serial,
            audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true)?
        );
        let p: Value = serde_json::from_slice(&fs::read(root.join("progress.json"))?)?;
        assert_eq!(p["reused_inputs"], inputs.len());
        let b = rect(&inputs[0]);
        s.insert(
            13,
            quant([(b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5, 1000.])?,
            false,
        )?;
        assert!(!audit_all_policy(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true, true)?.0);
        let p: Value = serde_json::from_slice(&fs::read(root.join("progress.json"))?)?;
        assert_eq!(p["early_failure"], true);
        assert!(state(&s, "certify-13")?.is_none());
        assert!(!audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true)?.0);
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn parallel_page_encoding_is_byte_identical_and_rejects_stale_epoch() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, _job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        s.cache_level(13)?;
        let patches = s.patches(13, &inputs.iter().map(rect).collect::<Vec<_>>())?;
        for (k, p) in patches.iter().enumerate() {
            s.persist_patch(13, &format!("serial{k}"), p)?;
        }
        let keys = (0..patches.len())
            .map(|k| format!("parallel{k}"))
            .collect::<Vec<_>>();
        s.persist_patches(13, &keys, &patches)?;
        for k in 0..patches.len() {
            let a: Vec<u8> = s.db.query_row(
                "SELECT payload FROM pages WHERE z=13 AND key=?",
                [format!("serial{k}")],
                |r| r.get(0),
            )?;
            let b: Vec<u8> = s.db.query_row(
                "SELECT payload FROM pages WHERE z=13 AND key=?",
                [format!("parallel{k}")],
                |r| r.get(0),
            )?;
            assert_eq!(a, b);
        }
        s.insert(
            13,
            quant([rect(&inputs[0])[0] + STEP, rect(&inputs[0])[1] + STEP, 1.])?,
            false,
        )?;
        assert!(s.persist_patches(13, &keys, &patches).is_err());
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn verified_fit_cache_reuses_proofs_and_rejects_external_epochs() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let mut cache = fit_cache::Verified::load(&s, &inputs, "test-signature")?;
        for i in &inputs {
            cache.mark(i);
        }
        cache.save(&s, "test-signature")?;
        let b = rect(&inputs[0]);
        cache.invalidate(&[[(b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5, STEP * STEP]]);
        assert!(!cache.has(0));
        assert!(cache.has(1));
        cache.save(&s, "test-signature")?;
        let restored = fit_cache::Verified::load(&s, &inputs, "test-signature")?;
        assert!(!restored.has(0));
        assert!(restored.has(1));
        assert_eq!(
            fit_cache::Verified::load(&s, &inputs, "different")?.count(),
            0
        );
        s.insert(13, quant([b[0] + STEP, b[1] + STEP, 0.])?, false)?;
        assert_eq!(
            fit_cache::Verified::load(&s, &inputs, "test-signature")?.count(),
            0
        );
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        s.db.execute("INSERT INTO meta VALUES('benchmark_only','true')", [])?;
        fit_finest_budget(&s, &inputs, &mut dem, &root, 1, Some(1))?;
        fit_finest_budget(&s, &inputs, &mut dem, &root, 1, Some(1))?;
        let report: Value = serde_json::from_slice(&fs::read(root.join("benchmark-fit.json"))?)?;
        assert_eq!(report["verified_inputs_reused"], 1);
        assert_eq!(report["added_points"], 0);
        assert!(audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, &root, true)?.0);
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn insertion_before_after_circles_enclose_all_observed_field_changes() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, _job, inputs) = initialize(&root, 8192, &[14500, 6400, 14503, 6401])?;
        let b = fit_bounds(&inputs[0]);
        for y in 0..17 {
            for x in 0..17 {
                s.insert(
                    13,
                    quant([
                        b[0] + STEP * (x as f64 * 16. + 0.5),
                        b[1] + STEP * (y as f64 * 16. + 0.5),
                        ((x * 7 + y * 11) % 31) as f64,
                    ])?,
                    false,
                )?;
            }
        }
        s.cache_level(13)?;
        let before = s.patch(13, b)?;
        let mut after = s.patch(13, b)?;
        let mut points = Vec::new();
        let mut circles = Vec::new();
        let mut known = HashMap::new();
        proposal_insert(
            quant([b[0] + STEP * 127.37, b[1] + STEP * 129.71, 500.])?,
            &mut after,
            &mut points,
            &mut circles,
            &mut known,
        )?;
        let mut a = Work::default();
        let mut c = Work::default();
        let mut outside = 0;
        for y in 1..64 {
            for x in 1..64 {
                let q = [
                    b[0] + (b[2] - b[0]) * x as f64 / 64.,
                    b[1] + (b[3] - b[1]) * y as f64 / 64.,
                ];
                if !circles
                    .iter()
                    .any(|&v| circle_hits(v, [q[0], q[1], q[0], q[1]]))
                {
                    outside += 1;
                    assert!(
                        (before.evaluate(q, &mut a)? - after.evaluate(q, &mut c)?).abs() < 1e-7
                    );
                }
            }
        }
        assert!(outside > 1000);
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn prune_repairs_a_missing_peak_before_accepting_the_level() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fixture(root)?;
        let (s, job, mut inputs) = initialize(root, 4096, &[14500, 6400, 14501, 6401])?;
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        // 最西列の有効画素に対応する制御点が削減された状態を再現する。
        let mut pixels = [128u8, 0, 0].repeat(65536);
        pixels[0..3].copy_from_slice(&[0, 7, 208]);
        let mut raw = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut raw, 256, 256);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header()?.write_image_data(&pixels)?;
        }
        fs::write(dem.root.join("14/14500/6400.png"), &raw)?;
        inputs[0].sha = natural_inventory::hash(&raw);
        let b = rect(&inputs[0]);
        let point = quant([b[0] + STEP / 2., b[1] + STEP / 2., 20.])?;
        s.insert(13, point, false)?;
        done(&s, "fit-13", json!({"epoch":s.epoch(13)?}))?;
        let id: i64 = s.db.query_row("SELECT id FROM points WHERE guard=0", [], |r| r.get(0))?;
        s.delete_batch(13, &[id])?;
        let failed = audit_all(&s, 13, FINEST_ERROR, &inputs, &mut dem, root, true)?;
        assert!(!failed.0 && failed.1 > FINEST_ERROR);
        let (max, count) = audit_pruned(&s, 13, FINEST_ERROR, &inputs, &mut dem, root)?;
        assert!(max <= FINEST_ERROR);
        assert_eq!(count, 1);
        assert_eq!(state(&s, "prune-repair-13")?.unwrap()["added"], 1);
        let epoch = s.epoch(13)?;
        assert_eq!(
            audit_pruned(&s, 13, FINEST_ERROR, &inputs, &mut dem, root)?,
            (max, count)
        );
        assert_eq!(s.epoch(13)?, epoch);
        Ok(())
    }
    #[test]
    fn coarse_prune_restores_only_existing_finer_points_at_every_level() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fixture(root)?;
        let (s, job, mut inputs) = initialize(root, 4096, &[14500, 6400, 14501, 6401])?;
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        let mut pixels = [128u8, 0, 0].repeat(65536);
        pixels[..3].copy_from_slice(&[0, 117, 48]);
        let mut raw = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut raw, 256, 256);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header()?.write_image_data(&pixels)?;
        }
        fs::write(dem.root.join("14/14500/6400.png"), &raw)?;
        inputs[0].sha = natural_inventory::hash(&raw);
        let b = rect(&inputs[0]);
        let point = quant([b[0] + STEP / 2., b[1] + STEP / 2., 300.])?;
        s.insert(13, point, false)?;
        let id: i64 =
            s.db.query_row("SELECT id FROM points WHERE guard=0", [], |r| r.get(0))?;
        for &(z, nominal) in &LEVELS[1..] {
            let error = crate::natural_lod_policy::prune_target(z, nominal);
            s.copy_level(z + 1, z)?;
            s.delete_batch(z, &[id])?;
            let finer_epoch = s.epoch(z + 1)?;
            let (max, count) = audit_pruned(&s, z, error, &inputs, &mut dem, root)?;
            assert!(max <= error);
            assert_eq!(count, 1);
            assert_eq!(s.epoch(z + 1)?, finer_epoch);
            assert!(nearest_fine(&s, z, [b[0], b[1]])?.is_none());
            let info = state(&s, &format!("prune-repair-{z}"))?.unwrap();
            assert_eq!(info["added"], 1);
            let epoch = s.epoch(z)?;
            audit_pruned(&s, z, error, &inputs, &mut dem, root)?;
            assert_eq!(s.epoch(z)?, epoch);
        }
        Ok(())
    }
    #[test]
    fn coarse_grid_violation_on_the_finest_surface_adds_one_shared_point() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fixture(root)?;
        let (s, _, mut inputs) = initialize(root, 4096, &[14500, 6400, 14501, 6401])?;
        inputs[0].grid_only = true;
        s.copy_level(13, 12)?;
        let b = rect(&inputs[0]);
        let q = quant([b[0] + STEP / 2., b[1] + STEP / 2., 48.])?;
        let epoch = s.epoch(13)?;
        let point = coarse_repair_point(&s, 12, &inputs[0], q, 37.5)?;
        assert_eq!(point, q);
        assert_eq!(s.epoch(13)?, epoch + 1);
        assert!(s.insert(12, point, false)?);
        let count: i64 = s.db.query_row(
            "SELECT count(*) FROM active a JOIN active b USING(id)
             JOIN points p USING(id) WHERE a.z=12 AND b.z=13 AND p.guard=0",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(count, 1);
        Ok(())
    }
    #[test]
    fn repair_fit_marker_is_retained_on_failure_and_cleared_after_verified_success() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, job, inputs) = initialize(&root, 4096, &[14500, 6400, 14503, 6401])?;
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        repair_certify_fit(&s, &inputs, &mut dem, &root)?;
        assert!(state(&s, "fit-13")?.is_some());
        assert!(
            s.db.query_row(
                "SELECT 1 FROM meta WHERE key='certify-repair-fit-13-v1'",
                [],
                |_| Ok(())
            )
            .optional()?
            .is_none()
        );
        s.db.execute("DELETE FROM stages WHERE name='fit-13'", [])?;
        let path = dem
            .root
            .join("14")
            .join(inputs[0].x.to_string())
            .join(format!("{}.png", inputs[0].y));
        fs::write(path, b"corrupted source")?;
        dem.cache.clear();
        dem.order.clear();
        assert!(repair_certify_fit(&s, &inputs, &mut dem, &root).is_err());
        assert!(
            s.db.query_row(
                "SELECT 1 FROM meta WHERE key='certify-repair-fit-13-v1'",
                [],
                |_| Ok(())
            )
            .optional()?
            .is_some()
        );
        assert!(state(&s, "fit-13")?.is_none());
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn broad_insert_invalidation_preserves_unaffected_verified_regions() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), 8192)?;
        s.insert(13, [0, 0, 0], true)?;
        let inputs = (12000..12600)
            .map(|x| Input {
                grid_only: false,
                detail: None,
                x,
                y: 6400,
                sha: String::new(),
            })
            .collect::<Vec<_>>();
        let mut cache = fit_cache::Verified::load(&s, &inputs, "broad-test")?;
        for i in &inputs {
            cache.mark(i);
        }
        let b = rect(&inputs[0]);
        let side = b[2] - b[0];
        cache.invalidate(&[[
            (b[0] + b[2]) * 0.5,
            (b[1] + b[3]) * 0.5,
            (side * 340.).powi(2),
        ]]);
        assert!(!cache.has(0));
        assert!(!cache.has(300));
        assert!(cache.has(599));
        Ok(())
    }

    #[test]
    fn repair_local_invalidation_encloses_changed_surface_and_keeps_remote_proofs() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, _, inputs) = initialize(&root, 8192, &[14500, 6400, 14503, 6401])?;
        let b = fit_bounds(&inputs[0]);
        for y in 0..17 {
            for x in 0..17 {
                s.insert(
                    12,
                    quant([
                        b[0] + STEP * (x as f64 * 16. + 0.5),
                        b[1] + STEP * (y as f64 * 16. + 0.5),
                        ((x * 7 + y * 11) % 31) as f64,
                    ])?,
                    false,
                )?;
            }
        }
        let before = s.patch(12, b)?;
        let mut after = s.patch(12, b)?;
        let q = quant([b[0] + STEP * 127.37, b[1] + STEP * 129.71, 500.])?;
        let xy = [q[0] as f64 / 16., q[1] as f64 / 16.];
        let mut circles = repair_support_circles(&before, xy)?;
        let mut angles = fit_cache::Verified::empty(&inputs);
        let mut errors = fit_cache::Verified::empty(&inputs);
        for i in &inputs {
            angles.mark(i);
            errors.mark(i);
        }
        assert!(repair_insert(
            &s,
            12,
            q,
            &mut after,
            &mut angles,
            &mut errors
        )?);
        circles.extend(repair_support_circles(&after, xy)?);
        assert!(!angles.has(0));
        assert!(!errors.has(0));
        let mut a = Work::default();
        let mut c = Work::default();
        let mut outside = 0;
        for y in 1..64 {
            for x in 1..64 {
                let q = [
                    b[0] + (b[2] - b[0]) * x as f64 / 64.,
                    b[1] + (b[3] - b[1]) * y as f64 / 64.,
                ];
                if !circles
                    .iter()
                    .any(|&v| circle_hits(v, [q[0], q[1], q[0], q[1]]))
                {
                    outside += 1;
                    assert!(
                        (before.evaluate(q, &mut a)? - after.evaluate(q, &mut c)?).abs() < 1e-7
                    );
                }
            }
        }
        assert!(outside > 1000);
        let remote = Input {
            grid_only: false,
            detail: None,
            x: 15000,
            y: 6400,
            sha: String::new(),
        };
        let mut proof = fit_cache::Verified::empty(&[inputs[0].clone(), remote.clone()]);
        proof.mark(&inputs[0]);
        proof.mark(&remote);
        proof.invalidate(&circles);
        assert!(!proof.has(0));
        assert!(proof.has(1));
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn phase_proofs_survive_restart_only_outside_certified_insert_scopes() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, job, inputs) = initialize(&root, 8192, &[14500, 6400, 14503, 6401])?;
        s.db.execute(
            "INSERT OR IGNORE INTO active SELECT 12,id FROM points WHERE guard=1",
            [],
        )?;
        s.bump(12)?;
        s.db.execute("INSERT OR REPLACE INTO meta VALUES('fixed-slope','1')", [])?;
        let b = fit_bounds(&inputs[0]);
        for y in 0..17 {
            for x in 0..17 {
                s.insert(
                    12,
                    quant([
                        b[0] + STEP * (x as f64 * 16. + 0.5),
                        b[1] + STEP * (y as f64 * 16. + 0.5),
                        0.,
                    ])?,
                    false,
                )?;
            }
        }
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        let error = LEVELS.iter().find(|v| v.0 == 12).unwrap().1;
        assert!(audit_all(&s, 12, error, &inputs, &mut dem, &root, true)?.0);
        for kind in ["angle:10deg:v1", "shape:guard-0.5:v1"] {
            let mut proof = fit_cache::Verified::load_shared(&s, 12, &inputs, kind)?;
            for input in &inputs {
                proof.mark(input);
            }
            proof.save_shared(&s)?;
        }
        let mut p = s.patch(12, b)?;
        assert!(s.insert_cached(
            12,
            quant([b[0] + STEP * 127.37, b[1] + STEP * 129.71, 1.])?,
            &mut p
        )?);
        for kind in ["angle:10deg:v1", "shape:guard-0.5:v1", "error:symmetric:v1"] {
            let proof = fit_cache::Verified::load_shared(&s, 12, &inputs, kind)?;
            assert!(!proof.has(0), "{kind}");
            assert!(proof.has(1), "{kind}");
        }
        let incremental = audit_all(&s, 12, error, &inputs, &mut dem, &root, true)?;
        let progress: Value = serde_json::from_slice(&fs::read(root.join("progress.json"))?)?;
        assert_eq!(progress["reused_inputs"], 1);
        assert_eq!(progress["fresh_inputs"], 1);
        let mut maximum = 0f64;
        let mut valid = 0u64;
        for input in &inputs {
            let patch = s.patch(12, rect(input))?;
            let raster = dem.read(input)?;
            let full = audit_patch(&patch, input, &raster)?;
            maximum = maximum.max(full.max);
            valid += full.valid;
        }
        assert_eq!(incremental, (maximum <= error + 1e-8, maximum, valid));
        drop(s);
        let s = Store::open(&root.join("work.sqlite3"), 8192)?;
        let mut proof = fit_cache::Verified::load_shared(&s, 12, &inputs, "shape:guard-0.5:v1")?;
        assert!(!proof.has(0));
        assert!(proof.has(1));
        s.invalidate_validation(12)?;
        proof.refresh_shared(&s)?;
        assert_eq!(proof.count(), 0);
        for i in &inputs {
            proof.mark(i);
        }
        proof.save_shared(&s)?;
        s.bump(12)?;
        proof.refresh_shared(&s)?;
        assert_eq!(proof.count(), 0);
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn missing_change_history_and_changed_input_identity_reject_phase_proofs() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, _, inputs) = initialize(&root, 8192, &[14500, 6400, 14503, 6401])?;
        let mut proof = fit_cache::Verified::load_shared(&s, 13, &inputs, "shape:guard-0.5:v1")?;
        for i in &inputs {
            proof.mark(i);
        }
        proof.save_shared(&s)?;
        let mut changed = inputs.clone();
        changed[0].sha = "different".into();
        assert_eq!(
            fit_cache::Verified::load_shared(&s, 13, &changed, "shape:guard-0.5:v1")?.count(),
            0
        );
        for i in &inputs {
            proof.mark(i);
        }
        proof.save_shared(&s)?;
        let b = rect(&inputs[0]);
        s.insert(
            13,
            quant([b[0] + STEP * 125.3, b[1] + STEP * 129.7, 1.])?,
            false,
        )?;
        s.db.execute("DELETE FROM validation_changes WHERE z=13", [])?;
        assert_eq!(
            fit_cache::Verified::load_shared(&s, 13, &inputs, "shape:guard-0.5:v1")?.count(),
            0
        );
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn changed_height_invalidates_local_phase_proofs_and_untracked_deletion_fails_closed()
    -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, _, inputs) = initialize(&root, 8192, &[14500, 6400, 14503, 6401])?;
        s.db.execute("INSERT OR REPLACE INTO meta VALUES('fixed-slope','1')", [])?;
        let b = fit_bounds(&inputs[0]);
        for y in 0..17 {
            for x in 0..17 {
                s.insert(
                    13,
                    quant([
                        b[0] + STEP * (x as f64 * 16. + 0.5),
                        b[1] + STEP * (y as f64 * 16. + 0.5),
                        0.,
                    ])?,
                    false,
                )?;
            }
        }
        let mut proof = fit_cache::Verified::load_shared(&s, 13, &inputs, "shape:guard-0.5:v1")?;
        for i in &inputs {
            proof.mark(i);
        }
        proof.save_shared(&s)?;
        let point = quant([b[0] + STEP * 128.5, b[1] + STEP * 128.5, 1.])?;
        assert!(s.replace_finest_height(point)?);
        proof.refresh_shared(&s)?;
        assert!(!proof.has(0));
        assert!(proof.has(1));
        proof.save_shared(&s)?;
        let id = s.db.query_row(
            "SELECT id FROM points WHERE x=? AND y=?",
            params![point[0], point[1]],
            |r| r.get::<_, i64>(0),
        )?;
        s.set_active(13, id, false)?;
        proof.refresh_shared(&s)?;
        assert_eq!(proof.count(), 0);
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn shape_reduction_forks_generation_keeps_finest_and_extends_existing_queue() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, mut job, inputs) = initialize(&root, 8192, &[14500, 6400, 14503, 6401])?;
        let b = rect(&inputs[0]);
        let q = quant([b[0] + STEP * 50., b[1] + STEP * 50., 0.])?;
        s.insert(13, q, false)?;
        let id: i64 = s.db.query_row(
            "SELECT id FROM points WHERE x=? AND y=?",
            params![q[0], q[1]],
            |r| r.get(0),
        )?;
        s.db.execute("UPDATE points SET guard=2 WHERE id=?", [id])?;
        s.db.execute(
            "INSERT INTO feature_min_levels VALUES(?,6,'shape',100.)",
            [id],
        )?;
        s.copy_level(13, 12)?;
        done(&s, "seed-12", json!({}))?;
        done(&s, "prune-queue-12", json!({"candidates":0,"workers":1}))?;
        done(&s, "prune-12", json!({}))?;
        s.db.execute_batch("CREATE TABLE prune_queue_before_locality_z12(x INTEGER)")?;
        done(&s, "certify-13", json!({"epoch":s.epoch(13)?}))?;
        done(
            &s,
            "shape-13",
            json!({"epoch":s.epoch(13)?,"newSharpPeaks":0}),
        )?;
        job["settings"]["profile"] = json!(FIXED_PROFILE);
        job["settings"]["generation"]["lod_feature_policy"] =
            json!({"id":"level-extrema-and-peak-guard-v2"});
        fs::write(root.join("job.json"), serde_json::to_vec(&job)?)?;
        let output = root.join("reduced");
        reduction::prepare_shape_reduction(&root, &output)?;
        assert!(reduction::prepare_shape_reduction(&root, &output).is_err());
        let next: Value = serde_json::from_slice(&fs::read(output.join("job.json"))?)?;
        assert_ne!(next["generation_id"], job["generation_id"]);
        assert_eq!(next["ready_to_generate"], false);
        let n = Store::open(&output.join("work.sqlite3"), 8192)?;
        assert_eq!(s.epoch(13)?, n.epoch(13)?);
        assert_eq!(
            s.db.query_row(
                "SELECT min_z FROM feature_min_levels WHERE id=?",
                [id],
                |r| r.get::<_, i64>(0)
            )?,
            6
        );
        assert_eq!(
            n.db.query_row(
                "SELECT min_z FROM feature_min_levels WHERE id=?",
                [id],
                |r| r.get::<_, i64>(0)
            )?,
            13
        );
        assert!(state(&n, "prune-12")?.is_none());
        assert_eq!(
            n.db.query_row(
                "SELECT count(*) FROM prune_queue WHERE z=12 AND id=?",
                [id],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        n.set_active(13, id, false)?;
        reduction::sync_coarse_supports(&n, 12, 13)?;
        assert_eq!(
            n.db.query_row(
                "SELECT count(*) FROM active WHERE z=12 AND id=?",
                [id],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        reduction::sync_coarse_supports(&n, 12, 13)?;
        drop(n);
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn coarse_pruning_releases_fine_only_guards_but_keeps_major_features() -> Result<()> {
        let root = temporary();
        fixture(&root)?;
        let (s, job, inputs) = initialize(&root, 8192, &[14500, 6400, 14503, 6401])?;
        let b = rect(&inputs[0]);
        let mut ids = Vec::new();
        for (x, y, min_z) in [
            (50., 50., Some(6)),
            (120., 70., Some(13)),
            (80., 160., None),
        ] {
            let q = quant([b[0] + STEP * x, b[1] + STEP * y, 0.])?;
            s.insert(13, q, false)?;
            let id = s.db.query_row(
                "SELECT id FROM points WHERE x=? AND y=?",
                params![q[0], q[1]],
                |r| r.get::<_, i64>(0),
            )?;
            s.db.execute("UPDATE points SET guard=2 WHERE id=?", [id])?;
            if let Some(z) = min_z {
                s.db.execute(
                    "INSERT INTO feature_min_levels VALUES(?,?,'peak',100.)",
                    params![id, z],
                )?;
            }
            ids.push(id);
        }
        let mut dem = Dem {
            root: PathBuf::from(job["identity"]["cache"].as_str().unwrap()),
            cache: HashMap::new(),
            order: VecDeque::new(),
        };
        prune(&s, 12, 13, 37.5, &inputs, &mut dem, &root)?;
        let active = |id| -> Result<bool> {
            Ok(s.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM active WHERE z=12 AND id=?)",
                [id],
                |r| r.get(0),
            )?)
        };
        assert!(active(ids[0])?);
        assert!(!active(ids[1])?);
        assert!(!active(ids[2])?);
        assert_eq!(
            s.db.query_row(
                "SELECT count(*) FROM active WHERE z=13 AND id IN (?1,?2,?3)",
                params![ids[0], ids[1], ids[2]],
                |r| r.get::<_, i64>(0)
            )?,
            3
        );
        drop(s);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
