//! Quitar el fondo de la cámara sin croma en Linux y Windows: el modelo de
//! segmentación de personas de MediaPipe («selfie», 256×256) calcula en el
//! procesador, con tract, una máscara de la persona para cada frame nuevo, que
//! se suaviza en el tiempo donde la imagen está quieta. Sólo hay cálculo (y
//! consumo) mientras alguna fuente visible lo pide.

use super::capture::{FrameSlot, MaskedSlot};
use super::sys::{BufferPool, ColorMatrix, PixelBuffer};
use platform::cv::format;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tract_onnx::prelude::*;
use anyhow::bail;

/// MediaPipe Selfie Segmentation (Apache-2.0), en ONNX: entrada RGB 0..1 de
/// 256×256 (NCHW) y salida la probabilidad de persona en cada punto.
const MODEL: &[u8] = include_bytes!("../../../resources/models/selfie_segmentation.onnx");
/// Lado de la entrada del modelo y de la máscara.
const SIZE: usize = 256;

pub struct Segmenter {
    pub output: Arc<MaskedSlot>,
    /// Recorte rápido: el modelo sólo se ejecuta en uno de cada dos frames.
    pub fast: bool,
    stop: Arc<AtomicBool>,
}

impl Segmenter {
    /// `active`: si alguien usa los frames. Mientras no (ventana oculta y sin
    /// emisión ni grabación) no se calcula la máscara, que es lo caro.
    pub fn start(input: Arc<FrameSlot>, fast: bool, active: Arc<AtomicBool>) -> Self {
        let output = Arc::new(MaskedSlot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (out, flag) = (output.clone(), stop.clone());
        if let Err(e) = std::thread::Builder::new().name("midulive-segment".into()).spawn(move || run(input, out, flag, fast, active)) {
            log::warn!("No se pudo iniciar la segmentación: {e}");
        }
        Self { output, fast, stop }
    }
}

impl Drop for Segmenter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run(input: Arc<FrameSlot>, output: Arc<MaskedSlot>, stop: Arc<AtomicBool>, fast: bool, active: Arc<AtomicBool>) {
    let mut sampled = Sampled::default();
    let mut matte = Matte::default();
    let mut generation = 0u64;
    // Recorte rápido: la última máscara, que sirve también para el frame siguiente.
    let mut reuse: Option<PixelBuffer> = None;
    let mut warned = false;
    while !stop.load(Ordering::Relaxed) {
        let Some((frame, next)) = input.wait_newer(generation, Duration::from_millis(200)) else { continue };
        generation = next;
        if !active.load(Ordering::Relaxed) {
            reuse = None;
            continue;
        }
        if let Some(mask) = reuse.take() {
            output.publish(frame, mask);
            continue;
        }
        // Sin modelo (no debería pasar: va dentro de la app) la fuente se ve entera.
        let Some(model) = Model::shared() else { return };
        if !sample(&frame, &mut sampled) {
            continue;
        }
        if let Err(error) = model.person(&sampled.input, &mut matte.mask_now) {
            if !warned {
                warned = true;
                log::warn!("El modelo no pudo recortar el frame: {error:#}");
            }
            continue;
        }
        let Some(mask) = matte.update(&sampled.luma) else { continue };
        if fast {
            reuse = Some(mask.clone());
        }
        output.publish(frame, mask);
    }
}

/// El modelo listo para ejecutarse, compartido por todas las fuentes.
struct Model {
    plan: Arc<TypedSimplePlan>,
}

impl Model {
    /// Se prepara una vez (unas décimas de segundo) y lo usan todas las fuentes.
    fn shared() -> Option<&'static Model> {
        static MODEL_PLAN: OnceLock<Option<Model>> = OnceLock::new();
        MODEL_PLAN
            .get_or_init(|| {
                Model::load()
                    .inspect_err(|error| log::warn!("No se pudo cargar el modelo para quitar el fondo: {error:#}"))
                    .ok()
            })
            .as_ref()
    }

    fn load() -> TractResult<Model> {
        // Las formas intermedias del archivo fijan el lote a un símbolo que no
        // casa con 1: se deducen de la entrada.
        let plan = tract_onnx::onnx()
            .with_ignore_value_info(true)
            .with_ignore_output_shapes(true)
            .model_for_read(&mut &MODEL[..])?
            .with_input_fact(0, f32::fact([1, 3, SIZE, SIZE]).into())?
            .into_optimized()?
            .into_runnable()?;
        Ok(Model { plan })
    }

    /// Probabilidad de persona (0..255) de cada punto de la rejilla.
    fn person(&self, input: &[f32], mask: &mut Vec<u8>) -> TractResult<()> {
        let tensor = Tensor::from_shape(&[1, 3, SIZE, SIZE], input)?;
        let outputs = self.plan.run(tvec!(tensor.into()))?;
        let alphas = outputs[0].to_plain_array_view::<f32>()?;
        if alphas.len() != SIZE * SIZE {
            bail!("la máscara tiene {} puntos", alphas.len());
        }
        mask.clear();
        mask.extend(alphas.iter().map(|&a| (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
        Ok(())
    }
}

/// Suavizado temporal de la máscara, en la rejilla del modelo (256 KB).
#[derive(Default)]
struct Matte {
    /// Máscara suavizada (0..1).
    value: Vec<f32>,
    /// Luma del frame anterior.
    luma: Vec<u8>,
    /// Máscara del frame actual, tal como sale del modelo.
    mask_now: Vec<u8>,
    pool: Option<BufferPool>,
}

impl Matte {
    /// Suaviza `mask_now` con la luma del frame y la deja en un buffer de un canal.
    fn update(&mut self, luma: &[u8]) -> Option<PixelBuffer> {
        if self.mask_now.len() != SIZE * SIZE || luma.len() != SIZE * SIZE {
            return None;
        }
        if self.value.len() != SIZE * SIZE {
            // Primer frame: sin historia que suavizar.
            self.value = self.mask_now.iter().map(|&m| m as f32 / 255.0).collect();
            self.luma = luma.to_vec();
        } else {
            smooth(&mut self.value, &mut self.luma, &self.mask_now, luma);
        }
        if self.pool.is_none() {
            self.pool = BufferPool::new(SIZE as u32, SIZE as u32, format::GRAY8, ColorMatrix::Bt709);
        }
        let mut target = self.pool.as_ref()?.next_mut()?;
        {
            let mut lock = target.lock()?;
            let plane = lock.plane_mut(0)?;
            let stride = plane.stride;
            for (row, values) in self.value.as_chunks::<SIZE>().0.iter().enumerate() {
                let Some(out) = plane.data.get_mut(row * stride..row * stride + SIZE) else { break };
                for (o, v) in out.iter_mut().zip(values) {
                    *o = (v * 255.0 + 0.5) as u8;
                }
            }
        }
        Some(target.into_shared())
    }
}

/// Entrada del modelo y luma de un frame, en la rejilla de 256×256.
struct Sampled {
    /// RGB 0..1, un plano por color (NCHW).
    input: Vec<f32>,
    /// Luma 0..255 de cada punto (para el suavizado temporal).
    luma: Vec<u8>,
}

impl Default for Sampled {
    fn default() -> Self {
        Self { input: vec![0.0; 3 * SIZE * SIZE], luma: vec![0; SIZE * SIZE] }
    }
}

/// Reduce el frame (BGRA o NV12) a la rejilla del modelo. `false` si el formato
/// no se conoce o el frame es demasiado pequeño.
fn sample(frame: &PixelBuffer, out: &mut Sampled) -> bool {
    let (fw, fh) = (frame.width(), frame.height());
    if fw < 2 || fh < 2 {
        return false;
    }
    let Some(lock) = frame.lock_read() else { return false };
    let Some(plane) = lock.plane(0) else { return false };
    // Cada punto de la rejilla es la media de 2×2 píxeles (menos ruido y menos
    // dientes de sierra que tomar uno solo).
    let mut columns = [0usize; SIZE];
    for (x, c) in columns.iter_mut().enumerate() {
        *c = ((2 * x + 1) * fw / (2 * SIZE)).min(fw - 2);
    }
    let row_of = |y: usize| ((2 * y + 1) * fh / (2 * SIZE)).min(fh - 2);
    let (red, rest) = out.input.split_at_mut(SIZE * SIZE);
    let (green, blue) = rest.split_at_mut(SIZE * SIZE);
    let mut put = |i: usize, [r, g, b]: [f32; 3]| {
        let [r, g, b] = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)];
        (red[i], green[i], blue[i]) = (r, g, b);
        out.luma[i] = ((r * 77.0 + g * 150.0 + b * 29.0) * 255.0 / 256.0 + 0.5) as u8;
    };
    match frame.pixel_format() {
        format::BGRA => {
            if plane.stride < fw * 4 || plane.data.len() < (fh - 1) * plane.stride + fw * 4 {
                return false;
            }
            for y in 0..SIZE {
                let fy = row_of(y);
                let (top, bottom) = (plane.row(fy, fw * 4), plane.row(fy + 1, fw * 4));
                for (x, &fx) in columns.iter().enumerate() {
                    let (a, b) = (&top[fx * 4..fx * 4 + 8], &bottom[fx * 4..fx * 4 + 8]);
                    let channel = |c: usize| (a[c] as f32 + a[4 + c] as f32 + b[c] as f32 + b[4 + c] as f32) / (4.0 * 255.0);
                    put(y * SIZE + x, [channel(2), channel(1), channel(0)]);
                }
            }
            true
        }
        format::NV12_VIDEO | format::NV12_FULL => {
            let Some(chroma) = lock.plane(1) else { return false };
            let (cw, ch) = (fw.div_ceil(2), fh.div_ceil(2));
            if plane.stride < fw
                || plane.data.len() < (fh - 1) * plane.stride + fw
                || chroma.stride < cw * 2
                || chroma.data.len() < (ch - 1) * chroma.stride + cw * 2
            {
                return false;
            }
            let video = frame.pixel_format() == format::NV12_VIDEO;
            let (y_scale, y_offset, c_scale) = if video { (1.0 / 219.0, 16.0, 1.0 / 224.0) } else { (1.0 / 255.0, 0.0, 1.0 / 255.0) };
            // Coeficientes de R←Cr, G←Cb, G←Cr y B←Cb.
            let [rv, gu, gv, bu] = if frame.is_bt601() { [1.402, 0.344136, 0.714136, 1.772] } else { [1.5748, 0.187324, 0.468124, 1.8556] };
            for y in 0..SIZE {
                let fy = row_of(y);
                let (top, bottom) = (plane.row(fy, fw), plane.row(fy + 1, fw));
                let cbcr = chroma.row(fy / 2, cw * 2);
                for (x, &fx) in columns.iter().enumerate() {
                    let sum = top[fx] as f32 + top[fx + 1] as f32 + bottom[fx] as f32 + bottom[fx + 1] as f32;
                    let luma = (sum / 4.0 - y_offset) * y_scale;
                    let (cb, cr) = ((cbcr[fx / 2 * 2] as f32 - 128.0) * c_scale, (cbcr[fx / 2 * 2 + 1] as f32 - 128.0) * c_scale);
                    put(y * SIZE + x, [luma + rv * cr, luma - gu * cb - gv * cr, luma + bu * cb]);
                }
            }
            true
        }
        _ => false,
    }
}

/// Peso de la máscara nueva donde la imagen está quieta: el modelo duda frame a
/// frame en lo ambiguo (el micro, un objeto con cara) y eso se ve como parpadeo.
const STILL_WEIGHT: f32 = 0.2;
/// Diferencia de luma (0-255) que se considera ruido del sensor…
const LUMA_NOISE: f32 = 6.0;
/// …y a partir de la que es movimiento real: ahí manda la máscara nueva, sin estela.
const LUMA_MOTION: f32 = 30.0;

/// Mezcla la máscara nueva con la acumulada: mucho donde la imagen está quieta
/// (quita el parpadeo) y nada donde se mueve (sin estela).
fn smooth(value: &mut [f32], prev_luma: &mut [u8], mask: &[u8], luma: &[u8]) {
    for (((value, prev), &mask), &luma) in value.iter_mut().zip(prev_luma.iter_mut()).zip(mask).zip(luma) {
        let delta = luma.abs_diff(*prev) as f32;
        *prev = luma;
        let motion = ((delta - LUMA_NOISE) / (LUMA_MOTION - LUMA_NOISE)).clamp(0.0, 1.0);
        let weight = STILL_WEIGHT + (1.0 - STILL_WEIGHT) * motion;
        *value += (mask as f32 / 255.0 - *value) * weight;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Persona dibujada: pelo, cara con ojos, cejas, nariz y boca, cuello y
    /// torso, en una rejilla de 256×256. `None` es fondo.
    fn drawn_person(x: f32, y: f32) -> Option<[f32; 3]> {
        let (hx, hy) = (128.0, 100.0);
        let (dx, dy) = ((x - hx) / 34.0, (y - hy) / 44.0);
        let d = dx * dx + dy * dy;
        let skin = |shade: f32| [0.88 * shade, 0.68 * shade, 0.56 * shade];
        let hair = ((x - hx) / 40.0).powi(2) + ((y - hy + 8.0) / 50.0).powi(2) < 1.0 && (y < hy - 22.0 || (d >= 1.0 && y < hy + 10.0));
        if hair {
            return Some([0.12, 0.08, 0.06]);
        }
        if d < 1.0 {
            let shade = 1.0 - 0.25 * dx.abs() - 0.1 * dy.max(0.0);
            let eye = |ex: f32| ((x - ex) / 6.0).powi(2) + ((y - (hy - 6.0)) / 3.5).powi(2) < 1.0;
            if eye(hx - 13.0) || eye(hx + 13.0) {
                return Some([0.1, 0.08, 0.08]);
            }
            let brow = |ex: f32| (x - ex).abs() < 8.0 && (y - (hy - 15.0)).abs() < 1.5;
            if brow(hx - 13.0) || brow(hx + 13.0) {
                return Some([0.15, 0.1, 0.08]);
            }
            if (x - hx).abs() < 3.0 && y > hy - 2.0 && y < hy + 10.0 {
                return Some(skin(shade * 0.8));
            }
            if ((x - hx) / 11.0).powi(2) + ((y - (hy + 20.0)) / 3.0).powi(2) < 1.0 {
                return Some([0.6, 0.25, 0.25]);
            }
            return Some(skin(shade));
        }
        if y > hy + 36.0 && y < hy + 58.0 && (x - hx).abs() < 15.0 {
            return Some(skin(0.75));
        }
        let half = 30.0 + (y - (hy + 52.0)) * 2.0;
        if y >= hy + 52.0 && (x - hx).abs() < half.min(110.0) {
            return Some([0.25, 0.32, 0.55]);
        }
        None
    }

    /// La persona en un frame BGRA de `w`×`h` (estirada, como la ve el modelo).
    fn person_frame(w: usize, h: usize, background: [f32; 3]) -> PixelBuffer {
        let pool = BufferPool::new(w as u32, h as u32, format::BGRA, ColorMatrix::Bt709).unwrap();
        let mut frame = pool.next_mut().unwrap();
        {
            let mut lock = frame.lock().unwrap();
            let plane = lock.plane_mut(0).unwrap();
            for y in 0..h {
                for x in 0..w {
                    let (gx, gy) = ((x as f32 + 0.5) * SIZE as f32 / w as f32, (y as f32 + 0.5) * SIZE as f32 / h as f32);
                    let [r, g, b] = drawn_person(gx, gy).unwrap_or(background);
                    let px = &mut plane.data[y * plane.stride + x * 4..][..4];
                    px.copy_from_slice(&[(b * 255.0) as u8, (g * 255.0) as u8, (r * 255.0) as u8, 255]);
                }
            }
        }
        frame.into_shared()
    }

    /// Frame NV12 de un solo color (Y, Cb, Cr).
    fn nv12_frame(w: usize, h: usize, pixel_format: u32, matrix: ColorMatrix, ycbcr: [u8; 3]) -> PixelBuffer {
        let pool = BufferPool::new(w as u32, h as u32, pixel_format, matrix).unwrap();
        let mut frame = pool.next_mut().unwrap();
        {
            let mut lock = frame.lock().unwrap();
            lock.plane_mut(0).unwrap().data.fill(ycbcr[0]);
            for pair in lock.plane_mut(1).unwrap().data.as_chunks_mut::<2>().0 {
                *pair = [ycbcr[1], ycbcr[2]];
            }
        }
        frame.into_shared()
    }

    /// Media de la máscara (0..1) dentro y fuera de la persona dibujada.
    fn inside_outside(mask: &PixelBuffer) -> (f32, f32) {
        assert_eq!((mask.width(), mask.height(), mask.pixel_format()), (SIZE, SIZE, format::GRAY8));
        let lock = mask.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        let (mut inside, mut n_in, mut outside, mut n_out) = (0.0, 0, 0.0, 0);
        for y in 0..SIZE {
            let row = plane.row(y, SIZE);
            for (x, &v) in row.iter().enumerate() {
                if drawn_person(x as f32 + 0.5, y as f32 + 0.5).is_some() {
                    inside += v as f32 / 255.0;
                    n_in += 1;
                } else {
                    outside += v as f32 / 255.0;
                    n_out += 1;
                }
            }
        }
        (inside / n_in as f32, outside / n_out as f32)
    }

    #[test]
    fn bgra_frames_are_reduced_to_the_model_grid() {
        let frame = person_frame(640, 360, [0.0, 1.0, 0.0]);
        let mut sampled = Sampled::default();
        assert!(sample(&frame, &mut sampled));
        let at = |c: usize, x: usize, y: usize| sampled.input[c * SIZE * SIZE + y * SIZE + x];
        // Esquina: fondo verde puro.
        assert!((at(0, 2, 2) - 0.0).abs() < 0.02 && (at(1, 2, 2) - 1.0).abs() < 0.02 && at(2, 2, 2) < 0.02);
        // Camiseta azul abajo en el centro.
        let [r, g, b] = [at(0, 128, 240), at(1, 128, 240), at(2, 128, 240)];
        assert!((r - 0.25).abs() < 0.03 && (g - 0.32).abs() < 0.03 && (b - 0.55).abs() < 0.03, "{r} {g} {b}");
        // Luma del verde puro: ~150.
        assert!(sampled.luma[2 * SIZE + 2].abs_diff(150) <= 3, "{}", sampled.luma[2 * SIZE + 2]);
    }

    #[test]
    fn nv12_frames_give_the_same_colors_as_bgra() {
        let mut sampled = Sampled::default();
        let rgb = |s: &Sampled| [s.input[0], s.input[SIZE * SIZE], s.input[2 * SIZE * SIZE]];
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.03);
        // Blanco en rango de vídeo y en rango completo.
        assert!(sample(&nv12_frame(64, 36, format::NV12_VIDEO, ColorMatrix::Bt709, [235, 128, 128]), &mut sampled));
        assert!(close(rgb(&sampled), [1.0, 1.0, 1.0]), "{:?}", rgb(&sampled));
        assert!(sample(&nv12_frame(64, 36, format::NV12_FULL, ColorMatrix::Bt709, [0, 128, 128]), &mut sampled));
        assert!(close(rgb(&sampled), [0.0, 0.0, 0.0]), "{:?}", rgb(&sampled));
        // Rojo puro: BT.709 y BT.601 lo codifican distinto.
        assert!(sample(&nv12_frame(64, 36, format::NV12_VIDEO, ColorMatrix::Bt709, [63, 102, 240]), &mut sampled));
        assert!(close(rgb(&sampled), [1.0, 0.0, 0.0]), "709: {:?}", rgb(&sampled));
        assert!(sample(&nv12_frame(64, 36, format::NV12_VIDEO, ColorMatrix::Bt601, [81, 90, 240]), &mut sampled));
        assert!(close(rgb(&sampled), [1.0, 0.0, 0.0]), "601: {:?}", rgb(&sampled));
        // Formatos desconocidos o frames diminutos: nada.
        let gray = BufferPool::new(64, 36, format::GRAY8, ColorMatrix::Bt709).unwrap().next().unwrap();
        assert!(!sample(&gray, &mut sampled));
        assert!(!sample(&nv12_frame(1, 1, format::NV12_VIDEO, ColorMatrix::Bt709, [16, 128, 128]), &mut sampled));
    }

    /// Espera a la siguiente máscara publicada (como mucho `timeout`).
    fn next_mask(output: &MaskedSlot, after: u64, timeout: Duration) -> Option<(PixelBuffer, PixelBuffer, u64)> {
        let until = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < until {
            let generation = output.generation();
            if generation > after {
                let (frame, mask) = output.get()?;
                return Some((frame, mask, generation));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn a_drawn_person_is_cut_out_from_the_background() {
        for background in [[0.6, 0.6, 0.6], [0.9, 0.9, 0.85], [0.2, 0.25, 0.2]] {
            let slot = Arc::new(FrameSlot::default());
            let segmenter = Segmenter::start(slot.clone(), false, Arc::new(AtomicBool::new(true)));
            let frame = person_frame(640, 360, background);
            slot.publish(frame.clone());
            let (shown, mask, _) = next_mask(&segmenter.output, 0, Duration::from_secs(10)).expect("llega una máscara");
            assert_eq!(shown, frame, "la máscara va con su frame");
            let (inside, outside) = inside_outside(&mask);
            assert!(inside > 0.85 && outside < 0.1, "fondo {background:?}: dentro {inside:.2}, fuera {outside:.2}");
        }
    }

    #[test]
    fn nothing_is_computed_while_nobody_watches() {
        let slot = Arc::new(FrameSlot::default());
        let active = Arc::new(AtomicBool::new(false));
        let segmenter = Segmenter::start(slot.clone(), false, active.clone());
        slot.publish(person_frame(320, 180, [0.6, 0.6, 0.6]));
        assert!(next_mask(&segmenter.output, 0, Duration::from_millis(600)).is_none(), "sin nadie mirando no hay máscara");
        active.store(true, Ordering::Relaxed);
        slot.publish(person_frame(320, 180, [0.6, 0.6, 0.6]));
        assert!(next_mask(&segmenter.output, 0, Duration::from_secs(10)).is_some(), "al volver a mirar, sí");
    }

    #[test]
    fn fast_cutout_runs_the_model_on_every_other_frame() {
        let slot = Arc::new(FrameSlot::default());
        let segmenter = Segmenter::start(slot.clone(), true, Arc::new(AtomicBool::new(true)));
        let mut masks = Vec::new();
        let mut generation = 0;
        for _ in 0..6 {
            let frame = person_frame(160, 90, [0.6, 0.6, 0.6]);
            slot.publish(frame.clone());
            let (shown, mask, next) = next_mask(&segmenter.output, generation, Duration::from_secs(10)).expect("cada frame sale");
            assert_eq!(shown, frame, "todos los frames se muestran");
            generation = next;
            masks.push(mask.id());
        }
        masks.dedup();
        assert_eq!(masks.len(), 3, "una máscara nueva cada dos frames");
    }

    #[test]
    fn the_segmenter_stops_when_dropped() {
        let slot = Arc::new(FrameSlot::default());
        let segmenter = Segmenter::start(slot.clone(), false, Arc::new(AtomicBool::new(true)));
        let output = segmenter.output.clone();
        drop(segmenter);
        std::thread::sleep(Duration::from_millis(400));
        slot.publish(person_frame(160, 90, [0.6, 0.6, 0.6]));
        assert!(next_mask(&output, 0, Duration::from_millis(600)).is_none(), "ya no calcula");
    }

    /// El micro aparece y desaparece en frames alternos con la imagen quieta.
    #[test]
    fn still_flicker_settles_instead_of_blinking() {
        let luma = vec![100u8; 4];
        let mut prev = luma.clone();
        let mut value = vec![1.0f32; 4];
        for i in 0..20 {
            let mask = if i % 2 == 0 { [0u8; 4] } else { [255u8; 4] };
            smooth(&mut value, &mut prev, &mask, &luma);
        }
        assert!(value.iter().all(|v| (0.3..0.7).contains(v)), "se queda a medias: {value:?}");
    }

    #[test]
    fn motion_follows_the_new_mask_at_once() {
        let mut prev = vec![100u8; 4];
        let mut value = vec![1.0f32; 4];
        smooth(&mut value, &mut prev, &[0; 4], &[200; 4]);
        assert!(value.iter().all(|&v| v < 0.01), "al moverse, sin estela: {value:?}");
        assert_eq!(prev, vec![200; 4], "guarda la luma nueva");
    }

    #[test]
    fn sensor_noise_counts_as_still() {
        let mut prev = vec![100u8; 4];
        let mut value = vec![1.0f32; 4];
        smooth(&mut value, &mut prev, &[0; 4], &[104; 4]);
        assert!(value.iter().all(|&v| (v - (1.0 - STILL_WEIGHT)).abs() < 1e-4), "{value:?}");
    }
}
