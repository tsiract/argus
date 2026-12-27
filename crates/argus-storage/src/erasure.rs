//! Erasure coding: turning one blob into `data + parity` shards.
//!
//! A systematic **Reed–Solomon** code over GF(2⁸). A blob is split into
//! `data_shards` equal pieces and `parity_shards` checks are computed so the
//! original is recoverable from **any** `data_shards` of the `total()`
//! fragments — whichever hosters are still online. Losing any `parity_shards`
//! of them (the rotating failure budget) does not lose the blob. Storage proofs
//! run per shard, so each hoster proves only its own slice.
//!
//! The default layout is `10 + 4` ([`ErasureConfig::default`]): a 40 % storage
//! overhead that tolerates four lost hosters at once.

use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::{ArgusError, Result};

/// Erasure layout.
#[derive(Clone, Copy, Debug)]
pub struct ErasureConfig {
    /// Number of data shards (the blob split into this many pieces).
    pub data_shards: usize,
    /// Number of parity shards (redundancy).
    pub parity_shards: usize,
}

impl Default for ErasureConfig {
    fn default() -> Self {
        // 10+4 => survives any 4 lost hosters; ~40% overhead. Tuned so a
        // 15-hoster committee still recovers if a quarter go dark at once.
        Self {
            data_shards: 10,
            parity_shards: 4,
        }
    }
}

impl ErasureConfig {
    /// Total shards produced.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.data_shards + self.parity_shards
    }

    /// Encode `data` into `total()` equal-length shards: the `data_shards`
    /// pieces in order (the last zero-padded to a common length), then the
    /// `parity_shards` checks.
    ///
    /// # Errors
    /// [`ArgusError::Erasure`] if `data_shards` is zero, or the layout exceeds
    /// the field's shard limit.
    pub fn encode(&self, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        let k = self.data_shards;
        let matrix = self.matrix()?;
        let shard_len = data.len().div_ceil(k);

        let mut shards: Vec<Vec<u8>> = Vec::with_capacity(self.total());
        for i in 0..k {
            let start = i * shard_len;
            let mut shard = vec![0u8; shard_len];
            if start < data.len() {
                let end = (start + shard_len).min(data.len());
                shard[..end - start].copy_from_slice(&data[start..end]);
            }
            shards.push(shard);
        }
        // Rows `k..` are the parity combinations; rows `0..k` are the identity,
        // so the data shards above already are the systematic outputs.
        for row in &matrix[k..] {
            let mut parity = vec![0u8; shard_len];
            for (j, &coef) in row.iter().enumerate() {
                if coef == 0 {
                    continue;
                }
                for (p, out) in parity.iter_mut().enumerate() {
                    *out ^= gf_mul(coef, shards[j][p]);
                }
            }
            shards.push(parity);
        }
        Ok(shards)
    }

    /// Rebuild the blob from up to `total()` shards, `None` for a fragment that
    /// could not be gathered. Any `data_shards` present shards suffice; fewer
    /// than that is an error. `data_len` is the original byte length (the
    /// padding added at [`encode`](Self::encode) cannot be recovered from the
    /// shards alone, so the caller supplies it).
    ///
    /// # Errors
    /// [`ArgusError::Erasure`] if fewer than `data_shards` usable shards are
    /// present, or the layout is invalid.
    pub fn reconstruct(&self, shards: &[Option<Vec<u8>>], data_len: usize) -> Result<Vec<u8>> {
        let k = self.data_shards;
        if k == 0 {
            return Err(ArgusError::Erasure("data_shards must be non-zero".into()));
        }
        let n = self.total();
        let shard_len = data_len.div_ceil(k);

        // A shard is usable only if it is present *and* the right length — a
        // short or bloated fragment is treated as missing rather than trusted.
        let usable: Vec<usize> = (0..n)
            .filter(|&i| {
                shards
                    .get(i)
                    .and_then(|slot| slot.as_ref())
                    .is_some_and(|bytes| bytes.len() == shard_len)
            })
            .collect();
        if usable.len() < k {
            return Err(ArgusError::Erasure(format!(
                "need {k} shards to reconstruct, have {}",
                usable.len()
            )));
        }

        let chosen = &usable[..k];
        let matrix = self.matrix()?;
        let rows: Vec<Vec<u8>> = chosen.iter().map(|&i| matrix[i].clone()).collect();
        let inverse = mat_inv(&rows);
        let inverse = inverse.ok_or_else(|| ArgusError::Erasure("singular decode block".into()))?;

        // Invert the chosen sub-block once, then apply it byte-column by column.
        let mut data_shards = vec![vec![0u8; shard_len]; k];
        for p in 0..shard_len {
            let column: Vec<u8> = chosen
                .iter()
                .map(|&i| shards[i].as_ref().map_or(0, |bytes| bytes[p]))
                .collect();
            for (j, out) in data_shards.iter_mut().enumerate() {
                let mut acc = 0u8;
                for (r, &coef) in inverse[j].iter().enumerate() {
                    if coef != 0 {
                        acc ^= gf_mul(coef, column[r]);
                    }
                }
                out[p] = acc;
            }
        }

        let mut blob = Vec::with_capacity(data_len);
        for shard in &data_shards {
            blob.extend_from_slice(shard);
        }
        blob.truncate(data_len);
        Ok(blob)
    }

    /// Assign each of the `total()` shards to a **distinct** hoster, so no one
    /// peer's disappearance costs more than a single fragment.
    ///
    /// # Errors
    /// [`ArgusError::Erasure`] if fewer than `total()` distinct peers are given.
    pub fn place(&self, peers: &[NodeId]) -> Result<Vec<(ShardId, NodeId)>> {
        let mut distinct: Vec<NodeId> = Vec::new();
        for &peer in peers {
            if !distinct.contains(&peer) {
                distinct.push(peer);
            }
        }
        let n = self.total();
        if distinct.len() < n {
            return Err(ArgusError::Erasure(format!(
                "need {n} distinct hosters for {n} shards, have {}",
                distinct.len()
            )));
        }
        Ok(distinct
            .into_iter()
            .take(n)
            .enumerate()
            .map(|(i, peer)| (ShardId(i as u16), peer))
            .collect())
    }

    /// The `total() × data_shards` systematic encode matrix over GF(2⁸).
    ///
    /// Rows `0..data_shards` are the identity (data passes through); the rest
    /// are parity combinations. It is built from a Vandermonde matrix, so
    /// **every** `data_shards × data_shards` sub-block is invertible — the
    /// property that makes reconstruction from *any* `data_shards` shards work.
    fn matrix(&self) -> Result<Vec<Vec<u8>>> {
        let k = self.data_shards;
        let n = self.total();
        if k == 0 {
            return Err(ArgusError::Erasure("data_shards must be non-zero".into()));
        }
        if n > MAX_SHARDS {
            return Err(ArgusError::Erasure(format!(
                "{n} shards exceeds the {MAX_SHARDS}-shard field limit"
            )));
        }
        // Vandermonde with distinct nodes alpha^0..alpha^{n-1}.
        let vandermonde: Vec<Vec<u8>> = (0..n)
            .map(|i| (0..k).map(|j| gf_pow(GENERATOR, (i * j) as u32)).collect())
            .collect();
        let inverse = mat_inv(&vandermonde[..k])
            .ok_or_else(|| ArgusError::Erasure("singular Vandermonde block".into()))?;
        Ok(mat_mul(&vandermonde, &inverse))
    }
}

/// Hash each shard, for committing into a Merkle root.
#[must_use]
pub fn shard_hashes(shards: &[Vec<u8>]) -> Vec<Hash> {
    shards.iter().map(|s| Hash::of(s)).collect()
}

// --- GF(2⁸) arithmetic ---------------------------------------------------------
//
// The field is GF(2)[x] / (x⁸ + x⁴ + x³ + x + 1) — the AES field. `0x02` (x) is
// a generator of the multiplicative group, whose order is 255.

/// The field generator (`x`), used to place `total()` distinct Vandermonde nodes.
const GENERATOR: u8 = 0x02;
/// The reduction polynomial `x⁸+x⁴+x³+x+1` without its implicit `x⁸` bit.
const REDUCTION: u8 = 0x1d;

/// The largest usable `data_shards + parity_shards`: GF(2⁸) has only 255
/// non-zero elements, so no MDS code can exceed that many distinct nodes.
const MAX_SHARDS: usize = 255;

/// Multiply two GF(2⁸) elements (Russian-peasant; no lookup tables).
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0u8;
    for _ in 0..8 {
        if b & 1 != 0 {
            product ^= a;
        }
        let carry = a & 0x80;
        a <<= 1;
        if carry != 0 {
            a ^= REDUCTION;
        }
        b >>= 1;
    }
    product
}

/// `base^exp` in GF(2⁸) by square-and-multiply.
fn gf_pow(mut base: u8, mut exp: u32) -> u8 {
    let mut acc = 1u8;
    while exp > 0 {
        if exp & 1 != 0 {
            acc = gf_mul(acc, base);
        }
        base = gf_mul(base, base);
        exp >>= 1;
    }
    acc
}

/// Multiplicative inverse in GF(2⁸), i.e. `a^(2⁸−2)`. Zero maps to zero.
fn gf_inv(a: u8) -> u8 {
    gf_pow(a, 254)
}

/// `a · b` over GF(2⁸); `a` is `r×s`, `b` is `s×c`.
fn mat_mul(a: &[Vec<u8>], b: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let s = b.len();
    let c = b.first().map_or(0, Vec::len);
    a.iter()
        .map(|row| {
            (0..c)
                .map(|j| (0..s).fold(0u8, |acc, k| acc ^ gf_mul(row[k], b[k][j])))
                .collect()
        })
        .collect()
}

/// Invert a square GF(2⁸) matrix by Gauss–Jordan elimination; `None` if singular.
fn mat_inv(mat: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let n = mat.len();
    // Augment with the identity: each row becomes `[mat | I]`.
    let mut aug: Vec<Vec<u8>> = (0..n)
        .map(|i| {
            let mut row = mat[i].clone();
            row.resize(2 * n, 0);
            row[n + i] = 1;
            row
        })
        .collect();

    for col in 0..n {
        let pivot = (col..n).find(|&r| aug[r][col] != 0)?;
        aug.swap(col, pivot);
        // Normalize the pivot row so the leading coefficient is 1.
        let inv = gf_inv(aug[col][col]);
        for cell in &mut aug[col] {
            *cell = gf_mul(*cell, inv);
        }
        // Clear `col` from every other row.
        let source = aug[col].clone();
        for (r, row) in aug.iter_mut().enumerate() {
            if r == col {
                continue;
            }
            let factor = row[col];
            if factor == 0 {
                continue;
            }
            for (cell, &s) in row.iter_mut().zip(&source) {
                *cell ^= gf_mul(factor, s);
            }
        }
    }

    Some(aug.into_iter().map(|row| row[n..].to_vec()).collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    /// Deterministic bytes that are neither all-zero nor uniform.
    fn sample(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(7))
            .collect()
    }

    fn present(shards: &[Vec<u8>]) -> Vec<Option<Vec<u8>>> {
        shards.iter().cloned().map(Some).collect()
    }

    #[test]
    fn round_trips_with_uniform_shards() {
        let cfg = ErasureConfig::default();
        let data = sample(4096);
        let shards = cfg.encode(&data).expect("encode");
        assert_eq!(shards.len(), cfg.total());
        let len = shards[0].len();
        assert!(
            shards.iter().all(|s| s.len() == len),
            "shards must be uniform"
        );
        let blob = cfg
            .reconstruct(&present(&shards), data.len())
            .expect("reconstruct");
        assert_eq!(blob, data);
    }

    #[test]
    fn reconstructs_from_any_data_shards() {
        let cfg = ErasureConfig::default();
        let data = sample(1000);
        let shards = cfg.encode(&data).expect("encode");
        let n = cfg.total();
        // Every loss pattern of at most `parity_shards` shards must rebuild the
        // blob; every larger loss must fail. This is the MDS property.
        for mask in 0u32..(1 << n) {
            let lost = mask.count_ones() as usize;
            let observed: Vec<Option<Vec<u8>>> = (0..n)
                .map(|i| {
                    if mask & (1 << i) == 0 {
                        Some(shards[i].clone())
                    } else {
                        None
                    }
                })
                .collect();
            let got = cfg.reconstruct(&observed, data.len());
            if lost <= cfg.parity_shards {
                assert_eq!(got.expect("should reconstruct"), data, "lost {lost}");
            } else {
                assert!(got.is_err(), "losing {lost} shards must fail");
            }
        }
    }

    #[test]
    fn general_layout_is_mds() {
        let cfg = ErasureConfig {
            data_shards: 3,
            parity_shards: 2,
        };
        let data = sample(37);
        let shards = cfg.encode(&data).expect("encode");
        let n = cfg.total();
        for mask in 0u32..(1 << n) {
            let lost = mask.count_ones() as usize;
            let observed: Vec<Option<Vec<u8>>> = (0..n)
                .map(|i| {
                    if mask & (1 << i) == 0 {
                        Some(shards[i].clone())
                    } else {
                        None
                    }
                })
                .collect();
            let got = cfg.reconstruct(&observed, data.len());
            if lost <= cfg.parity_shards {
                assert_eq!(got.expect("reconstruct"), data);
            } else {
                assert!(got.is_err());
            }
        }
    }

    #[test]
    fn one_shard_short_is_rejected() {
        let cfg = ErasureConfig::default();
        let data = sample(64);
        let shards = cfg.encode(&data).expect("encode");
        let mut observed = present(&shards);
        // Drop one more than the parity budget: 9 shards left, 10 needed.
        for slot in observed.iter_mut().take(cfg.parity_shards + 1) {
            *slot = None;
        }
        assert!(cfg.reconstruct(&observed, data.len()).is_err());
    }

    #[test]
    fn parity_shards_do_not_repeat_a_data_shard() {
        // Guards the old single-XOR degenerate case, where parity was just a
        // copy-like combination of the data shards.
        let cfg = ErasureConfig::default();
        let shards = cfg.encode(&sample(400)).expect("encode");
        for (i, parity) in shards[cfg.data_shards..].iter().enumerate() {
            assert!(
                !shards[..cfg.data_shards].contains(parity),
                "parity shard {i} duplicates a data shard"
            );
        }
    }

    #[test]
    fn shard_hashes_are_stable_and_bind_content() {
        let cfg = ErasureConfig::default();
        let shards = cfg.encode(&sample(300)).expect("encode");
        let a = shard_hashes(&shards);
        assert_eq!(a, shard_hashes(&shards), "hashing is deterministic");
        let mut tampered = shards.clone();
        tampered[0][0] ^= 0xff;
        let b = shard_hashes(&tampered);
        assert_ne!(a[0], b[0], "a flipped byte changes its shard hash");
        assert_eq!(a[1..], b[1..], "other shards are untouched");
    }

    #[test]
    fn placement_spreads_shards_over_distinct_peers() {
        let cfg = ErasureConfig::default();
        let peers: Vec<NodeId> = (1..=20).map(node).collect();
        let placement = cfg.place(&peers).expect("placement");
        assert_eq!(placement.len(), cfg.total());
        let ids: Vec<u16> = placement.iter().map(|(shard, _)| shard.0).collect();
        assert_eq!(ids, (0..cfg.total() as u16).collect::<Vec<_>>());
        let hosters: BTreeSet<NodeId> = placement.iter().map(|(_, peer)| *peer).collect();
        assert_eq!(hosters.len(), cfg.total(), "each shard on its own peer");
    }

    #[test]
    fn placement_needs_enough_distinct_peers() {
        let cfg = ErasureConfig::default();
        let peers = vec![node(1), node(1), node(2)]; // duplicates don't count twice
        assert!(cfg.place(&peers).is_err());
    }

    #[test]
    fn cluster_rebuilds_after_losing_hosters() {
        let cfg = ErasureConfig::default();
        let data = sample(10_000);
        let shards = cfg.encode(&data).expect("encode");
        let hashes = shard_hashes(&shards);

        let peers: Vec<NodeId> = (0..cfg.total() as u8).map(|i| node(i + 1)).collect();
        let placement = cfg.place(&peers).expect("placement");

        // Each hoster holds its assigned shard; the first `parity_shards` go down.
        let mut cluster: Vec<Option<Vec<u8>>> = shards.clone().into_iter().map(Some).collect();
        for slot in cluster.iter_mut().take(cfg.parity_shards) {
            *slot = None;
        }

        // Gather from the survivors, verifying each shard against its hash.
        let mut observed: Vec<Option<Vec<u8>>> = vec![None; cfg.total()];
        let mut verified = 0;
        for (shard, bytes) in cluster.iter().enumerate() {
            if let Some(bytes) = bytes {
                assert_eq!(Hash::of(bytes), hashes[shard], "shard {shard} fails PoR");
                observed[shard] = Some(bytes.clone());
                verified += 1;
            }
        }
        assert_eq!(verified, cfg.data_shards, "exactly the survivors remain");

        let rebuilt = cfg.reconstruct(&observed, data.len()).expect("reconstruct");
        assert_eq!(rebuilt, data);
        // And the placement really did use distinct hosters.
        assert_eq!(placement.len(), cfg.total());
    }

    #[test]
    fn empty_and_single_shard_layouts() {
        let cfg = ErasureConfig::default();
        let shards = cfg.encode(&[]).expect("encode");
        assert_eq!(shards.len(), cfg.total());
        assert!(shards.iter().all(Vec::is_empty));
        assert_eq!(
            cfg.reconstruct(&present(&shards), 0).expect("reconstruct"),
            Vec::<u8>::new()
        );

        let single = ErasureConfig {
            data_shards: 1,
            parity_shards: 0,
        };
        let data = sample(50);
        let shards = single.encode(&data).expect("encode");
        assert_eq!(shards, vec![data.clone()]);
        assert_eq!(
            single.reconstruct(&present(&shards), data.len()).unwrap(),
            data
        );
    }

    #[test]
    fn zero_data_shards_is_rejected() {
        let cfg = ErasureConfig {
            data_shards: 0,
            parity_shards: 4,
        };
        assert!(cfg.encode(b"x").is_err());
        assert!(cfg.reconstruct(&[], 1).is_err());
    }
}
