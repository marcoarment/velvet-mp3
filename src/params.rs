//! Tunable constants of the model and of the distortion measure.

macro_rules! params {
    ($(#[$about:meta])* $struct:ident from $variable:literal: $($(#[$doc:meta])* $name:ident = $value:expr;)*) => {
        $(#[$about])*
        #[derive(Clone, Debug)]
        pub struct $struct { $($(#[$doc])* pub $name: f32,)* }

        impl Default for $struct {
            fn default() -> Self {
                #[allow(unused_mut)]
                let mut p = $struct { $($name: $value,)* };
                #[cfg(feature = "tune")]
                for item in std::env::var($variable).unwrap_or_default().split(',').filter(|i| !i.is_empty()) {
                    let (name, value) = item.split_once('=').expect("name=value");
                    let value = value.parse().expect("number");
                    match name { $(stringify!($name) => p.$name = value,)* _ => panic!("{}: {name}", $variable) }
                }
                p
            }
        }
    };
}

params! {
    /// The model.
    Params from "PSY_PARAMS":

    /// Length of the Hann window of the long analysis, in samples.
    long_window = 1632.0;
    /// Signal-to-mask ratio of a tonal masker at 0 Bark, and its growth per Bark (dB).
    tone_offset = 20.0;
    tone_slope = -0.6038;
    /// Signal-to-mask ratio of a noise masker (dB).
    noise_offset = 3.859;
    /// Spectral flatness (dB below 0) at which a region starts to count as tonal, and at which it is fully tonal.
    flat_lo = 3.285;
    flat_hi = 18.41;
    /// Half width of the region over which flatness is measured (Bark).
    flat_width = 0.2;
    /// Spreading slopes towards higher and lower frequencies (dB per Bark).
    spread_up = 25.01;
    spread_down = 23.87;
    /// Exponent of the addition of maskers (1 adds powers).
    add_exp = 0.8022;
    /// How much of the gain of the spreading function is normalised away (0..1).
    spread_norm = 1.036;
    /// Strength of the reduction of long thresholds for quiet moments within the window, and its limit (dB).
    pre_strength = 0.2881;
    pre_limit = 14.29;
    /// Decay of forward masking between short windows 192 samples apart (dB).
    post_decay = 6.859;
    /// Decay of masking from one short window to the next, and back to the one before (dB).
    short_post = 8.0;
    short_pre = 14.0;
    /// The same as `pre_strength` for short windows, against the windows beside them.
    short_strength = 0.3;
    /// Exponent of the mean of threshold densities within a scalefactor band.
    band_exp = -0.9165;
    /// Rise of the high-passed envelope that counts as an attack (dB), and the lowest level it needs (dB re full scale).
    attack_rise = 13.86;
    attack_floor = -66.07;
    /// Ratio of the mean to the geometric mean of that envelope that counts as a series of pulses (dB).
    pulse = 10.0;
    /// Shift of the region whose attacks make a granule short (samples).
    attack_shift = 95.92;
    /// Binaural masking level difference at low frequencies (dB) and the frequency by which it has gone (Bark).
    bmld = 6.195;
    bmld_end = 11.44;
    /// Limit of the M and S thresholds relative to the smaller of those of L and R (dB).
    ms_cap = 2.319;
    /// The same for S alone, on top of `ms_cap`.
    side_cap = 0.4109;
    /// Trim of the S threshold below about 10 Bark and above about 18 Bark (dB).
    side_trim_lo = 0.001898;
    side_trim_hi = 1.318;
    /// Exponent applied to threshold / energy of each band: below 1, bands are treated more alike.
    smr_exp = 0.9493;
    /// Signal-to-mask ratio (dB) that `smr_exp` leaves unchanged.
    smr_pivot = 14.42;
    /// Loudness (dB) at and above which the threshold in quiet is nominal, slope below, release (dB per frame).
    quiet_level = -5.476;
    quiet_slope = 0.2493;
    quiet_release = 0.2017;
    /// Threshold trims in dB at 1, 5, 9, 11, 13, 15, 17, 19, 21 and 23 Bark.
    trim0 = -5.465;
    trim1 = -8.641;
    trim2 = -7.265;
    trim3 = -6.009;
    trim4 = -5.179;
    trim5 = -5.491;
    trim6 = -3.705;
    trim7 = -2.064;
    trim8 = -1.959;
    trim9 = 3.368;
    /// What a halving of the bitrate below 128 kbps in stereo adds (`low`), and a doubling above it (`high`), to
    /// `pre_strength`, `attack_rise`, `smr_exp`, both side trims, the trims up to 5 Bark, and those at 15 Bark and above.
    pre_low = 0.0;
    pre_high = 0.0;
    rise_low = 0.1098;
    rise_high = 0.0;
    smr_low = -0.002429;
    smr_high = 0.0;
    side_low = 0.453;
    side_high = -2.0;
    bass_low = -1.967;
    bass_high = 0.0;
    treble_low = -0.02193;
    treble_high = 0.1698;
}

params! {
    /// How distortion is measured, and how the quantizer searches.
    Shape from "ENC_PARAMS":

    /// Cost of a band whose energy is lost completely.
    loss = 2.824;
    /// How the cost of a loss falls with the bitrate: exponent of the bits per line.
    scarce = 0.7902;
    /// Exponent of the band width in the weight of a band; 0 counts all bands alike.
    width = 0.4807;
    /// Exponent of noise / allowed noise.
    power = 0.7052;
    /// Energy / allowed noise at which half of the cost of a loss applies.
    gate = 0.397;
    /// Level of the threshold in quiet (dB).
    hush = -3.86;
    /// Levels above the likely one for which both stereo modes are kept if their costs are close: part of the cost.
    decide = 0.0;
    /// Distortion per line, in prices of the finest level, that needs no finer step.
    refine = 0.5;
    /// Rounding of the values in the curves.
    round = 0.40;
    /// Rounding of the values before single ones are lowered.
    up = 0.405;
    /// Exponent of the energy of a band, relative to that of the time around it, in its weight.
    surge = 0.144;
    /// Frames over which that energy is averaged.
    span = 16.0;
    /// What a halving of the bitrate adds below the reference.
    power_low = 0.2351;
    width_low = 0.2625;
    hush_low = 1.022;
    surge_low = -0.004109;
    /// What a doubling of the bitrate adds above the reference.
    power_high = 0.05848;
    width_high = 0.02065;
    hush_high = -0.7025;
    surge_high = 0.04309;
    fade_high = 0.03;
    /// Exponent of the bits per line in `loss` above the reference.
    plenty = -0.3886;
    /// Price of a bit in VBR; 0 follows the quality.
    vbr = 0.0;
    /// Factor on the price for frames of short blocks: they need more than others for the same impression.
    vbr_short = 0.25;
    /// How fast the prices of the levels fall as the bits per line grow: exponent.
    ladder = 2.399;
    /// Lines above this frequency are dropped; 0 follows the bitrate.
    lowpass = 0.0;
    /// Factor on the curve of cutoff frequencies.
    pass = 1.004;
    /// What a halving of the bitrate adds to that factor.
    pass_low = 0.002486;
    /// How the cost of a loss changes from the lowest band to the highest: exponent of 2.
    loss_tilt = -0.003412;
    /// Exponent of 2 on the cost of a loss in the side channel.
    loss_side = -1.442;
    /// Exponent of 2 on the weight of noise in short blocks.
    brief = 0.8;
    /// Extra exponent of the surge in short blocks.
    surge_short = 0.2;
    /// Bits by which the curves may be wrong about a better scalefactor.
    spare_band = 12.0;
    /// How the exponent of the noise changes from the lowest band to the highest.
    power_tilt = 0.08822;
    /// Weight of noise that follows the share of the band in the loudness of its granule: exponent.
    mix = -0.03798;
    /// Exponent of the energy of a band, relative to the greatest in its granule, in the weight of its noise.
    fade = 0.01286;
    /// The same for the cost of a loss.
    loss_fade = -0.003356;
    /// Both stereo modes are coded in full if their expected costs differ by less than this part.
    both = 0.0;
    /// What a doubling of the bitrate above the reference adds to `up`.
    up_high = 0.03;
    /// Share of the energy of a diffuse band of zeros and ones up to which zeros may become ones; 0 leaves them.
    lift = 1.0;
    /// Least magnitude of a line that may become a one, as a part of the step.
    lift_least = 0.3;
    /// Frequency (Hz) from which bands may be lifted, and from which ones are removed only by the exact distortion.
    lift_from = 2500.0;
    /// Evenness of a band, (sum of magnitudes)^2 / (lines * energy), from which it counts as diffuse: 1 / lines for
    /// a single peak, 0.64 for noise.
    lift_even = 0.35;
}

impl Params {
    /// Adapt to a bitrate, given as doublings from the reference.
    pub fn at(mut self, doublings: f32) -> Self {
        let (low, high) = (-doublings.min(0.0), doublings.max(0.0));
        let by = |l: f32, h: f32| low * l + high * h;
        self.pre_strength = (self.pre_strength + by(self.pre_low, self.pre_high)).max(0.0);
        self.attack_rise = (self.attack_rise + by(self.rise_low, self.rise_high)).max(4.0);
        self.smr_exp = (self.smr_exp + by(self.smr_low, self.smr_high)).clamp(0.3, 1.6);
        let side = by(self.side_low, self.side_high);
        self.side_trim_lo += side;
        self.side_trim_hi += side;
        let bass = by(self.bass_low, self.bass_high);
        self.trim0 += bass;
        self.trim1 += bass;
        let treble = by(self.treble_low, self.treble_high);
        for t in [&mut self.trim5, &mut self.trim6, &mut self.trim7, &mut self.trim8, &mut self.trim9] {
            *t += treble;
        }
        self
    }
}
