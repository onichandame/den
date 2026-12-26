//! Bekko A8M, batch size one. Only the rows referenced by this input are
//! expanded from signed INT4. The four transformer layers stay in FP32.
use anyhow::{ensure, Result};
use candle_core::{Device, Tensor};

const WIDTH: usize = 384;
const HEADS: usize = 6;
const HEAD: usize = WIDTH / HEADS;
const FF: usize = 1152;
const BLOCK: usize = 32;
const VOCAB: usize = 256_000;
const LAYERS: usize = 4;

struct Table {
    codes: Vec<u8>,
    scales: Vec<f32>,
}

impl Table {
    fn lookup(&self, ids: &[u32]) -> Result<Tensor> {
        let mut values = Vec::with_capacity(ids.len() * WIDTH);
        for &id in ids {
            let row = id as usize;
            ensure!(row < VOCAB, "token outside Bekko vocabulary");
            let start = row * (WIDTH / 2);
            for (i, &pair) in self.codes[start..start + WIDTH / 2].iter().enumerate() {
                let scale = self.scales[row * (WIDTH / BLOCK) + i / (BLOCK / 2)];
                values.push(((pair << 4) as i8 >> 4) as f32 * scale);
                values.push((pair as i8 >> 4) as f32 * scale);
            }
        }
        Ok(Tensor::from_vec(values, (ids.len(), WIDTH), &Device::Cpu)?)
    }
}

struct Layer {
    qkv: Tensor,
    output: Tensor,
    gate_up: Tensor,
    down: Tensor,
}

pub(super) struct Engine {
    table: Table,
    norms: Vec<Tensor>,
    layers: Vec<Layer>,
    frequencies: Vec<f32>,
}

// The caller verifies both the byte count and the digest before parsing.
struct Weights<'a>(&'a [u8]);
impl Weights<'_> {
    fn floats(&mut self, count: usize) -> Result<Vec<f32>> {
        let (raw, rest) = self
            .0
            .split_at_checked(count * 4)
            .ok_or_else(|| anyhow::anyhow!("short Bekko weight table"))?;
        self.0 = rest;
        Ok(raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect())
    }

    fn matrix(&mut self, rows: usize, cols: usize) -> Result<Tensor> {
        Ok(Tensor::from_vec(
            self.floats(rows * cols)?,
            (rows, cols),
            &Device::Cpu,
        )?)
    }
}

impl Engine {
    pub(super) fn load(mut codes: Vec<u8>) -> Result<Self> {
        let packed = VOCAB * WIDTH / 2;
        ensure!(codes.len() >= packed, "short Bekko token table");
        let rest = codes.split_off(packed);
        let mut weights = Weights(&rest);
        let table = Table {
            codes,
            scales: weights.floats(VOCAB * WIDTH / BLOCK)?,
        };
        let frequencies = weights.floats(HEAD / 2)?;
        let norms = (0..=LAYERS * 2)
            .map(|_| weights.matrix(1, WIDTH))
            .collect::<Result<_>>()?;
        let mut layers = Vec::with_capacity(LAYERS);
        for _ in 0..LAYERS {
            layers.push(Layer {
                qkv: weights.matrix(WIDTH, 3 * WIDTH)?,
                output: weights.matrix(WIDTH, WIDTH)?,
                gate_up: weights.matrix(WIDTH, 2 * FF)?,
                down: weights.matrix(FF, WIDTH)?,
            });
        }
        ensure!(weights.0.is_empty(), "unexpected trailing Bekko weights");
        Ok(Self {
            table,
            norms,
            layers,
            frequencies,
        })
    }

    // RoPE pairs the two halves of each Q and K head. Values stay unchanged.
    fn rotate(&self, qkv: &mut [f32]) {
        for (position, row) in qkv
            .as_chunks_mut::<{ 3 * WIDTH }>()
            .0
            .iter_mut()
            .enumerate()
        {
            for (j, &frequency) in self.frequencies.iter().enumerate() {
                let (sin, cos) = (position as f32 * frequency).sin_cos();
                for head in row[..2 * WIDTH].as_chunks_mut::<HEAD>().0 {
                    let (a, b) = (head[j], head[j + HEAD / 2]);
                    head[j] = a * cos - b * sin;
                    head[j + HEAD / 2] = b * cos + a * sin;
                }
            }
        }
    }

    fn norm(&self, x: &Tensor, i: usize) -> candle_core::Result<Tensor> {
        let centered = x.broadcast_sub(&x.mean_keepdim(1)?)?;
        let std = (centered.sqr()?.mean_keepdim(1)? + 1e-5)?.sqrt()?;
        centered.broadcast_div(&std)?.broadcast_mul(&self.norms[i])
    }

    pub(super) fn run(&self, ids: &[u32]) -> Result<Vec<f32>> {
        let n = ids.len();
        let mut x = self.norm(&self.table.lookup(ids)?, 0)?;
        // Layers 0 and 3 use global attention. Layers 1 and 2 use a
        // symmetric 64-token radius. Inputs have no padding.
        let local = Tensor::from_vec(
            (0..n * n)
                .map(|i| {
                    if (i / n).abs_diff(i % n) > 64 {
                        f32::MIN
                    } else {
                        0.0
                    }
                })
                .collect(),
            (1, n, n),
            &Device::Cpu,
        )?;
        for (i, layer) in self.layers.iter().enumerate() {
            let input = if i == 0 {
                x.clone()
            } else {
                self.norm(&x, 2 * i)?
            };
            let mut qkv = input.matmul(&layer.qkv)?.flatten_all()?.to_vec1::<f32>()?;
            self.rotate(&mut qkv);
            let t = Tensor::from_vec(qkv, (n, 3, HEADS, HEAD), &Device::Cpu)?
                .permute((1, 2, 0, 3))?
                .contiguous()?;
            let mut score = (t.get(0)?.matmul(&t.get(1)?.t()?)? * 0.125)?;
            if i == 1 || i == 2 {
                score = score.broadcast_add(&local)?;
            }
            let p = score.broadcast_sub(&score.max_keepdim(2)?)?.exp()?;
            let p = p.broadcast_div(&p.sum_keepdim(2)?)?;
            let attention = p
                .matmul(&t.get(2)?)?
                .transpose(0, 1)?
                .contiguous()?
                .reshape((n, WIDTH))?;
            x = (&x + attention.matmul(&layer.output)?)?;
            let y = self.norm(&x, 2 * i + 1)?.matmul(&layer.gate_up)?;
            let gated = (y.narrow(1, 0, FF)?.gelu_erf()? * y.narrow(1, FF, FF)?)?;
            x = (&x + gated.matmul(&layer.down)?)?;
        }
        Ok(self.norm(&x, LAYERS * 2)?.flatten_all()?.to_vec1::<f32>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_nibbles_and_group_scales() {
        let mut table = Table {
            codes: vec![0x78; WIDTH / 2],
            scales: vec![1.; WIDTH / BLOCK],
        };
        table.scales[1] = 0.5;
        let row = table.lookup(&[0]).unwrap().to_vec2::<f32>().unwrap();
        assert_eq!(&row[0][30..34], &[-8., 7., -4., 3.5]);
        assert!(table.lookup(&[VOCAB as u32]).is_err());
    }
}
