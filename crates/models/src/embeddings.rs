//! Validate the model's row labels before associating any vector with a source.
use crate::providers::{Provider, Router};
use evernook_memory::redact_for_egress;
use evernook_storage::{Result, bounded_text};
use serde_json::{Value, json};

const INVALID: &str = "invalid_embeddings";
pub const BATCH: usize = 16;
pub const MAX_DIMS: usize = 8192;

fn inputs(texts: &[&str], remote: bool) -> Result<Vec<String>> {
    if !(1..=BATCH).contains(&texts.len()) {
        return Err(INVALID.into());
    }
    texts
        .iter()
        .map(|s| {
            bounded_text(s, 4096, false)?;
            if remote {
                redact_for_egress(s)
            } else {
                Ok((*s).to_owned())
            }
        })
        .collect()
}

fn valid(values: &[f32]) -> bool {
    (1..=MAX_DIMS).contains(&values.len())
        && values.iter().all(|x| x.is_finite() && x.abs() <= 1e12)
        && values.iter().any(|&x| x != 0.)
}

/// Scale a non-zero finite vector to unit length in place.
/// Cosine ranking is scale invariant; unit length keeps F16 in range and
/// matches USearch's I8 [-1, 1] quantization range.
pub fn normalize_in_place(values: &mut [f32]) -> Result<()> {
    if !valid(values) {
        return Err(INVALID.into());
    }
    let norm = values
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return Err(INVALID.into());
    }
    for x in values.iter_mut() {
        *x = (f64::from(*x) / norm) as f32;
    }
    Ok(())
}

/// The 0.5 cache used little-endian float32 independently of platform.
#[cfg(test)]
pub fn decode(bytes: &[u8]) -> Result<Vec<f32>> {
    let (chunks, tail) = bytes.as_chunks::<4>();
    if chunks.len() > MAX_DIMS || !tail.is_empty() {
        return Err(INVALID.into());
    }
    let values = chunks
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect::<Vec<_>>();
    if !valid(&values) {
        return Err(INVALID.into());
    }
    Ok(values)
}

/// Decode little-endian float32 bytes into a reusable buffer and normalize to
/// unit length in place, avoiding per-row allocations during batched loads.
pub fn decode_normalized_into(bytes: &[u8], out: &mut Vec<f32>) -> Result<()> {
    let (chunks, tail) = bytes.as_chunks::<4>();
    if chunks.is_empty() || chunks.len() > MAX_DIMS || !tail.is_empty() {
        return Err(INVALID.into());
    }
    out.clear();
    out.reserve(chunks.len());
    out.extend(chunks.iter().copied().map(f32::from_le_bytes));
    normalize_in_place(out)
}

fn parse(response: &Value, count: usize) -> Result<Vec<Vec<f32>>> {
    let rows = response["data"]
        .as_array()
        .filter(|items| items.len() == count)
        .ok_or(INVALID)?;
    let mut vectors = vec![Vec::new(); count];
    let mut dims = None;
    for row in rows {
        let index = row["index"]
            .as_u64()
            .filter(|&i| i < count as u64)
            .ok_or(INVALID)? as usize;
        if !vectors[index].is_empty() {
            return Err(INVALID.into());
        }
        let values = row["embedding"]
            .as_array()
            .filter(|v| (1..=MAX_DIMS).contains(&v.len()))
            .ok_or(INVALID)?;
        if *dims.get_or_insert(values.len()) != values.len() {
            return Err(INVALID.into());
        }
        let vector = values
            .iter()
            .map(|v| v.as_f64().filter(|x| x.abs() <= 1e12).map(|x| x as f32))
            .collect::<Option<Vec<_>>>()
            .ok_or(INVALID)?;
        if !valid(&vector) {
            return Err(INVALID.into());
        }
        vectors[index] = vector;
    }
    Ok(vectors)
}

impl Router {
    pub fn embed(
        &self,
        provider: &Provider,
        texts: &[&str],
        query: bool,
        verify: &dyn Fn() -> bool,
    ) -> Result<Vec<Vec<f32>>> {
        let request = json!({"model":provider.model,"input":inputs(texts,provider.remote)?});
        parse(
            &self.request_embeddings(provider, &request, query, verify)?,
            texts.len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_embeddings_are_redacted_before_serializing() {
        let text = "合成笔记，联系 synth@example.net";
        assert_eq!(inputs(&[text], false).unwrap(), vec![text]);
        assert!(!inputs(&[text], true).unwrap()[0].contains("synth@example.net"));
        assert!(inputs(&["password: example"], true).is_err());
    }

    #[test]
    fn response_indices_and_native_cache_floats_are_untrusted() {
        for vector in [
            json!([]),
            json!([0., 0.]),
            json!([false, 1]),
            json!([1e15]),
            json!(["1"]),
            json!([1e-100]),
            json!(vec![1; MAX_DIMS + 1]),
        ] {
            assert!(parse(&json!({"data":[{"index":0,"embedding":vector}]}), 1).is_err());
        }
        for index in [json!(true), json!(0), json!(2), json!(-1)] {
            assert!(
                parse(
                    &json!({"data":[{"index":0,"embedding":[1]},{"index":index,"embedding":[2]}]}),
                    2
                )
                .is_err()
            );
        }
        assert!(
            parse(
                &json!({"data":[{"index":0,"embedding":[1]},{"index":1,"embedding":[2,3]}]}),
                2
            )
            .is_err()
        );
        assert!(decode(&[1, 2, 3]).is_err());
        assert!(decode(&f32::NAN.to_le_bytes()).is_err());
    }

    #[test]
    fn decode_normalized_reuses_buffer_and_handles_extreme_magnitudes() {
        let mut buf = Vec::new();
        let huge = [1e12_f32, 1e12_f32]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        decode_normalized_into(&huge, &mut buf).unwrap();
        assert_eq!(buf.len(), 2);
        assert!((buf[0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);

        let tiny = [1e-30_f32, 0.0_f32]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        decode_normalized_into(&tiny, &mut buf).unwrap();
        assert_eq!(buf, vec![1.0, 0.0]);

        assert!(decode_normalized_into(&[], &mut buf).is_err());
        assert!(decode_normalized_into(&[0u8; 8], &mut buf).is_err());
        assert!(decode_normalized_into(&f32::INFINITY.to_le_bytes(), &mut buf).is_err());
    }
}
