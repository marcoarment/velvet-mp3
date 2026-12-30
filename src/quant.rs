//! Rate-distortion quantization of one granule of one channel.
//!
//! Distortion is the sum over bands of noise / allowed noise. For a given price of a bit, the search
//! finds the gains, scalefactors and values with the least distortion + price * bits.

use crate::filterbank::{Block, LINES};
use crate::huffman::{self, Coding, Packed, MAX_VALUE};
use crate::math::{self, Portable};
use crate::params::Shape;
use crate::spectrum::{fast_exp2, fast_log2, fma};
use crate::tables::{HUFF_BOOK, LINBITS, PRETAB, QUAD_LEN, SFB_LONG, SFB_SHORT, SLEN};
use alloc::sync::Arc;
use alloc::vec::Vec;

pub const STEPS: usize = 64;
/// Gains tried for short blocks (needs headroom for 8 * subblock_gain).
const GAINS: usize = 64;
/// Gains tried for long blocks, centered on the bands' optimal exponents.
const LONG_GAINS: usize = 16;
/// global_gain at which the step is 1.
const UNITY: i32 = 210;
const MAX_BITS: usize = 4095;
/// Rounds of improving single scalefactors.
const POLISH: usize = 1;
/// Size of the table of powers: masks replace the checks of bounds.
const POWERS: usize = 1 << 14;

/// One granule's unpolished fit result: `(choice, band_state, d_band)`.
#[cfg(all(feature = "apple", target_vendor = "apple"))]
pub type FitResult = (Choice, [(f32, f32); 39], [f32; 39]);

/// One granule item passed to batched Metal GPU polish.
#[cfg(all(feature = "apple", target_vendor = "apple"))]
pub type PolishItem<'a> = (&'a Granule, &'a mut Choice, f32, &'a mut [(f32, f32); 39], &'a mut [f32; 39]);

/// Side information of a granule and channel.
#[derive(Clone, Debug)]
pub struct Choice {
    pub gain: u8,
    pub scale: u8,
    pub preflag: bool,
    pub compress: u8,
    pub subblock: [u8; 3],
    pub sf: [u8; 39],
    pub coding: Coding,
    /// Scalefactors and Huffman codes.
    pub bits: usize,
    pub distortion: f32,
    pub ix: [u16; LINES],
}

impl Default for Choice {
    fn default() -> Self {
        Choice {
            gain: 0,
            scale: 0,
            preflag: false,
            compress: 0,
            subblock: [0; 3],
            sf: [0; 39],
            coding: Coding::default(),
            bits: 0,
            distortion: 0.0,
            ix: [0; LINES],
        }
    }
}

/// Band limits in bitstream order, with precomputed per-band shape constants.
pub struct Layout {
    pub block: Block,
    pub nbands: usize,
    pub edges: [usize; 40],
    pub long_edges: Option<&'static [usize; 23]>,
    pub band_scale: [f32; 39],
    pub band_power: [f32; 39],
    pub band_loss_tilt: [f32; 39],
    /// Bands of the treble, where zeros and ones are chosen for the level of the band; none in short blocks.
    pub band_lift: [bool; 39],
}

impl Layout {
    pub fn new(block: Block, rate: usize, shape: &Shape) -> Self {
        let mut edges = [0usize; 40];
        let (nbands, long_edges) = if block == Block::Short {
            let mut idx = 0;
            edges[0] = 0;
            for e in SFB_SHORT[rate].windows(2) {
                let w = e[1] - e[0];
                for _ in 0..3 {
                    edges[idx + 1] = edges[idx] + w;
                    idx += 1;
                }
            }
            (idx, None)
        } else {
            edges[..23].copy_from_slice(&SFB_LONG[rate]);
            // regions are free only in normal blocks
            (22, (block == Block::Long).then_some(&SFB_LONG[rate]))
        };
        let mut band_scale = [0f32; 39];
        let mut band_power = [0f32; 39];
        let mut band_loss_tilt = [0f32; 39];
        let mut band_lift = [false; 39];
        let hz = [44100.0, 48000.0, 32000.0][rate] / (2 * LINES) as f32;
        for b in 0..nbands {
            let n = edges[b + 1] - edges[b];
            let place = 2.0 * b as f32 / (nbands - 1) as f32 - 1.0;
            band_scale[b] = (n as f32 / 16.0).p_pow(shape.width);
            band_power[b] = (shape.power + shape.power_tilt * place).clamp(0.2, 1.5);
            band_loss_tilt[b] = shape.loss_tilt * place;
            band_lift[b] = block != Block::Short && shape.lift > 0.0 && (edges[b] + edges[b + 1]) as f32 * 0.5 * hz >= shape.lift_from;
        }
        Layout { block, nbands, edges, long_edges, band_scale, band_power, band_loss_tilt, band_lift }
    }

    #[inline(always)]
    pub fn bands(&self) -> usize {
        self.nbands
    }
}

#[derive(Clone, Copy, Default)]
struct Weight {
    noise: f32,
    /// 1 / energy, or 0 in silence.
    energy: f32,
    loss: f32,
    scale: f32,
    /// Weight of the noise alone.
    matter: f32,
    power: f32,
}

/// Highest frequency to code. CBR and ABR keep treble at low bitrates too, up to where FLAME does.
fn lowpass(kbps: f32, channels: usize, vbr: bool, factor: f32) -> f32 {
    /// By bitrate per channel.
    const VBR: [(f32, f32); 7] =
        [(16.0, 7200.0), (20.0, 11000.0), (24.0, 13800.0), (28.0, 14500.0), (32.0, 15000.0), (40.0, 17500.0), (48.0, 19500.0)];
    /// By bitrate.
    const STEREO: [(f32, f32); 7] =
        [(32.0, 13800.0), (40.0, 14900.0), (48.0, 15100.0), (56.0, 15400.0), (64.0, 18500.0), (80.0, 19000.0), (96.0, 20000.0)];
    const MONO: [(f32, f32); 7] =
        [(32.0, 15000.0), (40.0, 15500.0), (48.0, 15800.0), (56.0, 16000.0), (64.0, 20000.0), (80.0, 20300.0), (96.0, 20500.0)];
    let at = |curve: &[(f32, f32); 7], kbps: f32| {
        let i = curve.partition_point(|p| p.0 < kbps).clamp(1, curve.len() - 1);
        let (a, b) = (curve[i - 1], curve[i]);
        a.1 + (b.1 - a.1) * ((kbps - a.0) / (b.0 - a.0)).clamp(0.0, 1.0)
    };
    if !vbr && kbps <= 96.0 {
        return at(if channels == 2 { &STEREO } else { &MONO }, kbps);
    }
    let kbps = kbps / channels as f32;
    // above the curve, 4 kHz more per doubling, up to where nothing is audible
    (at(&VBR, kbps) * factor + 4000.0 * (kbps / 48.0).p_log2().max(0.0)).min(20500.0)
}

pub struct Tables {
    pub shape: Shape,
    /// Price of a bit at the finest level.
    pub base: f32,
    packed: Packed,
    pow43: [f32; POWERS],
    /// 2^(e / 4) and 2^(-3 e / 16) for e = -256..=255
    step: [f32; 512],
    inverse: [f32; 512],
}

impl Tables {
    /// `kbps`: bitrate of all channels; `rate`: samples per second.
    pub fn new(kbps: f32, channels: usize, rate: f32, vbr: bool) -> Self {
        let mut t = Tables::default();
        let all = kbps;
        let kbps = kbps / channels as f32;
        if t.shape.lowpass == 0.0 {
            t.shape.lowpass = lowpass(all, channels, vbr, t.shape.pass + t.shape.pass_low * (-(kbps * 1000.0 / rate / 1.45).p_log2()).max(0.0));
        }
        let bits = kbps * 1000.0 / rate; // per line, on average
        // 128 kbps in stereo is the reference
        let s = &mut t.shape;
        let doublings = (bits / 1.45).p_log2();
        let (low, high) = (-doublings.min(0.0), doublings.max(0.0));
        s.loss *= (low * s.scarce - high * s.plenty).p_exp2();
        s.power = (s.power + low * s.power_low + high * s.power_high).clamp(0.2, 1.5);
        s.width = (s.width + low * s.width_low + high * s.width_high).clamp(0.0, 1.5);
        s.up = (s.up + high * s.up_high).min(0.5);
        s.hush += low * s.hush_low + high * s.hush_high;
        s.fade += high * s.fade_high;
        s.surge = (s.surge + low * s.surge_low + high * s.surge_high).max(0.0);
        t.base *= (bits / 1.45).p_pow(-t.shape.ladder);
        t
    }
}

impl Default for Tables {
    fn default() -> Self {
        let mut pow43 = [0f32; POWERS];
        for (i, p) in pow43.iter_mut().enumerate() {
            *p = math::pow(i as f64, 4.0 / 3.0) as f32;
        }
        let mut step = [0f32; 512];
        let mut inverse = [0f32; 512];
        for idx in 0..512 {
            let e = idx as i32 - 256;
            step[idx] = math::exp2(e as f64 / 4.0) as f32;
            inverse[idx] = math::exp2(-3.0 * e as f64 / 16.0) as f32;
        }
        Tables {
            shape: Shape::default(),
            base: 0.0004,
            packed: Packed::default(),
            pow43,
            step,
            inverse,
        }
    }
}

/// Distortion and bits of one band for a range of steps that ends where all values become 0.
#[derive(Clone)]
struct Curve {
    /// Step (quarter powers of 2) of index STEPS - 1; the band is empty there and above.
    zero: i32,
    /// Best step and price found during VBR `curve()` (or `best_price = 0.0` when not precomputed).
    best_e: i32,
    best_price: f32,
    first: usize,
    d: [f32; STEPS],
    r: [f32; STEPS],
    width: f32,
}

#[cfg(all(feature = "apple", target_vendor = "apple"))]
#[derive(Clone)]
struct PrebakedVbr {
    price: f32,
    out: crate::apple::VbrGrOut,
}

#[cfg(all(feature = "apple", target_vendor = "apple"))]
#[derive(Clone)]
struct PrebakedCbrEst {
    lowest: usize,
    first_price: f32,
    est: [(f32, f32); 42],
}

#[derive(Clone)]
pub struct Granule {
    pub layout: Arc<Layout>,
    tables: Arc<Tables>,
    pub x: [f32; LINES],
    /// |x|
    abs_x: [f32; LINES],
    /// |x|^(3/4)
    root: [f32; LINES],
    energy: [f32; 39],
    /// Diffuse bands in the treble, where the level matters more than the lines: see `lift_band`.
    airy: [bool; 39],
    weight: [Weight; 39],
    curves: Vec<Curve>,
    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    prebaked: Option<alloc::boxed::Box<PrebakedVbr>>,
    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    prebaked_est: Option<alloc::boxed::Box<PrebakedCbrEst>>,
}

impl Granule {
    /// `allowed`: noise energy that each band may have; `matter`: weight of each band.
    pub fn new(x: [f32; LINES], allowed: &[f32], matter: &[f32], side: bool, layout: &Arc<Layout>, tables: &Arc<Tables>) -> Self {
        let mut abs_x = [0f32; LINES];
        let root = [0f32; LINES];
        let shape = &tables.shape;
        let nbands = layout.nbands;
        let gate = |r: f32| shape.loss * if shape.gate > 0.0 { r / (r + shape.gate) } else { (r > 1.0) as u32 as f32 };
        let short = layout.block == Block::Short;
        let mut energy = [0f32; 39];
        let mut airy = [false; 39];
        let mut peak = 1e-20f32;
        for b in 0..nbands {
            let start = layout.edges[b];
            let end = layout.edges[b + 1];
            let mut e = 0f32;
            for i in start..end {
                let v = x[i];
                abs_x[i] = v.abs();
                e += v * v;
            }
            energy[b] = e;
            peak = peak.max(e);
            if layout.band_lift[b] && e > 1e-20 {
                let sum: f32 = abs_x[start..end].iter().sum();
                airy[b] = sum * sum >= shape.lift_even * (end - start) as f32 * e;
            }
        }
        // smr of the bands, for `mix`
        let ratio = |b: usize| energy[b] / allowed[b].max(1e-20);
        let mean = (0..nbands).map(ratio).sum::<f32>() / nbands as f32;
        let side_loss = side as u32 as f32 * shape.loss_side;
        let mut weight = [Weight::default(); 39];
        for b in 0..nbands {
            let a = allowed[b];
            let e = energy[b];
            let scale = layout.band_scale[b];
            let mut m = matter[b];
            let mut noise = if short { shape.brief } else { 0.0 };
            let mut loss = layout.band_loss_tilt[b] + side_loss;
            if shape.fade != 0.0 || shape.loss_fade != 0.0 {
                let level = fast_log2((e / peak).max(1e-8));
                noise += shape.fade * level;
                loss += shape.loss_fade * level;
            }
            if shape.mix != 0.0 {
                m *= fast_exp2(shape.mix * fast_log2((ratio(b) + 1.0) / (mean + 1.0)));
            }
            let loss = gate(e / a.max(1e-20)) * fast_exp2(loss);
            let power = layout.band_power[b];
            weight[b] = Weight {
                noise: 1.0 / a.max(1e-20),
                energy: if e > 1e-20 { 1.0 / e } else { 0.0 },
                scale,
                loss,
                matter: m * fast_exp2(noise),
                power,
            };
        }
        Granule {
            layout: layout.clone(),
            tables: tables.clone(),
            x,
            abs_x,
            root,
            energy,
            airy,
            weight,
            curves: Vec::new(),
            #[cfg(all(feature = "apple", target_vendor = "apple"))]
            prebaked: None,
            #[cfg(all(feature = "apple", target_vendor = "apple"))]
            prebaked_est: None,
        }
    }

    /// Measure the bands. `floor`: distortion per line that needs no improvement.
    /// `target_price`: when known upfront (VBR), brackets the minimum of `d + price * r`.
    /// `hi_price`: coarsest active CBR price for skipping useless ultra-coarse steps.
    pub fn measure(&mut self, floor: f32, target_price: Option<f32>, hi_price: Option<f32>) {
        let nbands = self.layout.nbands;
        let max_line = self.layout.edges[nbands];
        for i in 0..max_line {
            let a = math::sqrt32(self.abs_x[i]);
            self.root[i] = a * math::sqrt32(a);
        }
        self.curves = (0..nbands)
            .map(|b| {
                let mut c = self.curve(b, floor, target_price, hi_price);
                self.lift_curve(b, &mut c, target_price, hi_price);
                c
            })
            .collect();
    }

    /// Batched Metal GPU curve measurement across all active granules of a chunk (full exact multi-book Huffman + stride-1),
    /// plus fused GPU VBR long-block search & quantization (zero-copy staging, single command buffer).
    /// Returns `true` if GPU executed; falls back to CPU `measure()` if unavailable.
    /// Batched Metal GPU curve measurement across all active granules of a chunk (full exact multi-book Huffman + stride-1),
    /// plus fused GPU VBR long-block search & quantization and CBR/ABR convex-hull estimate (zero-copy staging, single command buffer).
    /// Returns `true` if GPU executed; falls back to CPU `measure()` if unavailable.
    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    pub fn measure_batch_gpu(
        granules: &mut [&mut Granule],
        floor: f32,
        target_prices: &[Option<f32>],
        hi_price: Option<f32>,
        cbr_prices: Option<(&[f32; 42], usize)>,
    ) -> bool {
        let Some(pending) = Granule::measure_batch_gpu_begin(0, granules, floor, target_prices, hi_price, cbr_prices) else {
            return false;
        };
        pending.finish(granules);
        true
    }

    /// Launch batched Metal GPU curve measurement asynchronously on `slot` (0 or 1); call `PendingMeasureBatch::finish` later.
    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    pub fn measure_batch_gpu_begin(
        slot: usize,
        granules: &mut [&mut Granule],
        floor: f32,
        target_prices: &[Option<f32>],
        hi_price: Option<f32>,
        cbr_prices: Option<(&[f32; 42], usize)>,
    ) -> Option<PendingMeasureBatch> {
        use crate::apple::{BandTask, CbrGrTask, VbrGrTask};
        let ng = granules.len();
        if ng == 0 {
            return Some(PendingMeasureBatch {
                pending: None,
                meta: Vec::new(),
                vbr_gr_indices: Vec::new(),
                cbr_gr_indices: Vec::new(),
                need_root_copy: Vec::new(),
                target_prices: Vec::new(),
                floor,
                hi_price,
                cbr_prices: cbr_prices.map(|(p, l)| (*p, l)),
            });
        }
        let n_tasks_cap: usize = granules.iter().map(|g| g.layout.nbands).sum();
        let n_vbr_cap: usize = granules
            .iter()
            .enumerate()
            .filter(|&(gi, g)| target_prices[gi].is_some() && g.layout.block != Block::Short)
            .count();
        let n_cbr_cap: usize = if cbr_prices.is_some() {
            granules
                .iter()
                .enumerate()
                .filter(|&(gi, g)| target_prices[gi].is_none() && g.layout.block != Block::Short)
                .count()
        } else {
            0
        };
        // Metadata to unpack non-VBR-long tasks: (gr_idx, band, hi_idx, out_off, n_steps)
        let mut meta: Vec<(usize, usize, usize, usize, usize)> = Vec::with_capacity(n_tasks_cap.saturating_sub(n_vbr_cap * 22));
        let mut vbr_gr_indices: Vec<(usize, f32)> = Vec::with_capacity(n_vbr_cap);
        let mut cbr_gr_indices: Vec<usize> = Vec::with_capacity(n_cbr_cap);
        let mut need_root_copy = alloc::vec![false; ng];
        let tables = granules[0].tables.clone();
        let mut stage = crate::apple::EvalStage::acquire(slot, ng, n_tasks_cap.max(1), n_vbr_cap.max(1), n_cbr_cap.max(1))?;
        let mut n_tasks = 0usize;
        let mut max_steps = 0usize;
        let mut total_out = 0u32;
        let mut n_vbr = 0usize;
        let mut n_cbr = 0usize;
        let cbr_lowest = cbr_prices.map_or(0, |(_, l)| l);
        {
            let (abs_x_buf, tasks_buf, vtasks_buf, ctasks_buf) = stage.buffers_mut();
            for (gi, g) in granules.iter_mut().enumerate() {
                let nbands = g.layout.nbands;
                abs_x_buf[gi * LINES..(gi + 1) * LINES].copy_from_slice(&g.abs_x);
                let tp = target_prices[gi];
                let is_vbr_long = tp.is_some() && g.layout.block != Block::Short;
                let is_cbr_long = tp.is_none() && g.layout.block != Block::Short && cbr_prices.is_some();
                let round = g.tables.shape.round;

                if is_vbr_long {
                    let p = tp.unwrap();
                    let mut edges = [0u32; 23];
                    for (dst, &e) in edges.iter_mut().zip(&g.layout.edges[..23]) {
                        *dst = e as u32;
                    }
                    let mut vt = VbrGrTask {
                        gr_idx: gi as u32,
                        price: p,
                        up: g.tables.shape.up,
                        top: -200,
                        edges,
                        spare_band: g.tables.shape.spare_band,
                        zero: [-200; 22],
                        d_empty: [0.0; 22],
                        r_empty: [0.0; 22],
                        energy: [0.0; 22],
                        hi: [63; 22],
                        out_off: [0; 22],
                        n_steps: [0; 22],
                    };
                    let mut top = -200i32;
                    for b in 0..22 {
                        let start = g.layout.edges[b];
                        let end = g.layout.edges[b + 1];
                        let n = end - start;
                        let mut peak = 0f32;
                        for &v in &g.abs_x[start..end] {
                            peak = peak.max(v);
                        }
                        let s = math::sqrt32(peak);
                        let peak_root = s * math::sqrt32(s);
                        let zero = if peak > 1e-12 { (math::ceil32(4.0 * fast_log2(2.0 * peak)) as i32).clamp(-200, 44) } else { -200 };
                        top = top.max(zero);
                        let energy = g.energy[b];
                        let d_empty = g.distortion(b, energy, 0.0);
                        vt.zero[b] = zero;
                        vt.d_empty[b] = d_empty;
                        vt.r_empty[b] = n as f32 * 0.25;
                        vt.energy[b] = energy;
                        if peak > 1e-12 {
                            let w = &g.weight[b];
                            let e_min_valid = math::ceil32((16.0 / 3.0) * fast_log2((peak_root / 8200.0).max(1e-30))) as i32;
                            let i_min_valid = (STEPS as i32 - 1 - (zero - e_min_valid).max(0)).clamp(0, STEPS as i32 - 2) as usize;
                            let i_est = g.estimate_step(b, zero, n, energy, 0.72 * (n as f32) * p / w.power);
                            let hi = (i_est + 8).max(i_min_valid + 4).min(STEPS - 2);
                            let lo = hi.saturating_sub(17);
                            let n_steps = hi - lo + 1;
                            max_steps = max_steps.max(n_steps);
                            let e_start = zero - (STEPS - 1 - hi) as i32;
                            vt.hi[b] = hi as u32;
                            vt.out_off[b] = total_out;
                            vt.n_steps[b] = n_steps as u32;
                            tasks_buf[n_tasks] = BandTask {
                                gr_idx: gi as u32,
                                start: start as u32,
                                len: n as u32,
                                e_start,
                                n_steps: n_steps as u32,
                                out_off: total_out,
                                peak_root,
                                d_empty,
                                w_noise: w.noise,
                                w_energy: w.energy,
                                w_loss: w.loss,
                                w_scale: w.scale,
                                w_matter: w.matter,
                                w_power: w.power,
                                round,
                                _pad: 0,
                            };
                            n_tasks += 1;
                            total_out += n_steps as u32;
                        }
                    }
                    vt.top = top.min(255 - UNITY);
                    vtasks_buf[n_vbr] = vt;
                    vbr_gr_indices.push((gi, p));
                    n_vbr += 1;
                    continue;
                }

                need_root_copy[gi] = true;
                let mut ct = CbrGrTask {
                    lowest: cbr_lowest as u32,
                    floor,
                    _p0: 0,
                    _p1: 0,
                    d_empty: [0.0; 22],
                    r_empty: [0.0; 22],
                    width: [0.0; 22],
                    hi: [63; 22],
                    out_off: [0; 22],
                    n_steps: [0; 22],
                };
                let mut curves = Vec::with_capacity(nbands);
                for b in 0..nbands {
                    let start = g.layout.edges[b];
                    let end = g.layout.edges[b + 1];
                    let n = end - start;
                    let mut peak = 0f32;
                    for &v in &g.abs_x[start..end] {
                        peak = peak.max(v);
                    }
                    let s = math::sqrt32(peak);
                    let peak_root = s * math::sqrt32(s);
                    let zero = if peak > 1e-12 { (math::ceil32(4.0 * fast_log2(2.0 * peak)) as i32).clamp(-200, 44) } else { -200 };
                    let energy = g.energy[b];
                    let d_empty = g.distortion(b, energy, 0.0);
                    let r_empty = n as f32 * 0.25;
                    let mut c = Curve { zero, best_e: i32::MIN, best_price: 0.0, first: STEPS - 1, d: [0.0; STEPS], r: [0.0; STEPS], width: n as f32 };
                    c.d[STEPS - 1] = d_empty;
                    c.r[STEPS - 1] = r_empty;
                    if is_cbr_long {
                        ct.d_empty[b] = d_empty;
                        ct.r_empty[b] = r_empty;
                        ct.width[b] = n as f32;
                    }
                    if peak > 1e-12 {
                        let w = &g.weight[b];
                        let e_min_valid = math::ceil32((16.0 / 3.0) * fast_log2((peak_root / 8200.0).max(1e-30))) as i32;
                        let i_min_valid = (STEPS as i32 - 1 - (zero - e_min_valid).max(0)).clamp(0, STEPS as i32 - 2) as usize;
                        let (hi, n_steps) = if let Some(p) = tp {
                            let i_est = g.estimate_step(b, zero, n, energy, 0.72 * (n as f32) * p / w.power);
                            let hi = (i_est + 7).max(i_min_valid + 4).min(STEPS - 2);
                            let lo = hi.saturating_sub(15);
                            (hi, hi - lo + 1)
                        } else {
                            let hi = if let Some(p_hi) = hi_price {
                                let thresh = 24.0 * p_hi * n as f32;
                                if d_empty > thresh {
                                    (g.estimate_step(b, zero, n, energy, thresh) + 4).max(i_min_valid + 4).min(STEPS - 2)
                                } else {
                                    STEPS - 2
                                }
                            } else {
                                STEPS - 2
                            };
                            let n_steps = 36.min(hi + 1);
                            (hi, n_steps)
                        };
                        max_steps = max_steps.max(n_steps);
                        let e_start = zero - (STEPS - 1 - hi) as i32;
                        if is_cbr_long {
                            ct.hi[b] = hi as u32;
                            ct.out_off[b] = total_out;
                            ct.n_steps[b] = n_steps as u32;
                        }
                        tasks_buf[n_tasks] = BandTask {
                            gr_idx: gi as u32,
                            start: start as u32,
                            len: n as u32,
                            e_start,
                            n_steps: n_steps as u32,
                            out_off: total_out,
                            peak_root,
                            d_empty,
                            w_noise: w.noise,
                            w_energy: w.energy,
                            w_loss: w.loss,
                            w_scale: w.scale,
                            w_matter: w.matter,
                            w_power: w.power,
                            round,
                            _pad: 0,
                        };
                        n_tasks += 1;
                        meta.push((gi, b, hi, total_out as usize, n_steps));
                        total_out += n_steps as u32;
                    } else {
                        c.best_e = zero;
                        c.best_price = tp.unwrap_or(0.0);
                    }
                    curves.push(c);
                }
                g.curves = curves;
                if is_cbr_long {
                    ctasks_buf[n_cbr] = ct;
                    cbr_gr_indices.push(gi);
                    n_cbr += 1;
                }
            }
        }
        if n_tasks == 0 && n_vbr == 0 {
            return Some(PendingMeasureBatch {
                pending: None,
                meta,
                vbr_gr_indices,
                cbr_gr_indices: Vec::new(),
                need_root_copy,
                target_prices: target_prices.to_vec(),
                floor,
                hi_price,
                cbr_prices: cbr_prices.map(|(p, l)| (*p, l)),
            });
        }
        let pending = stage.begin(
            n_tasks,
            max_steps,
            total_out as usize,
            n_vbr,
            n_cbr,
            cbr_prices.map(|(p, _)| p),
            &tables.pow43,
            &tables.step,
            &tables.inverse,
            &tables.packed.w,
        )?;
        Some(PendingMeasureBatch {
            pending: Some(pending),
            meta,
            vbr_gr_indices,
            cbr_gr_indices,
            need_root_copy,
            target_prices: target_prices.to_vec(),
            floor,
            hi_price,
            cbr_prices: cbr_prices.map(|(p, l)| (*p, l)),
        })
    }

    pub fn is_measured(&self) -> bool {
        #[cfg(all(feature = "apple", target_vendor = "apple"))]
        if self.prebaked.is_some() {
            return true;
        }
        !self.curves.is_empty()
    }

    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    pub fn has_curves(&self) -> bool {
        !self.curves.is_empty()
    }

    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    pub fn clear_prebaked(&mut self) {
        self.prebaked = None;
        self.prebaked_est = None;
    }

    /// Rough need of bits: that of noise at the allowed level.
    pub fn need(&self) -> f32 {
        let mut total = 0.0f32;
        for b in 0..self.layout.nbands {
            let w = &self.weight[b];
            if w.energy > 0.0 {
                let n = (self.layout.edges[b + 1] - self.layout.edges[b]) as f32;
                total += n * fast_log2(1.0 + w.noise / w.energy);
            }
        }
        total
    }

    /// Distortion of a band from its noise energy and the energy that is left.
    #[inline(always)]
    fn distortion(&self, b: usize, noise: f32, energy: f32) -> f32 {
        let w = &self.weight[b];
        let lost = if w.energy == 0.0 {
            0.0
        } else {
            1.0 - energy * w.energy
        };
        let lost = lost.max(0.0);
        let n = noise * w.noise;
        w.scale * (w.matter * if w.power == 1.0 { n } else { fast_exp2(w.power * fast_log2(n)) } + w.loss * (lost * lost))
    }

    /// Fused single-pass quantization + distortion + Huffman bit estimate (no temporary `ix` buffer).
    #[inline]
    fn eval_step(&self, b: usize, e: i32, peak_root: f32, d_zero_4: &mut Option<f32>) -> Option<(f32, f32)> {
        let start = self.layout.edges[b];
        let end = self.layout.edges[b + 1];
        let abs_x = &self.abs_x[start..end];
        let root = &self.root[start..end];
        let n = abs_x.len();
        let round = self.tables.shape.round;
        let idx = (e + 256) as usize;
        let (step, inv) = (self.tables.step[idx], self.tables.inverse[idx]);
        let max_est = fma(peak_root, inv, round) as i32;
        if max_est > MAX_VALUE as i32 {
            return None;
        }
        if max_est == 0 {
            let d0 = *d_zero_4.get_or_insert_with(|| {
                let mut noise = [0f32; 4];
                let xs = abs_x.chunks_exact(4);
                for (k, &ax) in xs.remainder().iter().enumerate() {
                    noise[k] = fma(ax, ax, noise[k]);
                }
                for chunk in xs {
                    for k in 0..4 {
                        noise[k] = fma(chunk[k], chunk[k], noise[k]);
                    }
                }
                self.distortion(b, noise[0] + noise[1] + noise[2] + noise[3], 0.0)
            });
            return Some((d0, (n / 4) as f32));
        }
        let (mut noise, mut left) = ([0f32; 4], [0f32; 4]);
        let pow43 = &self.tables.pow43;
        let len_sign = &self.tables.packed.len_sign;
        let xs = abs_x.chunks_exact(4);
        let rs = root.chunks_exact(4);
        let rem_x = xs.remainder();
        let rem_r = rs.remainder();

        // Single-book `[u8; 256]` Huffman bit estimate per max class (256 B L1 table vs 4 KB `w` tables;
        // `finish()` still runs 100% exact multi-book `huffman::plan`).
        let r_bits: u32 = match max_est {
            1 => {
                let ls = &len_sign[HUFF_BOOK[1] as usize];
                let mut pb = 0u32;
                if rem_x.is_empty() {
                    let mut qb = 0u32;
                    for (ax, r) in xs.zip(rs) {
                        let c0 = fma(r[0], inv, round) as u32;
                        let c1 = fma(r[1], inv, round) as u32;
                        let c2 = fma(r[2], inv, round) as u32;
                        let c3 = fma(r[3], inv, round) as u32;
                        let y0 = if c0 != 0 { step } else { 0.0 };
                        let y1 = if c1 != 0 { step } else { 0.0 };
                        let y2 = if c2 != 0 { step } else { 0.0 };
                        let y3 = if c3 != 0 { step } else { 0.0 };
                        let (d0, d1, d2, d3) = (ax[0] - y0, ax[1] - y1, ax[2] - y2, ax[3] - y3);
                        noise[0] = fma(d0, d0, noise[0]);
                        noise[1] = fma(d1, d1, noise[1]);
                        noise[2] = fma(d2, d2, noise[2]);
                        noise[3] = fma(d3, d3, noise[3]);
                        left[0] = fma(y0, y0, left[0]);
                        left[1] = fma(y1, y1, left[1]);
                        left[2] = fma(y2, y2, left[2]);
                        left[3] = fma(y3, y3, left[3]);
                        let p0 = ((c0 << 4) | c1) as usize & 255;
                        let p1 = ((c2 << 4) | c3) as usize & 255;
                        pb += ls[p0] as u32 + ls[p1] as u32;
                        let qi = ((c0 << 3) | (c1 << 2) | (c2 << 1) | c3) as usize & 15;
                        qb += QUAD_LEN[0][qi] as u32 + qi.count_ones();
                    }
                    pb.min(qb)
                } else {
                    for (ax, r) in xs.zip(rs) {
                        let c0 = fma(r[0], inv, round) as u32;
                        let c1 = fma(r[1], inv, round) as u32;
                        let c2 = fma(r[2], inv, round) as u32;
                        let c3 = fma(r[3], inv, round) as u32;
                        let y0 = if c0 != 0 { step } else { 0.0 };
                        let y1 = if c1 != 0 { step } else { 0.0 };
                        let y2 = if c2 != 0 { step } else { 0.0 };
                        let y3 = if c3 != 0 { step } else { 0.0 };
                        let (d0, d1, d2, d3) = (ax[0] - y0, ax[1] - y1, ax[2] - y2, ax[3] - y3);
                        noise[0] = fma(d0, d0, noise[0]);
                        noise[1] = fma(d1, d1, noise[1]);
                        noise[2] = fma(d2, d2, noise[2]);
                        noise[3] = fma(d3, d3, noise[3]);
                        left[0] = fma(y0, y0, left[0]);
                        left[1] = fma(y1, y1, left[1]);
                        left[2] = fma(y2, y2, left[2]);
                        left[3] = fma(y3, y3, left[3]);
                        let p0 = ((c0 << 4) | c1) as usize & 255;
                        let p1 = ((c2 << 4) | c3) as usize & 255;
                        pb += ls[p0] as u32 + ls[p1] as u32;
                    }
                    if rem_x.len() >= 2 {
                        let c0 = fma(rem_r[0], inv, round) as u32;
                        let c1 = fma(rem_r[1], inv, round) as u32;
                        let y0 = if c0 != 0 { step } else { 0.0 };
                        let y1 = if c1 != 0 { step } else { 0.0 };
                        let (d0, d1) = (rem_x[0] - y0, rem_x[1] - y1);
                        noise[0] = fma(d0, d0, noise[0]);
                        noise[1] = fma(d1, d1, noise[1]);
                        left[0] = fma(y0, y0, left[0]);
                        left[1] = fma(y1, y1, left[1]);
                        pb += ls[((c0 << 4) | c1) as usize & 255] as u32;
                    }
                    pb
                }
            }
            2..=15 => {
                let table = match max_est {
                    2 => 2,
                    3 => 6,
                    4..=5 => 8,
                    6..=7 => 11,
                    _ => 13,
                };
                let ls = &len_sign[HUFF_BOOK[table] as usize];
                let (mut b0, mut b1) = (0u32, 0u32);
                for (ax, r) in xs.zip(rs) {
                    let c0 = (fma(r[0], inv, round) as usize) & 15;
                    let c1 = (fma(r[1], inv, round) as usize) & 15;
                    let c2 = (fma(r[2], inv, round) as usize) & 15;
                    let c3 = (fma(r[3], inv, round) as usize) & 15;
                    let y0 = pow43[c0] * step;
                    let y1 = pow43[c1] * step;
                    let y2 = pow43[c2] * step;
                    let y3 = pow43[c3] * step;
                    let (d0, d1, d2, d3) = (ax[0] - y0, ax[1] - y1, ax[2] - y2, ax[3] - y3);
                    noise[0] = fma(d0, d0, noise[0]);
                    noise[1] = fma(d1, d1, noise[1]);
                    noise[2] = fma(d2, d2, noise[2]);
                    noise[3] = fma(d3, d3, noise[3]);
                    left[0] = fma(y0, y0, left[0]);
                    left[1] = fma(y1, y1, left[1]);
                    left[2] = fma(y2, y2, left[2]);
                    left[3] = fma(y3, y3, left[3]);
                    b0 += ls[(c0 << 4) | c1] as u32;
                    b1 += ls[(c2 << 4) | c3] as u32;
                }
                if rem_x.len() >= 2 {
                    let c0 = (fma(rem_r[0], inv, round) as usize) & 15;
                    let c1 = (fma(rem_r[1], inv, round) as usize) & 15;
                    let y0 = pow43[c0] * step;
                    let y1 = pow43[c1] * step;
                    let (d0, d1) = (rem_x[0] - y0, rem_x[1] - y1);
                    noise[0] = fma(d0, d0, noise[0]);
                    noise[1] = fma(d1, d1, noise[1]);
                    left[0] = fma(y0, y0, left[0]);
                    left[1] = fma(y1, y1, left[1]);
                    b0 += ls[(c0 << 4) | c1] as u32;
                }
                b0 + b1
            }
            _ => {
                const A: [u8; 14] = [16, 16, 17, 18, 19, 20, 20, 21, 21, 22, 22, 23, 23, 23];
                let bits = (16 - ((max_est as u16) - 15).leading_zeros() as usize).min(13);
                let lin = LINBITS[A[bits] as usize] as u32;
                let ls = &len_sign[HUFF_BOOK[16] as usize];
                let (mut b0, mut esc) = (0u32, 0u32);
                for (ax, r) in xs.zip(rs) {
                    let c0 = (fma(r[0], inv, round) as usize) & (POWERS - 1);
                    let c1 = (fma(r[1], inv, round) as usize) & (POWERS - 1);
                    let c2 = (fma(r[2], inv, round) as usize) & (POWERS - 1);
                    let c3 = (fma(r[3], inv, round) as usize) & (POWERS - 1);
                    let y0 = pow43[c0] * step;
                    let y1 = pow43[c1] * step;
                    let y2 = pow43[c2] * step;
                    let y3 = pow43[c3] * step;
                    let (d0, d1, d2, d3) = (ax[0] - y0, ax[1] - y1, ax[2] - y2, ax[3] - y3);
                    noise[0] = fma(d0, d0, noise[0]);
                    noise[1] = fma(d1, d1, noise[1]);
                    noise[2] = fma(d2, d2, noise[2]);
                    noise[3] = fma(d3, d3, noise[3]);
                    left[0] = fma(y0, y0, left[0]);
                    left[1] = fma(y1, y1, left[1]);
                    left[2] = fma(y2, y2, left[2]);
                    left[3] = fma(y3, y3, left[3]);
                    let (m0, m1, m2, m3) = (c0.min(15), c1.min(15), c2.min(15), c3.min(15));
                    b0 += ls[(m0 << 4) | m1] as u32 + ls[(m2 << 4) | m3] as u32;
                    esc += (c0 >= 15) as u32 + (c1 >= 15) as u32 + (c2 >= 15) as u32 + (c3 >= 15) as u32;
                }
                if rem_x.len() >= 2 {
                    let c0 = (fma(rem_r[0], inv, round) as usize) & (POWERS - 1);
                    let c1 = (fma(rem_r[1], inv, round) as usize) & (POWERS - 1);
                    let y0 = pow43[c0] * step;
                    let y1 = pow43[c1] * step;
                    let (d0, d1) = (rem_x[0] - y0, rem_x[1] - y1);
                    noise[0] = fma(d0, d0, noise[0]);
                    noise[1] = fma(d1, d1, noise[1]);
                    left[0] = fma(y0, y0, left[0]);
                    left[1] = fma(y1, y1, left[1]);
                    b0 += ls[(c0.min(15) << 4) | c1.min(15)] as u32;
                    esc += (c0 >= 15) as u32 + (c1 >= 15) as u32;
                }
                b0 + lin * esc
            }
        };
        let d = self.distortion(b, noise[0] + noise[1] + noise[2] + noise[3], left[0] + left[1] + left[2] + left[3]);
        Some((d, r_bits as f32))
    }

    #[inline(always)]
    fn estimate_step(&self, b: usize, zero: i32, n: usize, energy: f32, d_target: f32) -> usize {
        let w = &self.weight[b];
        if w.scale > 0.0 && w.matter > 0.0 && w.noise > 0.0 && energy > 1e-20 {
            let log_n_target = fast_log2((d_target / (w.scale * w.matter)).max(1e-30)) / w.power - fast_log2(w.noise);
            // noise(e) ~= 0.148 * n^0.75 * energy^0.25 * 2^(3e/8)
            let log_base = -2.7563 + 0.75 * fast_log2(n as f32) + 0.25 * fast_log2(energy);
            let e_est = math::round32((8.0 / 3.0) * (log_n_target - log_base)) as i32;
            let delta = (zero - e_est).clamp(1, STEPS as i32 - 1) as usize;
            STEPS - 1 - delta
        } else {
            STEPS - 1
        }
    }

    fn curve(&self, b: usize, floor: f32, target_price: Option<f32>, hi_price: Option<f32>) -> Curve {
        let start = self.layout.edges[b];
        let end = self.layout.edges[b + 1];
        let abs_x = &self.abs_x[start..end];
        let root = &self.root[start..end];
        let n = abs_x.len();
        let mut peak = 0f32;
        let mut peak_root = 0f32;
        for (&ax, &r) in abs_x.iter().zip(root) {
            peak = peak.max(ax);
            peak_root = peak_root.max(r);
        }
        let zero = if peak > 1e-12 { (math::ceil32(4.0 * fast_log2(2.0 * peak)) as i32).clamp(-200, 44) } else { -200 };
        let energy = self.energy[b];
        let mut c = Curve { zero, best_e: i32::MIN, best_price: 0.0, first: STEPS - 1, d: [0.0; STEPS], r: [0.0; STEPS], width: n as f32 };
        c.d[STEPS - 1] = self.distortion(b, energy, 0.0);
        c.r[STEPS - 1] = n as f32 * 0.25; // empty quads, if anything follows
        if peak <= 1e-12 {
            c.best_e = zero;
            c.best_price = target_price.unwrap_or(0.0);
            return c;
        }
        let floor_n = floor * n as f32;
        let mut d_zero_4: Option<f32> = None;

        if let Some(p) = target_price {
            // VBR fast path: analytically estimate optimal step `i_est`, locally bracket minimum of `d + p*r`,
            // then evaluate exact stride-1 in `[best_i - 2 ..= best_i + 2]` (~5-6 evals per band!).
            let w = &self.weight[b];
            let i_est = self.estimate_step(b, zero, n, energy, 0.72 * (n as f32) * p / w.power);

            let mut evaluated = [false; STEPS];
            evaluated[STEPS - 1] = true;
            let mut eval_at = |idx: usize, c: &mut Curve, d_zero_4: &mut Option<f32>| -> Option<(f32, f32)> {
                if evaluated[idx] {
                    return Some((c.d[idx], c.r[idx]));
                }
                let e = zero - (STEPS - 1 - idx) as i32;
                if e < -UNITY {
                    return None;
                }
                let res = self.eval_step(b, e, peak_root, d_zero_4)?;
                c.d[idx] = res.0;
                c.r[idx] = res.1;
                evaluated[idx] = true;
                Some(res)
            };

            let mut best_i = STEPS - 1;
            let mut best_j = c.d[STEPS - 1] + p * c.r[STEPS - 1];
            // Early exit for very quiet bands where empty band is already optimal.
            if c.d[STEPS - 1] < 0.75 * p * n as f32 {
                let probe = i_est.max(STEPS - 5).min(STEPS - 2);
                if let Some((d, r)) = eval_at(probe, &mut c, &mut d_zero_4) {
                    if d + p * r >= best_j {
                        c.first = probe;
                        c.best_e = zero;
                        c.best_price = p;
                        if STEPS - 1 > probe + 1 {
                            let span = (STEPS - 1 - probe) as f32;
                            let (mut dv, r0) = (c.d[probe], c.r[probe]);
                            let dr = (c.r[STEPS - 1] - r0) / span;
                            let mult = fast_exp2(fast_log2((c.d[STEPS - 1] / dv.max(1e-30)).max(1e-30)) / span);
                            let mut rv = r0;
                            for m in probe + 1..STEPS - 1 {
                                dv *= mult;
                                rv += dr;
                                c.d[m] = dv;
                                c.r[m] = rv;
                            }
                        }
                        return c;
                    }
                }
            }
            // Evaluate `i_est` (stepping up if it overflows MAX_VALUE or goes below -UNITY).
            let mut cur = i_est;
            while cur < STEPS - 1 {
                if let Some((d, r)) = eval_at(cur, &mut c, &mut d_zero_4) {
                    let j = d + p * r;
                    if j < best_j {
                        best_j = j;
                        best_i = cur;
                    }
                    break;
                }
                cur = (cur + 4).min(STEPS - 1);
            }
            // Probe downward (finer) at stride 3 while improving.
            let mut down = cur;
            while down >= 3 {
                let next = down - 3;
                let Some((d, r)) = eval_at(next, &mut c, &mut d_zero_4) else {
                    break;
                };
                let j = d + p * r;
                if j < best_j {
                    best_j = j;
                    best_i = next;
                } else {
                    break;
                }
                down = next;
                if d < floor_n {
                    break;
                }
            }
            // Probe upward (coarser) at stride 3 only if downward didn't move past cur.
            if best_i >= cur {
                let mut up = cur;
                while up + 3 < STEPS - 1 {
                    let next = up + 3;
                    if let Some((d, r)) = eval_at(next, &mut c, &mut d_zero_4) {
                        let j = d + p * r;
                        if j < best_j {
                            best_j = j;
                            best_i = next;
                        } else {
                            break;
                        }
                    }
                    up = next;
                }
            }
            // Exact stride-1 refinement in `[best_i - 2 ..= best_i + 2]` around the optimum.
            let lo_ref = best_i.saturating_sub(2);
            let hi_ref = (best_i + 2).min(STEPS - 2);
            for k in (lo_ref..=hi_ref).rev() {
                if let Some((d, r)) = eval_at(k, &mut c, &mut d_zero_4) {
                    let j = d + p * r;
                    if j < best_j {
                        best_j = j;
                        best_i = k;
                    }
                }
            }
            let first = (0..STEPS).find(|&k| evaluated[k]).unwrap_or(STEPS - 1);
            let mut prev = first;
            for k in first + 1..STEPS {
                if evaluated[k] {
                    if k > prev + 1 {
                        let span = (k - prev) as f32;
                        let (mut dv, mut rv) = (c.d[prev], c.r[prev]);
                        let dr = (c.r[k] - rv) / span;
                        let mult = fast_exp2(fast_log2((c.d[k] / dv.max(1e-30)).max(1e-30)) / span);
                        for m in prev + 1..k {
                            dv *= mult;
                            rv += dr;
                            c.d[m] = dv;
                            c.r[m] = rv;
                        }
                    }
                    prev = k;
                }
            }
            c.first = first;
            c.best_e = zero - (STEPS - 1 - best_i) as i32;
            c.best_price = p;
            return c;
        }

        // CBR/ABR path: stride-4 coarse anchor above `24 * hi_price * n`, then exact stride-1 through active range.
        let mut i = STEPS - 1;
        if let Some(p_hi) = hi_price {
            let coarse_thresh = 24.0 * p_hi * n as f32;
            if c.d[STEPS - 1] > coarse_thresh {
                let i_hi = self.estimate_step(b, zero, n, energy, coarse_thresh);
                while i >= i_hi + 4 && c.d[i] > coarse_thresh {
                    let next_i = i - 4;
                    let e = zero - (STEPS - 1 - next_i) as i32;
                    if e < -UNITY || c.d[i] < floor_n {
                        break;
                    }
                    let Some((d, r)) = self.eval_step(b, e, peak_root, &mut d_zero_4) else {
                        break;
                    };
                    c.d[next_i] = d;
                    c.r[next_i] = r;
                    let (d_hi, r_hi) = (c.d[i], c.r[i]);
                    let d_mid = math::sqrt32(d_hi * d);
                    c.d[i - 2] = d_mid;
                    c.d[i - 1] = math::sqrt32(d_hi * d_mid);
                    c.d[i - 3] = math::sqrt32(d_mid * d);
                    for k in 1..4 {
                        let t = k as f32 * 0.25;
                        c.r[i - k] = r_hi + t * (r - r_hi);
                    }
                    c.first = next_i;
                    i = next_i;
                }
            }
        }
        while i >= 1 {
            i -= 1;
            let e = zero - (STEPS - 1 - i) as i32;
            if e < -UNITY || c.d[i + 1] < floor_n {
                break;
            }
            let Some((d, r)) = self.eval_step(b, e, peak_root, &mut d_zero_4) else {
                break;
            };
            c.d[i] = d;
            c.r[i] = r;
            c.first = i;
        }
        c
    }

    /// Distortion and bits at each price if every band could choose its step freely.
    pub fn estimate(&self, prices: &[f32], out: &mut [(f32, f32)]) {
        #[cfg(all(feature = "apple", target_vendor = "apple"))]
        if let Some(ref pe) = self.prebaked_est {
            if !prices.is_empty() && prices.len() == 42 - pe.lowest && prices[0] == pe.first_price {
                for (dst, &(d, r)) in out.iter_mut().zip(&pe.est[pe.lowest..]) {
                    dst.0 += d;
                    dst.1 += r;
                }
                return;
            }
        }
        let (mut silent_d, mut silent_r) = (0f32, 0f32);
        for c in &self.curves {
            if c.first == STEPS - 1 {
                silent_d += c.d[STEPS - 1];
                silent_r += c.r[STEPS - 1];
                continue;
            }
            // the lower convex hull, from the empty band on; measured steps only
            let mut hull = [(0f32, 0f32); STEPS + 1];
            let mut n = 0;
            for k in (c.first..STEPS).rev() {
                let p = (c.d[k], c.r[k]);
                if n > 0 && p.0 >= hull[n - 1].0 {
                    continue;
                }
                while n > 0 && p.1 <= hull[n - 1].1 {
                    n -= 1;
                }
                while n > 1 && {
                    let (a, b) = (hull[n - 2], hull[n - 1]);
                    (a.0 - b.0) * (p.1 - b.1) <= (b.0 - p.0) * (b.1 - a.1)
                } {
                    n -= 1;
                }
                hull[n] = p;
                n += 1;
            }
            if n == 1 {
                silent_d += hull[0].0;
                silent_r += hull[0].1;
                continue;
            }
            let mut slopes = [0f32; STEPS];
            for j in 0..n - 1 {
                slopes[j] = (hull[j].0 - hull[j + 1].0) / (hull[j + 1].1 - hull[j].1);
            }
            let mut i = 0;
            let last = n - 1;
            for (&price, out) in prices.iter().zip(out.iter_mut()).rev() {
                while i < last && slopes[i] > price {
                    i += 1;
                }
                out.0 += hull[i].0;
                out.1 += hull[i].1;
            }
        }
        if silent_d != 0.0 || silent_r != 0.0 {
            for out in out.iter_mut() {
                out.0 += silent_d;
                out.1 += silent_r;
            }
        }
    }

    /// Fast exact single-price estimate (used when only one price is needed, e.g. VBR level 0).
    pub fn estimate_one(&self, price: f32) -> (f32, f32) {
        let (mut sum_d, mut sum_r) = (0f32, 0f32);
        for c in &self.curves {
            let mut best = (c.d[STEPS - 1], c.r[STEPS - 1]);
            for k in (c.first..STEPS - 1).rev() {
                let (d, r) = (c.d[k], c.r[k]);
                if best.0 - d > price * (r - best.1) {
                    best = (d, r);
                }
            }
            sum_d += best.0;
            sum_r += best.1;
        }
        (sum_d, sum_r)
    }

    /// No values at all, which always fits.
    pub fn nothing(&self) -> Choice {
        let distortion = self.curves.iter().map(|c| c.d[STEPS - 1]).sum::<f32>().min(1e30);
        Choice { gain: UNITY as u8, distortion, ..Default::default() }
    }

    /// Best choice at a price per bit, or at the least higher one at which it fits into a granule.
    pub fn fit(&self, price: f32, full: bool) -> Choice {
        let (mut c, mut band_state, mut d_band) = self.fit_unpolished(price, full);
        if full && price < 1e8 && c.distortion.is_finite() {
            #[cfg(all(feature = "apple", target_vendor = "apple"))]
            if self.curves.is_empty() && self.prebaked.is_some() {
                let mut item = [(self, &mut c, price, &mut band_state, &mut d_band)];
                Granule::polish_batch_gpu(&mut item);
                return c;
            }
            for _ in 0..POLISH {
                if !self.polish(&mut c, price, &mut band_state, &mut d_band) {
                    break;
                }
            }
        }
        c
    }

    /// Like `fit`, but stops right before `polish` so callers can batch GPU polish across an entire chunk.
    pub fn fit_unpolished(&self, price: f32, full: bool) -> (Choice, [(f32, f32); 39], [f32; 39]) {
        #[cfg(all(feature = "apple", target_vendor = "apple"))]
        if let Some(ref pb) = self.prebaked {
            if pb.price == price {
                let o = &pb.out;
                let mut c = Choice {
                    gain: o.gain,
                    scale: o.scale,
                    preflag: o.preflag != 0,
                    compress: o.compress,
                    subblock: [0; 3],
                    sf: [0; 39],
                    ix: o.ix,
                    coding: Coding::default(),
                    bits: 0,
                    distortion: 0.0,
                };
                c.sf[..21].copy_from_slice(&o.sf);
                let mut band_state = [(0f32, 0f32); 39];
                let mut band_step = [0f32; 39];
                let mut band_max = [0u16; 39];
                for b in 0..22 {
                    band_state[b] = (o.band_noise[b], o.band_left[b]);
                    band_step[b] = o.band_step[b];
                    band_max[b] = o.band_max[b];
                }
                let mut d_band = [0f32; 39];
                self.finish_from_quantized(&mut c, price, full, &mut band_state, &band_step, &band_max, &mut d_band);
                if c.distortion.is_finite() {
                    return (c, band_state, d_band);
                }
            }
            if self.curves.is_empty() {
                let mut tmp = self.clone();
                tmp.prebaked = None;
                tmp.measure(price * self.tables.shape.refine, Some(price), None);
                return tmp.fit_unpolished(price, full);
            }
        }
        // small steps first; ever larger ones reach any scale of distortion
        let (mut p, mut step) = (price, 1.05);
        while p < 1e30 {
            let (c, st, db) = self.search_unpolished(p, full);
            if c.distortion.is_finite() {
                return (c, st, db);
            }
            p *= step;
            step *= 1.05;
        }
        (self.nothing(), [(0f32, 0f32); 39], [0f32; 39])
    }

    /// Best choice at a price per bit. Without `full` a draft that is a few percent worse.
    #[cfg(test)]
    pub fn search(&self, price: f32, full: bool) -> Choice {
        let (mut c, mut st, mut db) = self.search_unpolished(price, full);
        if full && price < 1e8 && c.distortion.is_finite() {
            for _ in 0..POLISH {
                if !self.polish(&mut c, price, &mut st, &mut db) {
                    break;
                }
            }
        }
        c
    }

    /// Like `search`, but stops right before `polish`.
    fn search_unpolished(&self, price: f32, full: bool) -> (Choice, [(f32, f32); 39], [f32; 39]) {
        let top = self.curves.iter().map(|c| c.zero).max().unwrap().min(255 - UNITY);
        let new = || Pick { cost: f32::MAX, ..Default::default() };
        let mut best = [new(), new(), new(), new()];
        if self.layout.block == Block::Short {
            let gains = GAINS.min((top + UNITY + 1) as usize);
            let mut cost = [[0f32; GAINS + 64]; 39];
            for (a, c) in cost.iter_mut().zip(&self.curves) {
                let slope = price * c.width * 0.1875;
                let ahead = (top - c.zero) as usize;
                let known = (ahead + STEPS - c.first).min(a.len());
                let ahead = ahead.min(a.len());
                a[..ahead].fill(c.d[STEPS - 1] + price * c.r[STEPS - 1]);
                for ((a, &d), &r) in a[ahead..known].iter_mut().zip(c.d.iter().rev()).zip(c.r.iter().rev()) {
                    *a = d + price * r;
                }
                let mut last = a[known - 1];
                for a in &mut a[known..] {
                    last += slope;
                    *a = last;
                }
            }
            for scale in 0..2u8 {
                self.short_config(&cost, price, scale, gains, &mut best[scale as usize * 2]);
            }
            return self.finalize_picks(&cost, top, price, full, &mut best);
        }
        // Long blocks (~95% of granules): single-pass j = d + price * r into reversed buffer,
        // then center a 16-gain window on the highest band optimum.
        let mut top_e = -UNITY;
        let mut min_coded_e = 255 - UNITY;
        let mut j_rev = [[0f32; STEPS]; 22];
        let mut c_empty = [0f32; 22];
        for (b, c) in self.curves.iter().enumerate() {
            let empty_j = c.d[STEPS - 1] + price * c.r[STEPS - 1];
            c_empty[b] = empty_j;
            j_rev[b][0] = empty_j;
            let be = if c.first == STEPS - 1 {
                c.zero
            } else {
                let mut bk = STEPS - 1;
                let mut bj = empty_j;
                let jr = &mut j_rev[b];
                for k in (c.first..STEPS - 1).rev() {
                    let j = c.d[k] + price * c.r[k];
                    jr[STEPS - 1 - k] = j;
                    if j < bj {
                        bj = j;
                        bk = k;
                    }
                }
                c.zero - (STEPS - 1 - bk) as i32
            };
            if be > top_e {
                top_e = be;
            }
            if be < c.zero && be < min_coded_e {
                min_coded_e = be;
            }
        }
        let top_win = (top_e + 4).min(top);
        let gains = LONG_GAINS.min((top_win + UNITY + 1).max(1) as usize);
        let need_scale1 = top_win - min_coded_e > 24;
        let cols_used = if need_scale1 { LONG_GAINS + 64 } else { LONG_GAINS + 32 };
        let mut cost = [[0f32; LONG_GAINS + 64]; 22];
        for (b, (a, c)) in cost.iter_mut().zip(&self.curves).enumerate() {
            let a = &mut a[..cols_used];
            let slope = price * c.width * 0.1875;
            let diff = top_win - c.zero;
            let jr = &j_rev[b];
            let n_known = STEPS - c.first;
            if diff >= 0 {
                let ahead = (diff as usize).min(a.len());
                let known = (ahead + n_known).min(a.len());
                a[..ahead].fill(c_empty[b]);
                let take = known - ahead;
                if take > 0 {
                    a[ahead..known].copy_from_slice(&jr[..take]);
                }
                let mut last = a[known - 1];
                for a in &mut a[known..] {
                    last += slope;
                    *a = last;
                }
            } else {
                let skip = (-diff) as usize;
                let avail = n_known.saturating_sub(skip);
                let known = avail.min(a.len());
                if known > 0 {
                    a[..known].copy_from_slice(&jr[skip..skip + known]);
                    let mut last = a[known - 1];
                    for dst in &mut a[known..] {
                        last += slope;
                        *dst = last;
                    }
                } else {
                    let extra = skip - (n_known - 1);
                    let mut last = jr[n_known - 1] + (extra as f32) * slope;
                    for dst in a.iter_mut() {
                        *dst = last;
                        last += slope;
                    }
                }
            }
        }
        {
            let [plain, pre] = &mut best[0..2] else { unreachable!() };
            self.long_config_shift::<2, 48>(&cost, price, 0, gains, [plain, pre]);
        }
        if need_scale1 {
            let [plain, pre] = &mut best[2..4] else { unreachable!() };
            self.long_config_shift::<4, { LONG_GAINS + 64 }>(&cost, price, 1, gains, [plain, pre]);
        }
        self.finalize_picks(&cost, top_win, price, full, &mut best)
    }

    fn finalize_picks<const COLS: usize>(
        &self,
        cost: &[[f32; COLS]],
        top: i32,
        price: f32,
        full: bool,
        best: &mut [Pick; 4],
    ) -> (Choice, [(f32, f32); 39], [f32; 39]) {
        let mut best_idx = 0usize;
        for i in 1..4 {
            if best[i].cost < best[best_idx].cost {
                best_idx = i;
            }
        }
        let mut choice = Choice::default();
        let mut state = [(0f32, 0f32); 39];
        let mut d_band = [0f32; 39];
        let p = &best[best_idx];
        if p.cost < f32::MAX {
            self.choose_into(cost, top, p, &mut choice);
            self.finish(&mut choice, price, full, &mut state, &mut d_band);
        }
        (choice, state, d_band)
    }

    /// Batched Metal GPU parallel polish for all long-block granules in a chunk (synchronous wrapper).
    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    pub fn polish_batch_gpu(items: &mut [PolishItem<'_>]) {
        if let Some(pending) = Granule::polish_batch_gpu_begin(0, items) {
            pending.finish(items);
        }
    }

    /// Launch batched Metal GPU polish asynchronously on `slot` (0 or 1); call `PendingPolishBatch::finish` later.
    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    pub fn polish_batch_gpu_begin(
        slot: usize,
        items: &mut [PolishItem<'_>],
    ) -> Option<PendingPolishBatch> {
        if POLISH == 0 || items.is_empty() {
            return None;
        }
        let mut long_idx: Vec<usize> = Vec::with_capacity(items.len());
        let mut any_prebaked = false;
        for (i, &(g, ref c, price, _, _)) in items.iter().enumerate() {
            if price < 1e8 && c.distortion.is_finite() && g.layout.block != Block::Short {
                long_idx.push(i);
                if g.curves.is_empty() && g.prebaked.is_some() {
                    any_prebaked = true;
                }
            }
        }
        if long_idx.len() < 8 && !any_prebaked {
            for (g, c, price, st, db) in items.iter_mut() {
                if *price < 1e8 && c.distortion.is_finite() {
                    g.polish(c, *price, st, db);
                }
            }
            return None;
        }
        // Polish short-block granules (~5%) on CPU.
        for (g, c, price, st, db) in items.iter_mut() {
            if *price < 1e8 && c.distortion.is_finite() && g.layout.block == Block::Short {
                g.polish(c, *price, st, db);
            }
        }
        let n_long = long_idx.len();
        if n_long == 0 {
            return None;
        }
        let tables = items[long_idx[0]].0.tables.clone();
        let Some(mut stage) = crate::apple::PolishStage::acquire(slot, n_long) else {
            for &idx in &long_idx {
                let (g, ref mut c, price, ref mut st, ref mut db) = items[idx];
                if !g.curves.is_empty() {
                    g.polish(c, price, st, db);
                }
            }
            return None;
        };
        {
            let (ax_buf, tasks_buf) = stage.buffers_mut();
            let packed = &tables.packed;
            for (gi, &idx) in long_idx.iter().enumerate() {
                let (g, ref c, price, ref st, ref db) = items[idx];
                ax_buf[gi * LINES..(gi + 1) * LINES].copy_from_slice(&g.abs_x);
                let cuts = g.cuts(&c.coding);
                let big = c.coding.big_values * 2;
                let shift = 2u32 << c.scale;
                let mut edges = [0u32; 23];
                for (dst, &e) in edges.iter_mut().zip(&g.layout.edges[..23]) {
                    *dst = e as u32;
                }
                let mut cur_exp = [0i32; 22];
                let mut best_j = [0f32; 22];
                let mut d_empty = [0f32; 22];
                let mut energy = [0f32; 22];
                let mut w_noise = [0f32; 22];
                let mut w_energy = [0f32; 22];
                let mut w_loss = [0f32; 22];
                let mut w_scale = [0f32; 22];
                let mut w_matter = [0f32; 22];
                let mut w_power = [0f32; 22];
                let mut table_arr = [255u8; 22];
                let mut sf_arr = [0u8; 21];
                let mut cand_mask = [0u8; 21];
                let mut empty_mask = 0u32;
                sf_arr.copy_from_slice(&c.sf[..21]);
                let use_prebaked = g.curves.is_empty() && g.prebaked.as_ref().is_some_and(|pb| pb.price == price);
                if use_prebaked {
                    let pb = g.prebaked.as_ref().unwrap();
                    d_empty = pb.out.d_empty;
                    cand_mask = pb.out.cand_mask;
                }
                let slen = SLEN[c.compress as usize];
                for b in 0..22 {
                    let start = g.layout.edges[b];
                    let end = g.layout.edges[b + 1];
                    let tbl = if start >= big {
                        None
                    } else {
                        Some(c.coding.table[(start >= cuts[0]) as usize + (start >= cuts[1]) as usize])
                    };
                    table_arr[b] = tbl.unwrap_or(255);
                    let ce = g.exponent(c, b);
                    cur_exp[b] = ce;
                    let has_energy = st[b].1 > 0.0;
                    let b_bits = if has_energy {
                        packed.bits_near(&c.ix[start..end], tbl)
                    } else {
                        packed.zero_bits(end - start, tbl)
                    };
                    best_j[b] = db[b] + price * b_bits as f32;
                    if has_energy {
                        empty_mask |= 1u32 << b;
                    }
                    energy[b] = g.energy[b];
                    let w = &g.weight[b];
                    w_noise[b] = w.noise;
                    w_energy[b] = w.energy;
                    w_loss[b] = w.loss;
                    w_scale[b] = w.scale;
                    w_matter[b] = w.matter;
                    w_power[b] = w.power;
                    if !use_prebaked {
                        d_empty[b] = g.curves[b].d[STEPS - 1];
                        if b < 21 {
                            let most = (1i32 << slen[(b >= 11) as usize]) - 1;
                            let lim = g.expected(b, ce, price) + price * g.tables.shape.spare_band;
                            let zero_b = g.curves[b].zero;
                            let sf_b = sf_arr[b] as i32;
                            let mut cm = 0u8;
                            for (u, dir) in [-1i32, 1].into_iter().enumerate() {
                                for by in 1..=2i32 {
                                    let v = sf_b + dir * by;
                                    if v < 0 || v > most {
                                        break;
                                    }
                                    let ec = ce - (shift as i32) * (dir * by);
                                    if ec >= zero_b {
                                        if dir < 0 {
                                            break;
                                        }
                                        continue;
                                    }
                                    if g.expected(b, ec, price) <= lim {
                                        cm |= 1u8 << (u * 3 + (by - 1) as usize);
                                    } else if by > 1 {
                                        break;
                                    }
                                }
                            }
                            cand_mask[b] = cm;
                        }
                    }
                }
                tasks_buf[gi] = crate::apple::PolishTask {
                    shift,
                    empty_mask,
                    price,
                    up: g.tables.shape.up,
                    edges,
                    cur_exp,
                    best_j,
                    d_empty,
                    energy,
                    w_noise,
                    w_energy,
                    w_loss,
                    w_scale,
                    w_matter,
                    w_power,
                    sf: sf_arr,
                    cand_mask,
                    table: table_arr,
                };
            }
        }
        let Some(pending) = stage.begin(
            &tables.pow43,
            &tables.step,
            &tables.inverse,
            &tables.packed.w,
            &tables.packed.len_sign,
        ) else {
            for &idx in &long_idx {
                let (g, ref mut c, price, ref mut st, ref mut db) = items[idx];
                if !g.curves.is_empty() {
                    g.polish(c, price, st, db);
                }
            }
            return None;
        };
        Some(PendingPolishBatch { pending, long_idx })
    }

    /// Changes scalefactors one by one where the actual Huffman tables make that worthwhile, then the gain.
    /// False if nothing helped.
    fn polish(&self, c: &mut Choice, price: f32, band_state: &mut [(f32, f32); 39], d_band: &mut [f32; 39]) -> bool {
        if !c.distortion.is_finite() {
            return false;
        }
        let short = self.layout.block == Block::Short;
        let (split, n) = if short { (18, 36) } else { (11, 21) };
        let slen = SLEN[c.compress as usize];
        let old = c.distortion + price * c.bits as f32;
        let mut t_sf = c.sf;
        let mut changed_mask = 0u64;
        let mut new_ix = [0u16; LINES];
        let mut new_state = *band_state;
        let mut new_d_band = *d_band;
        let mut values = [0u16; 192];
        let mut spare = [0u16; 192];
        let packed = &self.tables.packed;
        let cuts = self.cuts(&c.coding);
        let big = c.coding.big_values * 2;
        for b in 0..self.layout.nbands {
            let start = self.layout.edges[b];
            let end = self.layout.edges[b + 1];
            let len = end - start;
            let table = if start >= big {
                None
            } else {
                Some(c.coding.table[(start >= cuts[0]) as usize + (start >= cuts[1]) as usize])
            };
            let cur_exp = self.exponent_sf(c, &t_sf, b);
            let now = &c.ix[start..end];
            let mut best = d_band[b] + price * packed.bits_near(now, table) as f32;
            let mut best_st = band_state[b];
            let mut best_db = d_band[b];
            let (mut found, sf) = (None, t_sf[b.min(38)]);
            // nothing at all
            if band_state[b].1 > 0.0 {
                let d_empty = self.curves[b].d[STEPS - 1];
                let j = d_empty + price * packed.zero_bits(len, table) as f32;
                if j < best {
                    best = j;
                    best_st = (self.energy[b], 0.0);
                    best_db = d_empty;
                    values[..len].fill(0);
                    found = Some(sf);
                }
            }
            if b < n {
                let most = (1i32 << slen[(b >= split) as usize]) - 1;
                let limit = self.expected(b, cur_exp, price) + price * self.tables.shape.spare_band;
                let zero_b = self.curves[b].zero;
                for up in [-1i32, 1] {
                    for by in 1..=2 {
                        let v = sf as i32 + up * by;
                        if v < 0 || v > most {
                            break;
                        }
                        t_sf[b] = v as u8;
                        let e = self.exponent_sf(c, &t_sf, b);
                        if e >= zero_b {
                            if up < 0 {
                                break;
                            }
                            continue;
                        }
                        if self.expected(b, e, price) > limit {
                            if by > 1 {
                                break;
                            }
                            continue;
                        }
                        let (j, st, db) = self.code_band(b, e, table, price, &mut spare);
                        if j < best {
                            best = j;
                            best_st = st;
                            best_db = db;
                            found = Some(v as u8);
                            values[..len].copy_from_slice(&spare[..len]);
                        } else if by > 1 {
                            break;
                        }
                    }
                }
                t_sf[b] = found.unwrap_or(sf);
            }
            if found.is_some() {
                if changed_mask == 0 {
                    new_ix.copy_from_slice(&c.ix);
                }
                changed_mask |= 1u64 << b;
                new_ix[start..end].copy_from_slice(&values[..len]);
                new_state[b] = best_st;
                new_d_band[b] = best_db;
            }
        }
        let cost = |c: &Choice| c.distortion + price * c.bits as f32;
        if changed_mask != 0 {
            let mut t = Choice { sf: t_sf, ix: new_ix, ..*c };
            let d: f32 = new_d_band[..self.layout.nbands].iter().sum();
            t.coding = huffman::plan(&self.tables.packed, &t.ix, self.layout.long_edges);
            t.bits = t.coding.bits + self.scalefactor_bits(&t);
            t.distortion = if t.bits <= MAX_BITS { d } else { f32::INFINITY };
            if cost(&t) < cost(c) {
                *c = t;
                *band_state = new_state;
                *d_band = new_d_band;
            }
        }
        cost(c) < old * 0.9995
    }

    /// Cost of a band at an exponent, by its curve.
    #[inline(always)]
    fn expected(&self, b: usize, exponent: i32, price: f32) -> f32 {
        let c = &self.curves[b];
        let at = STEPS - 1 - (c.zero - exponent).clamp(0, STEPS as i32 - 1) as usize;
        let known = at.max(c.first);
        c.d[known] + price * (c.r[known] + (known - at) as f32 * c.width * 0.1875)
    }

    #[inline(always)]
    fn cuts(&self, c: &Coding) -> [usize; 2] {
        match self.layout.long_edges {
            Some(e) => {
                let a = c.region0 as usize + 1;
                [e[a], e[(a + c.region1 as usize + 1).min(22)]]
            }
            None => [36, 576],
        }
    }

    /// Values of band `b` at an exponent, each rounded down where that pays off.
    /// Returns `(distortion + price * bits, (noise, left), distortion)`.
    fn code_band(&self, b: usize, exponent: i32, table: Option<u8>, price: f32, out: &mut [u16; 192]) -> (f32, (f32, f32), f32) {
        let start = self.layout.edges[b];
        let end = self.layout.edges[b + 1];
        let e = (exponent + 256).max(0) as usize;
        let (step, inv) = (self.tables.step[e], self.tables.inverse[e]);
        let out = &mut out[..end - start];
        let up = self.tables.shape.up;
        let abs_x = &self.abs_x[start..end];
        let root = &self.root[start..end];
        let pow43 = &self.tables.pow43;
        let packed = &self.tables.packed;
        let (mut n0, mut n1) = (0f32, 0f32);
        let (mut l0, mut l1) = (0f32, 0f32);
        let mut max = 0u16;
        let mut most = 0u32;
        for ((q, r), x) in out.chunks_exact_mut(2).zip(root.chunks_exact(2)).zip(abs_x.chunks_exact(2)) {
            let (v0, v1) = ((r[0] * inv + up) as u32, (r[1] * inv + up) as u32);
            most = most.max(v0).max(v1);
            let q0 = v0.min(MAX_VALUE as u32) as u16;
            let q1 = v1.min(MAX_VALUE as u32) as u16;
            q[0] = q0;
            q[1] = q1;
            max = max.max(q0).max(q1);
            let y0 = pow43[q0 as usize & (POWERS - 1)] * step;
            let y1 = pow43[q1 as usize & (POWERS - 1)] * step;
            let e0 = x[0] - y0;
            let e1 = x[1] - y1;
            n0 += e0 * e0;
            n1 += e1 * e1;
            l0 += y0 * y0;
            l1 += y1 * y1;
        }
        if most > MAX_VALUE as u32 {
            // the step is too small for the largest line: the format has no such value
            return (f32::INFINITY, (n0 + n1, l0 + l1), f32::INFINITY);
        }
        let mut state = (n0 + n1, l0 + l1);
        let part = |i: usize, q: u16| {
            let y = pow43[q as usize & (POWERS - 1)] * step;
            let e = abs_x[i] - y;
            (e * e, y * y)
        };
        let mut slope = self.slopes(b, state);
        let mut ref_n = state.0;
        let orig_table = table;
        let chosen_table = match table {
            Some(t) if huffman::can_code(t, max) => Some(t),
            None if max <= 1 => None,
            _ => Some(packed.best_table_with_max(out, max).0),
        };
        let mut used_fallback_bits = false;
        let mut total_bits = 0u32;
        let mut new_max = 0u16;
        match chosen_table {
            Some(t) if t > 0 => {
                let ls = &packed.len_sign[HUFF_BOOK[t as usize] as usize];
                let lin = if t >= 16 { LINBITS[t as usize] as u32 } else { 0 };
                let zero_pair_bits = ls[0] as u32;
                for i in (0..out.len()).step_by(2) {
                    let (a, c) = (out[i], out[i + 1]);
                    if a | c == 0 {
                        total_bits += zero_pair_bits;
                        continue;
                    }
                    let (a1_15, c1_15) = (a.min(15) as usize, c.min(15) as usize);
                    let (ae1, ce1) = ((a > 14) as u32, (c > 14) as u32);
                    let bits11 = ls[(a1_15 << 4) | c1_15] as u32 + lin * (ae1 + ce1);
                    if a > 15 && c > 15 {
                        total_bits += bits11;
                        new_max = new_max.max(a).max(c);
                        continue;
                    }
                    let (best_p, best_q, best_bits, best_pa, best_pc, pa1, pc1) = if a > 0 && c > 0 {
                        let (a0, c0) = (a - 1, c - 1);
                        let (a0_15, c0_15) = (a0.min(15) as usize, c0.min(15) as usize);
                        let (ae0, ce0) = ((a0 > 14) as u32, (c0 > 14) as u32);
                        let bits00 = ls[(a0_15 << 4) | c0_15] as u32 + lin * (ae0 + ce0);
                        let bits01 = ls[(a0_15 << 4) | c1_15] as u32 + lin * (ae0 + ce1);
                        let bits10 = ls[(a1_15 << 4) | c0_15] as u32 + lin * (ae1 + ce0);
                        if bits00 >= bits11 && bits01 >= bits11 && bits10 >= bits11 {
                            total_bits += bits11;
                            new_max = new_max.max(a).max(c);
                            continue;
                        }
                        let pa1 = part(i, a);
                        let pc1 = part(i + 1, c);
                        let ca1 = pa1.0 * slope.0 - pa1.1 * slope.1;
                        let cc1 = pc1.0 * slope.0 - pc1.1 * slope.1;
                        let pa0 = part(i, a0);
                        let pc0 = part(i + 1, c0);
                        let ca0 = pa0.0 * slope.0 - pa0.1 * slope.1;
                        let cc0 = pc0.0 * slope.0 - pc0.1 * slope.1;
                        let j00 = ca0 + cc0 + price * bits00 as f32;
                        let j01 = ca0 + cc1 + price * bits01 as f32;
                        let j10 = ca1 + cc0 + price * bits10 as f32;
                        let j11 = ca1 + cc1 + price * bits11 as f32;
                        let mut bj = j00;
                        let mut res = (a0, c0, bits00, pa0, pc0, pa1, pc1);
                        if j01 < bj { bj = j01; res = (a0, c, bits01, pa0, pc1, pa1, pc1); }
                        if j10 < bj { bj = j10; res = (a, c0, bits10, pa1, pc0, pa1, pc1); }
                        if j11 < bj { res = (a, c, bits11, pa1, pc1, pa1, pc1); }
                        res
                    } else if a > 0 {
                        let a0 = a - 1;
                        let bits0 = ls[(a0.min(15) as usize) << 4] as u32 + lin * (a0 > 14) as u32;
                        if bits0 >= bits11 {
                            total_bits += bits11;
                            new_max = new_max.max(a);
                            continue;
                        }
                        let pa1 = part(i, a);
                        let pa0 = part(i, a0);
                        let pc1 = (0.0, 0.0);
                        let ca1 = pa1.0 * slope.0 - pa1.1 * slope.1;
                        let ca0 = pa0.0 * slope.0 - pa0.1 * slope.1;
                        if ca1 + price * (bits11 as f32) < ca0 + price * (bits0 as f32) {
                            (a, 0, bits11, pa1, pc1, pa1, pc1)
                        } else {
                            (a0, 0, bits0, pa0, pc1, pa1, pc1)
                        }
                    } else {
                        let c0 = c - 1;
                        let bits0 = ls[c0.min(15) as usize] as u32 + lin * (c0 > 14) as u32;
                        if bits0 >= bits11 {
                            total_bits += bits11;
                            new_max = new_max.max(c);
                            continue;
                        }
                        let pc1 = part(i + 1, c);
                        let pc0 = part(i + 1, c0);
                        let pa1 = (0.0, 0.0);
                        let cc1 = pc1.0 * slope.0 - pc1.1 * slope.1;
                        let cc0 = pc0.0 * slope.0 - pc0.1 * slope.1;
                        if cc1 + price * (bits11 as f32) < cc0 + price * (bits0 as f32) {
                            (0, c, bits11, pa1, pc1, pa1, pc1)
                        } else {
                            (0, c0, bits0, pa1, pc0, pa1, pc1)
                        }
                    };
                    total_bits += best_bits;
                    new_max = new_max.max(best_p).max(best_q);
                    if (best_p, best_q) != (a, c) {
                        state = ((state.0 + best_pa.0 - pa1.0).max(0.0), state.1 + best_pa.1 - pa1.1);
                        state = ((state.0 + best_pc.0 - pc1.0).max(0.0), state.1 + best_pc.1 - pc1.1);
                        let w = &self.weight[b];
                        let lost = (1.0 - state.1 * w.energy).max(0.0);
                        slope.1 = w.scale * w.loss * 2.0 * lost * w.energy;
                        if w.power != 1.0 && (state.0 - ref_n).abs() > 0.05 * ref_n {
                            slope.0 = w.scale * w.matter * w.noise * w.power * fast_exp2((w.power - 1.0) * fast_log2(state.0 * w.noise));
                            ref_n = state.0;
                        }
                        (out[i], out[i + 1]) = (best_p, best_q);
                    }
                }
                // If original `table` couldn't code `max` (or `table` was None and `max > 1`), `bits_near` after trimming
                // might pick a smaller table if `new_max < max`. Only re-check `bits_near` in that rare case!
                if new_max < max && !matches!(orig_table, Some(ot) if ot == t) {
                    used_fallback_bits = true;
                }
            }
            None => {
                let len = &QUAD_LEN[0];
                for at in (0..out.len()).step_by(4) {
                    let hi = (at + 4).min(out.len());
                    let mut v = (at..hi).fold(0usize, |v, i| v | (out[i] as usize) << (3 - (i - at)));
                    if v == 0 {
                        total_bits += len[0] as u32;
                        continue;
                    }
                    for (off, q) in out[at..hi].iter_mut().enumerate() {
                        if *q == 0 {
                            continue;
                        }
                        let k = at + off;
                        let without = v & !(8 >> off);
                        let saved = len[v] as f32 + 1.0 - len[without] as f32;
                        let (zero, one) = (part(k, 0), part(k, 1));
                        if (zero.0 - one.0) * slope.0 + one.1 * slope.1 < price * saved {
                            *q = 0;
                            v = without;
                            state = ((state.0 + zero.0 - one.0).max(0.0), state.1 - one.1);
                            let w = &self.weight[b];
                            let lost = (1.0 - state.1 * w.energy).max(0.0);
                            slope.1 = w.scale * w.loss * 2.0 * lost * w.energy;
                            if w.power != 1.0 && (state.0 - ref_n).abs() > 0.05 * ref_n {
                                slope.0 = w.scale * w.matter * w.noise * w.power * fast_exp2((w.power - 1.0) * fast_log2(state.0 * w.noise));
                                ref_n = state.0;
                            }
                        }
                    }
                    let qv = (at..hi).fold(0usize, |acc, i| (acc << 1) | out[i] as usize);
                    total_bits += len[qv] as u32 + qv.count_ones();
                }
            }
            _ => {}
        }
        let bits = if used_fallback_bits { packed.bits_near(out, orig_table) as f32 } else { total_bits as f32 };
        let st = (state.0, state.1.max(0.0));
        let dist = self.distortion(b, st.0, st.1);
        (dist + price * bits, st, dist)
    }

    /// The scalefactor below 2^n with the least cost.
    fn best_sf(cost: &[f32], shift: usize, n: usize) -> u8 {
        let mut m = (f32::MAX, 0);
        for (sf, &v) in cost.iter().step_by(shift).take(1 << n).enumerate() {
            if v < m.0 {
                m = (v, sf as u8);
            }
        }
        m.1
    }

    fn long_config_shift<const SHIFT: usize, const M: usize>(
        &self,
        cost: &[[f32; LONG_GAINS + 64]; 22],
        price: f32,
        scale: u8,
        gains: usize,
        best: [&mut Pick; 2],
    ) {
        // Part 0 (bands 0..11) + band 21 (no scalefactor).
        let mut low = [[0f32; LONG_GAINS]; 5];
        low.iter_mut().for_each(|s| s.copy_from_slice(&cost[21][..LONG_GAINS]));
        for row in cost.iter().take(11) {
            least_n_shift::<LONG_GAINS, M, SHIFT>(row, &mut low, 4);
        }
        for (n, sum) in low.iter_mut().enumerate() {
            let bits = price * (n * 11) as f32;
            for s in sum.iter_mut() {
                *s += bits;
            }
        }
        // Part 1 (bands 11..21): compute `pre = false` and `pre = true` in a single `least` pass per band!
        let mut high = [[[0f32; LONG_GAINS]; 4]; 2];
        let [h0, h1] = &mut high;
        for b in 11..21 {
            let pre_off = PRETAB[b] as usize * SHIFT;
            least_dual_n_shift::<LONG_GAINS, M, SHIFT>(&cost[b], pre_off, h0, h1);
        }
        for pre in 0..2 {
            for (n, sum) in high[pre].iter_mut().enumerate() {
                let bits = price * (n * 10) as f32;
                for s in sum.iter_mut() {
                    *s += bits;
                }
            }
            for (k, s) in SLEN.iter().enumerate() {
                if let Some((c, at)) = below_sum(&low[s[0] as usize][..gains], &high[pre][s[1] as usize][..gains], best[pre].cost) {
                    *best[pre] = Pick { cost: c, at, scale, pre: pre == 1, compress: k, sub: [0; 3] };
                }
            }
        }
    }

    fn short_config(&self, cost: &[[f32; GAINS + 64]; 39], price: f32, scale: u8, gains: usize, best: &mut Pick) {
        let shift = 2usize << scale;
        // cost of each window at each gain, before the subblock gain
        let mut sum = [[[[0f32; GAINS]; 5]; 2]; 3];
        for w in 0..3 {
            for b in 0..12 {
                least(&cost[b * 3 + w], shift, &mut sum[w][(b >= 6) as usize], if b < 6 { 4 } else { 3 });
            }
        }
        for (k, s) in SLEN.iter().enumerate() {
            let (a, b) = (s[0] as usize, s[1] as usize);
            let mut total = [price * (18 * (a + b)) as f32; GAINS];
            let mut sub = [[0u8; GAINS]; 3];
            for w in 0..3 {
                let one: [f32; GAINS] = core::array::from_fn(|i| sum[w][0][a][i] + sum[w][1][b][i] + cost[36 + w][i]);
                let mut m = one;
                for g in 1..8 {
                    for i in 0..GAINS - 8 * g {
                        if one[i + 8 * g] < m[i] {
                            m[i] = one[i + 8 * g];
                            sub[w][i] = g as u8;
                        }
                    }
                }
                total.iter_mut().zip(&m).for_each(|(t, m)| *t += m);
            }
            if let Some((cost, at)) = below(&total[..gains], best.cost) {
                *best = Pick { cost, at, scale, pre: false, compress: k, sub: [0, 1, 2].map(|w| sub[w][at]) };
            }
        }
    }

    /// The best scalefactors for a configuration, written directly into `c`.
    fn choose_into<const COLS: usize>(&self, cost: &[[f32; COLS]], top: i32, p: &Pick, c: &mut Choice) {
        let shift = 2usize << p.scale;
        c.gain = (top + UNITY - p.at as i32) as u8;
        c.scale = p.scale;
        c.preflag = p.pre;
        c.compress = p.compress as u8;
        c.subblock = p.sub;
        let short = self.layout.block == Block::Short;
        let (split, n) = if short { (18, 36) } else { (11, 21) };
        let more = |b: usize| match (short, p.pre) {
            (true, _) => 8 * p.sub[b % 3] as usize,
            (_, true) => PRETAB[b] as usize * shift,
            _ => 0,
        };
        let width = |b: usize| SLEN[p.compress][(b >= split) as usize] as usize;
        for (b, out) in c.sf[..n].iter_mut().enumerate() {
            *out = Self::best_sf(&cost[b][p.at + more(b)..], shift, width(b));
        }
        c.sf[n..].fill(0);
    }

    #[inline(always)]
    fn exponent(&self, c: &Choice, b: usize) -> i32 {
        self.exponent_sf(c, &c.sf, b)
    }

    #[inline(always)]
    fn exponent_sf(&self, c: &Choice, sf: &[u8; 39], b: usize) -> i32 {
        let shift = 2 << c.scale;
        let base = c.gain as i32 - UNITY;
        if self.layout.block == Block::Short {
            base - 8 * c.subblock[b % 3] as i32 - shift * sf[b] as i32
        } else {
            base - shift * (sf[b] as i32 + if c.preflag { PRETAB[b] as i32 } else { 0 })
        }
    }

    /// Quantize for real, count the bits, and measure the noise (fuses quantization + noise accumulation).
    fn finish(
        &self,
        c: &mut Choice,
        price: f32,
        full: bool,
        band_state: &mut [(f32, f32); 39],
        d_band: &mut [f32; 39],
    ) {
        let up = self.tables.shape.up;
        let pow43 = &self.tables.pow43;
        let nbands = self.layout.nbands;
        let mut band_step = [0f32; 39];
        let mut band_max = [0u16; 39];
        let mut most = 0u32;
        for b in 0..nbands {
            let exp = self.exponent(c, b);
            let start = self.layout.edges[b];
            let end = self.layout.edges[b + 1];
            if exp >= self.curves[b].zero || self.energy[b] == 0.0 {
                c.ix[start..end].fill(0);
                band_step[b] = 0.0;
                band_state[b] = (self.energy[b], 0.0);
                continue;
            }
            let e = (exp + 256).max(0) as usize;
            let inv = self.tables.inverse[e];
            let step = self.tables.step[e];
            band_step[b] = step;
            let (mut n0, mut n1) = (0f32, 0f32);
            let (mut l0, mut l1) = (0f32, 0f32);
            let mut bmax = 0u16;
            let ix_slice = &mut c.ix[start..end];
            let r_slice = &self.root[start..end];
            let ax_slice = &self.abs_x[start..end];
            for ((q, r), ax) in ix_slice.chunks_exact_mut(2).zip(r_slice.chunks_exact(2)).zip(ax_slice.chunks_exact(2)) {
                let (v0, v1) = ((r[0] * inv + up) as u32, (r[1] * inv + up) as u32);
                most = most.max(v0).max(v1);
                let q0 = v0.min(MAX_VALUE as u32) as u16;
                let q1 = v1.min(MAX_VALUE as u32) as u16;
                q[0] = q0;
                q[1] = q1;
                bmax = bmax.max(q0).max(q1);
                let y0 = pow43[q0 as usize & (POWERS - 1)] * step;
                let y1 = pow43[q1 as usize & (POWERS - 1)] * step;
                let e0 = ax[0] - y0;
                let e1 = ax[1] - y1;
                n0 += e0 * e0;
                n1 += e1 * e1;
                l0 += y0 * y0;
                l1 += y1 * y1;
            }
            band_max[b] = bmax;
            band_state[b] = (n0 + n1, l0 + l1);
        }
        self.finish_from_quantized(c, price, full, band_state, &band_step, &band_max, d_band);
        if most > MAX_VALUE as u32 {
            // a step too small for the largest line: never a choice, as the values were cut to fit
            c.distortion = f32::INFINITY;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_from_quantized(
        &self,
        c: &mut Choice,
        price: f32,
        full: bool,
        band_state: &mut [(f32, f32); 39],
        band_step: &[f32; 39],
        band_max: &[u16; 39],
        d_band: &mut [f32; 39],
    ) {
        let nbands = self.layout.nbands;
        let (mut steps, mut maxima) = (*band_step, *band_max);
        if self.tables.shape.lift > 0.0 {
            self.lift(c, price, band_state, &mut steps, &mut maxima);
        }
        let (band_step, band_max) = (&steps, &maxima);
        let mut plan = huffman::plan(&self.tables.packed, &c.ix, self.layout.long_edges);
        let mut d = 0.0f32;
        for (b, &(n, left)) in band_state[..nbands].iter().enumerate() {
            let db = self.distortion(b, n, left);
            d_band[b] = db;
            d += db;
        }
        if full && (plan.big_values > 0 || plan.quads > 0) {
            let mut state2 = *band_state;
            let mut undo: [(u16, u16); 64] = [(0, 0); 64];
            let mut undo_overflow: Vec<(u16, u16)> = Vec::new();
            let mut n_undo = 0usize;
            let (saved, replan, changed_mask) = self.trim_fused(
                price,
                &plan,
                band_step,
                band_max,
                &mut state2,
                &mut c.ix,
                &mut undo,
                &mut n_undo,
                &mut undo_overflow,
            );
            if saved != 0 {
                let plan2 = if replan {
                    huffman::plan(&self.tables.packed, &c.ix, self.layout.long_edges)
                } else {
                    Coding { bits: (plan.bits as isize - saved) as usize, ..plan }
                };
                let mut d_delta = 0.0f32;
                let mut new_d = *d_band;
                let mut m = changed_mask;
                while m != 0 {
                    let b = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let db = self.distortion(b, state2[b].0, state2[b].1);
                    new_d[b] = db;
                    d_delta += db - d_band[b];
                }
                if d_delta + price * (plan2.bits as f32 - plan.bits as f32) < 0.0 {
                    plan = plan2;
                    d += d_delta;
                    *band_state = state2;
                    *d_band = new_d;
                } else {
                    for &(idx, old) in undo_overflow.iter().rev() {
                        c.ix[idx as usize] = old;
                    }
                    for &(idx, old) in undo[..n_undo].iter().rev() {
                        c.ix[idx as usize] = old;
                    }
                }
            }
        }
        if full && plan.quads > 0 && self.tables.shape.lift > 0.0 {
            d += self.lift_end(c, price, &mut plan, band_state, d_band);
        }
        c.coding = plan;
        c.bits = c.coding.bits + self.scalefactor_bits(c);
        c.distortion = if c.bits <= MAX_BITS { d } else { f32::INFINITY };
    }

    /// The same as `lift_band` once the tables are known, within the quads that are in use. Returns the change of
    /// the distortion.
    fn lift_end(&self, c: &mut Choice, price: f32, plan: &mut Coding, state: &mut [(f32, f32); 39], d_band: &mut [f32; 39]) -> f32 {
        let shape = &self.tables.shape;
        let big = plan.big_values * 2;
        let limit = big + 4 * plan.quads;
        let len = &QUAD_LEN[plan.quad_table as usize];
        let mut change = 0.0;
        for b in 0..self.layout.nbands {
            let (start, end) = (self.layout.edges[b], self.layout.edges[b + 1]);
            let (lo, hi) = (start.max(big), end.min(limit));
            let e = self.energy[b];
            if lo >= hi || !self.airy[b] || c.ix[start..lo].iter().any(|&q| q > 1) {
                continue;
            }
            let step = self.tables.step[(self.exponent(c, b) + 256).clamp(0, 511) as usize];
            let (full, one, least) = (shape.lift * e, step * step, shape.lift_least * step);
            let (mut n, mut left) = state[b];
            if left + 0.5 * one > full {
                continue;
            }
            let mut order = [0u64; 192];
            let mut count = 0;
            for i in lo..hi {
                let x = self.abs_x[i];
                if c.ix[i] == 0 && x >= least {
                    order[count] = ((!x.to_bits()) as u64) << 16 | i as u64;
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let order = &mut order[..count];
            order.sort_unstable();
            let was = d_band[b];
            let mut d = was;
            // a smaller line adds more noise: after a refusal it must cost fewer bits to be taken
            let mut refused = i32::MAX;
            for &key in order.iter() {
                let i = (key & 0xffff) as usize;
                if left + 0.5 * one > full || refused <= 1 {
                    break;
                }
                let q = big + (i - big) / 4 * 4;
                let v = (c.ix[q] << 3 | c.ix[q + 1] << 2 | c.ix[q + 2] << 1 | c.ix[q + 3]) as usize;
                let bits = len[v | 8 >> (i - q)] as i32 + 1 - len[v] as i32;
                if bits >= refused {
                    continue;
                }
                let x = self.abs_x[i];
                let n2 = (n + (step - x) * (step - x) - x * x).max(0.0);
                let d2 = self.distortion(b, n2, left + one);
                if d2 - d + price * bits as f32 >= 0.0 {
                    refused = bits;
                    continue;
                }
                c.ix[i] = 1;
                plan.bits = (plan.bits as i32 + bits) as usize;
                (n, left, d, refused) = (n2, left + one, d2, i32::MAX);
            }
            if d != was {
                state[b] = (n, left);
                d_band[b] = d;
                change += d - was;
            }
        }
        change
    }

    /// Diffuse bands of zeros and ones that are too quiet get ones for some zeros; see `lift_band`.
    fn lift(&self, c: &mut Choice, price: f32, state: &mut [(f32, f32); 39], steps: &mut [f32; 39], maxima: &mut [u16; 39]) {
        for b in 0..self.layout.nbands {
            if !self.airy[b] || maxima[b] > 1 {
                continue;
            }
            let step = self.tables.step[(self.exponent(c, b) + 256).clamp(0, 511) as usize];
            // No line that is 0 here reaches half a step, so a one adds noise: it must pay by the energy alone.
            let w = &self.weight[b];
            let lost = (1.0 - state[b].1 * w.energy).max(0.0);
            let less = (lost - step * step * w.energy).max(0.0);
            if w.scale * w.loss * (lost * lost - less * less) <= price {
                continue;
            }
            let (start, end) = (self.layout.edges[b], self.layout.edges[b + 1]);
            if let Some(lifted) = self.lift_band(b, step, &mut c.ix[start..end], state[b], price) {
                state[b] = lifted;
                steps[b] = step;
                maxima[b] = 1;
            }
        }
    }

    /// Turns zeros of a band of zeros and ones into ones, the largest lines first, as long as distortion + price * bits
    /// falls and the energy stays below a part of the original. The bits are those of quads from the start of the band,
    /// in the better table. Returns the new noise and energy if anything changed.
    fn lift_band(&self, b: usize, step: f32, ix: &mut [u16], (mut n, mut left): (f32, f32), price: f32) -> Option<(f32, f32)> {
        let shape = &self.tables.shape;
        let full = shape.lift * self.energy[b];
        let one = step * step;
        if left + 0.5 * one > full {
            return None;
        }
        let abs_x = &self.abs_x[self.layout.edges[b]..self.layout.edges[b + 1]];
        let least = shape.lift_least * step;
        let mut order = [0u64; 192];
        let mut count = 0;
        let mut largest = 0f32;
        for (i, (&q, &x)) in ix.iter().zip(abs_x).enumerate() {
            if q == 0 && x >= least {
                order[count] = ((!x.to_bits()) as u64) << 16 | i as u64;
                count += 1;
                largest = largest.max(x);
            }
        }
        if count == 0 {
            return None;
        }
        let mut d = self.distortion(b, n, left);
        // if the largest line is not worth one bit, none is worth anything
        let best = self.distortion(b, (n + (step - largest) * (step - largest) - largest * largest).max(0.0), left + one);
        if best - d + price >= 0.0 {
            return None;
        }
        let order = &mut order[..count];
        order.sort_unstable();
        let quad = |ix: &[u16], i: usize| {
            let q = i & !3;
            (q, ix[q..(q + 4).min(ix.len())].iter().enumerate().fold(0usize, |v, (k, &x)| v | (x as usize) << (3 - k)))
        };
        // bits of the band in both quad tables
        let (mut a, mut plain) = (0i32, 0i32);
        for q in (0..ix.len()).step_by(4) {
            let v = quad(ix, q).1;
            a += QUAD_LEN[0][v] as i32 + v.count_ones() as i32;
            plain += QUAD_LEN[1][v] as i32 + v.count_ones() as i32;
        }
        let mut any = false;
        // a smaller line adds more noise: after a refusal it must cost fewer bits to be taken
        let mut refused = i32::MAX;
        for &key in order.iter() {
            let i = (key & 0xffff) as usize;
            if left + 0.5 * one > full {
                break;
            }
            let (q, v) = quad(ix, i);
            let with = v | 8 >> (i - q);
            let a2 = a + QUAD_LEN[0][with] as i32 - QUAD_LEN[0][v] as i32 + 1;
            let bits = a2.min(plain + 1) - a.min(plain);
            if bits >= refused {
                continue;
            }
            let x = abs_x[i];
            let n2 = (n + (step - x) * (step - x) - x * x).max(0.0);
            let d2 = self.distortion(b, n2, left + one);
            if d2 - d + price * bits as f32 >= 0.0 {
                refused = bits;
                continue;
            }
            ix[i] = 1;
            (n, left, d, a, plain, any, refused) = (n2, left + one, d2, a2, plain + 1, true, i32::MAX);
        }
        any.then_some((n, left))
    }

    /// Lets the curve of a diffuse band know what `lift` will do at steps that leave zeros and ones. Without a price,
    /// a step takes part at the price at which the next finer step is worth its bits. Steps that are too coarse for
    /// the highest price in use are left out, as in `curve`.
    /// Returns `true` if any point `(d[k], r[k])` on `c` changed.
    fn lift_curve(&self, b: usize, c: &mut Curve, target: Option<f32>, highest: Option<f32>) -> bool {
        let shape = &self.tables.shape;
        if !self.airy[b] || c.first >= STEPS - 1 {
            return false;
        }
        let (start, end) = (self.layout.edges[b], self.layout.edges[b + 1]);
        let n = end - start;
        let (abs_x, root) = (&self.abs_x[start..end], &self.root[start..end]);
        let (mut peak_x, mut peak_root) = (0f32, 0f32);
        for (&x, &r) in abs_x.iter().zip(root) {
            peak_x = peak_x.max(x);
            peak_root = peak_root.max(r);
        }
        let ls = &self.tables.packed.len_sign[HUFF_BOOK[1] as usize];
        let mut best = target.map(|p| {
            let k = STEPS - 1 - (c.zero - c.best_e).clamp(0, STEPS as i32 - 1) as usize;
            c.d[k] + p * c.r[k]
        });
        let coarse = highest.or(target).map_or(f32::MAX, |p| 24.0 * p * n as f32);
        let full = shape.lift * self.energy[b];
        // Pre-sort band lines by descending |x| lazily at most once across all steps `k`.
        let mut sorted_all = [0u64; 192];
        let mut have_sorted = false;
        let mut modified = false;
        for k in (c.first..STEPS - 1).rev() {
            let e = c.zero - (STEPS - 1 - k) as i32;
            if e < -UNITY {
                break;
            }
            let (step, inv) = (self.tables.step[(e + 256) as usize], self.tables.inverse[(e + 256) as usize]);
            let peak_q = peak_root * inv + shape.round;
            if peak_q >= 2.0 {
                break;
            }
            if c.d[k] > coarse {
                continue;
            }
            let price = match target {
                Some(p) => p,
                None if k > c.first && c.r[k - 1] > c.r[k] => ((c.d[k] - c.d[k - 1]) / (c.r[k - 1] - c.r[k])).max(0.0),
                None => continue,
            };
            // what the first one can gain at most, before any work: no line that is 0 reaches half a step
            let w = &self.weight[b];
            let one = step * step;
            let less = (1.0 - one * w.energy).max(0.0);
            if w.scale * w.loss * (1.0 - less * less) <= price {
                continue;
            }
            let least = shape.lift_least * step;
            let all_zero = peak_q < 1.0;
            let (mut noise, mut left, largest) = if all_zero {
                (self.energy[b], 0.0, peak_x)
            } else {
                let mut ones = 0u32;
                let mut sum_x_ones = 0f32;
                let mut largest = 0f32;
                for (&r, &x) in root.iter().zip(abs_x) {
                    let is_one = r * inv + shape.round >= 1.0;
                    ones += is_one as u32;
                    sum_x_ones += if is_one { x } else { 0.0 };
                    let cand = if is_one { 0.0 } else { x };
                    largest = if cand > largest { cand } else { largest };
                }
                let left = ones as f32 * one;
                if left + 0.5 * one > full {
                    break;
                }
                let noise = (self.energy[b] + left - 2.0 * step * sum_x_ones).max(0.0);
                (noise, left, largest)
            };
            if all_zero && 0.5 * one > full {
                break;
            }
            if largest < least {
                continue;
            }
            let mut d = self.distortion(b, noise, left);
            let at_best = self.distortion(b, (noise + (step - largest) * (step - largest) - largest * largest).max(0.0), left + one);
            if at_best - d + price >= 0.0 {
                continue;
            }
            let mut ix = [0u16; 192];
            if !all_zero {
                noise = 0.0;
                left = 0.0;
                for ((q, &r), &x) in ix[..n].iter_mut().zip(root).zip(abs_x) {
                    let is_one = (r * inv + shape.round) as u16;
                    *q = is_one;
                    let y = is_one as f32 * step;
                    noise += (x - y) * (x - y);
                    left += y * y;
                }
                d = self.distortion(b, noise, left);
            }
            if !have_sorted {
                for (i, &x) in abs_x.iter().enumerate() {
                    sorted_all[i] = ((!x.to_bits()) as u64) << 16 | i as u64;
                }
                sorted_all[..n].sort_unstable();
                have_sorted = true;
            }
            let ix = &mut ix[..n];
            let quad = |ix: &[u16], i: usize| {
                let q = i & !3;
                (q, ix[q..(q + 4).min(ix.len())].iter().enumerate().fold(0usize, |v, (k, &x)| v | (x as usize) << (3 - k)))
            };
            let (mut a, mut plain) = if all_zero {
                let nq = n.div_ceil(4) as i32;
                (nq * QUAD_LEN[0][0] as i32, nq * QUAD_LEN[1][0] as i32)
            } else {
                let (mut a, mut plain) = (0i32, 0i32);
                for q in (0..n).step_by(4) {
                    let v = quad(ix, q).1;
                    a += QUAD_LEN[0][v] as i32 + v.count_ones() as i32;
                    plain += QUAD_LEN[1][v] as i32 + v.count_ones() as i32;
                }
                (a, plain)
            };
            let mut any = false;
            let mut refused = i32::MAX;
            for &key in &sorted_all[..n] {
                let i = (key & 0xffff) as usize;
                let x = abs_x[i];
                if x < least || left + 0.5 * one > full {
                    break;
                }
                if ix[i] != 0 {
                    continue;
                }
                let (q, v) = quad(ix, i);
                let with = v | 8 >> (i - q);
                let a2 = a + QUAD_LEN[0][with] as i32 - QUAD_LEN[0][v] as i32 + 1;
                let bits = a2.min(plain + 1) - a.min(plain);
                if bits >= refused {
                    continue;
                }
                let n2 = (noise + (step - x) * (step - x) - x * x).max(0.0);
                let d2 = self.distortion(b, n2, left + one);
                if d2 - d + price * bits as f32 >= 0.0 {
                    refused = bits;
                    continue;
                }
                ix[i] = 1;
                (noise, left, d, a, plain, any, refused) = (n2, left + one, d2, a2, plain + 1, true, i32::MAX);
            }
            if !any {
                continue;
            }
            let pairs: u32 = ix.chunks_exact(2).map(|p| ls[(p[0] as usize) << 4 | p[1] as usize] as u32).sum();
            let bits = if n % 4 == 0 {
                pairs.min(a.min(plain) as u32)
            } else {
                pairs
            } as f32;
            if d + price * bits < c.d[k] + price * c.r[k] {
                (c.d[k], c.r[k]) = (d, bits);
                modified = true;
                if best.is_some_and(|j| d + price * bits < j) {
                    best = Some(d + price * bits);
                    c.best_e = e;
                }
            }
        }
        modified
    }

    pub fn scalefactor_bits(&self, c: &Choice) -> usize {
        let [a, b] = SLEN[c.compress as usize].map(|x| x as usize);
        if self.layout.block == Block::Short {
            return 18 * (a + b);
        }
        11 * a + 10 * b
    }

    /// Slopes of the distortion of a band: per noise energy, and per energy that is left.
    #[inline(always)]
    fn slopes(&self, b: usize, (n, left): (f32, f32)) -> (f32, f32) {
        let w = &self.weight[b];
        let lost = 1.0 - left * w.energy;
        let lost = lost.max(0.0);
        let noise = w.scale * w.matter * w.noise * w.power * fast_exp2((w.power - 1.0) * fast_log2(n * w.noise));
        (noise, w.scale * w.loss * 2.0 * lost * w.energy)
    }

    #[allow(clippy::too_many_arguments)]
    fn trim_fused(
        &self,
        price: f32,
        plan: &Coding,
        band_step: &[f32; 39],
        band_max: &[u16; 39],
        band_state: &mut [(f32, f32); 39],
        ix: &mut [u16; LINES],
        undo: &mut [(u16, u16); 64],
        n_undo: &mut usize,
        undo_overflow: &mut Vec<(u16, u16)>,
    ) -> (isize, bool, u64) {
        let big = plan.big_values * 2;
        let limit = big + 4 * plan.quads;
        let cuts = self.cuts(plan);
        let pow43 = &self.tables.pow43;
        let packed = &self.tables.packed;
        let nbands = self.layout.nbands;
        let mut bits_saved = 0isize;
        let mut replan = false;
        let mut changed_mask = 0u64;
        #[inline(always)]
        fn exact_dist(w: &Weight, cur_n: f32, inv_n: f32, cur_nt: f32, dn: f32, new_left: f32) -> (f32, f32) {
            let n2 = (cur_n + dn).max(0.0);
            let nt = if w.power == 1.0 {
                w.scale * w.matter * (n2 * w.noise)
            } else if inv_n > 0.0 && dn.abs() <= 0.25 * cur_n {
                let u = dn * inv_n;
                let p = w.power;
                cur_nt * (1.0 + p * u * (1.0 + 0.5 * (p - 1.0) * u * (1.0 + (p - 2.0) * (1.0 / 3.0) * u)))
            } else {
                w.scale * w.matter * fast_exp2(w.power * fast_log2(n2 * w.noise))
            };
            let lost = if w.energy == 0.0 { 0.0 } else { (1.0 - new_left * w.energy).max(0.0) };
            (nt + w.scale * w.loss * (lost * lost), nt)
        }
        #[inline(always)]
        fn crosses_table_bound(v: u16) -> bool {
            if v < 16 { ((1u32 << v) & 0x015e) != 0 } else { ((v - 15) & (v - 16)) == 0 }
        }
        let mut push_undo = |idx: usize, old: u16| {
            if *n_undo < 64 {
                undo[*n_undo] = (idx as u16, old);
                *n_undo += 1;
            } else {
                undo_overflow.push((idx as u16, old));
            }
        };

        // Phase 1: big_values pairs, band-by-band (region table is constant within every band).
        if big > 0 {
            for band in 0..nbands {
                let start = self.layout.edges[band];
                if start >= big {
                    break;
                }
                let bm = band_max[band];
                if bm == 0 {
                    continue;
                }
                let reg = (start >= cuts[0]) as usize + (start >= cuts[1]) as usize;
                let t = plan.table[reg] as usize;
                if t == 0 {
                    continue;
                }
                let end = self.layout.edges[band + 1].min(big);
                let ls = &packed.len_sign[HUFF_BOOK[t] as usize];
                let lin = if t >= 16 { LINBITS[t] as u32 } else { 0 };
                let step = band_step[band];
                let mut state = band_state[band];
                let mut slope = self.slopes(band, state);
                let mut ref_n = state.0;
                let w = &self.weight[band];
                let exact = self.layout.band_lift[band];
                let part = |idx: usize, q: u16| {
                    let y = pow43[q as usize & (POWERS - 1)] * step;
                    let e = self.abs_x[idx] - y;
                    (e * e, y * y)
                };

                if !exact {
                    for i in (start..end).step_by(2) {
                        let (a, b) = (ix[i], ix[i + 1]);
                        if a | b == 0 || (a > 15 && b > 15) {
                            continue;
                        }
                        let (a1_15, b1_15) = (a.min(15) as usize, b.min(15) as usize);
                        let (ae1, be1) = ((a > 14) as u32, (b > 14) as u32);
                        let bits11 = ls[(a1_15 << 4) | b1_15] as u32 + lin * (ae1 + be1);
                        let (best_p, best_q, best_bits, best_pa, best_pb, pa1, pb1) = if a > 0 && b > 0 {
                            let (a0, b0) = (a - 1, b - 1);
                            let (a0_15, b0_15) = (a0.min(15) as usize, b0.min(15) as usize);
                            let (ae0, be0) = ((a0 > 14) as u32, (b0 > 14) as u32);
                            let bits00 = ls[(a0_15 << 4) | b0_15] as u32 + lin * (ae0 + be0);
                            let bits01 = ls[(a0_15 << 4) | b1_15] as u32 + lin * (ae0 + be1);
                            let bits10 = ls[(a1_15 << 4) | b0_15] as u32 + lin * (ae1 + be0);
                            if bits00 >= bits11 && bits01 >= bits11 && bits10 >= bits11 {
                                continue;
                            }
                            let pa1 = part(i, a);
                            let pb1 = part(i + 1, b);
                            let pa0 = part(i, a0);
                            let pb0 = part(i + 1, b0);
                            let ca1 = pa1.0 * slope.0 - pa1.1 * slope.1;
                            let cb1 = pb1.0 * slope.0 - pb1.1 * slope.1;
                            let ca0 = pa0.0 * slope.0 - pa0.1 * slope.1;
                            let cb0 = pb0.0 * slope.0 - pb0.1 * slope.1;
                            let j00 = ca0 + cb0 + price * bits00 as f32;
                            let j01 = ca0 + cb1 + price * bits01 as f32;
                            let j10 = ca1 + cb0 + price * bits10 as f32;
                            let j11 = ca1 + cb1 + price * bits11 as f32;
                            let mut bj = j00;
                            let mut res = (a0, b0, bits00, pa0, pb0, pa1, pb1);
                            if j01 < bj { bj = j01; res = (a0, b, bits01, pa0, pb1, pa1, pb1); }
                            if j10 < bj { bj = j10; res = (a, b0, bits10, pa1, pb0, pa1, pb1); }
                            if j11 < bj { res = (a, b, bits11, pa1, pb1, pa1, pb1); }
                            res
                        } else if a > 0 {
                            let a0 = a - 1;
                            let bits0 = ls[(a0.min(15) as usize) << 4] as u32 + lin * (a0 > 14) as u32;
                            if bits0 >= bits11 {
                                continue;
                            }
                            let pa1 = part(i, a);
                            let pa0 = part(i, a0);
                            let ca1 = pa1.0 * slope.0 - pa1.1 * slope.1;
                            let ca0 = pa0.0 * slope.0 - pa0.1 * slope.1;
                            if ca1 + price * (bits11 as f32) < ca0 + price * (bits0 as f32) {
                                continue;
                            }
                            (a0, 0, bits0, pa0, (0.0, 0.0), pa1, (0.0, 0.0))
                        } else {
                            let b0 = b - 1;
                            let bits0 = ls[b0.min(15) as usize] as u32 + lin * (b0 > 14) as u32;
                            if bits0 >= bits11 {
                                continue;
                            }
                            let pb1 = part(i + 1, b);
                            let pb0 = part(i + 1, b0);
                            let cb1 = pb1.0 * slope.0 - pb1.1 * slope.1;
                            let cb0 = pb0.0 * slope.0 - pb0.1 * slope.1;
                            if cb1 + price * (bits11 as f32) < cb0 + price * (bits0 as f32) {
                                continue;
                            }
                            (0, b0, bits0, (0.0, 0.0), pb0, (0.0, 0.0), pb1)
                        };
                        if (best_p, best_q) != (a, b) {
                            state = ((state.0 + best_pa.0 - pa1.0).max(0.0), state.1 + best_pa.1 - pa1.1);
                            state = ((state.0 + best_pb.0 - pb1.0).max(0.0), state.1 + best_pb.1 - pb1.1);
                            let lost = (1.0 - state.1 * w.energy).max(0.0);
                            slope.1 = w.scale * w.loss * 2.0 * lost * w.energy;
                            if w.power != 1.0 && (state.0 - ref_n).abs() > 0.05 * ref_n {
                                slope.0 = w.scale * w.matter * w.noise * w.power * fast_exp2((w.power - 1.0) * fast_log2(state.0 * w.noise));
                                ref_n = state.0;
                            }
                            bits_saved += bits11 as isize - best_bits as isize;
                            if (i + 2 >= big && best_p <= 1 && best_q <= 1)
                                || (a == bm && best_p < a && crosses_table_bound(a))
                                || (b == bm && best_q < b && crosses_table_bound(b))
                            {
                                replan = true;
                            }
                            if best_p != a {
                                push_undo(i, a);
                            }
                            if best_q != b {
                                push_undo(i + 1, b);
                            }
                            changed_mask |= 1u64 << band;
                            (ix[i], ix[i + 1]) = (best_p, best_q);
                        }
                    }
                } else {
                    let nv = state.0 * w.noise;
                    let mut cur_nt = w.scale * w.matter * if w.power == 1.0 { nv } else { fast_exp2(w.power * fast_log2(nv)) };
                    let lost0 = if w.energy == 0.0 { 0.0 } else { (1.0 - state.1 * w.energy).max(0.0) };
                    let mut cur_d = cur_nt + w.scale * w.loss * (lost0 * lost0);
                    let mut inv_n = if state.0 > 1e-20 { 1.0 / state.0 } else { 0.0 };
                    for i in (start..end).step_by(2) {
                        let (a, b) = (ix[i], ix[i + 1]);
                        if a | b == 0 || (a > 15 && b > 15) {
                            continue;
                        }
                        let (a1_15, b1_15) = (a.min(15) as usize, b.min(15) as usize);
                        let (ae1, be1) = ((a > 14) as u32, (b > 14) as u32);
                        let bits11 = ls[(a1_15 << 4) | b1_15] as u32 + lin * (ae1 + be1);
                        let mut next_cur_d = cur_d;
                        let mut next_cur_nt = cur_nt;
                        let (best_p, best_q, best_bits, best_pa, best_pb, pa1, pb1) = if a > 0 && b > 0 {
                            let (a0, b0) = (a - 1, b - 1);
                            let (a0_15, b0_15) = (a0.min(15) as usize, b0.min(15) as usize);
                            let (ae0, be0) = ((a0 > 14) as u32, (b0 > 14) as u32);
                            let bits00 = ls[(a0_15 << 4) | b0_15] as u32 + lin * (ae0 + be0);
                            let bits01 = ls[(a0_15 << 4) | b1_15] as u32 + lin * (ae0 + be1);
                            let bits10 = ls[(a1_15 << 4) | b0_15] as u32 + lin * (ae1 + be0);
                            if bits00 >= bits11 && bits01 >= bits11 && bits10 >= bits11 {
                                continue;
                            }
                            if a == 1 && b == 1 {
                                let (ax0, ax1) = (self.abs_x[i], self.abs_x[i + 1]);
                                let s2 = step * step;
                                let pa0 = (ax0 * ax0, 0.0);
                                let pb0 = (ax1 * ax1, 0.0);
                                let (ea1, eb1) = (ax0 - step, ax1 - step);
                                let pa1 = (ea1 * ea1, s2);
                                let pb1 = (eb1 * eb1, s2);
                                let dn_a = pa0.0 - pa1.0;
                                let dn_b = pb0.0 - pb1.0;
                                let (d00, nt00) = exact_dist(w, state.0, inv_n, cur_nt, dn_a + dn_b, state.1 - 2.0 * s2);
                                let (d01, nt01) = exact_dist(w, state.0, inv_n, cur_nt, dn_a, state.1 - s2);
                                let (d10, nt10) = exact_dist(w, state.0, inv_n, cur_nt, dn_b, state.1 - s2);
                                let j00 = d00 + price * bits00 as f32;
                                let j01 = d01 + price * bits01 as f32;
                                let j10 = d10 + price * bits10 as f32;
                                let j11 = cur_d + price * bits11 as f32;
                                let mut bj = j00;
                                let mut res = (0, 0, bits00, pa0, pb0, pa1, pb1);
                                next_cur_d = d00;
                                next_cur_nt = nt00;
                                if j01 < bj { bj = j01; res = (0, 1, bits01, pa0, pb1, pa1, pb1); next_cur_d = d01; next_cur_nt = nt01; }
                                if j10 < bj { bj = j10; res = (1, 0, bits10, pa1, pb0, pa1, pb1); next_cur_d = d10; next_cur_nt = nt10; }
                                if j11 < bj { res = (1, 1, bits11, pa1, pb1, pa1, pb1); next_cur_d = cur_d; next_cur_nt = cur_nt; }
                                res
                            } else {
                                let pa1 = part(i, a);
                                let pb1 = part(i + 1, b);
                                let pa0 = part(i, a0);
                                let pb0 = part(i + 1, b0);
                                let ca1 = pa1.0 * slope.0 - pa1.1 * slope.1;
                                let cb1 = pb1.0 * slope.0 - pb1.1 * slope.1;
                                let ca0 = pa0.0 * slope.0 - pa0.1 * slope.1;
                                let cb0 = pb0.0 * slope.0 - pb0.1 * slope.1;
                                let j00 = ca0 + cb0 + price * bits00 as f32;
                                let j01 = ca0 + cb1 + price * bits01 as f32;
                                let j10 = ca1 + cb0 + price * bits10 as f32;
                                let j11 = ca1 + cb1 + price * bits11 as f32;
                                let mut bj = j00;
                                let mut res = (a0, b0, bits00, pa0, pb0, pa1, pb1);
                                if j01 < bj { bj = j01; res = (a0, b, bits01, pa0, pb1, pa1, pb1); }
                                if j10 < bj { bj = j10; res = (a, b0, bits10, pa1, pb0, pa1, pb1); }
                                if j11 < bj { res = (a, b, bits11, pa1, pb1, pa1, pb1); }
                                res
                            }
                        } else if a > 0 {
                            let a0 = a - 1;
                            let bits0 = ls[(a0.min(15) as usize) << 4] as u32 + lin * (a0 > 14) as u32;
                            if bits0 >= bits11 {
                                continue;
                            }
                            let (pa1, pa0) = if a == 1 {
                                let ax = self.abs_x[i];
                                let ea = ax - step;
                                let pa1 = (ea * ea, step * step);
                                let pa0 = (ax * ax, 0.0);
                                let (d0, nt0) = exact_dist(w, state.0, inv_n, cur_nt, pa0.0 - pa1.0, state.1 - pa1.1);
                                if cur_d + price * (bits11 as f32) < d0 + price * (bits0 as f32) {
                                    continue;
                                }
                                next_cur_d = d0;
                                next_cur_nt = nt0;
                                (pa1, pa0)
                            } else {
                                let pa1 = part(i, a);
                                let pa0 = part(i, a0);
                                let ca1 = pa1.0 * slope.0 - pa1.1 * slope.1;
                                let ca0 = pa0.0 * slope.0 - pa0.1 * slope.1;
                                if ca1 + price * (bits11 as f32) < ca0 + price * (bits0 as f32) {
                                    continue;
                                }
                                (pa1, pa0)
                            };
                            (a0, 0, bits0, pa0, (0.0, 0.0), pa1, (0.0, 0.0))
                        } else {
                            let b0 = b - 1;
                            let bits0 = ls[b0.min(15) as usize] as u32 + lin * (b0 > 14) as u32;
                            if bits0 >= bits11 {
                                continue;
                            }
                            let (pb1, pb0) = if b == 1 {
                                let ax = self.abs_x[i + 1];
                                let eb = ax - step;
                                let pb1 = (eb * eb, step * step);
                                let pb0 = (ax * ax, 0.0);
                                let (d0, nt0) = exact_dist(w, state.0, inv_n, cur_nt, pb0.0 - pb1.0, state.1 - pb1.1);
                                if cur_d + price * (bits11 as f32) < d0 + price * (bits0 as f32) {
                                    continue;
                                }
                                next_cur_d = d0;
                                next_cur_nt = nt0;
                                (pb1, pb0)
                            } else {
                                let pb1 = part(i + 1, b);
                                let pb0 = part(i + 1, b0);
                                let cb1 = pb1.0 * slope.0 - pb1.1 * slope.1;
                                let cb0 = pb0.0 * slope.0 - pb0.1 * slope.1;
                                if cb1 + price * (bits11 as f32) < cb0 + price * (bits0 as f32) {
                                    continue;
                                }
                                (pb1, pb0)
                            };
                            (0, b0, bits0, (0.0, 0.0), pb0, (0.0, 0.0), pb1)
                        };
                        if (best_p, best_q) != (a, b) {
                            state = ((state.0 + best_pa.0 - pa1.0).max(0.0), state.1 + best_pa.1 - pa1.1);
                            state = ((state.0 + best_pb.0 - pb1.0).max(0.0), state.1 + best_pb.1 - pb1.1);
                            if a <= 1 && b <= 1 {
                                cur_d = next_cur_d;
                                cur_nt = next_cur_nt;
                            } else {
                                let nv = state.0 * w.noise;
                                cur_nt = w.scale * w.matter * if w.power == 1.0 { nv } else { fast_exp2(w.power * fast_log2(nv)) };
                                let lost = if w.energy == 0.0 { 0.0 } else { (1.0 - state.1 * w.energy).max(0.0) };
                                cur_d = cur_nt + w.scale * w.loss * (lost * lost);
                            }
                            inv_n = if state.0 > 1e-20 { 1.0 / state.0 } else { 0.0 };
                            let lost = (1.0 - state.1 * w.energy).max(0.0);
                            slope.1 = w.scale * w.loss * 2.0 * lost * w.energy;
                            if w.power != 1.0 && (state.0 - ref_n).abs() > 0.05 * ref_n {
                                slope.0 = w.scale * w.matter * w.noise * w.power * fast_exp2((w.power - 1.0) * fast_log2(state.0 * w.noise));
                                ref_n = state.0;
                            }
                            bits_saved += bits11 as isize - best_bits as isize;
                            if (i + 2 >= big && best_p <= 1 && best_q <= 1)
                                || (a == bm && best_p < a && crosses_table_bound(a))
                                || (b == bm && best_q < b && crosses_table_bound(b))
                            {
                                replan = true;
                            }
                            if best_p != a {
                                push_undo(i, a);
                            }
                            if best_q != b {
                                push_undo(i + 1, b);
                            }
                            changed_mask |= 1u64 << band;
                            (ix[i], ix[i + 1]) = (best_p, best_q);
                        }
                    }
                }
                band_state[band] = state;
            }
        }

        // Phase 2: count1 quads, band-by-band.
        if plan.quads > 0 {
            let len = &QUAD_LEN[plan.quad_table as usize];
            for band in 0..nbands {
                let end = self.layout.edges[band + 1];
                if end <= big {
                    continue;
                }
                let start = self.layout.edges[band];
                if start >= limit {
                    break;
                }
                if band_max[band] == 0 {
                    continue;
                }
                let lo = start.max(big);
                let hi = end.min(limit);
                let step = band_step[band];
                let s2 = step * step;
                let mut state = band_state[band];
                let w = &self.weight[band];
                let exact = self.layout.band_lift[band];
                if exact {
                    let nv = state.0 * w.noise;
                    let mut cur_nt = w.scale * w.matter * if w.power == 1.0 { nv } else { fast_exp2(w.power * fast_log2(nv)) };
                    let lost0 = if w.energy == 0.0 { 0.0 } else { (1.0 - state.1 * w.energy).max(0.0) };
                    let mut cur_d = cur_nt + w.scale * w.loss * (lost0 * lost0);
                    let mut inv_n = if state.0 > 1e-20 { 1.0 / state.0 } else { 0.0 };
                    for i in (lo..hi).step_by(2) {
                        if ix[i] | ix[i + 1] == 0 {
                            continue;
                        }
                        let q = i - (i - big) % 4;
                        let mut v = (ix[q] * 8 + ix[q + 1] * 4 + ix[q + 2] * 2 + ix[q + 3]) as usize;
                        for k in i..i + 2 {
                            if ix[k] == 1 {
                                let without = v & !(8 >> (k - q));
                                let saved_bits = len[v] as isize + 1 - len[without] as isize;
                                let ax = self.abs_x[k];
                                let e1 = ax - step;
                                let dn = ax * ax - e1 * e1;
                                let new_l = state.1 - s2;
                                let (d_without, nt_without) = exact_dist(w, state.0, inv_n, cur_nt, dn, new_l);
                                if d_without - cur_d < price * saved_bits as f32 {
                                    state = ((state.0 + dn).max(0.0), new_l);
                                    cur_d = d_without;
                                    cur_nt = nt_without;
                                    inv_n = if state.0 > 1e-20 { 1.0 / state.0 } else { 0.0 };
                                    push_undo(k, 1);
                                    ix[k] = 0;
                                    v = without;
                                    bits_saved += saved_bits;
                                    changed_mask |= 1u64 << band;
                                    if q + 4 >= limit && without == 0 {
                                        replan = true;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    let mut slope = self.slopes(band, state);
                    let mut ref_n = state.0;
                    for i in (lo..hi).step_by(2) {
                        if ix[i] | ix[i + 1] == 0 {
                            continue;
                        }
                        let q = i - (i - big) % 4;
                        let mut v = (ix[q] * 8 + ix[q + 1] * 4 + ix[q + 2] * 2 + ix[q + 3]) as usize;
                        let mut any = false;
                        for k in i..i + 2 {
                            if ix[k] == 1 {
                                let without = v & !(8 >> (k - q));
                                let saved_bits = len[v] as isize + 1 - len[without] as isize;
                                let ax = self.abs_x[k];
                                let e1 = ax - step;
                                let dn = ax * ax - e1 * e1;
                                if dn * slope.0 + s2 * slope.1 < price * saved_bits as f32 {
                                    state = ((state.0 + dn).max(0.0), state.1 - s2);
                                    push_undo(k, 1);
                                    ix[k] = 0;
                                    v = without;
                                    bits_saved += saved_bits;
                                    changed_mask |= 1u64 << band;
                                    any = true;
                                    if q + 4 >= limit && without == 0 {
                                        replan = true;
                                    }
                                }
                            }
                        }
                        if any {
                            let lost = (1.0 - state.1 * w.energy).max(0.0);
                            slope.1 = w.scale * w.loss * 2.0 * lost * w.energy;
                            if w.power != 1.0 && (state.0 - ref_n).abs() > 0.05 * ref_n {
                                slope.0 = w.scale * w.matter * w.noise * w.power * fast_exp2((w.power - 1.0) * fast_log2(state.0 * w.noise));
                                ref_n = state.0;
                            }
                        }
                    }
                }
                band_state[band] = state;
            }
        }
        (bits_saved, replan || bits_saved >= 48, changed_mask)
    }
}

/// In-flight GPU curve measurement + VBR/CBR batch handle; call `finish` with the same `granules` slice.
#[cfg(all(feature = "apple", target_vendor = "apple"))]
pub struct PendingMeasureBatch {
    pending: Option<crate::apple::PendingEval>,
    meta: Vec<(usize, usize, usize, usize, usize)>,
    vbr_gr_indices: Vec<(usize, f32)>,
    cbr_gr_indices: Vec<usize>,
    need_root_copy: Vec<bool>,
    target_prices: Vec<Option<f32>>,
    floor: f32,
    hi_price: Option<f32>,
    cbr_prices: Option<([f32; 42], usize)>,
}

#[cfg(all(feature = "apple", target_vendor = "apple"))]
fn estimate_curve_delta(c: &Curve, prices: &[f32], out: &mut [(f32, f32)], sign: f32) {
    if c.first == STEPS - 1 {
        let (sd, sr) = (sign * c.d[STEPS - 1], sign * c.r[STEPS - 1]);
        for o in out.iter_mut() {
            o.0 += sd;
            o.1 += sr;
        }
        return;
    }
    let mut hull = [(0f32, 0f32); STEPS + 1];
    let mut n = 0;
    for k in (c.first..STEPS).rev() {
        let p = (c.d[k], c.r[k]);
        if n > 0 && p.0 >= hull[n - 1].0 {
            continue;
        }
        while n > 0 && p.1 <= hull[n - 1].1 {
            n -= 1;
        }
        while n > 1 && {
            let (a, b) = (hull[n - 2], hull[n - 1]);
            (a.0 - b.0) * (p.1 - b.1) <= (b.0 - p.0) * (b.1 - a.1)
        } {
            n -= 1;
        }
        hull[n] = p;
        n += 1;
    }
    if n == 1 {
        let (sd, sr) = (sign * hull[0].0, sign * hull[0].1);
        for o in out.iter_mut() {
            o.0 += sd;
            o.1 += sr;
        }
        return;
    }
    let mut slopes = [0f32; STEPS];
    for j in 0..n - 1 {
        slopes[j] = (hull[j].0 - hull[j + 1].0) / (hull[j + 1].1 - hull[j].1);
    }
    let mut i = 0;
    let last = n - 1;
    for (&price, o) in prices.iter().zip(out.iter_mut()).rev() {
        while i < last && slopes[i] > price {
            i += 1;
        }
        o.0 += sign * hull[i].0;
        o.1 += sign * hull[i].1;
    }
}

#[cfg(all(feature = "apple", target_vendor = "apple"))]
impl PendingMeasureBatch {
    pub fn finish(self, granules: &mut [&mut Granule]) {
        let Some(pending) = self.pending else {
            return;
        };
        let PendingMeasureBatch {
            meta,
            vbr_gr_indices,
            cbr_gr_indices,
            need_root_copy,
            target_prices,
            floor,
            hi_price,
            cbr_prices,
            ..
        } = self;
        pending.wait_with(|rt, out_dr, vout, cest| {
            for (vi, &(gi, price)) in vbr_gr_indices.iter().enumerate() {
                granules[gi].prebaked = Some(alloc::boxed::Box::new(PrebakedVbr { price, out: vout[vi] }));
            }
            if let Some((ref prices, lowest)) = cbr_prices {
                let first_price = prices[lowest];
                for (ci, &gi) in cbr_gr_indices.iter().enumerate() {
                    let mut est = [(0f32, 0f32); 42];
                    let base = ci * 42 * 2;
                    for l in lowest..42 {
                        est[l] = (cest[base + l * 2], cest[base + l * 2 + 1]);
                    }
                    granules[gi].prebaked_est = Some(alloc::boxed::Box::new(PrebakedCbrEst { lowest, first_price, est }));
                }
            }
            for (gi, g) in granules.iter_mut().enumerate() {
                if need_root_copy[gi] {
                    g.root.copy_from_slice(&rt[gi * LINES..(gi + 1) * LINES]);
                }
            }
            for &(gi, b, hi, off, ns) in &meta {
                let g = &mut granules[gi];
                let tp = target_prices[gi];
                let c = &mut g.curves[b];
                let floor_n = floor * c.width;
                let mut last_valid = STEPS - 1;
                for s in 0..ns {
                    let d = out_dr[(off + s) * 2];
                    let r = out_dr[(off + s) * 2 + 1];
                    if d < 0.0 {
                        break;
                    }
                    let idx = hi - s;
                    c.d[idx] = d;
                    c.r[idx] = r;
                    c.first = idx;
                    last_valid = idx;
                    if tp.is_none() && d < floor_n {
                        break;
                    }
                }
                if last_valid < STEPS - 1 && hi < STEPS - 2 {
                    let span = (STEPS - 1 - hi) as f32;
                    let (mut dv, mut rv) = (c.d[hi], c.r[hi]);
                    let dr = (c.r[STEPS - 1] - rv) / span;
                    let mult = fast_exp2(fast_log2((c.d[STEPS - 1] / dv.max(1e-30)).max(1e-30)) / span);
                    for m in hi + 1..STEPS - 1 {
                        dv *= mult;
                        rv += dr;
                        c.d[m] = dv;
                        c.r[m] = rv;
                    }
                }
                if let Some(p) = tp {
                    let mut best_i = STEPS - 1;
                    let mut best_j = c.d[STEPS - 1] + p * c.r[STEPS - 1];
                    for k in c.first..STEPS - 1 {
                        let j = c.d[k] + p * c.r[k];
                        if j < best_j {
                            best_j = j;
                            best_i = k;
                        }
                    }
                    c.best_e = c.zero - (STEPS - 1 - best_i) as i32;
                    c.best_price = p;
                }
                if g.airy[b] {
                    let old_c = g.prebaked_est.is_some().then(|| g.curves[b].clone());
                    let mut curves = core::mem::take(&mut g.curves);
                    let changed = g.lift_curve(b, &mut curves[b], tp, hi_price);
                    if changed {
                        if let (Some(old_c), Some(ref mut pe), Some((ref prices, _))) = (old_c, &mut g.prebaked_est, &cbr_prices) {
                            let lo = pe.lowest;
                            estimate_curve_delta(&old_c, &prices[lo..], &mut pe.est[lo..], -1.0);
                            estimate_curve_delta(&curves[b], &prices[lo..], &mut pe.est[lo..], 1.0);
                            for o in &mut pe.est[lo..] {
                                o.0 = o.0.max(0.0);
                                o.1 = o.1.max(0.0);
                            }
                        }
                    }
                    g.curves = curves;
                }
            }
        });
    }
}

/// In-flight GPU polish batch handle; call `finish` with the same `items` slice to apply results.
#[cfg(all(feature = "apple", target_vendor = "apple"))]
pub struct PendingPolishBatch {
    pending: crate::apple::PendingPolish,
    long_idx: Vec<usize>,
}

#[cfg(all(feature = "apple", target_vendor = "apple"))]
impl PendingPolishBatch {
    pub fn finish(self, items: &mut [PolishItem<'_>]) {
        let long_idx = self.long_idx;
        self.pending.wait_with(|outs| {
            for (gi, &idx) in long_idx.iter().enumerate() {
                let o = &outs[gi];
                let mut m = o.changed_mask;
                if m == 0 {
                    continue;
                }
                let (g, ref mut c, price, _, ref mut db) = items[idx];
                let mut t = (*c).clone();
                let mut d_delta = 0.0f32;
                while m != 0 {
                    let b = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let start = g.layout.edges[b];
                    let end = g.layout.edges[b + 1];
                    t.ix[start..end].copy_from_slice(&o.ix[start..end]);
                    if b < 21 {
                        t.sf[b] = o.sf[b];
                    }
                    d_delta += o.d_band[b] - db[b];
                }
                t.coding = huffman::plan(&g.tables.packed, &t.ix, g.layout.long_edges);
                t.bits = t.coding.bits + g.scalefactor_bits(&t);
                let new_d = c.distortion + d_delta;
                t.distortion = if t.bits <= MAX_BITS { new_d } else { f32::INFINITY };
                if t.distortion + price * (t.bits as f32) < c.distortion + price * (c.bits as f32) {
                    **c = t;
                }
            }
        });
    }
}

/// A configuration of a granule before its scalefactors are chosen.
#[derive(Default)]
struct Pick {
    cost: f32,
    /// Steps of global gain below the coarsest useful one.
    at: usize,
    scale: u8,
    pre: bool,
    compress: usize,
    sub: [u8; 3],
}

/// The least element and its place, if it is below a limit.
fn below(x: &[f32], limit: f32) -> Option<(f32, usize)> {
    let mut m = [f32::MAX; 8];
    let c = x.chunks_exact(8);
    let rest = c.remainder().iter().copied().fold(f32::MAX, f32::min);
    for c in c {
        for i in 0..8 {
            m[i] = if c[i] < m[i] { c[i] } else { m[i] };
        }
    }
    let least = m.iter().copied().fold(rest, f32::min);
    (least < limit).then(|| (least, x.iter().position(|&v| v == least).unwrap_or(0)))
}

/// The least element of `a[i] + b[i]` and its place, if it is below `limit`.
#[inline]
fn below_sum(a: &[f32], b: &[f32], limit: f32) -> Option<(f32, usize)> {
    let mut m = [f32::MAX; 8];
    let (ca, cb) = (a.chunks_exact(8), b.chunks_exact(8));
    let mut rest = f32::MAX;
    for (&x, &y) in ca.remainder().iter().zip(cb.remainder()) {
        rest = rest.min(x + y);
    }
    for (x, y) in ca.zip(cb) {
        for i in 0..8 {
            let s = x[i] + y[i];
            m[i] = if s < m[i] { s } else { m[i] };
        }
    }
    let least = m.iter().copied().fold(rest, f32::min);
    if least < limit {
        for (i, (&x, &y)) in a.iter().zip(b).enumerate() {
            if x + y == least {
                return Some((least, i));
            }
        }
    }
    None
}

/// Simultaneous `least` for both `pre = false` (offset 0) and `pre = true` (offset `pre_off`), `top = 3`,
/// with compile-time constant `SHIFT` and tight buffer size `M` so LLVM emits NEON `fminnm.4s`.
#[inline]
fn least_dual_n_shift<const G: usize, const M: usize, const SHIFT: usize>(
    cost: &[f32],
    pre_off: usize,
    plain: &mut [[f32; G]; 4],
    pre: &mut [[f32; G]; 4],
) {
    let need = (G + pre_off + SHIFT * 7).min(M);
    let len = cost.len().min(need);
    let mut m = [0.0f32; M];
    m[..len].copy_from_slice(&cost[..len]);
    if len < need {
        m[len..need].fill(f32::MAX);
    }
    for n in 0..4 {
        if n > 0 {
            let by = SHIFT << (n - 1);
            let rest = (G + pre_off + SHIFT * (8 - (1 << n))).min(M - by);
            for i in 0..rest {
                let (a, b) = (m[i], m[i + by]);
                m[i] = if b < a { b } else { a };
            }
        }
        let sp = &mut plain[n];
        let sq = &mut pre[n];
        for i in 0..G {
            sp[i] += m[i];
            sq[i] += m[i + pre_off];
        }
    }
}

/// Adds to `sum[n][i]` the least of `cost[i + SHIFT * sf]` for sf below 2^n, for n up to `top`.
#[inline]
fn least_n_shift<const G: usize, const M: usize, const SHIFT: usize>(cost: &[f32], sum: &mut [[f32; G]; 5], top: usize) {
    let need = (G + SHIFT * ((1 << top) - 1)).min(M);
    let len = cost.len().min(need);
    let mut m = [0.0f32; M];
    m[..len].copy_from_slice(&cost[..len]);
    if len < need {
        m[len..need].fill(f32::MAX);
    }
    for (n, sum) in sum.iter_mut().enumerate().take(top + 1) {
        if n > 0 {
            let by = SHIFT << (n - 1);
            let rest = (G + SHIFT * ((1 << top) - (1 << n))).min(M - by);
            for i in 0..rest {
                let (a, b) = (m[i], m[i + by]);
                m[i] = if b < a { b } else { a };
            }
        }
        for i in 0..G {
            sum[i] += m[i];
        }
    }
}

fn least(cost: &[f32], shift: usize, sum: &mut [[f32; GAINS]; 5], top: usize) {
    if shift == 2 {
        least_n_shift::<GAINS, { GAINS + 64 }, 2>(cost, sum, top);
    } else {
        least_n_shift::<GAINS, { GAINS + 64 }, 4>(cost, sum, top);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_that_is_too_big_is_replaced_by_the_best_that_fits() {
        let tables = Arc::new(Tables::default());
        let layout = Arc::new(Layout::new(Block::Long, 0, &tables.shape));
        let mut seed = 1u32;
        let x: [f32; LINES] = core::array::from_fn(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as f32 / 65536.0 - 0.5
        });
        let mut g = Granule::new(x, &[1e-9; 22], &[1.0; 22], false, &layout, &tables);
        g.measure(0.0, None, None);
        assert!(g.search(1e-6, true).distortion.is_infinite());
        let c = g.fit(1e-6, true);
        assert!(c.distortion.is_finite() && c.bits <= MAX_BITS && c.bits > MAX_BITS * 3 / 4, "{} bits", c.bits);
    }

    #[test]
    fn no_step_is_too_small_for_the_largest_line() {
        let tables = Arc::new(Tables::default());
        let layout = Arc::new(Layout::new(Block::Long, 0, &tables.shape));
        // a loud pure tone near 1 kHz
        let mut x = [0f32; LINES];
        (x[45], x[46], x[47], x[48]) = (0.1, 1.0, -0.6, 0.05);
        let mut g = Granule::new(x, &[1e-12; 22], &[1.0; 22], false, &layout, &tables);
        g.measure(0.0, None, None);
        let b = (0..22).find(|&b| layout.edges[b + 1] > 46).unwrap();
        let peak = g.root[46];
        let value = |e: i32| (peak * tables.inverse[(e + 256) as usize] + tables.shape.up) as u32;
        let last = (-UNITY..0).rev().find(|&e| value(e - 1) > MAX_VALUE as u32).unwrap();
        let mut out = [0u16; 192];
        assert!(g.code_band(b, last, None, 1e-9, &mut out).0.is_finite());
        assert_eq!(g.code_band(b, last - 1, None, 1e-9, &mut out).0, f32::INFINITY);
        assert_eq!(g.code_band(b, last - 9, None, 1e-9, &mut out).0, f32::INFINITY);
        let finish = |gain: i32| {
            let mut c = Choice { gain: gain as u8, ..Default::default() };
            g.finish(&mut c, 1e-9, true, &mut [(0.0, 0.0); 39], &mut [0.0; 39]);
            c.distortion
        };
        assert!(finish(last + UNITY).is_finite());
        assert_eq!(finish(last + UNITY - 1), f32::INFINITY);
        // and the search goes around it
        for price in [1e-14, 1e-10] {
            let c = g.fit(price, true);
            assert!(c.distortion.is_finite() && g.exponent(&c, b) >= last);
        }
    }

    #[test]
    fn noise_in_the_treble_gets_ones_for_its_largest_lines_and_a_tone_none() {
        let tables = Arc::new(Tables::default());
        let layout = Arc::new(Layout::new(Block::Long, 0, &tables.shape));
        let (low, high) = (8, 18); // 1.4 and 9.9 kHz
        let mut seed = 5u32;
        let mut x = [0f32; LINES];
        for b in [low, high] {
            for v in &mut x[layout.edges[b]..layout.edges[b + 1]] {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *v = ((seed >> 16) as f32 / 65536.0 - 0.5) * 0.9;
            }
        }
        x[layout.edges[high + 1] + 5] = 0.45;
        let energy = |b: usize| x[layout.edges[b]..layout.edges[b + 1]].iter().map(|v| v * v).sum::<f32>();
        let allowed: [f32; 22] = core::array::from_fn(energy);
        let g = Granule::new(x, &allowed, &[1.0; 22], false, &layout, &tables);
        assert!(g.airy[high] && !g.airy[low] && !g.airy[high + 1]);
        // with a step of 1 every line rounds to 0
        let lines = &g.abs_x[layout.edges[high]..layout.edges[high + 1]];
        let mut ix = [0u16; 192];
        let ix = &mut ix[..lines.len()];
        let (noise, left) = g.lift_band(high, 1.0, ix, (g.energy[high], 0.0), 0.0).unwrap();
        let ones = ix.iter().filter(|&&q| q == 1).count();
        assert!(ones > 0 && ix.iter().all(|&q| q <= 1) && left == ones as f32);
        assert!(left > 0.5 * g.energy[high] && left <= tables.shape.lift * g.energy[high] + 0.5, "{left} of {}", g.energy[high]);
        let expected: f32 = lines.iter().zip(ix.iter()).map(|(&x, &q)| (x - q as f32) * (x - q as f32)).sum();
        assert!((noise - expected).abs() < 1e-3 * expected);
        let least = lines.iter().zip(ix.iter()).filter(|p| *p.1 == 1).map(|p| *p.0).fold(1.0, f32::min);
        assert!(least >= tables.shape.lift_least && lines.iter().zip(ix.iter()).all(|(&x, &q)| q == 1 || x <= least));
        // and at a price that no gain is worth, none
        assert!(g.lift_band(high, 1.0, &mut [0u16; 50][..lines.len()], (g.energy[high], 0.0), 1e9).is_none());
    }

    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    #[test]
    fn gpu_vbr_search_quant_matches_cpu() {
        let tables = Arc::new(Tables::new(177.0, 2, 44100.0, true));
        let layout = Arc::new(Layout::new(Block::Long, 0, &tables.shape));
        let mut seed = 777u32;
        let price = 0.006012f32;
        let mut cpu_grs: Vec<Granule> = (0..8)
            .map(|_| {
                let x: [f32; LINES] = core::array::from_fn(|i| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let v = (seed >> 16) as f32 / 65536.0 - 0.5;
                    v * 0.2 * math::exp(-0.008 * i as f64) as f32
                });
                Granule::new(x, &[1e-4; 22], &[1.0; 22], false, &layout, &tables)
            })
            .collect();
        let mut gpu_grs = cpu_grs.clone();
        let mut ptrs: Vec<&mut Granule> = gpu_grs.iter_mut().collect();
        let tps = alloc::vec![Some(price); ptrs.len()];
        assert!(Granule::measure_batch_gpu(&mut ptrs, 0.0, &tps, None, None));
        drop(ptrs);
        for (i, (cg, gg)) in cpu_grs.iter_mut().zip(&gpu_grs).enumerate() {
            cg.measure(0.0, Some(price), None);
            let cc = cg.fit(price, true);
            let gc = gg.fit(price, true);
            assert!(gc.distortion.is_finite(), "gr {i} non-finite");
            let cj = cc.distortion + price * cc.bits as f32;
            let gj = gc.distortion + price * gc.bits as f32;
            // GPU evaluates exact multi-book Huffman + stride-1 across 24 steps, so it matches or beats CPU J.
            assert!(
                gj <= cj * 1.02,
                "gr {i}: gpu J={gj} (gain={} sc={} pre={} cmp={} bits={} d={}) vs cpu J={cj} (gain={} sc={} pre={} cmp={} bits={} d={})",
                gc.gain, gc.scale, gc.preflag, gc.compress, gc.bits, gc.distortion,
                cc.gain, cc.scale, cc.preflag, cc.compress, cc.bits, cc.distortion,
            );
        }
    }

    #[cfg(all(feature = "apple", target_vendor = "apple"))]
    #[test]
    fn gpu_cbr_estimate_matches_cpu() {
        let tables = Arc::new(Tables::new(128.0, 2, 44100.0, false));
        let layout = Arc::new(Layout::new(Block::Long, 0, &tables.shape));
        let mut seed = 999u32;
        let mut prices = [0.0f32; 42];
        for (i, p) in prices.iter_mut().enumerate() {
            *p = tables.base * math::exp2(i as f64 * 0.5) as f32;
        }
        let lowest = 6usize;
        let floor = prices[lowest] * tables.shape.refine;
        let hi_price = Some(prices[(lowest + 14).min(40)]);
        let mut grs: Vec<Granule> = (0..8)
            .map(|_| {
                let x: [f32; LINES] = core::array::from_fn(|i| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let v = (seed >> 16) as f32 / 65536.0 - 0.5;
                    v * 0.25 * math::exp(-0.004 * i as f64) as f32
                });
                Granule::new(x, &[1e-4; 22], &[1.0; 22], false, &layout, &tables)
            })
            .collect();
        let mut ptrs: Vec<&mut Granule> = grs.iter_mut().collect();
        let tps = alloc::vec![None; ptrs.len()];
        assert!(Granule::measure_batch_gpu(&mut ptrs, floor, &tps, hi_price, Some((&prices, lowest))));
        drop(ptrs);
        for (gi, g) in grs.iter_mut().enumerate() {
            assert!(g.prebaked_est.is_some());
            let mut gpu_est = [(0f32, 0f32); 42];
            g.estimate(&prices[lowest..], &mut gpu_est[lowest..]);
            g.prebaked_est = None;
            let mut cpu_est = [(0f32, 0f32); 42];
            g.estimate(&prices[lowest..], &mut cpu_est[lowest..]);
            for l in lowest..42 {
                let (gd, gr) = gpu_est[l];
                let (cd, cr) = cpu_est[l];
                let rd = (gd - cd).abs() / cd.abs().max(1.0);
                let rr = (gr - cr).abs() / cr.abs().max(1.0);
                assert!(rd < 1e-3 && rr < 1e-3, "gr {gi} l {l}: gpu=({gd},{gr}) cpu=({cd},{cr})");
            }
        }
    }
}
