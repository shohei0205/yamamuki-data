//! 生成済みの点と未処理キューを別世代へ引き継ぎ、斜面支持点だけを追加削減する。
use super::*;
fn backup(source: &Path, target: &Path) -> Result<()> {
    let src = Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut dst = Connection::open(target)?;
    rusqlite::backup::Backup::new(&src, &mut dst)?.run_to_completion(
        4096,
        std::time::Duration::ZERO,
        None,
    )?;
    Ok(())
}
/// 元の作業領域と完成物は変更せず、新しい生成世代を準備する。
pub fn prepare_shape_reduction(source: &Path, output: &Path) -> Result<()> {
    prepare(source, output, false)
}
pub fn resume_shape_reduction_copy(source: &Path, output: &Path) -> Result<()> {
    prepare(source, output, true)
}
fn copy_body_hash(path: &Path) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path)?;
    // SQLite Backupで更新されるファイルヘッダー以外の全ページを照合する。
    file.seek(SeekFrom::Start(100))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn prepare(source: &Path, output: &Path, reuse: bool) -> Result<()> {
    ensure!(
        reuse || !output.exists(),
        "追加削減の準備先は新規ディレクトリを指定してください"
    );
    let mut job: Value = serde_json::from_slice(&fs::read(source.join("job.json"))?)?;
    ensure!(
        fixed_job(&job) && job["inputs_verified"] == true,
        "検証済みの固定曲面だけを引き継げます"
    );
    ensure!(
        job["settings"]["generation"]["lod_feature_policy"]["id"]
            == "level-extrema-and-peak-guard-v2",
        "追加削減の移行元ポリシーが異なります"
    );
    let src = Store::open_read_only(&source.join("work.sqlite3"), usize::MAX)?;
    let identity: Value = serde_json::from_str(&src.db.query_row(
        "SELECT value FROM meta WHERE key='identity'",
        [],
        |r| r.get::<_, String>(0),
    )?)?;
    ensure!(
        identity["generation"] == job["generation_id"],
        "移行元の世代が不一致です"
    );
    for name in ["certify-13", "shape-13"] {
        let proof = state(&src, name)?.context("z13の監査が未完了です")?;
        ensure!(
            proof["epoch"].as_i64() == Some(src.epoch(13)?),
            "z13の監査後に点が変化しています"
        );
        if name == "shape-13" {
            ensure!(proof["newSharpPeaks"] == 0, "z13の突起監査が未達です");
        }
    }
    drop(src);
    if reuse {
        ensure!(
            !output.join("job.json").exists(),
            "完了した移行先は上書きしません"
        );
        // 停止した未確定トランザクションを回復してから複製内容を検査する。
        let recovery = Connection::open(output.join("work.sqlite3"))?;
        recovery.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        drop(recovery);
        for name in ["work.sqlite3", "inputs.sqlite3"] {
            let a = source.join(name);
            let b = output.join(name);
            let wal = PathBuf::from(format!("{}-wal", a.display()));
            ensure!(
                fs::metadata(&wal).map(|m| m.len() == 0).unwrap_or(true),
                "移行元の書き込みが確定していません"
            );
            ensure!(
                fs::metadata(&a)?.len() == fs::metadata(&b)?.len()
                    && copy_body_hash(&a)? == copy_body_hash(&b)?,
                "停止した複製が原本と一致しません: {name}"
            );
        }
    } else {
        fs::create_dir_all(output)?;
        backup(
            &source.join("inputs.sqlite3"),
            &output.join("inputs.sqlite3"),
        )?;
        progress(
            output,
            json!({"stage":"copy-shape-reduction","complete":false}),
        )?;
        backup(&source.join("work.sqlite3"), &output.join("work.sqlite3"))?;
    }
    let old_generation = job["generation_id"].clone();
    job["settings"]["generation"]["lod_feature_policy"] = crate::natural_lod_policy::descriptor();
    job["identity"]["settings_sha256"] = json!(natural_inventory::hash(&serde_json::to_vec(
        &job["settings"]
    )?));
    job["generation_id"] = json!(format!(
        "NF1-{}",
        &natural_inventory::hash(&serde_json::to_vec(
            &json!({"settings":job["settings"],"sourceSmoothing":job["source_smoothing"]})
        )?)[..24]
    ));
    job["ready_to_generate"] = json!(false);
    job["complete"] = json!(false);
    job["distributable"] = json!(false);
    let s = Store::open(&output.join("work.sqlite3"), usize::MAX)?;
    let mut identity = identity;
    identity["generation"] = job["generation_id"].clone();
    let tx = s.db.unchecked_transaction()?;
    tx.execute(
        "UPDATE meta SET value=? WHERE key='identity'",
        [identity.to_string()],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO meta VALUES('removable-shape-anchors-v1','true')",
        [],
    )?;
    tx.execute(
        "UPDATE feature_min_levels SET min_z=13 WHERE kind='shape'",
        [],
    )?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS prune_queue(z INTEGER,stripe INTEGER,sequence INTEGER,id INTEGER,PRIMARY KEY(z,stripe,sequence)) WITHOUT ROWID")?;
    let mut levels = Vec::new();
    for z in 6..13 {
        let queued = format!("prune-queue-{z}");
        let raw: Option<String> = tx
            .query_row("SELECT details FROM stages WHERE name=?", [&queued], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(raw) = raw else {
            continue;
        };
        let mut details: Value = serde_json::from_str(&raw)?;
        let workers = details["workers"]
            .as_i64()
            .context("既存キューのレーン数が不明です")?;
        ensure!(workers > 0, "既存キューのレーン数が不正です");
        let offset: i64 = tx.query_row(
            "SELECT coalesce(max(sequence),0) FROM prune_queue WHERE z=?",
            [z],
            |r| r.get(0),
        )?;
        let added = tx.execute("INSERT INTO prune_queue SELECT ?1,ntile(?2) OVER(ORDER BY p.y,p.x,a.id)-1,?3+row_number() OVER(ORDER BY p.y,p.x,a.id),a.id FROM active a JOIN points p ON p.id=a.id JOIN feature_min_levels f ON f.id=a.id WHERE a.z=?1 AND f.kind='shape' AND p.guard<>1 AND a.id NOT IN(SELECT id FROM prune_queue WHERE z=?1 AND id IS NOT NULL)",params![z,workers,offset])?;
        let remaining: u64 =
            tx.query_row("SELECT count(*) FROM prune_queue WHERE z=?", [z], |r| {
                r.get(0)
            })?;
        details["previousCandidates"] = details["candidates"].clone();
        details["candidates"] = json!(remaining);
        details["additionalShapeCandidates"] = json!(added);
        tx.execute(
            "UPDATE stages SET details=? WHERE name=?",
            params![details.to_string(), queued],
        )?;
        tx.execute("DELETE FROM stages WHERE name=?", [format!("prune-{z}")])?;
        tx.execute(
            "DELETE FROM meta WHERE key=?",
            [format!("prune-locality-{z}-v1")],
        )?;
        // 旧並べ替えの退避キューは元の世代に残し、新世代での再整理を許す。
        tx.execute_batch(&format!(
            "DROP TABLE IF EXISTS prune_queue_before_locality_z{z}"
        ))?;
        tx.execute("DELETE FROM meta WHERE key=?", [format!("cursor-{z}")])?;
        levels.push(json!({"z":z,"additionalShapeCandidates":added}));
    }
    tx.commit()?;
    let report = json!({"source":source,"sourceGenerationId":old_generation,"generationId":job["generation_id"],"preservedFinestLevel":13,"levels":levels,"qualityChecksUnchanged":true});
    fs::write(
        output.join("shape-reduction-source.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    fs::write(output.join("job.json"), serde_json::to_vec_pretty(&job)?)?;
    progress(
        output,
        json!({"stage":"shape-reduction-prepared","complete":false,"report":report}),
    )?;
    Ok(())
}
/// 精細側で削除された点は粗側にも残さず、粗側の誤差・形状を再検証する。
pub(super) fn sync_coarse_supports(s: &Store, z: i64, fine: i64) -> Result<()> {
    if z == fine
        || s.db
            .query_row(
                "SELECT 1 FROM meta WHERE key='removable-shape-anchors-v1'",
                [],
                |_| Ok(()),
            )
            .optional()?
            .is_none()
    {
        return Ok(());
    }
    let n: i64 = s.db.query_row("SELECT count(*) FROM active a WHERE a.z=?1 AND NOT EXISTS(SELECT 1 FROM active b WHERE b.z=?2 AND b.id=a.id)",params![z,fine],|r|r.get(0))?;
    if n == 0 {
        return Ok(());
    }
    // 一括変更は影響領域を局所証明していないため、旧監査を全て失効させる。
    // 削除より先に失効させ、停止しても古い証明を再利用できないようにする。
    s.invalidate_validation(z)?;
    let tx = s.db.unchecked_transaction()?;
    tx.execute("DELETE FROM active WHERE z=?1 AND NOT EXISTS(SELECT 1 FROM active b WHERE b.z=?2 AND b.id=active.id)",params![z,fine])?;
    tx.execute(
        "INSERT INTO epochs VALUES(?1,1) ON CONFLICT(z) DO UPDATE SET epoch=epoch+1",
        [z],
    )?;
    tx.execute("DELETE FROM stages WHERE name=?", [format!("prune-{z}")])?;
    tx.commit()?;
    s.rebuild_cache(z)?;
    Ok(())
}
