//! 適合済み入力の証明を保持し、挿入前後の支持円に触れる入力だけを無効化する。
use super::*;
struct Shared {
    z: i64,
    kind: String,
    signature: String,
    epoch: i64,
    generation: i64,
}
pub(super) struct Verified {
    shared: Option<Shared>,
    flags: Vec<u8>,
    count: usize,
    index: rstar::RTree<InputBox>,
    lookup: HashMap<(i32, i32), usize>,
    pub enabled: bool,
}
impl Verified {
    pub fn empty(inputs: &[Input]) -> Self {
        Self {
            shared: None,
            flags: vec![0; inputs.len().div_ceil(8)],
            count: 0,
            index: input_index(inputs),
            lookup: inputs
                .iter()
                .enumerate()
                .map(|(k, i)| ((i.x, i.y), k))
                .collect(),
            enabled: true,
        }
    }
    pub fn signature(s: &Store, inputs: &[Input], kind: &str) -> Result<String> {
        let mut digest = Sha256::new();
        digest.update(format!(
            "validation-v1:{PROFILE}:{LEVELS:?}:fixed={}:kind={kind}",
            s.fixed_slope()?
        ));
        for i in inputs {
            digest.update(i.x.to_le_bytes());
            digest.update(i.y.to_le_bytes());
            digest.update(i.sha.as_bytes());
        }
        Ok(format!("{:x}", digest.finalize()))
    }
    pub fn load_shared(s: &Store, z: i64, inputs: &[Input], kind: &str) -> Result<Self> {
        let mut result = Self::empty(inputs);
        if std::env::var_os("TERRAIN_NO_PHASE_REUSE").is_some() {
            return Ok(result);
        }
        let signature = Self::signature(s, inputs, kind)?;
        let epoch = s.epoch(z)?;
        let generation = s.validation_generation(z)?;
        let row=s.db.query_row("SELECT signature,epoch,generation,flags FROM validation_proofs WHERE z=? AND kind=?",params![z,kind],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,Vec<u8>>(3)?))).optional()?;
        let mut previous = epoch;
        let mut old_generation = generation;
        if let Some((sig, ep, stored_generation, flags)) = row {
            let padding_ok = inputs.len() % 8 == 0
                || flags
                    .last()
                    .is_some_and(|b| b & !((1u8 << (inputs.len() % 8)) - 1) == 0);
            if sig == signature && flags.len() == result.flags.len() && padding_ok {
                result.flags = flags;
                result.count = result.flags.iter().map(|v| v.count_ones() as usize).sum();
                previous = ep;
                old_generation = stored_generation;
            }
        }
        result.shared = Some(Shared {
            z,
            kind: kind.into(),
            signature,
            epoch: previous,
            generation: old_generation,
        });
        result.refresh_shared(s)?;
        result.save_shared(s)?;
        Ok(result)
    }
    pub fn is_shared(&self) -> bool {
        self.shared.is_some()
    }
    pub fn refresh_shared(&mut self, s: &Store) -> Result<()> {
        let Some(shared) = self.shared.as_ref() else {
            return Ok(());
        };
        let (z, previous, old_generation) = (shared.z, shared.epoch, shared.generation);
        let epoch = s.epoch(z)?;
        let generation = s.validation_generation(z)?;
        if generation != old_generation || previous > epoch {
            self.clear();
        } else if previous < epoch && self.count > 0 {
            let mut cursor = previous;
            let mut stmt=s.db.prepare("SELECT previous,epoch,circles FROM validation_changes WHERE z=? AND epoch>? AND epoch<=? ORDER BY epoch")?;
            let rows = stmt.query_map(params![z, previous, epoch], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (from, to, text) = row?;
                if from != cursor || to <= from {
                    self.clear();
                    break;
                }
                match serde_json::from_str::<Vec<[f64; 3]>>(&text) {
                    Ok(circles) if !circles.is_empty() => self.invalidate(&circles),
                    _ => {
                        self.clear();
                        break;
                    }
                }
                cursor = to;
                if self.count == 0 {
                    break;
                }
            }
            if cursor != epoch {
                self.clear();
            }
        }
        let shared = self.shared.as_mut().unwrap();
        shared.epoch = epoch;
        shared.generation = generation;
        Ok(())
    }
    pub fn save_shared(&mut self, s: &Store) -> Result<()> {
        self.refresh_shared(s)?;
        if let Some(shared) = &self.shared {
            s.db.execute(
                "INSERT OR REPLACE INTO validation_proofs VALUES(?,?,?,?,?,?)",
                params![
                    shared.z,
                    shared.kind,
                    shared.signature,
                    shared.epoch,
                    shared.generation,
                    self.flags
                ],
            )?;
        }
        Ok(())
    }
    pub fn clear(&mut self) {
        self.flags.fill(0);
        self.count = 0;
    }

    pub fn load(s: &Store, inputs: &[Input], signature: &str) -> Result<Self> {
        s.db.execute_batch("CREATE TABLE IF NOT EXISTS fit_verified(id INTEGER PRIMARY KEY CHECK(id=1),signature TEXT,epoch INTEGER,flags BLOB)")?;
        let disabled=s.db.query_row("SELECT 1 FROM meta WHERE key='benchmark_disable_fit_verified' AND EXISTS(SELECT 1 FROM meta WHERE key='benchmark_only')",[],|_|Ok(())).optional()?.is_some();
        let enabled = std::env::var_os("TERRAIN_FIT_NO_VALID_CACHE").is_none() && !disabled;
        let cache_signature =
            format!("fit-valid-v2:E{FINEST_ERROR}:symmetric:before-after:{signature}");
        let len = inputs.len().div_ceil(8);
        let row =
            s.db.query_row(
                "SELECT signature,epoch,flags FROM fit_verified WHERE id=1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()?;
        let flags = match row {
            Some((sig, epoch, flags))
                if enabled
                    && sig == cache_signature
                    && epoch == s.epoch(13)?
                    && flags.len() == len =>
            {
                flags
            }
            _ => vec![0; len],
        };
        let count = flags.iter().map(|v| v.count_ones() as usize).sum();
        Ok(Self {
            shared: None,
            flags,
            count,
            index: input_index(inputs),
            lookup: inputs
                .iter()
                .enumerate()
                .map(|(k, i)| ((i.x, i.y), k))
                .collect(),
            enabled,
        })
    }
    pub fn count(&self) -> usize {
        self.count
    }
    pub fn seed_from_audit(&mut self, s: &Store) -> Result<()> {
        let mut stmt =
            s.db.prepare("SELECT x,y,valid,up,down FROM audit WHERE z=13 AND epoch=?")?;
        let rows = stmt.query_map([s.epoch(13)?], |r| {
            Ok((
                r.get::<_, i32>(0)?,
                r.get::<_, i32>(1)?,
                r.get::<_, u64>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, f64>(4)?,
            ))
        })?;
        for row in rows {
            let (x, y, _valid, up, down) = row?;
            if up.is_finite() && down.is_finite() && up.max(down) <= FINEST_ERROR + 1e-8 {
                if let Some(&k) = self.lookup.get(&(x, y)) {
                    if !self.has(k) {
                        self.flags[k / 8] |= 1 << (k % 8);
                        self.count += 1;
                    }
                }
            }
        }
        Ok(())
    }
    pub fn has(&self, k: usize) -> bool {
        self.enabled && (self.flags[k / 8] & (1 << (k % 8))) != 0
    }
    pub fn mark(&mut self, i: &Input) {
        if !self.enabled {
            return;
        }
        let k = self.lookup[&(i.x, i.y)];
        if !self.has(k) {
            self.flags[k / 8] |= 1 << (k % 8);
            self.count += 1;
        }
    }
    pub fn invalidate(&mut self, circles: &[[f64; 3]]) {
        if !self.enabled || self.count == 0 {
            return;
        }
        for c in circles {
            if !c.iter().all(|x| x.is_finite()) || c[2] < 0. {
                self.flags.fill(0);
                self.count = 0;
                return;
            }
            let r = c[2].sqrt() * (1. + 1e-10) + STEP * 4.;
            for item in self.index.locate_within_distance([c[0], c[1]], r * r) {
                let k = item.index;
                if self.has(k) {
                    self.flags[k / 8] &= !(1 << (k % 8));
                    self.count -= 1;
                }
            }
        }
    }
    pub fn save(&self, s: &Store, signature: &str) -> Result<()> {
        s.db.execute(
            "INSERT OR REPLACE INTO fit_verified VALUES(1,?,?,?)",
            params![
                format!("fit-valid-v2:E{FINEST_ERROR}:symmetric:before-after:{signature}"),
                s.epoch(13)?,
                self.flags
            ],
        )?;
        Ok(())
    }
}
