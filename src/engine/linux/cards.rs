//! Tarjetas de Linux: textos, cuentas atrás, el mensaje destacado del chat, las
//! alertas de Twitch y los mensajes de la fuente «Chat», rasterizados en BGRA
//! premultiplicado para el compositor.
//!
//! Copia las tarjetas de macOS (`engine/compositor.rs`, `chat_feed.rs` y
//! `twitch_alerts.rs`): mismas medidas y colocación, pero con el origen arriba a
//! la izquierda. Si cambias una, cambia la otra. El texto lo compone cosmic-text
//! (la librería de texto de GPUI en Linux) con las fuentes del sistema; los
//! fondos redondeados, las imágenes y las sombras se pintan aquí.

use crate::config::{
    ChatBackground, ChatFeed, ChatHighlight, ChatMessage, ChatOverlayStyle, Countdown, CountdownFont, CountdownStyle,
    CountdownWeight, TwitchAlert, TwitchAlertEvent, TwitchAlertStyle,
};
use crate::engine::sys::{BufferPool, ColorMatrix, PixelBuffer};
use cosmic_text::{Attrs, Buffer, Color, Family, FeatureTag, FontFeatures, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};
use image::RgbaImage;
use parking_lot::{Mutex, MutexGuard};
use platform::cv::format;
use std::sync::{Arc, LazyLock};

// ---------- Fuentes ----------

struct Fonts {
    system: FontSystem,
    cache: SwashCache,
    /// Familia de cada diseño, si hay alguna de las preferidas instalada.
    families: [Option<&'static str>; 4],
    /// Familia de los emojis en color, si está instalada.
    emoji: Option<&'static str>,
    /// Pesos de cada familia (y si es variable, con todos).
    weights: std::collections::HashMap<&'static str, (Vec<u16>, bool)>,
}

impl Fonts {
    fn family(&self, design: Design) -> Family<'static> {
        let index = match design {
            Design::Default => 0,
            Design::Mono => 1,
            Design::Rounded => 2,
            Design::Serif => 3,
        };
        match (self.families[index], design) {
            (Some(name), _) => Family::Name(name),
            (None, Design::Mono) => Family::Monospace,
            (None, Design::Serif) => Family::Serif,
            (None, _) => Family::SansSerif,
        }
    }

    /// El peso de `family` más cercano a `wanted`, como en CSS: cosmic-text
    /// descarta la familia si no tiene el peso exacto (Noto Sans sólo trae
    /// normal y negrita) y el texto sale en otra fuente.
    fn weight(&self, family: Family, wanted: u16) -> u16 {
        let Family::Name(name) = family else { return wanted };
        match self.weights.get(name) {
            Some((weights, false)) if !weights.is_empty() => nearest_weight(weights, wanted),
            _ => wanted,
        }
    }
}

fn nearest_weight(weights: &[u16], wanted: u16) -> u16 {
    let below = weights.iter().copied().filter(|&w| w <= wanted).max();
    let above = weights.iter().copied().filter(|&w| w >= wanted).min();
    let found = match wanted {
        ..400 => below.or(above),
        400..=500 => weights.iter().copied().filter(|&w| w >= wanted && w <= 500).min().or(below).or(above),
        _ => above.or(below),
    };
    found.unwrap_or(wanted)
}

/// ¿Es una fuente variable (tiene tabla `fvar`)? Admite cualquier peso.
fn is_variable(data: &[u8]) -> bool {
    let number = |at: usize| data.get(at..at + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]) as usize);
    (0..number(4)).any(|i| data.get(12 + i * 16..16 + i * 16) == Some(b"fvar"))
}

/// Las fuentes del sistema, cargadas una vez. Componer y dibujar texto las usa en
/// exclusiva: los textos se preparan de uno en uno.
fn fonts() -> MutexGuard<'static, Fonts> {
    static FONTS: LazyLock<Mutex<Fonts>> = LazyLock::new(|| Mutex::new(load_fonts()));
    FONTS.lock()
}

/// Carga las fuentes en otro hilo: tarda unas décimas, y así no se las come un
/// frame del directo al aparecer el primer texto.
pub fn preload() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("midulive-fonts".into()).spawn(|| drop(fonts()));
    });
}

/// Familias preferidas de cada tipo, en orden: las de Ubuntu y GNOME primero.
// Las de Linux primero y, al final, las que trae Windows.
const SANS: &[&str] = &["Noto Sans", "Ubuntu Sans", "Cantarell", "DejaVu Sans", "Liberation Sans", "Segoe UI", "Arial"];
const SERIF: &[&str] = &["Noto Serif", "DejaVu Serif", "Liberation Serif", "Cambria", "Georgia", "Times New Roman"];
const MONO: &[&str] = &["Ubuntu Sans Mono", "Noto Sans Mono", "DejaVu Sans Mono", "Liberation Mono", "Cascadia Mono", "Consolas"];
const ROUNDED: &[&str] = &["Ubuntu", "Nunito", "Varela Round", "Segoe UI"];
const EMOJI: &[&str] = &["Noto Color Emoji", "Twemoji", "JoyPixels", "Segoe UI Emoji"];

fn load_fonts() -> Fonts {
    let mut system = FontSystem::new();
    let db = system.db_mut();
    // fontdb no lee los alias de fontconfig: sin esto, «sans-serif» es Arial o
    // la primera que encuentre, con otros pesos y espacios.
    let first = |names: &[&'static str]| {
        names.iter().copied().find(|name| db.faces().any(|face| face.families.iter().any(|(family, _)| family == name)))
    };
    let (sans, serif, mono, rounded, emoji) = (first(SANS), first(SERIF), first(MONO), first(ROUNDED), first(EMOJI));
    log::info!("Fuentes para textos: {sans:?}, {serif:?}, {mono:?}, redondeada {rounded:?}, emojis {emoji:?}");
    let mut weights = std::collections::HashMap::new();
    for name in [sans, mono, rounded, serif].into_iter().flatten() {
        let faces: Vec<_> = db
            .faces()
            .filter(|face| face.style == cosmic_text::Style::Normal && face.families.iter().any(|(family, _)| family == name))
            .map(|face| (face.id, face.weight.0))
            .collect();
        let variable = faces.iter().any(|(id, _)| db.with_face_data(*id, |data, _| is_variable(data)) == Some(true));
        weights.insert(name, (faces.iter().map(|(_, weight)| *weight).collect(), variable));
    }
    if let Some(sans) = sans {
        db.set_sans_serif_family(sans);
    }
    if let Some(serif) = serif {
        db.set_serif_family(serif);
    }
    if let Some(mono) = mono {
        db.set_monospace_family(mono);
    }
    Fonts { system, cache: SwashCache::new(), families: [sans, mono, rounded, serif], emoji, weights }
}

/// ¿Va en la fuente de emojis? Los pictogramas y los símbolos que tienen versión
/// en color, con sus modificadores. Sin esto, ⭐ o ❤ salen en blanco y negro de
/// la primera fuente de texto que los tenga.
fn is_emoji(c: char) -> bool {
    matches!(c as u32, 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x1F000..=0x1FAFF | 0xFE0F | 0x200D | 0x20E3 | 0xE0020..=0xE007F)
}

/// Alto de línea en proporción al tamaño de letra (el de la fuente del sistema de macOS).
const LINE: f32 = 1.2;

pub const REGULAR: u16 = 400;
pub const MEDIUM: u16 = 500;
pub const SEMIBOLD: u16 = 600;
pub const BOLD: u16 = 700;
pub const BLACK: u16 = 900;

/// Estilo de letra, como los diseños de la fuente del sistema de macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Design {
    Default,
    Mono,
    /// Ubuntu, de trazos redondeados (no hay una versión redondeada de la del sistema).
    Rounded,
    Serif,
}

impl From<CountdownFont> for Design {
    fn from(font: CountdownFont) -> Self {
        match font {
            CountdownFont::System => Self::Default,
            CountdownFont::Mono => Self::Mono,
            CountdownFont::Rounded => Self::Rounded,
            CountdownFont::Serif => Self::Serif,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Font {
    size: f32,
    weight: u16,
    design: Design,
    /// Cifras de ancho fijo (las de una cuenta atrás no bailan).
    tabular: bool,
}

impl Font {
    pub fn new(size: f64, weight: u16, design: Design) -> Self {
        Self { size: size.clamp(1.0, 2000.0) as f32, weight, design, tabular: false }
    }

    pub fn bold(size: f64) -> Self {
        Self::new(size, BOLD, Design::Default)
    }

    fn tabular(self) -> Self {
        Self { tabular: true, ..self }
    }

}

/// Texto ya compuesto, listo para dibujar.
pub struct TextBlock {
    buffer: Buffer,
    rgb: u32,
    /// Tamaño de su caja (px).
    pub w: f64,
    pub h: f64,
}

/// Compone `text` en una o varias líneas (las que traiga), sin partirlas.
pub fn text_block(text: &str, font: &Font, rgb: u32) -> Option<TextBlock> {
    if text.is_empty() {
        return None;
    }
    let mut fonts = fonts();
    let mut buffer = Buffer::new(&mut fonts.system, Metrics::new(font.size, (font.size * LINE).ceil()));
    buffer.set_wrap(Wrap::None);
    buffer.set_size(None, None);
    let mut features = FontFeatures::new();
    if font.tabular {
        features.enable(FeatureTag::new(b"tnum"));
    }
    let family = fonts.family(font.design);
    let weight = fonts.weight(family, font.weight);
    let attrs = Attrs::new().family(family).weight(Weight(weight)).font_features(features);
    match fonts.emoji.filter(|_| text.chars().any(is_emoji)) {
        Some(emoji) => {
            // En su único peso: cosmic-text descarta la familia pedida si no tiene
            // el peso exacto, y la ⭐ en negrita saldría de una fuente de texto.
            let emoji_attrs = attrs.clone().family(Family::Name(emoji)).weight(Weight::NORMAL);
            let mut spans = Vec::new();
            let mut start = 0;
            let mut chars = text.char_indices().peekable();
            while let Some((_, c)) = chars.next() {
                if chars.peek().is_none_or(|&(_, next)| is_emoji(next) != is_emoji(c)) {
                    let end = chars.peek().map_or(text.len(), |&(j, _)| j);
                    spans.push((&text[start..end], if is_emoji(c) { emoji_attrs.clone() } else { attrs.clone() }));
                    start = end;
                }
            }
            buffer.set_rich_text(spans, &attrs, Shaping::Advanced, None);
        }
        None => buffer.set_text(text, &attrs, Shaping::Advanced, None),
    }
    buffer.shape_until_scroll(&mut fonts.system, false);
    let (mut w, mut h) = (0f32, 0f32);
    for run in buffer.layout_runs() {
        w = w.max(run.line_w);
        h = h.max(run.line_top + run.line_height);
    }
    (w > 0.0 && h > 0.0).then_some(TextBlock { buffer, rgb, w: w as f64, h: h as f64 })
}

// ---------- Tarjetas ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

/// Rectángulo redondeado relleno de un color.
pub struct Fill {
    pub rect: Rect,
    pub rgb: u32,
    pub alpha: f64,
    pub radius: f64,
}

impl Fill {
    /// Ocupa toda la tarjeta (el fondo).
    pub fn whole(size: (f64, f64), rgb: u32, alpha: f64, radius: f64) -> Self {
        Self { rect: Rect::new(0.0, 0.0, size.0, size.1), rgb, alpha, radius }
    }
}

pub struct CardImage {
    pub image: Arc<RgbaImage>,
    pub rect: Rect,
    pub radius: f64,
}

impl CardImage {
    /// `image` entera y centrada en `area`, sin deformarla.
    pub fn contained(image: Arc<RgbaImage>, area: Rect) -> Self {
        let (iw, ih) = (image.width().max(1) as f64, image.height().max(1) as f64);
        let scale = (area.w / iw).min(area.h / ih);
        let (w, h) = (iw * scale, ih * scale);
        Self { image, rect: Rect::new(area.x + (area.w - w) / 2.0, area.y + (area.h - h) / 2.0, w, h), radius: 0.0 }
    }
}

/// Imagen hecha de rectángulos redondeados (el primero, el fondo) y, encima,
/// imágenes y textos, en coordenadas con el origen arriba a la izquierda.
pub struct Card {
    pub size: (f64, f64),
    /// Se pintan en orden, antes que las imágenes y los textos.
    pub fills: Vec<Fill>,
    pub images: Vec<CardImage>,
    /// Cada texto con la esquina superior izquierda de su caja.
    pub texts: Vec<(TextBlock, (f64, f64))>,
    /// Desenfoque de la sombra de imágenes y textos (0 = sin sombra).
    pub shadow: f64,
}

impl Card {
    /// Un texto suelto, del tamaño de su caja.
    fn text(block: TextBlock) -> Self {
        let size = (block.w.ceil(), block.h.ceil());
        Self { size, fills: Vec::new(), images: Vec::new(), texts: vec![(block, (0.0, 0.0))], shadow: 0.0 }
    }

    pub fn pixel_size(&self) -> (f32, f32) {
        (self.size.0.ceil() as f32, self.size.1.ceil() as f32)
    }
}

/// Imagen BGRA premultiplicada, sin relleno entre filas.
pub struct Bitmap {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

impl Bitmap {
    pub fn row(&self, y: usize) -> Option<&[u8]> {
        self.data.get(y * self.width * 4..(y + 1) * self.width * 4)
    }
}

/// Lienzo de una tarjeta: RGBA premultiplicado en coma flotante.
struct Canvas {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![[0.0; 4]; w * h] }
    }

    /// Pone `src` (premultiplicado) encima del píxel.
    fn blend(&mut self, x: i64, y: i64, src: [f32; 4]) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h || src[3] <= 0.0 {
            return;
        }
        let dst = &mut self.px[y as usize * self.w + x as usize];
        let keep = 1.0 - src[3];
        for (d, s) in dst.iter_mut().zip(src) {
            *d = s + *d * keep;
        }
    }

    /// Recorre los píxeles de `rect` (recortado al lienzo) con su centro.
    fn pixels(&self, rect: Rect) -> impl Iterator<Item = (i64, i64)> + use<> {
        let x0 = rect.x.floor().max(0.0) as i64;
        let y0 = rect.y.floor().max(0.0) as i64;
        let x1 = (rect.x + rect.w).ceil().min(self.w as f64) as i64;
        let y1 = (rect.y + rect.h).ceil().min(self.h as f64) as i64;
        (y0..y1).flat_map(move |y| (x0..x1).map(move |x| (x, y)))
    }

    fn fill(&mut self, &Fill { rect, rgb, alpha, radius }: &Fill) {
        let [r, g, b] = rgb_f32(rgb);
        for (x, y) in self.pixels(rect) {
            let a = coverage(x, y, rect, radius) * alpha as f32;
            self.blend(x, y, [r * a, g * a, b * a, a]);
        }
    }

    fn image(&mut self, CardImage { image, rect, radius }: &CardImage) {
        // A píxeles enteros: escalada una vez con buen filtro, se ve nítida.
        let rect = Rect::new(rect.x.round(), rect.y.round(), rect.w.round().max(1.0), rect.h.round().max(1.0));
        let (w, h) = (rect.w as u32, rect.h as u32);
        let scaled;
        let image = if (image.width(), image.height()) == (w, h) {
            image.as_ref()
        } else {
            scaled = image::imageops::resize(image.as_ref(), w, h, image::imageops::FilterType::CatmullRom);
            &scaled
        };
        for (x, y) in self.pixels(rect) {
            let [r, g, b, a] = image.get_pixel((x - rect.x as i64) as u32, (y - rect.y as i64) as u32).0;
            let shape = if *radius > 0.0 { coverage(x, y, rect, *radius) } else { 1.0 };
            let a = a as f32 / 255.0 * shape;
            self.blend(x, y, [r as f32 / 255.0 * a, g as f32 / 255.0 * a, b as f32 / 255.0 * a, a]);
        }
    }

    /// Dibuja `block` con la esquina de su caja en `origin` (a píxeles enteros).
    fn text(&mut self, fonts: &mut Fonts, block: &mut TextBlock, origin: (f64, f64)) {
        let (ox, oy) = (origin.0.round() as i64, origin.1.round() as i64);
        let [r, g, b] = rgb_u8(block.rgb);
        let Fonts { system, cache, .. } = fonts;
        block.buffer.draw(system, cache, Color::rgb(r, g, b), |x, y, w, h, color| {
            let a = color.a() as f32 / 255.0;
            let src = [color.r() as f32 / 255.0 * a, color.g() as f32 / 255.0 * a, color.b() as f32 / 255.0 * a, a];
            for dy in 0..h as i64 {
                for dx in 0..w as i64 {
                    self.blend(ox + x as i64 + dx, oy + y as i64 + dy, src);
                }
            }
        });
    }

    /// Pone `layer` encima con su sombra: negra, desenfocada `blur` px y algo
    /// más abajo, como la de CoreGraphics en macOS.
    fn shadowed(&mut self, layer: &Canvas, blur: f64) {
        let alpha: Vec<f32> = layer.px.iter().map(|p| p[3] * 0.9).collect();
        let alpha = box_blur(alpha, self.w, self.h, blur / 2.0);
        let dy = (blur * 0.25).round() as usize;
        for y in dy..self.h {
            for x in 0..self.w {
                let a = alpha[(y - dy) * self.w + x];
                self.blend(x as i64, y as i64, [0.0, 0.0, 0.0, a]);
            }
        }
        for (i, src) in layer.px.iter().enumerate() {
            self.blend((i % self.w) as i64, (i / self.w) as i64, *src);
        }
    }

    fn bitmap(&self) -> Bitmap {
        let mut data = Vec::with_capacity(self.px.len() * 4);
        for [r, g, b, a] in &self.px {
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            data.extend_from_slice(&[byte(*b), byte(*g), byte(*r), byte(*a)]);
        }
        Bitmap { width: self.w, height: self.h, data }
    }
}

/// Cuánto del píxel (x, y) cubre el rectángulo redondeado (borde suavizado de 1 px).
fn coverage(x: i64, y: i64, rect: Rect, radius: f64) -> f32 {
    let (hw, hh) = (rect.w / 2.0, rect.h / 2.0);
    let r = radius.clamp(0.0, hw.min(hh));
    let qx = (x as f64 + 0.5 - (rect.x + hw)).abs() - (hw - r);
    let qy = (y as f64 + 0.5 - (rect.y + hh)).abs() - (hh - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let distance = outside + qx.max(qy).min(0.0) - r;
    (0.5 - distance).clamp(0.0, 1.0) as f32
}

/// Aproxima un desenfoque gaussiano de desviación `sigma` con tres pasadas de caja.
fn box_blur(mut values: Vec<f32>, w: usize, h: usize, sigma: f64) -> Vec<f32> {
    let radius = (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0).round() as usize;
    if radius == 0 || w == 0 || h == 0 {
        return values;
    }
    let mut line = Vec::new();
    // Una pasada sobre `len` valores separados `step` empezando en `start`.
    let mut pass = |values: &mut [f32], start: usize, len: usize, step: usize| {
        line.clear();
        line.extend((0..len).map(|i| values[start + i * step]));
        let window = (radius * 2 + 1) as f32;
        let mut sum: f32 = (0..=radius).filter_map(|i| line.get(i)).sum();
        for i in 0..len {
            values[start + i * step] = sum / window;
            if let Some(v) = line.get(i + radius + 1) {
                sum += v;
            }
            if i >= radius {
                sum -= line[i - radius];
            }
        }
    };
    for _ in 0..3 {
        for y in 0..h {
            pass(&mut values, y * w, w, 1);
        }
        for x in 0..w {
            pass(&mut values, x, h, w);
        }
    }
    values
}

fn rgb_u8(rgb: u32) -> [u8; 3] {
    [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8]
}

fn rgb_f32(rgb: u32) -> [f32; 3] {
    rgb_u8(rgb).map(|c| c as f32 / 255.0)
}

/// Pinta `card` en BGRA premultiplicado.
pub fn paint(mut card: Card) -> Option<Bitmap> {
    let (w, h) = (card.size.0.ceil(), card.size.1.ceil());
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 || w > 16384.0 || h > 16384.0 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let mut canvas = Canvas::new(w, h);
    for fill in &card.fills {
        canvas.fill(fill);
    }
    // Con sombra, lo de encima se pinta aparte para sacarla de su silueta.
    let mut layer = (card.shadow > 0.0).then(|| Canvas::new(w, h));
    let top = layer.as_mut().unwrap_or(&mut canvas);
    for image in &card.images {
        top.image(image);
    }
    let mut fonts = fonts();
    for (block, origin) in &mut card.texts {
        top.text(&mut fonts, block, *origin);
    }
    drop(fonts);
    if let Some(layer) = layer {
        canvas.shadowed(&layer, card.shadow);
    }
    Some(canvas.bitmap())
}

/// Copia `bitmap` en un buffer para el compositor.
pub fn to_buffer(bitmap: &Bitmap) -> Option<PixelBuffer> {
    let mut buffer = BufferPool::new(bitmap.width as u32, bitmap.height as u32, format::BGRA, ColorMatrix::Bt709)?.next_mut()?;
    {
        let mut lock = buffer.lock()?;
        let plane = lock.plane_mut(0)?;
        for y in 0..bitmap.height {
            let row = bitmap.row(y)?;
            plane.data.get_mut(y * plane.stride..y * plane.stride + row.len())?.copy_from_slice(row);
        }
    }
    Some(buffer.into_shared())
}

pub fn rasterize(card: Card) -> Option<PixelBuffer> {
    to_buffer(&paint(card)?)
}

/// Descodifica una imagen (avatar, emoji, logo).
pub fn decode_image(bytes: &[u8]) -> Option<Arc<RgbaImage>> {
    image::load_from_memory(bytes).ok().map(|image| Arc::new(image.to_rgba8()))
}

// ---------- Texto ----------

pub fn text_card(text: &str, size: f32, rgb: u32) -> Option<Card> {
    text_block(text, &Font::bold(size.clamp(4.0, 2000.0) as f64), rgb).map(Card::text)
}

// ---------- Mensaje del chat ----------

/// Reparte `text` en líneas que no superan `max` según `measure`. Las palabras
/// más largas que una línea se parten por caracteres. Busca cada corte por
/// bisección: medir texto es lo que más cuesta, y un enlace o un mensaje de spam
/// de cientos de caracteres no puede costar una medida por carácter.
pub fn wrap_lines(text: &str, max: f64, mut measure: impl FnMut(&str) -> f64) -> Vec<String> {
    // El mayor `n` de `1..=len` con el que cabe `text(n)`; 0 si no cabe ninguno.
    let mut longest = |len: usize, text: &dyn Fn(usize) -> String| {
        let (mut lo, mut hi, mut mid) = (0, len, len);
        while lo < hi {
            if measure(&text(mid)) <= max { lo = mid } else { hi = mid - 1 }
            mid = (lo + hi).div_ceil(2);
        }
        lo
    };
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut words: std::collections::VecDeque<String> = paragraph.split_whitespace().map(String::from).collect();
        while !words.is_empty() {
            let line = |n: usize| words.range(..n).map(String::as_str).collect::<Vec<_>>().join(" ");
            let fit = longest(words.len(), &line);
            if fit > 0 {
                lines.push(line(fit));
                words.drain(..fit);
                continue;
            }
            // No cabe ni una palabra: lo que quepa de ella, y el resto sigue en la siguiente línea.
            let chars: Vec<char> = words.pop_front().unwrap_or_default().chars().collect();
            let fit = longest(chars.len(), &|n| chars[..n].iter().collect()).max(1);
            lines.push(chars.iter().take(fit).collect());
            if fit < chars.len() {
                words.push_front(chars[fit..].iter().collect());
            }
        }
    }
    lines
}

/// Fondo de la tarjeta del chat (y color de la inicial del autor).
pub const CHAT_BACKGROUND: u32 = 0x101116;
/// Radio de la tarjeta del chat, en proporción al tamaño de letra.
pub const CHAT_RADIUS: f64 = 0.55;

/// Inicial del autor para su círculo: la primera letra o cifra del nombre (sin
/// la @ de YouTube), en mayúscula.
fn chat_initial(name: &str) -> Option<String> {
    let name = name.trim();
    let first = name.chars().find(|c| c.is_alphanumeric()).or_else(|| name.chars().next())?;
    Some(first.to_uppercase().collect())
}

/// Ocupa en el texto el sitio de un emoji con imagen.
const EMOTE: char = '\u{FFFC}';
/// Al principio del texto, deja un hueco para lo que vaya delante.
const LEAD: char = '\u{FFFB}';

type Emotes = Vec<Option<Arc<RgbaImage>>>;

/// El texto del mensaje con `EMOTE` en lugar de cada emoji con imagen, y esas
/// imágenes en orden. Las que no se pueden leer se quedan como texto; las que aún
/// no han llegado (sin bytes), como un hueco.
fn rich_text(message: &str, emotes: &[(std::ops::Range<usize>, Arc<[u8]>)]) -> (String, Emotes) {
    let (mut text, mut images, mut at) = (String::new(), Vec::new(), 0);
    let plain = |part: &str| part.replace([EMOTE, LEAD], "");
    for (range, bytes) in emotes {
        let (Some(before), true) = (message.get(at..range.start), message.is_char_boundary(range.end)) else { continue };
        let image = decode_image(bytes);
        if image.is_none() && !bytes.is_empty() {
            continue;
        }
        text.push_str(&plain(before));
        text.push(EMOTE);
        images.push(image);
        at = range.end;
    }
    text.push_str(&plain(message.get(at..).unwrap_or_default()));
    (text, images)
}

/// Tarjeta del mensaje destacado: cabecera con la foto del autor (o un círculo
/// de su color con su inicial) y su nombre (en ese color, que la interfaz ya aclara), y
/// debajo el texto partido en líneas de como mucho `max_width` píxeles, todo
/// sobre una caja redondeada oscura.
pub fn chat_card(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<Card> {
    let size = style.size.clamp(8.0, 400.0) as f64;
    let (pad_x, pad_y) = ((size * 0.7).round(), (size * 0.6).round());
    let avatar = (size * 1.2).round();
    // Entre el círculo y el nombre, y entre la cabecera y el mensaje.
    let (beside, below) = ((size * 0.35).round(), (size * 0.35).round());
    let name_font = Font::bold(size * 0.8);
    let initial_font = Font::bold(size * 0.62);
    let text_font = Font::new(size, MEDIUM, Design::Default);
    let inner = (max_width as f64 - pad_x * 2.0).max(size * 4.0);
    let (background, text_color) = chat.background.map_or((CHAT_BACKGROUND, 0xFFFFFF), |rgb| (rgb, chat.color));
    let name = text_block(chat.name.trim(), &name_font, chat.color);
    let (text, emotes) = rich_text(&chat.text, &chat.emotes);
    let lines = chat_lines(&text, size, inner, 0.0, |text| text_block(text, &text_font, text_color));
    if name.is_none() && lines.is_empty() {
        return None;
    }
    let dims = |block: &TextBlock| (block.w.ceil(), block.h.ceil());
    let (header_w, header_h) = name.as_ref().map_or((0.0, 0.0), |name| {
        let (w, h) = dims(name);
        (avatar + beside + w, avatar.max(h))
    });
    let lines_w = lines.iter().map(|line| line.width).fold(0.0, f64::max);
    let lines_h: f64 = lines.iter().map(|line| line.height).sum();
    let spacing = if name.is_some() && !lines.is_empty() { below } else { 0.0 };
    let (w, h) = ((header_w.max(lines_w) + pad_x * 2.0).ceil(), (header_h + spacing + lines_h + pad_y * 2.0).ceil());
    // El color de un Super Chat, sin transparencia para que sea el suyo.
    let mut fills = vec![Fill::whole((w, h), background, if chat.background.is_some() { 1.0 } else { 0.92 }, size * CHAT_RADIUS)];
    let (mut texts, mut images) = (Vec::new(), Vec::new());
    if let Some(name) = name {
        let circle_top = pad_y + ((header_h - avatar) / 2.0).round();
        let circle = Rect::new(pad_x, circle_top, avatar, avatar);
        fills.push(Fill { rect: circle, rgb: chat.color, alpha: 1.0, radius: avatar / 2.0 });
        if let Some(image) = chat.avatar.as_deref().and_then(decode_image) {
            images.push(CardImage { image, rect: circle, radius: avatar / 2.0 });
        } else if let Some(letter) = chat_initial(&chat.name).and_then(|c| text_block(&c, &initial_font, background)) {
            let (lw, lh) = dims(&letter);
            let origin = (pad_x + ((avatar - lw) / 2.0).round(), circle_top + ((avatar - lh) / 2.0).round());
            texts.push((letter, origin));
        }
        let nh = dims(&name).1;
        texts.push((name, (pad_x + avatar + beside, pad_y + ((header_h - nh) / 2.0).round())));
    }
    let mut card = Card { size: (w, h), fills, images, texts, shadow: 0.0 };
    card.add_lines(lines, emotes, pad_x, pad_y + header_h + spacing);
    Some(card)
}

fn emote_size(size: f64) -> f64 {
    (size * 1.35).round()
}

/// Línea del mensaje: textos y emojis (`None`), cada uno con su x.
pub struct ChatCardLine {
    parts: Vec<(f64, Option<TextBlock>)>,
    width: f64,
    height: f64,
    /// Lado de sus emojis.
    emote: f64,
}

/// Reparte el texto de un mensaje (ver `rich_text`) en líneas de como mucho
/// `max` píxeles, con sus textos (los crea `block`, a tamaño `size`) y emojis
/// colocados. Si empieza por `LEAD`, deja ahí un hueco de ancho `lead`.
fn chat_lines(text: &str, size: f64, max: f64, lead: f64, block: impl Fn(&str) -> Option<TextBlock>) -> Vec<ChatCardLine> {
    let (emote, space) = (emote_size(size), (size * 0.28).round());
    // Reparte una línea en textos y emojis (`None`), cada uno con su x; y su ancho.
    let place = |line: &str| {
        let (line, mut x) = line.strip_prefix(LEAD).map_or((line, 0.0), |rest| (rest, lead));
        let mut parts = Vec::new();
        for (i, part) in line.split(EMOTE).enumerate() {
            if i > 0 {
                parts.push((x, None));
                x += emote;
            }
            let word = part.trim();
            if part.starts_with(' ') {
                x += space;
            }
            if let Some(block) = block(word) {
                let width = block.w;
                parts.push((x, Some(block)));
                x += width;
                if part.ends_with(' ') {
                    x += space;
                }
            }
        }
        (parts, x)
    };
    wrap_lines(text, max, |line| place(line).1)
        .iter()
        .map(|line| {
            let (parts, width) = place(line);
            let height = parts.iter().map(|(_, part): &(f64, Option<TextBlock>)| part.as_ref().map_or(emote, |b| b.h.ceil()));
            ChatCardLine { width: width.ceil(), height: height.fold(0.0, f64::max), parts, emote }
        })
        .filter(|line| line.width > 0.0)
        .collect()
}

impl Card {
    /// Pone las líneas de un mensaje, con sus emojis en orden, desde `top` hacia abajo.
    fn add_lines(&mut self, lines: Vec<ChatCardLine>, emotes: Emotes, left: f64, mut top: f64) {
        let mut emotes = emotes.into_iter();
        for line in lines {
            for (x, part) in line.parts {
                let height = part.as_ref().map_or(line.emote, |block| block.h.ceil());
                let origin = (left + x, top + ((line.height - height) / 2.0).round());
                match part {
                    Some(block) => self.texts.push((block, origin)),
                    None => self.images.extend(emotes.next().flatten().map(|image| {
                        CardImage::contained(image, Rect::new(origin.0, origin.1, line.emote, line.emote))
                    })),
                }
            }
            top += line.height;
        }
    }
}

/// Tamaño de la tarjeta de un mensaje.
pub fn chat_size(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<(f32, f32)> {
    chat_card(chat, style, max_width).map(|card| card.pixel_size())
}

// ---------- Cuenta atrás ----------

/// Fuente de la cuenta atrás, siempre con cifras de ancho fijo.
fn countdown_font(style: &CountdownStyle) -> Font {
    let weight = match style.weight {
        CountdownWeight::Regular => REGULAR,
        CountdownWeight::Semibold => SEMIBOLD,
        CountdownWeight::Bold => BOLD,
        CountdownWeight::Black => BLACK,
    };
    Font::new(style.size.clamp(4.0, 2000.0) as f64, weight, style.font.into()).tabular()
}

/// Texto de la cuenta atrás con su caja de fondo opcional (esquinas redondeadas).
pub fn countdown_card(text: &str, style: &CountdownStyle) -> Option<Card> {
    let block = text_block(text, &countdown_font(style), style.rgb)?;
    if !style.background {
        return Some(Card::text(block));
    }
    let pad = style.bg_padding.clamp(0.0, 1000.0).round() as f64;
    let (w, h) = (block.w.ceil() + pad * 2.0, block.h.ceil() + pad * 2.0);
    let radius = (style.bg_radius.max(0.0) as f64).min(w.min(h) / 2.0);
    let background = Fill::whole((w, h), style.bg_rgb, style.bg_opacity.clamp(0.0, 1.0) as f64, radius);
    Some(Card { size: (w, h), fills: vec![background], images: Vec::new(), texts: vec![(block, (pad, pad))], shadow: 0.0 })
}

/// Tamaño de la caja de una cuenta atrás: el de su texto más ancho (duración
/// completa o texto final), en píxeles de lienzo.
pub fn countdown_size(countdown: &Countdown) -> Option<(f32, f32)> {
    countdown
        .layout_texts()
        .iter()
        .filter_map(|text| countdown_card(text, &countdown.style))
        .map(|card| card.pixel_size())
        .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
}

// ---------- Alertas de Twitch ----------

/// Tarjeta de la alerta: la foto del autor (o un círculo de su color con su
/// inicial), su nombre y qué ha hecho, y debajo su mensaje partido en líneas de
/// como mucho `max_width` píxeles.
pub fn alert_card(alert: &TwitchAlert, style: &TwitchAlertStyle, max_width: f32) -> Option<Card> {
    let size = style.size.clamp(8.0, 400.0) as f64;
    let (pad_x, pad_y) = ((size * 0.7).round(), (size * 0.6).round());
    let avatar = (size * 1.9).round();
    let (beside, below) = ((size * 0.45).round(), (size * 0.4).round());
    let design = Design::from(style.font);
    let name_font = Font::new(size, BOLD, design);
    let title_font = Font::new(size * 0.62, SEMIBOLD, design);
    let text_size = size * 0.72;
    let text_font = Font::new(text_size, MEDIUM, design);
    let initial_font = Font::bold(size * 0.95);
    let name = text_block(alert.name.trim(), &name_font, style.rgb)?;
    let icon = match alert.event {
        TwitchAlertEvent::Subscription | TwitchAlertEvent::Resubscription => "⭐",
        TwitchAlertEvent::Gift => "🎁",
        TwitchAlertEvent::Follow => "💜",
    };
    let title = text_block(&format!("{icon} {}", alert.title.trim()), &title_font, style.rgb);
    let dims = |block: &TextBlock| (block.w.ceil(), block.h.ceil());
    let (name_w, name_h) = dims(&name);
    let (title_w, title_h) = title.as_ref().map_or((0.0, 0.0), dims);
    let header_h = avatar.max(name_h + title_h);
    let header_w = avatar + beside + name_w.max(title_w);
    let (text, emotes) = if style.message { rich_text(&alert.text, &alert.emotes) } else { Default::default() };
    let inner = (max_width as f64 - pad_x * 2.0).max(size * 4.0);
    let lines = chat_lines(&text, text_size, inner, 0.0, |text| text_block(text, &text_font, style.rgb));
    let lines_w = lines.iter().map(|line| line.width).fold(0.0, f64::max);
    let lines_h: f64 = lines.iter().map(|line| line.height).sum();
    let spacing = if lines.is_empty() { 0.0 } else { below };
    let (w, h) = ((header_w.max(lines_w) + pad_x * 2.0).ceil(), (header_h + spacing + lines_h + pad_y * 2.0).ceil());
    let alpha = style.bg_opacity.clamp(0.0, 1.0) as f64;
    let mut fills = vec![Fill::whole((w, h), style.bg_rgb, alpha, size * CHAT_RADIUS)];
    let (mut texts, mut images) = (Vec::new(), Vec::new());
    let circle_top = pad_y + ((header_h - avatar) / 2.0).round();
    let circle = Rect::new(pad_x, circle_top, avatar, avatar);
    fills.push(Fill { rect: circle, rgb: alert.color, alpha: 1.0, radius: avatar / 2.0 });
    if let Some(image) = alert.avatar.as_deref().and_then(decode_image) {
        images.push(CardImage { image, rect: circle, radius: avatar / 2.0 });
    } else if let Some(letter) = chat_initial(&alert.name).and_then(|c| text_block(&c, &initial_font, CHAT_BACKGROUND)) {
        let (lw, lh) = dims(&letter);
        texts.push((letter, (pad_x + ((avatar - lw) / 2.0).round(), circle_top + ((avatar - lh) / 2.0).round())));
    }
    // Nombre y título, juntos y centrados junto al círculo.
    let left = pad_x + avatar + beside;
    let top = pad_y + ((header_h - name_h - title_h) / 2.0).round();
    texts.push((name, (left, top)));
    if let Some(title) = title {
        texts.push((title, (left, top + name_h)));
    }
    let mut card = Card { size: (w, h), fills, images, texts, shadow: 0.0 };
    card.add_lines(lines, emotes, pad_x, pad_y + header_h + spacing);
    Some(card)
}

// ---------- Fuente «Chat» ----------

/// Un mensaje: el logo de su plataforma, el nombre y el texto seguido, en líneas
/// de como mucho `width` píxeles.
pub fn message_card(message: &ChatMessage, style: &ChatFeed, width: f64, logo: Option<Arc<RgbaImage>>) -> Option<Card> {
    let chat = &message.content;
    let size = style.size as f64;
    // Un Super Chat lleva siempre su color.
    let fill = match (chat.background, style.background) {
        (Some(rgb), _) => Some((rgb, 1.0)),
        (None, ChatBackground::Bubbles) => Some((style.bg_rgb, style.bg_opacity as f64)),
        (None, _) => None,
    };
    let (text_rgb, name_rgb) = match chat.background {
        Some(_) => (chat.color, chat.color),
        None => (style.rgb, style.name_rgb.unwrap_or(chat.color)),
    };
    let shadow = if style.shadow && chat.background.is_none() { size * 0.2 } else { 0.0 };
    // Sin fondo, sólo el hueco para que la sombra no se corte.
    let (pad_x, pad_y) = match fill {
        Some(_) => ((size * 0.5).round(), (size * 0.32).round()),
        None => (shadow.ceil(), (shadow * 0.75).ceil()),
    };
    let design = Design::from(style.font);
    let (font, bold) = (Font::new(size, REGULAR, design), Font::new(size, BOLD, design));
    let name = text_block(chat.name.trim(), &bold, name_rgb);
    let logo_size = (size * 0.9).round();
    let name_x = if logo.is_some() { logo_size + (size * 0.3).round() } else { 0.0 };
    let (name_w, name_h) = name.as_ref().map_or((0.0, 0.0), |name| (name.w.ceil(), name.h.ceil()));
    let lead = name_x + name_w + (size * 0.12).round();

    let (text, emotes) = rich_text(&chat.text, &chat.emotes);
    let inner = (width - pad_x * 2.0).max(size);
    let mut lines = chat_lines(&format!("{LEAD} {text}"), size, inner, lead, |text| text_block(text, &font, text_rgb));
    let first = lines.first_mut()?;
    first.height = first.height.max(name_h).max(if logo.is_some() { logo_size } else { 0.0 });
    let first = first.height;
    let w = (lines.iter().map(|line| line.width).fold(0.0, f64::max) + pad_x * 2.0).min(width).ceil();
    let h = (lines.iter().map(|line| line.height).sum::<f64>() + pad_y * 2.0).ceil();

    let fills = fill.map(|(rgb, alpha)| Fill::whole((w, h), rgb, alpha, style.bg_radius as f64));
    let mut card = Card { size: (w, h), fills: fills.into_iter().collect(), images: Vec::new(), texts: Vec::new(), shadow };
    // Centrados en la primera línea.
    let at = |x: f64, height: f64| (pad_x + x, pad_y + ((first - height) / 2.0).round());
    if let Some(logo) = logo {
        let (x, y) = at(0.0, logo_size);
        card.images.push(CardImage::contained(logo, Rect::new(x, y, logo_size, logo_size)));
    }
    card.texts.extend(name.map(|name| (name, at(name_x, name_h))));
    card.add_lines(lines, emotes, pad_x, pad_y);
    Some(card)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(bitmap: &Bitmap) -> Vec<u8> {
        bitmap.data.chunks(4).map(|px| px[3]).collect()
    }

    #[test]
    fn wraps_words_and_long_words() {
        let measure = |s: &str| s.chars().count() as f64;
        assert_eq!(wrap_lines("hola que tal", 8.0, measure), ["hola que", "tal"]);
        assert_eq!(wrap_lines("abcdefghij", 4.0, measure), ["abcd", "efgh", "ij"]);
    }

    #[test]
    fn text_has_ink_and_grows_with_size() {
        let small = text_card("Hola", 40.0, 0xFFFFFF).unwrap().pixel_size();
        let big = text_card("Hola", 80.0, 0xFFFFFF).unwrap().pixel_size();
        assert!(big.0 > small.0 * 1.8 && big.1 > small.1 * 1.8, "{small:?} {big:?}");
        let bitmap = paint(text_card("Hola", 40.0, 0xFFFFFF).unwrap()).unwrap();
        let ink = alpha(&bitmap).iter().filter(|&&a| a > 128).count();
        assert!(ink > 200, "sin tinta: {ink}");
        // Blanco premultiplicado: cada canal igual al alfa.
        assert!(bitmap.data.chunks(4).all(|px| px[0] == px[3] && px[2] == px[3]));
        assert!(text_card("", 40.0, 0).is_none());
    }

    #[test]
    fn countdown_digits_have_fixed_width_in_every_font() {
        for font in [CountdownFont::System, CountdownFont::Mono, CountdownFont::Rounded, CountdownFont::Serif] {
            let style = CountdownStyle { font, ..Default::default() };
            let width = |text| countdown_card(text, &style).unwrap().pixel_size().0;
            assert_eq!(width("11:11"), width("00:00"), "{font:?}");
        }
    }

    #[test]
    fn countdown_box_adds_padding_and_weights_differ() {
        let style = CountdownStyle { background: false, ..Default::default() };
        let plain = countdown_card("05:00", &style).unwrap().pixel_size();
        let boxed = countdown_card("05:00", &CountdownStyle { background: true, bg_padding: 20.0, ..style.clone() })
            .unwrap()
            .pixel_size();
        assert_eq!((boxed.0 - plain.0, boxed.1 - plain.1), (40.0, 40.0));
        for font in [CountdownFont::System, CountdownFont::Mono, CountdownFont::Rounded, CountdownFont::Serif] {
            let ink = |weight| {
                let card = countdown_card("05:00", &CountdownStyle { weight, font, ..style.clone() }).unwrap();
                alpha(&paint(card).unwrap()).iter().map(|&a| a as u64).sum::<u64>()
            };
            let (regular, black) = (ink(CountdownWeight::Regular), ink(CountdownWeight::Black));
            // La monoespaciada engorda menos: sus letras ya ocupan su celda.
            assert!(black > regular * 21 / 20, "{font:?}: la negrita no engorda ({regular} → {black})");
        }
    }

    #[test]
    fn chat_card_wraps_to_width() {
        let chat = ChatHighlight {
            name: "midu".into(),
            color: 0xFFD600,
            text: "Un mensaje bastante largo que no cabe en una sola línea de la tarjeta".into(),
            ..Default::default()
        };
        let style = ChatOverlayStyle::default();
        let (w, h) = chat_size(&chat, &style, 500.0).unwrap();
        assert!(w <= 500.0, "{w}");
        let (_, one_line) = chat_size(&ChatHighlight { text: "Hola".into(), ..chat.clone() }, &style, 500.0).unwrap();
        assert!(h > one_line * 1.5, "{h} vs {one_line}");
        // El fondo es la caja redondeada: esquinas transparentes, centro opaco.
        let bitmap = paint(chat_card(&chat, &style, 500.0).unwrap()).unwrap();
        let a = alpha(&bitmap);
        assert_eq!(a[0], 0);
        assert!(a[bitmap.width * (bitmap.height / 2) + bitmap.width / 2] > 200);
    }

    #[test]
    fn weights_snap_like_css() {
        let noto = [400, 700];
        assert_eq!([500, 600, 900, 300].map(|w| nearest_weight(&noto, w)), [400, 700, 700, 400]);
        assert_eq!(nearest_weight(&[300, 500, 800], 450), 500);
        // Ningún peso cae en otra fuente: siempre la de su diseño.
        for design in [Design::Default, Design::Mono, Design::Rounded, Design::Serif] {
            for weight in [REGULAR, MEDIUM, SEMIBOLD, BOLD, BLACK] {
                let block = text_block("Hola", &Font::new(30.0, weight, design), 0).unwrap();
                let fonts = fonts();
                let Family::Name(name) = fonts.family(design) else { continue };
                for run in block.buffer.layout_runs() {
                    for glyph in run.glyphs {
                        let face = fonts.system.db().face(glyph.font_id).unwrap();
                        assert!(face.families.iter().any(|(f, _)| f == name), "{design:?} {weight}: {:?}", face.families);
                    }
                }
            }
        }
    }

    #[test]
    fn emojis_are_in_color_even_in_bold() {
        for text in ["⭐", "❤", "🚀", "Hola ⭐"] {
            for font in [Font::bold(30.0), Font::new(30.0, REGULAR, Design::Mono)] {
                let card = Card::text(text_block(text, &font, 0xFFFFFF).unwrap());
                let bitmap = paint(card).unwrap();
                let colored = bitmap.data.chunks(4).filter(|p| p[3] > 100 && (p[0] as i32 - p[2] as i32).abs() > 40).count();
                assert!(colored > 20, "{text} {font:?}: sin color");
            }
        }
    }

    #[test]
    fn rounded_corners_and_shadow() {
        let fill = Fill::whole((100.0, 50.0), 0xFF0000, 1.0, 20.0);
        let card = Card { size: (100.0, 50.0), fills: vec![fill], images: Vec::new(), texts: Vec::new(), shadow: 0.0 };
        let bitmap = paint(card).unwrap();
        let px = |x: usize, y: usize| &bitmap.data[(y * 100 + x) * 4..][..4];
        assert_eq!(px(0, 0), [0, 0, 0, 0]);
        assert_eq!(px(50, 25), [0, 0, 255, 255]);
        // Un texto con sombra deja gris oscuro debajo de las letras.
        let mut card = text_card("I", 40.0, 0xFFFFFF).unwrap();
        card.size = (card.size.0 + 20.0, card.size.1 + 20.0);
        card.texts[0].1 = (10.0, 5.0);
        card.shadow = 8.0;
        let bitmap = paint(card).unwrap();
        let dark = bitmap.data.chunks(4).filter(|px| px[3] > 40 && px[0] < px[3] / 2).count();
        assert!(dark > 20, "sin sombra: {dark}");
    }

    /// Guarda las tarjetas en PNG para mirarlas: `MIDULIVE_CARDS_DIR=/ruta cargo test cards_png -- --ignored`.
    #[test]
    #[ignore = "escribe imágenes para revisarlas a ojo"]
    fn cards_png() {
        let dir = std::env::var("MIDULIVE_CARDS_DIR").unwrap_or_else(|_| std::env::temp_dir().display().to_string());
        let save = |name: &str, card: Card| {
            let bitmap = paint(card).unwrap();
            let mut rgba = Vec::with_capacity(bitmap.data.len());
            for px in bitmap.data.chunks(4) {
                let a = px[3].max(1) as u32;
                let un = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255) as u8;
                rgba.extend_from_slice(&[un(px[2]), un(px[1]), un(px[0]), px[3]]);
            }
            let image = RgbaImage::from_raw(bitmap.width as u32, bitmap.height as u32, rgba).unwrap();
            image.save(format!("{dir}/{name}.png")).unwrap();
        };
        save("texto", text_card("Hola, Linux 👋", 64.0, 0xFFD600).unwrap());
        for font in [CountdownFont::System, CountdownFont::Mono, CountdownFont::Rounded, CountdownFont::Serif] {
            let style = CountdownStyle { font, background: true, ..Default::default() };
            save(&format!("cuenta_{font:?}"), countdown_card("04:59", &style).unwrap());
            for weight in [CountdownWeight::Regular, CountdownWeight::Black] {
                let style = CountdownStyle { weight, background: false, ..style.clone() };
                save(&format!("peso_{font:?}_{weight:?}"), countdown_card("04:59", &style).unwrap());
            }
        }
        let chat = ChatHighlight {
            name: "midudev".into(),
            color: 0xFFD600,
            text: "¡Hola desde Linux! Este mensaje es largo para ver cómo se parte en varias líneas 🚀".into(),
            ..Default::default()
        };
        save("chat", chat_card(&chat, &ChatOverlayStyle::default(), 700.0).unwrap());
        let alert = TwitchAlert {
            name: "ana_dev".into(),
            title: "Se ha suscrito".into(),
            text: "¡Gracias por el directo!".into(),
            color: 0x9146FF,
            ..Default::default()
        };
        save("alerta", alert_card(&alert, &TwitchAlertStyle::default(), 700.0).unwrap());
        let message = ChatMessage { platform: crate::config::Platform::Twitch, content: chat };
        let feed = ChatFeed { shadow: true, ..Default::default() };
        save("mensaje", message_card(&message, &feed, 500.0, decode_image(include_bytes!("../../../resources/platforms/twitch.png"))).unwrap());
    }
}
