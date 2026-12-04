//! 生成時の全画素監査を、配布タイルの点集合・Voronoi近傍・傾きの同一性で引き継ぐ。
use super::*;
use crate::natural_regional_surface::Fast;
fn world_points(model: &Fast, origin: [f64; 2]) -> Result<Vec<[i32; 3]>> {
    model
        .base
        .points
        .iter()
        .map(|p| quant([p[0] + origin[0], p[1] + origin[1], p[2]]))
        .collect()
}
fn neighbors(model: &Fast, i: usize, points: &[[i32; 3]]) -> BTreeSet<[i32; 3]> {
    model.base.neighbors[i]
        .iter()
        .copied()
        .filter(|&j| {
            let mut faces = model.base.incident[i]
                .iter()
                .copied()
                .filter(|f| model.base.incident[j].contains(f));
            if let (Some(a), Some(b)) = (faces.next(), faces.next()) {
                let opposite = |f: usize| {
                    *model.base.topology.triangles[f * 3..f * 3 + 3]
                        .iter()
                        .find(|&&v| v != i && v != j)
                        .unwrap()
                };
                let [a, b, c, d] = [i, j, opposite(a), opposite(b)].map(|v| robust::Coord {
                    x: model.base.points[v][0],
                    y: model.base.points[v][1],
                });
                // 厳密に共円の対角線はVoronoi辺の長さが0で、補間面を変えない。
                if robust::incircle(a, b, c, d) == 0. {
                    return false;
                }
            }
            true
        })
        .map(|j| points[j])
        .collect()
}
// 外接円が領域に触れる面の頂点が実際の補間候補になる。
// support_verticesは傾き用の一周近傍も含むため、共円対角線に依存する
// 補助点まで同一性比較に混ぜない。有効近傍と傾きは候補頂点ごとに検査する。
fn basis_vertices(model: &Fast, rect: [f64; 4]) -> BTreeSet<usize> {
    model
        .base
        .faces_for_rect(rect)
        .into_iter()
        .flat_map(|face| {
            model.base.topology.triangles[face * 3..face * 3 + 3]
                .iter()
                .copied()
        })
        .collect()
}
fn same_field(reference: &Patch, decoded: &[[i32; 3]], bounds: [f64; 4]) -> Result<usize> {
    let model = Fast::certified(
        decoded
            .iter()
            .map(|p| {
                [
                    p[0] as f64 / 16. - reference.origin[0],
                    p[1] as f64 / 16. - reference.origin[1],
                    p[2] as f64 / 8.,
                ]
            })
            .collect(),
    )?
    .with_fixed_slope(reference.model.is_fixed_slope());
    let original = world_points(&reference.model, reference.origin)?;
    let rect = reference.local_rect(bounds);
    let a = basis_vertices(&reference.model, rect)
        .into_iter()
        .map(|i| (original[i], i))
        .collect::<BTreeMap<_, _>>();
    let b = basis_vertices(&model, rect)
        .into_iter()
        .map(|i| (decoded[i], i))
        .collect::<BTreeMap<_, _>>();
    ensure!(
        a.keys().eq(b.keys()),
        "保存後の直接補間点集合が異なります: 元{}点 復元{}点 / 欠落{:?}",
        a.len(),
        b.len(),
        a.keys()
            .filter(|k| !b.contains_key(*k))
            .take(3)
            .collect::<Vec<_>>()
    );
    for (point, &i) in &a {
        let j = b[point];
        ensure!(
            neighbors(&reference.model, i, &original) == neighbors(&model, j, decoded),
            "保存後のVoronoi近傍が異なります: {point:?}"
        );
        if model.is_fixed_slope() {
            let g = crate::natural_local_gradient::local_gradient(&reference.model, i);
            let h = crate::natural_local_gradient::local_gradient(&model, j);
            ensure!(
                g.iter().zip(h).all(|(g, h)| g.is_finite()
                    && h.is_finite()
                    && (g - h).abs() <= 1e-12 * (1. + g.abs().max(h.abs()))),
                "保存後の固定傾きが異なります: {point:?}"
            );
        }
    }
    Ok(a.len())
}
fn check_tile(s: &Store, c: &Connection, key: Key) -> Result<usize> {
    let side = WORLD / 2f64.powi(key.0 as i32);
    let bounds = [
        key.1 as f64 * side,
        key.2 as f64 * side,
        (key.1 + 1) as f64 * side,
        (key.2 + 1) as f64 * side,
    ];
    let reference = s.patch(key.0, bounds)?;
    let original = world_points(&reference.model, reference.origin)?
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    let decoded = restore(c, key, &mut BTreeMap::new(), &mut BTreeSet::new())?;
    // 再実行時の余白点・抽出順は一意ではない。各復号点が元の有効点であることを
    // 確認し、支持域と曲面そのものの同一性を別に証明する。
    let mut lookup=s.db.prepare_cached("SELECT EXISTS(SELECT 1 FROM points p JOIN active a ON a.id=p.id WHERE a.z=?1 AND p.x=?2 AND p.y=?3 AND p.h=?4)")?;
    for point in &decoded {
        if !original.contains(point) {
            let active: bool =
                lookup.query_row(params![key.0, point[0], point[1], point[2]], |r| r.get(0))?;
            ensure!(
                active,
                "復号点が生成時の有効点に存在しません: {key:?} {point:?}"
            );
        }
    }
    same_field(&reference, &decoded, bounds)
        .with_context(|| format!("保存曲面の同一性検査 {key:?}"))
}
pub(super) fn verify(s: &Store, job: &Value, inputs: &[Input], root: &Path) -> Result<Value> {
    let path = distribution_path(root);
    let c = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let stored: Value = serde_json::from_str(&c.query_row(
        "SELECT value FROM metadata WHERE key='generation_id'",
        [],
        |r| r.get::<_, String>(0),
    )?)?;
    ensure!(
        stored == job["generation_id"],
        "配布データと生成監査の世代が異なります"
    );
    if fixed_job(job) {
        let settings: Value = serde_json::from_str(&c.query_row(
            "SELECT value FROM metadata WHERE key='fixed_slope_generation'",
            [],
            |r| r.get::<_, String>(0),
        )?)?;
        ensure!(
            settings["slopeMode"] == "local-hermite-v1"
                && settings["errorEvaluationMultiplier"] == 1
                && settings["sourceSmoothing"] == job["source_smoothing"]
                && settings["fixedSlopeAdjustment"]["mode"] == "local-hermite-v1"
                && settings["fixedSlopeAdjustment"]["certifiedMultiplier"] == 1
                && settings["fixedSlopeAdjustment"]["lodFeaturePolicy"]
                    == job["settings"]["generation"]["lod_feature_policy"],
            "保存した補間設定が生成監査と異なります"
        );
    }
    let db = Connection::open(root.join("saved-identity.sqlite3"))?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS proofs(z INTEGER,x INTEGER,y INTEGER,signature TEXT,supports INTEGER,PRIMARY KEY(z,x,y)) WITHOUT ROWID")?;
    let implementation = natural_inventory::hash_file(&std::env::current_exe()?)?;
    let mut checked = 0usize;
    let mut reused = 0usize;
    let mut total_pixels = 0u64;
    let mut maximum_error = 0f64;
    let mut inherited = Vec::new();
    for &(z, error) in LEVELS.iter().rev() {
        let epoch = s.epoch(z)?;
        let cert = state(s, &format!("certify-{z}"))?.context("生成時の全画素監査がありません")?;
        ensure!(
            cert["epoch"].as_i64() == Some(epoch)
                && cert["minimum_angle"]
                    .as_f64()
                    .is_some_and(|v| v >= 10. - 1e-7)
                && cert["maximum_directional_error"]
                    .as_f64()
                    .is_some_and(|v| v <= error + 1e-6),
            "生成時の誤差・角度監査を引き継げません: z{z}"
        );
        let shape = if fixed_job(job) {
            let v = state(s, &format!("shape-{z}"))?.context("生成時の突起監査がありません")?;
            ensure!(
                v["epoch"].as_i64() == Some(epoch) && v["newSharpPeaks"] == 0,
                "生成時の突起監査が古いか未達です: z{z}"
            );
            v
        } else {
            Value::Null
        };
        let valid = cert["valid"].as_u64().context("有効画素数がありません")?;
        total_pixels += valid;
        maximum_error = maximum_error.max(cert["maximum_directional_error"].as_f64().unwrap());
        let shift = 14 - z;
        let mut expected=s.db.prepare("SELECT (x>>?2),(y>>?2),sum(valid) FROM audit WHERE z=?1 GROUP BY (x>>?2),(y>>?2) HAVING sum(valid)>0")?;
        let counts = expected
            .query_map(params![z, shift], |r| {
                Ok((Key(z, r.get(0)?, r.get(1)?), r.get::<_, u64>(2)?))
            })?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        ensure!(
            counts.values().sum::<u64>() == valid,
            "生成監査の画素被覆が一致しません: z{z}"
        );
        let mut query = c.prepare("SELECT x,y,xyz_sha256 FROM tiles WHERE z=? ORDER BY y,x")?;
        let rows = query
            .query_map([z], |r| {
                Ok((Key(z, r.get(0)?, r.get(1)?), r.get::<_, String>(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ensure!(
            rows.iter().map(|v| v.0).collect::<BTreeSet<_>>() == counts.keys().copied().collect(),
            "配布タイルの被覆が生成監査と異なります: z{z}"
        );
        let signature = natural_inventory::hash(&serde_json::to_vec(
            &json!({"format":"saved-field-identity-v1","implementation":implementation,"generation":job["generation_id"],"epoch":epoch,"certified":cert,"shape":shape}),
        )?);
        let mut snapshot = None;
        let mut prepared = false;
        let mut done = 0;
        for batch in rows.chunks(4) {
            ensure!(
                !root.join("stop-requested").exists(),
                "停止要求を受けました。同一性の検査結果は保持しています"
            );
            let mut requests = Vec::new();
            for (key, hash) in batch {
                let sig = format!("{signature}:{hash}");
                let old = db
                    .query_row(
                        "SELECT signature FROM proofs WHERE z=? AND x=? AND y=?",
                        params![key.0, key.1, key.2],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                if old.as_deref() == Some(sig.as_str()) {
                    reused += 1;
                } else {
                    requests.push((*key, sig));
                }
            }
            if !requests.is_empty() && !prepared {
                s.cache_level(z)?;
                snapshot = s.read_snapshot(z)?;
                prepared = true;
            }
            let results = if let Some(snapshot) = &snapshot {
                requests
                    .par_iter()
                    .map(|(key, sig)| -> Result<_> {
                        let reader = snapshot.open()?;
                        let c = Connection::open_with_flags(
                            &path,
                            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                        )?;
                        Ok((*key, sig.clone(), check_tile(&reader, &c, *key)?))
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                requests
                    .iter()
                    .map(|(key, sig)| Ok((*key, sig.clone(), check_tile(s, &c, *key)?)))
                    .collect::<Result<Vec<_>>>()?
            };
            let tx = db.unchecked_transaction()?;
            for (key, sig, n) in results {
                tx.execute(
                    "INSERT OR REPLACE INTO proofs VALUES(?,?,?,?,?)",
                    params![key.0, key.1, key.2, sig, n],
                )?;
                checked += 1;
            }
            tx.commit()?;
            done += batch.len();
            if done % 32 == 0 || done == rows.len() {
                progress(
                    root,
                    json!({"stage":"verify-saved-identity","z":z,"done":done,"total":rows.len(),"checked_tiles":checked,"reused_tiles":reused,"complete":false}),
                )?;
            }
        }
        ensure!(
            s.epoch(z)? == epoch,
            "同一性の検査中に生成点が変更されました"
        );
        inherited
            .push(json!({"z":z,"epoch":epoch,"certified":cert,"shape":shape,"tiles":rows.len()}));
    }
    Ok(
        json!({"method":"generation-audits-and-saved-field-identity-v1","all_valid_pixels":true,"dem_retested_after_packing":false,"newly_tested_pixels":0,"total_audited_pixels":total_pixels,"maximum_up":maximum_error,"maximum_down":maximum_error,"new_sharp_peaks":if fixed_job(job){Some(0)}else{None},"checked_tiles":checked,"reused_tiles":reused,"inherited_levels":inherited,"evaluator":if fixed_job(job){"local-hermite-v1 multiplier 1"}else{"direct-Sibson"},"input_tiles":inputs.len()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reference() -> Patch {
        let points = (0..9)
            .flat_map(|y| {
                (0..9).map(move |x| {
                    [
                        x as f64 * 16.,
                        y as f64 * 16.,
                        ((x - 4i32).pow(2) + (y - 4i32).pow(2)) as f64,
                    ]
                })
            })
            .collect::<Vec<_>>();
        let n = points.len();
        Patch {
            model: Fast::certified(points).unwrap().with_fixed_slope(true),
            ids: (0..n as i64).collect(),
            epoch: 0,
            origin: [0., 0.],
            hint_face: 0,
            point_limit: usize::MAX,
            certified_bounds: [32., 32., 96., 96.],
            id_index: std::sync::OnceLock::new(),
        }
    }
    #[test]
    fn cocircular_subset_and_permutation_keep_field_and_pixel_oracle() -> Result<()> {
        let r = reference();
        let bounds = r.certified_bounds;
        let selected = r
            .model
            .base
            .support_vertices(bounds)
            .into_iter()
            .flat_map(|i| std::iter::once(i).chain(r.model.base.neighbors[i].iter().copied()))
            .collect::<BTreeSet<_>>();
        let mut decoded = selected
            .into_iter()
            .map(|i| quant(r.point(i)))
            .collect::<Result<Vec<_>>>()?;
        decoded.reverse();
        assert!(same_field(&r, &decoded, bounds)? > 0);
        let m = Fast::certified(
            decoded
                .iter()
                .map(|p| [p[0] as f64 / 16., p[1] as f64 / 16., p[2] as f64 / 8.])
                .collect(),
        )?
        .with_fixed_slope(true);
        let mut a = Work::default();
        let mut b = Work::default();
        for y in 0..=32 {
            for x in 0..=32 {
                let q = [32. + x as f64 * 2., 32. + y as f64 * 2.];
                assert!((r.model.evaluate(q, &mut a)? - m.evaluate(q, &mut b)?).abs() < 1e-7);
            }
        }
        Ok(())
    }
    #[test]
    fn cocircular_auxiliary_vertex_change_keeps_the_same_field() -> Result<()> {
        let r = reference();
        let bounds = [80.125, 16.125, 81., 17.];
        let mut decoded = world_points(&r.model, r.origin)?;
        decoded.rotate_left(1);
        let model = Fast::certified(
            decoded
                .iter()
                .map(|p| [p[0] as f64 / 16., p[1] as f64 / 16., p[2] as f64 / 8.])
                .collect(),
        )?
        .with_fixed_slope(true);
        let old = world_points(&r.model, r.origin)?;
        let expanded_a = r
            .model
            .base
            .support_vertices(bounds)
            .into_iter()
            .map(|i| old[i])
            .collect::<BTreeSet<_>>();
        let expanded_b = model
            .base
            .support_vertices(bounds)
            .into_iter()
            .map(|i| decoded[i])
            .collect::<BTreeSet<_>>();
        assert_eq!((expanded_a.len(), expanded_b.len()), (19, 18));
        assert_ne!(expanded_a, expanded_b);
        assert_eq!(same_field(&r, &decoded, bounds)?, 8);
        let mut a = Work::default();
        let mut b = Work::default();
        for iy in 0..=8 {
            for ix in 0..=8 {
                let q = [
                    bounds[0] + (bounds[2] - bounds[0]) * ix as f64 / 8.,
                    bounds[1] + (bounds[3] - bounds[1]) * iy as f64 / 8.,
                ];
                assert!((r.model.evaluate(q, &mut a)? - model.evaluate(q, &mut b)?).abs() < 1e-7);
            }
        }
        Ok(())
    }
    #[test]
    #[ignore = "同じ世代の作業DBと圧縮済みSQLiteをローカルで指定する"]
    fn saved_tile_from_local_prepared_database() -> Result<()> {
        let root = PathBuf::from(std::env::var("TERRAIN_IDENTITY_TEST_PREPARED")?);
        let coords = std::env::var("TERRAIN_IDENTITY_TEST_TILE")?
            .split(',')
            .map(str::parse::<i64>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(coords.len() == 3, "検査タイルはz,x,yで指定します");
        let key = Key(coords[0], coords[1], coords[2]);
        let s = Store::open_read_only(&root.join("work.sqlite3"), usize::MAX)?;
        s.cache_level(key.0)?;
        let snapshot = s
            .read_snapshot(key.0)?
            .context("作業DBのスナップショットがありません")?;
        let reader = snapshot.open()?;
        let c = Connection::open_with_flags(
            distribution_path(&root),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let n = check_tile(&reader, &c, key)?;
        println!("{key:?}: 直接補間点{n}点の点集合・有効近傍・傾きが一致しました");
        assert!(n > 0);
        Ok(())
    }
    #[test]
    fn missing_support_or_changed_height_is_rejected() -> Result<()> {
        let r = reference();
        let points = world_points(&r.model, r.origin)?;
        let center = points
            .iter()
            .position(|p| p[0] == 64 * 16 && p[1] == 64 * 16)
            .unwrap();
        let mut missing = points.clone();
        missing.remove(center);
        assert!(same_field(&r, &missing, r.certified_bounds).is_err());
        let mut changed = points;
        changed[center][2] += 1;
        assert!(same_field(&r, &changed, r.certified_bounds).is_err());
        Ok(())
    }
}
