//! 固定曲面の余分な局所突起を全画素で検査し、粗品質は細品質の点だけを復帰する。
use super::*;
#[cfg(test)]
const GUARD: f64 = 0.5;
pub(super) fn peak_guard(z: i64) -> f64 {
    crate::natural_lod_policy::policy(z).peak_guard
}
fn bad_peak_with(
    evaluate: impl FnMut([f64; 2], &mut Work) -> Result<f64>,
    input: &Input,
    source: &HashMap<(i32, i32), &Input>,
    dem: &mut Dem,
    z: i64,
) -> Result<(Option<Vec<[f64; 3]>>, u64)> {
    bad_peak_mode(
        evaluate,
        input,
        source,
        dem,
        std::env::var_os("TERRAIN_FULL_SHAPE_EVALUATION").is_none(),
        peak_guard(z),
    )
}
fn bad_peak_mode(
    mut evaluate: impl FnMut([f64; 2], &mut Work) -> Result<f64>,
    input: &Input,
    source: &HashMap<(i32, i32), &Input>,
    dem: &mut Dem,
    streaming: bool,
    guard: f64,
) -> Result<(Option<Vec<[f64; 3]>>, u64)> {
    let mut target = vec![f64::NAN; 258 * 258];
    for dy in -1..=1 {
        for dx in -1..=1 {
            let Some(i) = source.get(&(input.x + dx, input.y + dy)) else {
                continue;
            };
            let a = dem.read(i)?;
            let x0 = (1 + dx * 256).max(0) as usize;
            let x1 = (257 + dx * 256).min(258) as usize;
            let y0 = (1 + dy * 256).max(0) as usize;
            let y1 = (257 + dy * 256).min(258) as usize;
            for yy in y0..y1 {
                let src = ((yy as i32 - 1 - dy * 256) * 256 + x0 as i32 - 1 - dx * 256) as usize;
                target[yy * 258 + x0..yy * 258 + x1].copy_from_slice(&a[src..src + x1 - x0]);
            }
        }
    }
    let mut values = vec![f64::NAN; target.len()];
    let mut work = Work::default();
    let mut tested = 0;
    for row in 0..258 {
        let first = if streaming { row } else { 0 };
        let last = if streaming {
            row + 1
        } else if row == 0 {
            258
        } else {
            0
        };
        for y in first..last {
            for x in 0..258 {
                let k = y * 258 + x;
                if target[k].is_finite() {
                    values[k] = evaluate(
                        [
                            (input.x as f64 * 256. + x as f64 - 0.5) * STEP,
                            (input.y as f64 * 256. + y as f64 - 0.5) * STEP,
                        ],
                        &mut work,
                    )?;
                }
            }
        }
        if row < 2 {
            continue;
        }
        let y = row - 1;
        for x in 1..257 {
            let k = y * 258 + x;
            let v = values[k];
            if !v.is_finite() {
                continue;
            }
            let mut high = f64::NEG_INFINITY;
            let mut raw_high = f64::NEG_INFINITY;
            let mut valid = true;
            for dy in -1isize..=1 {
                for dx in -1isize..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let j = (k as isize + dy * 258 + dx) as usize;
                    valid &= values[j].is_finite() && target[j].is_finite();
                    high = high.max(values[j]);
                    raw_high = raw_high.max(target[j]);
                }
            }
            if !valid {
                continue;
            }
            tested += 1;
            if (v - high).max(0.) - (target[k] - raw_high).max(0.) > guard + 1e-7 {
                let mut candidates = Vec::new();
                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        let xx = x as isize + dx;
                        let yy = y as isize + dy;
                        let j = (yy * 258 + xx) as usize;
                        candidates.push([
                            (input.x as f64 * 256. + xx as f64 - 0.5) * STEP,
                            (input.y as f64 * 256. + yy as f64 - 0.5) * STEP,
                            target[j],
                        ]);
                    }
                }
                return Ok((Some(candidates), tested));
            }
        }
    }
    Ok((None, tested))
}
fn shape_bounds(input: &Input) -> [f64; 4] {
    let b = rect(input);
    [
        b[0] - STEP * 2.,
        b[1] - STEP * 2.,
        b[2] + STEP * 2.,
        b[3] + STEP * 2.,
    ]
}
fn audit_group(
    s: &Store,
    z: i64,
    group: &[(usize, &Input)],
    source: &HashMap<(i32, i32), &Input>,
    dem: &mut Dem,
    parallel: bool,
    streaming: bool,
) -> Result<Vec<(usize, Option<Vec<[f64; 3]>>, u64)>> {
    if group.len() < 2 || !parallel {
        return group
            .iter()
            .map(|&(n, input)| {
                let p = s.patch(z, shape_bounds(input))?;
                let (bad, tested) = bad_peak_mode(
                    |q, w| p.evaluate(q, w),
                    input,
                    source,
                    dem,
                    streaming,
                    peak_guard(z),
                )?;
                Ok((n, bad, tested))
            })
            .collect();
    }
    let Some(snapshot) = s.read_snapshot(z)? else {
        return group
            .iter()
            .map(|&(n, input)| {
                let p = s.patch(z, shape_bounds(input))?;
                let (bad, tested) = bad_peak_mode(
                    |q, w| p.evaluate(q, w),
                    input,
                    source,
                    dem,
                    streaming,
                    peak_guard(z),
                )?;
                Ok((n, bad, tested))
            })
            .collect();
    };
    let epoch = s.epoch(z)?;
    let dem_root = dem.root.clone();
    let results = group
        .par_iter()
        .map_init(
            || Dem {
                root: dem_root.clone(),
                cache: HashMap::new(),
                order: VecDeque::new(),
            },
            |local, &(n, input)| {
                let reader = snapshot.open()?;
                let p = reader.patch(z, shape_bounds(input))?;
                let (bad, tested) = bad_peak_mode(
                    |q, w| p.evaluate(q, w),
                    input,
                    source,
                    local,
                    streaming,
                    peak_guard(z),
                )?;
                Ok((n, bad, tested))
            },
        )
        .collect::<Result<Vec<_>>>()?;
    ensure!(s.epoch(z)? == epoch, "形状監査中に点集合が変わりました");
    Ok(results)
}
pub(super) fn certify(
    s: &Store,
    z: i64,
    inputs: &[Input],
    dem: &mut Dem,
    root: &Path,
) -> Result<()> {
    if !s.fixed_slope()? {
        return Ok(());
    }
    let name = format!("shape-{z}");
    if state(s, &name)?.is_some_and(|v| v["epoch"].as_i64() == Some(s.epoch(z).unwrap_or(-1))) {
        return Ok(());
    }
    let source = inputs
        .iter()
        .map(|i| ((i.x, i.y), i))
        .collect::<HashMap<_, _>>();
    let mut verified = fit_cache::Verified::load_shared(
        s,
        z,
        inputs,
        &format!("shape:lod-v2:guard{}", peak_guard(z)),
    )?;
    let mut added = 0u64;
    let mut valid = 0u64;
    let mut pass = 0;
    let workers = if std::env::var_os("TERRAIN_SERIAL_SHAPE_AUDIT").is_some() {
        1
    } else {
        rayon::current_num_threads().clamp(1, 10)
    };
    let started = Instant::now();
    let mut audit_seconds = 0.;
    let mut repair_seconds = 0.;
    let mut audited_inputs = 0u64;
    let mut reused_inputs = 0u64;
    loop {
        pass += 1;
        let _progress_scope = super::ShapeProgress::enter(z, pass);

        for (batch, chunk) in inputs.chunks(workers).enumerate() {
            ensure!(
                !root.join("stop-requested").exists(),
                "停止要求を受けました"
            );
            verified.refresh_shared(s)?;
            let group = chunk
                .iter()
                .enumerate()
                .filter_map(|(k, input)| {
                    let n = batch * workers + k;
                    (!verified.has(n)).then_some((n, input))
                })
                .collect::<Vec<_>>();
            let phase = Instant::now();
            let checks = audit_group(
                s,
                z,
                &group,
                &source,
                dem,
                workers > 1,
                std::env::var_os("TERRAIN_FULL_SHAPE_EVALUATION").is_none(),
            )?;
            audit_seconds += phase.elapsed().as_secs_f64();
            audited_inputs += checks.len() as u64;
            reused_inputs += (chunk.len() - group.len()) as u64;
            // 同世代の合格を先に登録し、その後の補修で影響域を必ず無効化する。
            // 補修後に古い合格結果を書き戻してはならない。
            for (n, bad, tested) in &checks {
                let n = *n;
                valid += *tested;
                if bad.is_none() {
                    verified.mark(&inputs[n]);
                }
            }
            let phase = Instant::now();
            for (n, bad, _) in &checks {
                let n = *n;
                if bad.is_none() {
                    continue;
                }
                let input = &inputs[n];
                let bounds = shape_bounds(input);
                loop {
                    ensure!(
                        !root.join("stop-requested").exists(),
                        "停止要求を受けました"
                    );
                    let mut p = s.patch(z, bounds)?;
                    let (bad, tested) =
                        bad_peak_with(|q, w| p.evaluate(q, w), input, &source, dem, z)?;
                    valid += tested;
                    let Some(candidates) = bad else {
                        verified.mark(input);
                        break;
                    };
                    let mut count = 0;
                    for q in candidates {
                        let q = if z == 13 {
                            quant(q)?
                        } else {
                            let Some(id) = nearest_fine(s, z, [q[0], q[1]])? else {
                                continue;
                            };
                            quant(s.point(id)?)?
                        };
                        if z == 13 && s.replace_finest_height(q)? {
                            s.db.execute(
                                "UPDATE points SET guard=2 WHERE x=?1 AND y=?2 AND guard=0",
                                params![q[0], q[1]],
                            )?;
                            if verified.is_shared() {
                                verified.refresh_shared(s)?;
                            } else {
                                verified.clear();
                            }
                            p = s.patch(z, bounds)?;
                            count += 1;
                            continue;
                        }
                        let xy = [q[0] as f64 / 16., q[1] as f64 / 16.];
                        let mut circles = repair_support_circles(&p, xy)?;
                        if s.insert_cached(z, q, &mut p)? {
                            if z == 13 {
                                s.db.execute(
                                    "UPDATE points SET guard=2 WHERE x=?1 AND y=?2 AND guard=0",
                                    params![q[0], q[1]],
                                )?;
                            }
                            circles.extend(repair_support_circles(&p, xy)?);
                            verified.invalidate(&circles);
                            verified.refresh_shared(s)?;
                            count += 1;
                        }
                    }
                    ensure!(
                        count > 0,
                        "突起補修に使える点がありません z{z} {}/{}",
                        input.x,
                        input.y
                    );
                    added += count;
                }
            }
            repair_seconds += phase.elapsed().as_secs_f64();
            if batch % 32 == 0 {
                verified.save_shared(s)?;
            }
            if batch % 4 == 0 || (batch + 1) * workers >= inputs.len() {
                progress(
                    root,
                    json!({"stage":"fixed-shape-audit","z":z,"pass":pass,
                    "done":((batch+1)*workers).min(inputs.len()),"total":inputs.len(),
                    "verifiedInputs":verified.count(),"added":added,"workers":workers,
                    "profile":{"audit_seconds":audit_seconds,"repair_seconds":repair_seconds,
                        "audited_inputs":audited_inputs,"reused_inputs":reused_inputs,"elapsed_seconds":started.elapsed().as_secs_f64()},
                    "complete":false}),
                )?;
            }
        }
        verified.save_shared(s)?;
        if verified.count() < inputs.len() {
            continue;
        }
        let certified = state(s, &format!("certify-{z}"))?.and_then(|v| v["epoch"].as_i64());
        if certified != Some(s.epoch(z)?) {
            // 角度・許容誤差の証明を更新し、変化しなかった領域の形状証明は引き継ぐ。
            super::certify(s, z, inputs, dem, root)?;
            if verified.is_shared() {
                verified.refresh_shared(s)?;
            } else {
                verified.clear();
            }
            verified.save_shared(s)?;
            continue;
        }
        done(
            s,
            &name,
            json!({"epoch":s.epoch(z)?,"peakGuardMetres":peak_guard(z),"newSharpPeaks":0,"auditedPixels":valid,"added":added,"passes":pass}),
        )?;
        return Ok(());
    }
}

/// 配布用の整数点から復元した曲面を同じ基準で再監査する。
#[cfg(test)]
pub(super) fn audit_saved(
    model: &crate::natural_regional_surface::Fast,
    origin: [f64; 2],
    input: &Input,
    source: &HashMap<(i32, i32), &Input>,
    dem: &mut Dem,
    z: i64,
) -> Result<u64> {
    let (bad, tested) = bad_peak_with(
        |q, w| model.evaluate([q[0] - origin[0], q[1] - origin[1]], w),
        input,
        source,
        dem,
        z,
    )?;
    ensure!(
        bad.is_none(),
        "保存後の曲面に余分な突起があります {}/{}",
        input.x,
        input.y
    );
    Ok(tested)
}

/// 同じ読み取り専用世代で検出結果と検査画素数を照合する。
pub(super) fn benchmark(
    s: &Store,
    z: i64,
    inputs: &[Input],
    dem: &mut Dem,
    start: usize,
    count: usize,
) -> Result<Value> {
    let source = inputs
        .iter()
        .map(|i| ((i.x, i.y), i))
        .collect::<HashMap<_, _>>();
    let group = (0..count)
        .map(|k| {
            let n = (start + k * 97) % inputs.len();
            (n, &inputs[n])
        })
        .collect::<Vec<_>>();
    let mut reference = None;
    let mut records = Vec::new();
    for repeat in 0..3 {
        for (name, parallel, streaming) in [
            ("serial-full", false, false),
            ("serial-streaming", false, true),
            ("parallel-streaming", true, true),
        ] {
            dem.cache.clear();
            dem.order.clear();
            let started = Instant::now();
            let mut result = Vec::new();
            for chunk in group.chunks(if parallel {
                rayon::current_num_threads().clamp(1, 10)
            } else {
                1
            }) {
                result.extend(audit_group(s, z, chunk, &source, dem, parallel, streaming)?);
            }
            let seconds = started.elapsed().as_secs_f64();
            if let Some(old) = &reference {
                ensure!(
                    old == &result,
                    "形状監査の検出結果または検査画素数が変わりました"
                );
            } else {
                reference = Some(result.clone());
            }
            let record = json!({"mode":name,"repeat":repeat+1,"seconds":seconds,"inputs":count,
                "bad_inputs":result.iter().filter(|v|v.1.is_some()).count(),"tested_pixels":result.iter().map(|v|v.2).sum::<u64>()});
            eprintln!("{record}");
            records.push(record);
        }
    }
    Ok(
        json!({"z":z,"workers":rayon::current_num_threads(),"results_identical":true,"scope":"same epoch / sampled inputs / OS cache retained / no repairs","measurements":records}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn streaming_keeps_first_peak_missing_edges_and_tested_pixels() -> Result<()> {
        for peak in [None, Some((17, 31)), Some((255, 255))] {
            let inputs = (-1..=1)
                .flat_map(|y| {
                    (-1..=1).map(move |x| Input {
                        grid_only: false,
                        detail: None,
                        x,
                        y,
                        sha: String::new(),
                    })
                })
                .collect::<Vec<_>>();
            let source = inputs
                .iter()
                .map(|i| ((i.x, i.y), i))
                .collect::<HashMap<_, _>>();
            let input = &inputs[4];
            let mut results = Vec::new();
            let mut calls = Vec::new();
            for streaming in [false, true] {
                let mut dem = Dem {
                    root: PathBuf::new(),
                    cache: inputs
                        .iter()
                        .map(|i| {
                            let mut a = vec![0.; 65536];
                            if i.x == 0 && i.y == 0 {
                                a[0] = f64::NAN;
                            }
                            ((i.x, i.y), Arc::new(a))
                        })
                        .collect(),
                    order: VecDeque::new(),
                };
                let mut evaluated = 0;
                let got = bad_peak_mode(
                    |q, _| {
                        evaluated += 1;
                        let x = (q[0] / STEP - 0.5).round() as i32;
                        let y = (q[1] / STEP - 0.5).round() as i32;
                        Ok(if peak == Some((x, y)) { 1. } else { 0. })
                    },
                    input,
                    &source,
                    &mut dem,
                    streaming,
                    GUARD,
                )?;
                results.push(got);
                calls.push(evaluated);
            }
            assert_eq!(results[0], results[1]);
            if peak == Some((17, 31)) {
                assert!(calls[1] < calls[0] / 2);
            }
            if peak.is_none() {
                assert_eq!(calls[0], calls[1]);
            }
        }
        Ok(())
    }
    #[test]
    fn coarse_guards_ignore_subscale_noise_but_reject_large_needles() -> Result<()> {
        let inputs = (-1..=1)
            .flat_map(|y| {
                (-1..=1).map(move |x| Input {
                    grid_only: false,
                    detail: None,
                    x,
                    y,
                    sha: String::new(),
                })
            })
            .collect::<Vec<_>>();
        let source = inputs
            .iter()
            .map(|i| ((i.x, i.y), i))
            .collect::<HashMap<_, _>>();
        for (z, height, bad) in [(13, 2., true), (6, 2., false), (6, 20., true)] {
            let mut dem = Dem {
                root: PathBuf::new(),
                cache: inputs
                    .iter()
                    .map(|i| ((i.x, i.y), Arc::new(vec![0.; 65536])))
                    .collect(),
                order: VecDeque::new(),
            };
            let (found, _) = bad_peak_mode(
                |q, _| {
                    let x = (q[0] / STEP - 0.5).round() as i32;
                    let y = (q[1] / STEP - 0.5).round() as i32;
                    Ok(if x == 128 && y == 128 { height } else { 0. })
                },
                &inputs[4],
                &source,
                &mut dem,
                true,
                peak_guard(z),
            )?;
            assert_eq!(found.is_some(), bad);
        }
        Ok(())
    }
}
