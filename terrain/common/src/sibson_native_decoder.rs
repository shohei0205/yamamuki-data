//! NQC1/NDC1の境界検査付き整数復号。
// 点数欄の表現幅に合わせ、実在するブロックごとに確保する。
const MAX: usize = u32::MAX as usize;
type R<T> = Result<T, ()>;
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or(())?;
        let out = self.bytes.get(self.pos..end).ok_or(())?;
        self.pos = end;
        Ok(out)
    }
    fn byte(&mut self) -> R<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> R<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| ())?,
        ))
    }
    fn var(&mut self) -> R<u64> {
        let mut value = 0;
        for i in 0..10 {
            let b = self.byte()?;
            if i == 9 && b > 1 {
                return Err(());
            }
            value |= ((b & 127) as u64) << (i * 7);
            if b < 128 {
                return Ok(value);
            }
        }
        Err(())
    }
    fn end(&self) -> bool {
        self.pos == self.bytes.len()
    }
}
struct Bits<'a> {
    bytes: &'a [u8],
    bit: usize,
    limit: usize,
}
impl Bits<'_> {
    fn word(&self) -> u64 {
        let start = self.bit >> 3;
        if let Some(bytes) = self.bytes.get(start..start + 8) {
            u64::from_le_bytes(bytes.try_into().unwrap())
        } else {
            let mut bytes = [0u8; 8];
            let tail = &self.bytes[start..];
            bytes[..tail.len()].copy_from_slice(tail);
            u64::from_le_bytes(bytes)
        }
    }
    fn read(&mut self, width: usize) -> R<u64> {
        if width > 64 || self.bit.checked_add(width).ok_or(())? > self.limit {
            return Err(());
        }
        if width == 0 {
            return Ok(0);
        }
        let offset = self.bit & 7;
        let mut value = self.word() >> offset;
        if width > 64 - offset {
            value |= u64::from(*self.bytes.get((self.bit >> 3) + 8).ok_or(())?) << (64 - offset);
        }
        self.bit += width;
        Ok(value
            & if width == 64 {
                u64::MAX
            } else {
                (1u64 << width) - 1
            })
    }
    fn unary(&mut self) -> R<u64> {
        let mut zeros = 0u64;
        loop {
            if self.bit >= self.limit {
                return Err(());
            }
            let available = (64 - (self.bit & 7)).min(self.limit - self.bit);
            let n = ((self.word() >> (self.bit & 7)).trailing_zeros() as usize).min(available);
            self.bit += n;
            zeros += n as u64;
            if n < available {
                self.bit += 1;
                return Ok(zeros);
            }
        }
    }
}

fn signed(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}
pub(crate) fn stream(bytes: &[u8]) -> R<Vec<i64>> {
    stream_block(bytes, 128)
}
pub(crate) fn stream_block(bytes: &[u8], block: usize) -> R<Vec<i64>> {
    let mut r = Reader::new(bytes);
    let count = usize::try_from(r.var()?).map_err(|_| ())?;
    if count > MAX {
        return Err(());
    }
    let mut out = Vec::new();
    while out.len() < count {
        let size = usize::try_from(r.var()?).map_err(|_| ())?;
        let mut b = Reader::new(r.take(size)?);
        let n = (count - out.len()).min(block);
        out.try_reserve(n).map_err(|_| ())?;
        match b.byte()? {
            0 => {
                let base = signed(b.var()?);
                let width = b.byte()? as usize;
                if width > 63 {
                    return Err(());
                }
                let limit = n.checked_mul(width).ok_or(())?;
                let data = b.take((limit + 7) / 8)?;
                if !b.end() {
                    return Err(());
                }
                let mut bits = Bits {
                    bytes: data,
                    bit: 0,
                    limit,
                };
                for _ in 0..n {
                    out.push(base.checked_add(bits.read(width)? as i64).ok_or(())?);
                }
            }
            1 => {
                let end = out.len() + n;
                while out.len() < end {
                    let v = b.var()?;
                    if v != 0 {
                        out.push(signed(v - 1));
                    } else {
                        let run = usize::try_from(b.var()?).map_err(|_| ())?;
                        if run == 0 || run > end - out.len() {
                            return Err(());
                        }
                        out.resize(out.len() + run, 0);
                    }
                }
                if !b.end() {
                    return Err(());
                }
            }
            2 => {
                let k = b.byte()? as usize;
                let limit = usize::try_from(b.var()?).map_err(|_| ())?;
                if k > 32 {
                    return Err(());
                }
                let data = b.take(limit.checked_add(7).ok_or(())? / 8)?;
                if !b.end() {
                    return Err(());
                }
                let mut bits = Bits {
                    bytes: data,
                    bit: 0,
                    limit,
                };
                for _ in 0..n {
                    let q = bits.unary()?;
                    if q > (u64::MAX >> k) {
                        return Err(());
                    }
                    out.push(signed((q << k) | bits.read(k)?));
                }
                if bits.bit != limit {
                    return Err(());
                }
            }
            _ => return Err(()),
        }
    }
    if !r.end() {
        return Err(());
    }
    Ok(out)
}
#[cfg(test)]
fn decode(bytes: &[u8], parents: &[f32], offsets: &[u32], out: &mut [f32]) -> R<usize> {
    let mut r = Reader::new(bytes);
    let magic = r.take(4)?;
    let n = r.u32()? as usize;
    let pc = r.u32()? as usize;
    let fresh = r.u32()? as usize;
    let xy = f32::from_bits(r.u32()?) as f64;
    let z = f32::from_bits(r.u32()?) as f64;
    if n > MAX
        || pc > 256
        || fresh > n
        || out.len() / 3 < n
        || !xy.is_finite()
        || !z.is_finite()
        || xy <= 0.
        || z <= 0.
    {
        return Err(());
    }
    let mut columns = Vec::new();
    while !r.end() {
        if columns.len() == 7 {
            return Err(());
        }
        let len = r.u32()? as usize;
        columns.push(stream(r.take(len)?)?);
    }
    if magic == b"NQC1" {
        if pc != 0 || fresh != n || columns.len() != 3 || columns.iter().any(|v| v.len() != n) {
            return Err(());
        }
        let mut previous = [0_i64; 3];
        for i in 0..n {
            for axis in 0..3 {
                previous[axis] = previous[axis].checked_add(columns[axis][i]).ok_or(())?;
                out[i * 3 + axis] = (previous[axis] as f64 * if axis == 2 { z } else { xy }) as f32;
            }
        }
    } else if magic == b"NDC1" {
        if columns.len() != 7
            || columns[0].len() != n
            || columns[1..4].iter().any(|v| v.len() != n - fresh)
            || columns[4..7].iter().any(|v| v.len() != fresh)
            || offsets.len() != pc + 1
            || offsets[0] != 0
            || offsets.windows(2).any(|v| v[0] > v[1])
            || offsets[pc] as usize > parents.len() / 3
        {
            return Err(());
        }
        let mut indices = vec![0_i64; pc];
        let mut previous = [0_i64; 3];
        let mut ni = 0;
        let mut nf = 0;
        for i in 0..n {
            match columns[0][i] {
                1 => {
                    if nf >= fresh {
                        return Err(());
                    }
                    for axis in 0..3 {
                        previous[axis] = previous[axis]
                            .checked_add(columns[axis + 4][nf])
                            .ok_or(())?;
                        out[i * 3 + axis] =
                            (previous[axis] as f64 * if axis == 2 { z } else { xy }) as f32;
                    }
                    nf += 1;
                }
                0 => {
                    if ni >= n - fresh {
                        return Err(());
                    }
                    let slot = usize::try_from(columns[1][ni]).map_err(|_| ())?;
                    if slot >= pc {
                        return Err(());
                    }
                    indices[slot] = indices[slot].checked_add(columns[2][ni]).ok_or(())?;
                    let index = usize::try_from(indices[slot]).map_err(|_| ())?;
                    if index >= (offsets[slot + 1] - offsets[slot]) as usize {
                        return Err(());
                    }
                    let source = (offsets[slot] as usize + index) * 3;
                    out[i * 3] = parents[source];
                    out[i * 3 + 1] = parents[source + 1];
                    out[i * 3 + 2] =
                        (parents[source + 2] as f64 + columns[3][ni] as f64 * z) as f32;
                    ni += 1;
                }
                _ => return Err(()),
            }
        }
        if ni != n - fresh || nf != fresh {
            return Err(());
        }
    } else {
        return Err(());
    }
    if out[..n * 3].iter().any(|v| !v.is_finite()) {
        return Err(());
    }
    Ok(n)
}
/// 全国仕様の正規整数を復元する。float32の全球座標を経由しない。
pub(crate) fn decode_global(
    bytes: &[u8],
    origin: [i32; 2],
    parents: &[Vec<[i32; 3]>],
) -> R<Vec<[i32; 3]>> {
    decode_global_block(bytes, origin, parents, 128)
}
pub(crate) fn decode_global_block(
    bytes: &[u8],
    origin: [i32; 2],
    parents: &[Vec<[i32; 3]>],
    block: usize,
) -> R<Vec<[i32; 3]>> {
    let parents = parents.iter().map(Vec::as_slice).collect::<Vec<_>>();
    decode_global_block_refs(bytes, origin, &parents, block)
}
pub(crate) fn decode_global_block_refs(
    bytes: &[u8],
    origin: [i32; 2],
    parents: &[&[[i32; 3]]],
    block: usize,
) -> R<Vec<[i32; 3]>> {
    if bytes.len() > 16777216 || parents.len() > 4 {
        return Err(());
    }
    let mut r = Reader::new(bytes);
    let magic = r.take(4)?;
    let n = r.u32()? as usize;
    let pc = r.u32()? as usize;
    let nf = r.u32()? as usize;
    if r.u32()? != 0.0625f32.to_bits()
        || r.u32()? != 0.125f32.to_bits()
        || n == 0
        || nf > n
        || pc != parents.len()
    {
        return Err(());
    }
    #[cfg(feature = "decode-profile")]
    let _timing = crate::decode_profile::span("integer_columns");
    let mut columns = Vec::new();
    while !r.end() {
        if columns.len() == 7 {
            return Err(());
        }
        let len = r.u32()? as usize;
        let b = r.take(len)?;
        if Reader::new(b).var()? > n as u64 {
            return Err(());
        }
        columns.push(stream_block(b, block)?);
    }
    #[cfg(feature = "decode-profile")]
    drop(_timing);
    let mut out = Vec::new();
    if magic == b"NQC1" {
        if pc != 0 || nf != n || columns.len() != 3 || columns.iter().any(|c| c.len() != n) {
            return Err(());
        }
        #[cfg(feature = "decode-profile")]
        let _timing = crate::decode_profile::span("output_allocation");
        out.try_reserve_exact(n).map_err(|_| ())?;
        out.resize(n, [0; 3]);
        #[cfg(feature = "decode-profile")]
        drop(_timing);
        #[cfg(feature = "decode-profile")]
        let _timing = crate::decode_profile::span("xyz_reconstruction");

        let mut sum = [0i64; 3];
        for i in 0..n {
            for k in 0..3 {
                sum[k] = sum[k].checked_add(columns[k][i]).ok_or(())?;
                let v = sum[k]
                    .checked_add(if k < 2 { origin[k] as i64 } else { 0 })
                    .ok_or(())?;
                out[i][k] = i32::try_from(v).map_err(|_| ())?;
            }
        }
        #[cfg(feature = "decode-profile")]
        drop(_timing);
    } else if magic == b"NDC1" {
        if columns.len() != 7
            || columns[0].len() != n
            || columns[1..4].iter().any(|c| c.len() != n - nf)
            || columns[4..].iter().any(|c| c.len() != nf)
        {
            return Err(());
        }
        #[cfg(feature = "decode-profile")]
        let _timing = crate::decode_profile::span("output_allocation");
        out.try_reserve_exact(n).map_err(|_| ())?;
        out.resize(n, [0; 3]);
        #[cfg(feature = "decode-profile")]
        drop(_timing);
        #[cfg(feature = "decode-profile")]
        let _timing = crate::decode_profile::span("xyz_reconstruction");

        let mut last = vec![0i64; pc];
        let mut sum = [0i64; 3];
        let mut fresh = 0;
        let mut inherited = 0;
        for i in 0..n {
            match columns[0][i] {
                1 => {
                    if fresh >= nf {
                        return Err(());
                    }
                    for k in 0..3 {
                        sum[k] = sum[k].checked_add(columns[k + 4][fresh]).ok_or(())?;
                        out[i][k] = i32::try_from(
                            sum[k]
                                .checked_add(if k < 2 { origin[k] as i64 } else { 0 })
                                .ok_or(())?,
                        )
                        .map_err(|_| ())?;
                    }
                    fresh += 1;
                }
                0 => {
                    if inherited >= n - nf {
                        return Err(());
                    }
                    let slot = usize::try_from(columns[1][inherited]).map_err(|_| ())?;
                    if slot >= pc {
                        return Err(());
                    }
                    last[slot] = last[slot].checked_add(columns[2][inherited]).ok_or(())?;
                    let index = usize::try_from(last[slot]).map_err(|_| ())?;
                    if index >= parents[slot].len() {
                        return Err(());
                    }
                    out[i] = parents[slot][index];
                    out[i][2] = i32::try_from(
                        (out[i][2] as i64)
                            .checked_add(columns[3][inherited])
                            .ok_or(())?,
                    )
                    .map_err(|_| ())?;
                    inherited += 1;
                }
                _ => return Err(()),
            }
        }
        if fresh != nf || inherited != n - nf {
            return Err(());
        }
        #[cfg(feature = "decode-profile")]
        drop(_timing);
    } else {
        return Err(());
    }
    #[cfg(feature = "decode-profile")]
    let _timing = crate::decode_profile::span("coordinate_validation");
    if out
        .iter()
        .any(|p| p[0] < 0 || p[1] < 0 || p[0] > 641200267 || p[1] > 641200267)
    {
        return Err(());
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn word_reads_match_reference_at_all_offsets_and_widths() {
        let bytes = (0..32u8)
            .map(|v| v.wrapping_mul(73).wrapping_add(19))
            .collect::<Vec<_>>();
        for offset in 0..8 {
            for width in 0..=64 {
                let mut reader = Bits {
                    bytes: &bytes,
                    bit: offset,
                    limit: bytes.len() * 8,
                };
                let expected = (0..width).fold(0u64, |v, i| {
                    v | (u64::from((bytes[(offset + i) / 8] >> ((offset + i) % 8)) & 1) << i)
                });
                assert_eq!(reader.read(width), Ok(expected));
                assert_eq!(reader.bit, offset + width);
            }
        }
    }
    #[test]
    fn unary_word_scan_checks_the_declared_end() {
        let mut bytes = [0u8; 32];
        bytes[16] = 4;
        let mut reader = Bits {
            bytes: &bytes,
            bit: 5,
            limit: 256,
        };
        assert_eq!(reader.unary(), Ok(125));
        assert_eq!(reader.bit, 131);
        let mut reader = Bits {
            bytes: &bytes,
            bit: 5,
            limit: 130,
        };
        assert!(reader.unary().is_err());
        let mut reader = Bits {
            bytes: &bytes,
            bit: 250,
            limit: 256,
        };
        assert!(reader.read(7).is_err());
        assert!(reader.read(65).is_err());
    }

    fn point() -> Vec<u8> {
        let mut b = b"NQC1".to_vec();
        for v in [1_u32, 0, 1, 0.0625_f32.to_bits(), 0.125_f32.to_bits()] {
            b.extend(v.to_le_bytes());
        }
        for value in [16_u8, 32, 80] {
            let mut payload = vec![0];
            let v = value as u16 * 2;
            if v >= 128 {
                payload.push((v as u8 & 127) | 128);
                payload.push((v >> 7) as u8);
            } else {
                payload.push(v as u8);
            }
            payload.push(0);
            let mut block = vec![1, payload.len() as u8];
            block.extend(payload);
            b.extend((block.len() as u32).to_le_bytes());
            b.extend(block);
        }
        b
    }
    #[test]
    fn independent_point() {
        let mut out = [0.; 3];
        assert_eq!(decode(&point(), &[], &[0], &mut out), Ok(1));
        assert_eq!(out, [1., 2., 10.]);
    }
    #[test]
    fn truncated_and_trailing() {
        let mut out = [0.; 3];
        let b = point();
        for end in 0..b.len() {
            assert!(decode(&b[..end], &[], &[0], &mut out).is_err());
        }
        let mut extra = b;
        extra.push(0);
        assert!(decode(&extra, &[], &[0], &mut out).is_err());
    }
    #[test]
    fn rice_zero_and_run() {
        assert_eq!(stream(&[3, 4, 2, 0, 3, 7]), Ok(vec![0, 0, 0]));
        assert_eq!(stream(&[3, 3, 1, 0, 3]), Ok(vec![0, 0, 0]));
    }
    #[test]
    fn reject_overflow_and_bad_run() {
        assert!(stream(&[1, 3, 1, 0, 2]).is_err());
        assert!(stream(&[1, 3, 0, 0, 64]).is_err());
        assert!(stream(&[1, 5, 2, 0, 3, 0]).is_err());
    }
    #[test]
    fn small_byte_fuzz_never_panics() {
        for n in 0..256 {
            for byte in [0, 1, 2, 127, 255] {
                let mut b = vec![byte; n];
                if n >= 4 {
                    b[..4].copy_from_slice(b"NDC1");
                }
                let mut out = [0.; 30];
                assert!(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode(
                        &b,
                        &[],
                        &[0],
                        &mut out
                    )))
                    .is_ok()
                );
            }
        }
    }
}

pub(crate) fn limited_stream(bytes: &[u8], limit: usize) -> R<Vec<i64>> {
    if Reader::new(bytes).var()? > limit as u64 {
        return Err(());
    }
    stream(bytes)
}

#[cfg(test)]
mod uncapped_count_tests {
    #[test]
    fn huge_declared_count_with_short_columns_fails_before_point_allocation() {
        let mut bytes = b"NQC1".to_vec();
        for v in [
            u32::MAX,
            0,
            u32::MAX,
            0.0625f32.to_bits(),
            0.125f32.to_bits(),
        ] {
            bytes.extend(v.to_le_bytes());
        }
        for _ in 0..3 {
            let c = crate::natural_codec::stream(&[0, 1, 2]).unwrap();
            bytes.extend((c.len() as u32).to_le_bytes());
            bytes.extend(c);
        }
        assert!(super::decode_global_block_refs(&bytes, [0, 0], &[], 128).is_err());
    }
}
