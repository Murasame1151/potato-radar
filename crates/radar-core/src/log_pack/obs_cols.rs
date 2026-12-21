//! Lossless binary columnar encoding for high-volume `research.observations.ship_state`
//! channels (`positions`, `attitude`, `motion`) inside `PRLOG2` packs.
use super::{read_varint, varint, MAX_HEAD};
use anyhow::{bail, ensure, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;

const CHANNEL_POSITIONS: u8 = 1;
const CHANNEL_ATTITUDE: u8 = 2;
const CHANNEL_MOTION: u8 = 3;

const MAX_OBS_ROWS: usize = 48_000;
const MAX_OBS_SHIPS: usize = 4_096;

#[inline]
fn zz_enc(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
fn zz_dec(z: u64) -> i64 {
    (z >> 1) as i64 ^ -((z & 1) as i64)
}

/// Maps IEEE-754 `f32` bit patterns so adjacent signed values map to adjacent integers.
#[inline]
fn f32_bits_order(b: u32) -> u32 {
    if b & 0x8000_0000 != 0 { !b } else { b ^ 0x8000_0000 }
}

#[inline]
fn f32_bits_unorder(x: u32) -> u32 {
    if x & 0x8000_0000 != 0 { x ^ 0x8000_0000 } else { !x }
}

fn push_opt_i64(rows: &[Vec<Value>], col: usize, ship_idx: &[usize], ship_count: usize, out: &mut Vec<u8>) -> Option<()> {
    let mut bitset = vec![0u8; rows.len().div_ceil(8)];
    let mut last = vec![0i64; ship_count];
    let mut vals = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        match &row[col] {
            Value::Null => {}
            Value::Number(n) => {
                let v = n.as_i64()?;
                bitset[i >> 3] |= 1 << (i & 7);
                let s = ship_idx[i];
                varint(zz_enc(v.wrapping_sub(last[s])), &mut vals);
                last[s] = v;
            }
            _ => return None,
        }
    }
    out.extend_from_slice(&bitset);
    out.extend_from_slice(&vals);
    Some(())
}

fn push_req_i64(rows: &[Vec<Value>], col: usize, ship_idx: &[usize], ship_count: usize, out: &mut Vec<u8>) -> Option<()> {
    let mut last = vec![0i64; ship_count];
    for (i, row) in rows.iter().enumerate() {
        let v = row[col].as_i64()?;
        let s = ship_idx[i];
        varint(zz_enc(v.wrapping_sub(last[s])), out);
        last[s] = v;
    }
    Some(())
}

fn push_req_f32_bits(rows: &[Vec<Value>], col: usize, ship_idx: &[usize], ship_count: usize, out: &mut Vec<u8>) -> Option<()> {
    let mut last = vec![0i64; ship_count];
    for (i, row) in rows.iter().enumerate() {
        let u = row[col].as_u64().and_then(|v| u32::try_from(v).ok())?;
        let ord = i64::from(f32_bits_order(u));
        let s = ship_idx[i];
        varint(zz_enc(ord.wrapping_sub(last[s])), out);
        last[s] = ord;
    }
    Some(())
}

fn push_opt_f32_bits(rows: &[Vec<Value>], col: usize, ship_idx: &[usize], ship_count: usize, out: &mut Vec<u8>) -> Option<()> {
    let mut bitset = vec![0u8; rows.len().div_ceil(8)];
    let mut last = vec![0i64; ship_count];
    let mut vals = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        match &row[col] {
            Value::Null => {}
            Value::Number(n) => {
                let u = n.as_u64().and_then(|v| u32::try_from(v).ok())?;
                bitset[i >> 3] |= 1 << (i & 7);
                let ord = i64::from(f32_bits_order(u));
                let s = ship_idx[i];
                varint(zz_enc(ord.wrapping_sub(last[s])), &mut vals);
                last[s] = ord;
            }
            _ => return None,
        }
    }
    out.extend_from_slice(&bitset);
    out.extend_from_slice(&vals);
    Some(())
}

fn push_motion_num(rows: &[Vec<Value>], col: usize, ship_idx: &[usize], ship_count: usize, out: &mut Vec<u8>) -> Option<()> {
    let mut kinds = vec![0u8; rows.len().div_ceil(4)];
    let mut last_f32 = vec![0i64; ship_count];
    let mut last_i64 = vec![0i64; ship_count];
    let mut payload = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let s = ship_idx[i];
        let kind: u8 = match &row[col] {
            Value::Null => 0,
            Value::Number(n) if n.is_i64() => {
                let v = n.as_i64()?;
                varint(zz_enc(v.wrapping_sub(last_i64[s])), &mut payload);
                last_i64[s] = v;
                3
            }
            Value::Number(n) => {
                let f = n.as_f64()?;
                let f32_v = f as f32;
                if f.is_finite() && f64::from(f32_v).to_bits() == f.to_bits() {
                    let ord = i64::from(f32_bits_order(f32_v.to_bits()));
                    varint(zz_enc(ord.wrapping_sub(last_f32[s])), &mut payload);
                    last_f32[s] = ord;
                    1
                } else {
                    payload.extend_from_slice(&f.to_bits().to_le_bytes());
                    2
                }
            }
            _ => return None,
        };
        kinds[i >> 2] |= kind << ((i & 3) * 2);
    }
    out.extend_from_slice(&kinds);
    out.extend_from_slice(&payload);
    Some(())
}

fn encode_channel(channel_id: u8, rows: &[Vec<Value>]) -> Option<Vec<u8>> {
    let expected_cols = match channel_id {
        CHANNEL_POSITIONS => 6,
        CHANNEL_ATTITUDE => 10,
        CHANNEL_MOTION => 9,
        _ => return None,
    };
    if rows.is_empty() || rows.len() > MAX_OBS_ROWS || rows.iter().any(|r| r.len() != expected_cols) {
        return None;
    }

    let mut ship_ids: Vec<i64> = Vec::new();
    let mut ship_map: HashMap<i64, usize> = HashMap::new();
    let mut ship_idx = Vec::with_capacity(rows.len());
    for row in rows {
        let id = row[3].as_i64()?;
        let idx = match ship_map.get(&id) {
            Some(&idx) => idx,
            None => {
                let idx = ship_ids.len();
                if idx >= MAX_OBS_SHIPS {
                    return None;
                }
                ship_ids.push(id);
                ship_map.insert(id, idx);
                idx
            }
        };
        ship_idx.push(idx);
    }

    let mut out = Vec::new();
    varint(rows.len() as u64, &mut out);
    varint(ship_ids.len() as u64, &mut out);
    for &id in &ship_ids {
        varint(zz_enc(id), &mut out);
    }

    // Col 0: sec (Option<i64>, raw zigzag as already delta-encoded by research::deltas)
    let mut sec_bits = vec![0u8; rows.len().div_ceil(8)];
    let mut sec_vals = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        match &row[0] {
            Value::Null => {}
            Value::Number(n) => {
                let v = n.as_i64()?;
                sec_bits[i >> 3] |= 1 << (i & 7);
                varint(zz_enc(v), &mut sec_vals);
            }
            _ => return None,
        }
    }
    out.extend_from_slice(&sec_bits);
    out.extend_from_slice(&sec_vals);

    // Col 1 & 2: dclock, dseq
    for col in [1, 2] {
        for row in rows {
            varint(zz_enc(row[col].as_i64()?), &mut out);
        }
    }

    // Col 3: ship_idx
    if ship_ids.len() <= 256 {
        for &idx in &ship_idx {
            out.push(idx as u8);
        }
    } else {
        for &idx in &ship_idx {
            varint(idx as u64, &mut out);
        }
    }

    match channel_id {
        CHANNEL_POSITIONS => {
            push_req_i64(rows, 4, &ship_idx, ship_ids.len(), &mut out)?;
            push_req_i64(rows, 5, &ship_idx, ship_ids.len(), &mut out)?;
        }
        CHANNEL_ATTITUDE => {
            push_req_f32_bits(rows, 4, &ship_idx, ship_ids.len(), &mut out)?;
            push_req_f32_bits(rows, 5, &ship_idx, ship_ids.len(), &mut out)?;
            push_req_f32_bits(rows, 6, &ship_idx, ship_ids.len(), &mut out)?;
            push_opt_i64(rows, 7, &ship_idx, ship_ids.len(), &mut out)?;
            push_opt_f32_bits(rows, 8, &ship_idx, ship_ids.len(), &mut out)?;
            push_opt_i64(rows, 9, &ship_idx, ship_ids.len(), &mut out)?;
        }
        CHANNEL_MOTION => {
            push_motion_num(rows, 4, &ship_idx, ship_ids.len(), &mut out)?;
            push_motion_num(rows, 5, &ship_idx, ship_ids.len(), &mut out)?;
            push_opt_i64(rows, 6, &ship_idx, ship_ids.len(), &mut out)?;
            push_motion_num(rows, 7, &ship_idx, ship_ids.len(), &mut out)?;
            push_motion_num(rows, 8, &ship_idx, ship_ids.len(), &mut out)?;
        }
        _ => return None,
    }

    Some(out)
}

fn find_json_string_end(bytes: &[u8], open_quote: usize) -> Option<usize> {
    let mut i = open_quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Finds `\"<key>\":[...]` inside `escaped_obs` (relative to `base_off` in `head`).
fn find_escaped_array_span(head: &[u8], slice_start: usize, slice_end: usize, key: &[u8]) -> Option<(usize, usize)> {
    let slice = &head[slice_start..slice_end];
    let rel = find_subslice(slice, key)?;
    let arr_start = slice_start + rel + key.len() - 1; // points at '['
    if head.get(arr_start) != Some(&b'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = arr_start;
    while i < slice_end {
        match head[i] {
            b'"' | b'\\' => return None, // numeric/null arrays must not contain escapes or quotes
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some((arr_start, i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Attempts to strip `positions`, `attitude`, `motion` from `head` into a lossless binary `obs_cols` chunk.
/// Returns `Some((head_stripped, obs_cols))` only after verifying byte-exact reconstruction against `head`.
pub(super) fn encode(head: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    if head.len() > MAX_HEAD {
        return None;
    }
    const OBS_MARKER: &[u8] = b"\"observations\":\"";
    let obs_pos = find_subslice(head, OBS_MARKER)?;
    let quote_pos = obs_pos + OBS_MARKER.len() - 1;
    let obs_end = find_json_string_end(head, quote_pos)?;
    let obs_start = quote_pos + 1;
    let ship_state_rel = find_subslice(&head[obs_start..obs_end], b"\\\"ship_state\\\":{")?;
    let ss_start = obs_start + ship_state_rel;

    let mut candidates: Vec<(usize, usize, u8, Vec<u8>)> = Vec::new();
    for (channel_id, needle) in [
        (CHANNEL_POSITIONS, b"\\\"positions\\\":[" as &[u8]),
        (CHANNEL_ATTITUDE, b"\\\"attitude\\\":[" as &[u8]),
        (CHANNEL_MOTION, b"\\\"motion\\\":[" as &[u8]),
    ] {
        let Some((arr_start, arr_end)) = find_escaped_array_span(head, ss_start, obs_end, needle) else {
            continue;
        };
        if arr_end - arr_start <= 2 {
            continue;
        }
        let Ok(rows) = serde_json::from_slice::<Vec<Vec<Value>>>(&head[arr_start..arr_end]) else {
            continue;
        };
        let Some(payload) = encode_channel(channel_id, &rows) else {
            continue;
        };
        candidates.push((arr_start, arr_end, channel_id, payload));
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by_key(|c| c.0);
    // Ensure non-overlapping spans
    if candidates.windows(2).any(|w| w[0].1 > w[1].0) {
        return None;
    }

    let mut head_stripped = Vec::with_capacity(head.len());
    let mut obs_cols = Vec::new();
    obs_cols.push(candidates.len() as u8);

    let mut cursor = 0usize;
    for (arr_start, arr_end, channel_id, payload) in &candidates {
        head_stripped.extend_from_slice(&head[cursor..*arr_start]);
        let splice_offset = u32::try_from(head_stripped.len()).ok()?;
        head_stripped.extend_from_slice(b"[]");
        cursor = *arr_end;

        obs_cols.push(*channel_id);
        obs_cols.extend_from_slice(&splice_offset.to_le_bytes());
        varint(payload.len() as u64, &mut obs_cols);
        obs_cols.extend_from_slice(payload);
    }
    head_stripped.extend_from_slice(&head[cursor..]);

    // Strict byte-exact self-verification before committing to PRLOG2.
    if reconstruct(&head_stripped, &obs_cols).ok().as_deref() != Some(head) {
        return None;
    }
    Some((head_stripped, obs_cols))
}

fn read_bytes<'a>(cur: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    ensure!(cur.len() >= len, "obs_cols 数据不完整");
    let (head, tail) = cur.split_at(len);
    *cur = tail;
    Ok(head)
}

fn read_u8(cur: &mut &[u8]) -> Result<u8> {
    let b = read_bytes(cur, 1)?;
    Ok(b[0])
}

fn read_opt_i64(cur: &mut &[u8], rows: usize, ship_idx: &[usize], ship_count: usize) -> Result<Vec<Option<i64>>> {
    let bits = read_bytes(cur, rows.div_ceil(8))?;
    let mut last = vec![0i64; ship_count];
    let mut out = Vec::with_capacity(rows);
    for (i, &s) in ship_idx.iter().enumerate() {
        if (bits[i >> 3] >> (i & 7)) & 1 != 0 {
            let d = zz_dec(read_varint(cur)?);
            let v = last[s].wrapping_add(d);
            last[s] = v;
            out.push(Some(v));
        } else {
            out.push(None);
        }
    }
    Ok(out)
}

fn read_req_i64(cur: &mut &[u8], rows: usize, ship_idx: &[usize], ship_count: usize) -> Result<Vec<i64>> {
    let mut last = vec![0i64; ship_count];
    let mut out = Vec::with_capacity(rows);
    for &s in ship_idx {
        let d = zz_dec(read_varint(cur)?);
        let v = last[s].wrapping_add(d);
        last[s] = v;
        out.push(v);
    }
    Ok(out)
}

fn read_req_f32_bits(cur: &mut &[u8], rows: usize, ship_idx: &[usize], ship_count: usize) -> Result<Vec<u32>> {
    let mut last = vec![0i64; ship_count];
    let mut out = Vec::with_capacity(rows);
    for &s in ship_idx {
        let d = zz_dec(read_varint(cur)?);
        let ord = last[s].wrapping_add(d);
        last[s] = ord;
        let u = u32::try_from(ord).map_err(|_| anyhow::anyhow!("obs_cols f32 位越界"))?;
        out.push(f32_bits_unorder(u));
    }
    Ok(out)
}

fn read_opt_f32_bits(cur: &mut &[u8], rows: usize, ship_idx: &[usize], ship_count: usize) -> Result<Vec<Option<u32>>> {
    let bits = read_bytes(cur, rows.div_ceil(8))?;
    let mut last = vec![0i64; ship_count];
    let mut out = Vec::with_capacity(rows);
    for (i, &s) in ship_idx.iter().enumerate() {
        if (bits[i >> 3] >> (i & 7)) & 1 != 0 {
            let d = zz_dec(read_varint(cur)?);
            let ord = last[s].wrapping_add(d);
            last[s] = ord;
            let u = u32::try_from(ord).map_err(|_| anyhow::anyhow!("obs_cols f32 位越界"))?;
            out.push(Some(f32_bits_unorder(u)));
        } else {
            out.push(None);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum MotionCell {
    Null,
    F64(f64),
    I64(i64),
}

fn read_motion_num(cur: &mut &[u8], rows: usize, ship_idx: &[usize], ship_count: usize) -> Result<Vec<MotionCell>> {
    let kinds = read_bytes(cur, rows.div_ceil(4))?;
    let mut last_f32 = vec![0i64; ship_count];
    let mut last_i64 = vec![0i64; ship_count];
    let mut out = Vec::with_capacity(rows);
    for (i, &s) in ship_idx.iter().enumerate() {
        let kind = (kinds[i >> 2] >> ((i & 3) * 2)) & 3;
        let cell = match kind {
            0 => MotionCell::Null,
            1 => {
                let d = zz_dec(read_varint(cur)?);
                let ord = last_f32[s].wrapping_add(d);
                last_f32[s] = ord;
                let u = u32::try_from(ord).map_err(|_| anyhow::anyhow!("obs_cols motion f32 位越界"))?;
                MotionCell::F64(f64::from(f32::from_bits(f32_bits_unorder(u))))
            }
            2 => {
                let b: [u8; 8] = read_bytes(cur, 8)?.try_into()?;
                let f = f64::from_le_bytes(b);
                ensure!(f.is_finite(), "obs_cols 非有限浮点数");
                MotionCell::F64(f)
            }
            _ => {
                let d = zz_dec(read_varint(cur)?);
                let v = last_i64[s].wrapping_add(d);
                last_i64[s] = v;
                MotionCell::I64(v)
            }
        };
        out.push(cell);
    }
    Ok(out)
}

#[inline]
fn push_opt_i64_json(v: Option<i64>, out: &mut Vec<u8>) {
    match v {
        Some(n) => {
            let _ = write!(out, "{n}");
        }
        None => out.extend_from_slice(b"null"),
    }
}

#[inline]
fn push_opt_u32_json(v: Option<u32>, out: &mut Vec<u8>) {
    match v {
        Some(n) => {
            let _ = write!(out, "{n}");
        }
        None => out.extend_from_slice(b"null"),
    }
}

#[inline]
fn push_motion_json(c: MotionCell, out: &mut Vec<u8>) -> Result<()> {
    match c {
        MotionCell::Null => out.extend_from_slice(b"null"),
        MotionCell::I64(n) => {
            let _ = write!(out, "{n}");
        }
        MotionCell::F64(f) => serde_json::to_writer(&mut *out, &f)?,
    }
    Ok(())
}

fn decode_channel(channel_id: u8, mut payload: &[u8], out: &mut Vec<u8>, max_out: usize) -> Result<()> {
    let rows = usize::try_from(read_varint(&mut payload)?)?;
    let ship_count = usize::try_from(read_varint(&mut payload)?)?;
    ensure!(rows > 0 && rows <= MAX_OBS_ROWS && rows <= payload.len(), "obs_cols 行数越界");
    ensure!(ship_count > 0 && ship_count <= MAX_OBS_SHIPS && ship_count <= payload.len(), "obs_cols 船数越界");

    let mut ship_ids = Vec::with_capacity(ship_count);
    for _ in 0..ship_count {
        ship_ids.push(zz_dec(read_varint(&mut payload)?));
    }

    let sec_bits = read_bytes(&mut payload, rows.div_ceil(8))?;
    let mut secs = Vec::with_capacity(rows);
    for i in 0..rows {
        if (sec_bits[i >> 3] >> (i & 7)) & 1 != 0 {
            secs.push(Some(zz_dec(read_varint(&mut payload)?)));
        } else {
            secs.push(None);
        }
    }

    let mut dclocks = Vec::with_capacity(rows);
    for _ in 0..rows {
        dclocks.push(zz_dec(read_varint(&mut payload)?));
    }
    let mut dseqs = Vec::with_capacity(rows);
    for _ in 0..rows {
        dseqs.push(zz_dec(read_varint(&mut payload)?));
    }

    let mut ship_idx = Vec::with_capacity(rows);
    if ship_count <= 256 {
        let bytes = read_bytes(&mut payload, rows)?;
        for &b in bytes {
            let idx = b as usize;
            ensure!(idx < ship_count, "obs_cols 船索引越界");
            ship_idx.push(idx);
        }
    } else {
        for _ in 0..rows {
            let idx = usize::try_from(read_varint(&mut payload)?)?;
            ensure!(idx < ship_count, "obs_cols 船索引越界");
            ship_idx.push(idx);
        }
    }

    out.push(b'[');
    match channel_id {
        CHANNEL_POSITIONS => {
            let xs = read_req_i64(&mut payload, rows, &ship_idx, ship_count)?;
            let zs = read_req_i64(&mut payload, rows, &ship_idx, ship_count)?;
            ensure!(payload.is_empty(), "obs_cols positions 多余字节");
            for i in 0..rows {
                if i > 0 {
                    out.push(b',');
                }
                out.push(b'[');
                push_opt_i64_json(secs[i], out);
                let _ = write!(out, ",{},{},{},{},{}]", dclocks[i], dseqs[i], ship_ids[ship_idx[i]], xs[i], zs[i]);
                ensure!(out.len() <= max_out, "obs_cols 还原首行过大");
            }
        }
        CHANNEL_ATTITUDE => {
            let yaws = read_req_f32_bits(&mut payload, rows, &ship_idx, ship_count)?;
            let seconds = read_req_f32_bits(&mut payload, rows, &ship_idx, ship_count)?;
            let thirds = read_req_f32_bits(&mut payload, rows, &ship_idx, ship_count)?;
            let signs = read_opt_i64(&mut payload, rows, &ship_idx, ship_count)?;
            let rudders = read_opt_f32_bits(&mut payload, rows, &ship_idx, ship_count)?;
            let engines = read_opt_i64(&mut payload, rows, &ship_idx, ship_count)?;
            ensure!(payload.is_empty(), "obs_cols attitude 多余字节");
            for i in 0..rows {
                if i > 0 {
                    out.push(b',');
                }
                out.push(b'[');
                push_opt_i64_json(secs[i], out);
                let _ = write!(out, ",{},{},{},{},{},{},", dclocks[i], dseqs[i], ship_ids[ship_idx[i]], yaws[i], seconds[i], thirds[i]);
                push_opt_i64_json(signs[i], out);
                out.push(b',');
                push_opt_u32_json(rudders[i], out);
                out.push(b',');
                push_opt_i64_json(engines[i], out);
                out.push(b']');
                ensure!(out.len() <= max_out, "obs_cols 还原首行过大");
            }
        }
        CHANNEL_MOTION => {
            let regens = read_motion_num(&mut payload, rows, &ship_idx, ship_count)?;
            let regen_limits = read_motion_num(&mut payload, rows, &ship_idx, ship_count)?;
            let burnings = read_opt_i64(&mut payload, rows, &ship_idx, ship_count)?;
            let speeds = read_motion_num(&mut payload, rows, &ship_idx, ship_count)?;
            let max_speeds = read_motion_num(&mut payload, rows, &ship_idx, ship_count)?;
            ensure!(payload.is_empty(), "obs_cols motion 多余字节");
            for i in 0..rows {
                if i > 0 {
                    out.push(b',');
                }
                out.push(b'[');
                push_opt_i64_json(secs[i], out);
                let _ = write!(out, ",{},{},{},", dclocks[i], dseqs[i], ship_ids[ship_idx[i]]);
                push_motion_json(regens[i], out)?;
                out.push(b',');
                push_motion_json(regen_limits[i], out)?;
                out.push(b',');
                push_opt_i64_json(burnings[i], out);
                out.push(b',');
                push_motion_json(speeds[i], out)?;
                out.push(b',');
                push_motion_json(max_speeds[i], out)?;
                out.push(b']');
                ensure!(out.len() <= max_out, "obs_cols 还原首行过大");
            }
        }
        _ => bail!("未知 obs_cols 通道 {channel_id}"),
    }
    out.push(b']');
    ensure!(out.len() <= max_out, "obs_cols 还原首行过大");
    Ok(())
}

/// Reconstructs the original JSONL first line from `head_stripped` and `obs_cols`.
pub(super) fn reconstruct(head_stripped: &[u8], obs_cols: &[u8]) -> Result<Vec<u8>> {
    ensure!(head_stripped.len() <= MAX_HEAD && obs_cols.len() <= MAX_HEAD, "obs_cols 超出首行上限");
    let mut cur = obs_cols;
    let count = read_u8(&mut cur)? as usize;
    ensure!(count > 0 && count <= 3, "obs_cols 通道数异常");

    let mut out = Vec::with_capacity(head_stripped.len());
    let mut cursor = 0usize;
    for _ in 0..count {
        let channel_id = read_u8(&mut cur)?;
        let off_bytes: [u8; 4] = read_bytes(&mut cur, 4)?.try_into()?;
        let off = u32::from_le_bytes(off_bytes) as usize;
        let payload_len = usize::try_from(read_varint(&mut cur)?)?;
        let payload = read_bytes(&mut cur, payload_len)?;
        ensure!(off >= cursor && head_stripped.get(off..off + 2) == Some(b"[]"), "obs_cols 偏移无效");
        out.extend_from_slice(&head_stripped[cursor..off]);
        ensure!(out.len() <= MAX_HEAD, "obs_cols 还原首行过大");
        decode_channel(channel_id, payload, &mut out, MAX_HEAD)?;
        cursor = off + 2;
    }
    ensure!(cur.is_empty(), "obs_cols 尾部有多余字节");
    let tail_len = head_stripped.len() - cursor;
    ensure!(out.len().saturating_add(tail_len) <= MAX_HEAD, "obs_cols 还原首行过大");
    out.extend_from_slice(&head_stripped[cursor..]);
    Ok(out)
}
