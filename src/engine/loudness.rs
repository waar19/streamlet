//! Volumen percibido de la mezcla del directo (ITU-R BS.1770 / EBU R128).
//!
//! El pico dice si algo satura; la sonoridad (LUFS) dice cuánto se oye:
//! con ella se ve si el directo suena bajo o alto comparado con otros. Se
//! mide la sonoridad a corto plazo (ventana de 3 s), la que enseñan los
//! medidores de radio y streaming.

use std::collections::VecDeque;

/// Por debajo, silencio (la puerta absoluta de BS.1770).
const SILENCE_LUFS: f32 = -70.0;
/// Bloques de 100 ms: la ventana de 3 s son 30.
const BLOCK_MS: u32 = 100;
const SHORT_TERM_BLOCKS: usize = 30;

/// Biquad en forma directa II transpuesta.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 2]) -> Self {
        Self { b, a, z: [0.0; 2] }
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// Ponderación K a 48 kHz (los coeficientes de la norma): un realce de
/// agudos como el de la cabeza y un paso alto que ignora los graves.
fn k_weighting() -> [Biquad; 2] {
    [
        Biquad::new([1.535_124_859_586_97, -2.691_696_189_406_38, 1.198_392_810_852_85], [-1.690_659_293_182_41, 0.732_480_774_215_85]),
        Biquad::new([1.0, -2.0, 1.0], [-1.990_047_454_833_98, 0.990_072_250_366_21]),
    ]
}

pub struct Loudness {
    filters: [[Biquad; 2]; 2],
    block_len: usize,
    /// Suma de cuadrados ponderados del bloque en curso (por canal) y cuántas muestras lleva.
    current: [f64; 2],
    filled: usize,
    /// Potencia media (suma de canales) de los últimos bloques.
    blocks: VecDeque<f64>,
}

impl Default for Loudness {
    /// A 48 kHz, la frecuencia de la mezcla.
    fn default() -> Self {
        Self::new(48_000)
    }
}

impl Loudness {
    /// Para audio estéreo a 48 kHz (el de la mezcla).
    pub fn new(sample_rate: u32) -> Self {
        Self {
            filters: [k_weighting(), k_weighting()],
            block_len: (sample_rate * BLOCK_MS / 1000).max(1) as usize,
            current: [0.0; 2],
            filled: 0,
            blocks: VecDeque::with_capacity(SHORT_TERM_BLOCKS + 1),
        }
    }

    /// Muestras estéreo intercaladas (L, R, L, R…).
    pub fn push(&mut self, frames: &[[f32; 2]]) {
        for frame in frames {
            for (ch, sample) in frame.iter().enumerate() {
                let [shelf, high_pass] = &mut self.filters[ch];
                let y = high_pass.run(shelf.run(f64::from(*sample)));
                self.current[ch] += y * y;
            }
            self.filled += 1;
            if self.filled == self.block_len {
                let power = (self.current[0] + self.current[1]) / self.block_len as f64;
                if self.blocks.len() == SHORT_TERM_BLOCKS {
                    self.blocks.pop_front();
                }
                self.blocks.push_back(power);
                self.current = [0.0; 2];
                self.filled = 0;
            }
        }
    }

    /// Tras un corte (otro dispositivo, una pausa): se empieza de cero.
    pub fn reset(&mut self) {
        *self = Self { block_len: self.block_len, ..Self::new(48_000) };
    }

    /// Sonoridad de los últimos 3 s; `None` hasta tenerlos o si es silencio.
    pub fn short_term(&self) -> Option<f32> {
        if self.blocks.len() < SHORT_TERM_BLOCKS {
            return None;
        }
        let power = self.blocks.iter().sum::<f64>() / self.blocks.len() as f64;
        let lufs = (-0.691 + 10.0 * power.max(1e-12).log10()) as f32;
        (lufs > SILENCE_LUFS).then_some(lufs)
    }
}

/// Cómo suena el directo según su sonoridad a corto plazo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Quiet,
    Good,
    Loud,
}

/// Zona recomendada para directos: de −20 a −12 LUFS (alrededor de los −14
/// a −16 de las plataformas de vídeo).
pub fn verdict(lufs: f32) -> Verdict {
    match lufs {
        l if l < -20.0 => Verdict::Quiet,
        l if l > -12.0 => Verdict::Loud,
        _ => Verdict::Good,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amplitude: f32, secs: f32) -> Vec<[f32; 2]> {
        let n = (48_000.0 * secs) as usize;
        (0..n)
            .map(|i| {
                let s = amplitude * (2.0 * std::f32::consts::PI * freq * i as f32 / 48_000.0).sin();
                [s, s]
            })
            .collect()
    }

    /// La referencia de la norma: un tono de 1 kHz a −20 dBFS en los dos
    /// canales mide −20 LUFS (la ponderación K casi no toca 1 kHz).
    #[test]
    fn a_reference_tone_measures_its_level() {
        let mut meter = Loudness::new(48_000);
        meter.push(&sine(997.0, 0.1, 3.5));
        let lufs = meter.short_term().expect("3 s medidos");
        assert!((lufs + 20.0).abs() < 0.3, "{lufs}");
        assert_eq!(verdict(lufs), Verdict::Good);
    }

    /// Los graves cuentan menos que lo que oye el oído: 40 Hz al mismo pico
    /// mide bastante menos.
    #[test]
    fn low_bass_counts_less() {
        let mut meter = Loudness::new(48_000);
        meter.push(&sine(40.0, 0.1, 3.5));
        assert!(meter.short_term().unwrap() < -21.5);
    }

    #[test]
    fn it_needs_three_seconds_and_ignores_silence() {
        let mut meter = Loudness::new(48_000);
        meter.push(&sine(997.0, 0.1, 2.0));
        assert_eq!(meter.short_term(), None, "aún no hay 3 s");
        meter.push(&vec![[0.0, 0.0]; 48_000 * 4]);
        assert_eq!(meter.short_term(), None, "silencio");
        meter.push(&sine(997.0, 0.5, 3.5));
        assert!(meter.short_term().unwrap() > -10.0);
        meter.reset();
        assert_eq!(meter.short_term(), None);
    }

    #[test]
    fn the_verdict_marks_quiet_and_loud() {
        assert_eq!(verdict(-30.0), Verdict::Quiet);
        assert_eq!(verdict(-16.0), Verdict::Good);
        assert_eq!(verdict(-8.0), Verdict::Loud);
    }
}
