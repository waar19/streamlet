//! Buffers de imagen en memoria de la CPU: la misma API que los `CVPixelBuffer`
//! de macOS. Sirven para pruebas y para la vista previa mientras no haya un
//! camino por la GPU (en macOS los buffers son IOSurface compartidas con Metal).

use std::sync::{Arc, Mutex, Weak};

/// Formatos de píxel, con los mismos códigos que CoreVideo.
pub mod format {
    /// BGRA de 8 bits, 4 bytes por píxel (`kCVPixelFormatType_32BGRA`).
    pub const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
    /// NV12 (Y + CbCr intercalado) en rango de vídeo (`…420YpCbCr8BiPlanarVideoRange`).
    pub const NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
    /// NV12 en rango completo (`…420YpCbCr8BiPlanarFullRange`).
    pub const NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
    /// Un canal de 8 bits (`kCVPixelFormatType_OneComponent8`).
    pub const GRAY8: u32 = u32::from_be_bytes(*b"L008");
}

#[derive(Debug)]
struct PlaneData {
    data: Vec<u8>,
    stride: usize,
    width: usize,
    height: usize,
}

#[derive(Debug)]
struct Frame {
    width: usize,
    height: usize,
    pixel_format: u32,
    matrix: ColorMatrix,
    planes: Vec<PlaneData>,
    /// Pool al que vuelve su memoria al soltarse (ver `BufferPool`).
    recycle: Option<Weak<Spare>>,
    /// La misma imagen ya reducida en la GPU para un codificador más pequeño.
    rendition: std::sync::OnceLock<PixelBuffer>,
    /// La vista previa D3D11 puede tener menos píxeles que la ventana.
    native: Option<(u32, u32)>,
}

/// Memoria de frames ya soltados, lista para el siguiente.
type Spare = Mutex<Vec<Vec<PlaneData>>>;

/// Frames de reserva que guarda un pool: los que circulan a la vez (captura,
/// GPU, codificador, vista previa) sin que la memoria crezca sin límite.
const MAX_SPARE: usize = 4;

impl Drop for Frame {
    fn drop(&mut self) {
        let Some(spare) = self.recycle.take().and_then(|weak| weak.upgrade()) else { return };
        let mut spare = spare.lock().unwrap_or_else(|e| e.into_inner());
        if spare.len() < MAX_SPARE {
            spare.push(std::mem::take(&mut self.planes));
        }
    }
}

impl Frame {
    fn new(width: usize, height: usize, pixel_format: u32, matrix: ColorMatrix) -> Option<Self> {
        let plane = |bytes_per_pixel: usize, w: usize, h: usize| PlaneData {
            data: vec![0; w * bytes_per_pixel * h],
            stride: w * bytes_per_pixel,
            width: w,
            height: h,
        };
        let planes = match pixel_format {
            format::BGRA => vec![plane(4, width, height)],
            format::GRAY8 => vec![plane(1, width, height)],
            format::NV12_VIDEO | format::NV12_FULL => {
                vec![plane(1, width, height), plane(2, width.div_ceil(2), height.div_ceil(2))]
            }
            _ => return None,
        };
        Some(Self { width, height, pixel_format, matrix, planes, recycle: None, rendition: std::sync::OnceLock::new(), native: None })
    }
}

/// Imagen compartible entre hilos. Compartida sólo se lee: para escribirla hace
/// falta un `PixelBufferMut`, que es la única referencia.
#[derive(Clone, Debug)]
pub struct PixelBuffer(Arc<Frame>);

/// Mantiene única la dirección del Arc, pero permite reciclar los planos.
pub struct FrameIdentity(Weak<Frame>);

impl FrameIdentity {
    pub fn matches(&self, frame: &PixelBuffer) -> bool {
        self.0.as_ptr() == Arc::as_ptr(&frame.0)
    }
}

impl PartialEq for PixelBuffer {
    /// Como en macOS: el mismo buffer, no el mismo contenido.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PixelBuffer {}

impl PixelBuffer {
    #[cfg(windows)]
    pub(crate) fn set_native_size(&mut self, size: (u32, u32)) {
        if let Some(frame) = Arc::get_mut(&mut self.0) {
            frame.native = Some(size);
        }
    }

    pub fn native_size(&self) -> (u32, u32) {
        self.0.native.unwrap_or((self.width() as u32, self.height() as u32))
    }

    /// Sólo la reducción BGRA de la rama D3D11 sigue sin encajar en el lienzo.
    /// Un cuadro ya compuesto debe ocupar todo el rectángulo de la interfaz.
    #[cfg(windows)]
    pub fn window_preview_size(&self) -> Option<(u32, u32)> {
        self.0.native.filter(|&(w, h)| w > 0 && h > 0 && self.pixel_format() == format::BGRA)
    }

    /// Identidad del buffer (la misma mientras viva alguna copia): sirve de
    /// clave para no subir dos veces la misma imagen a la GPU.
    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }

    pub fn identity(&self) -> FrameIdentity {
        FrameIdentity(Arc::downgrade(&self.0))
    }

    pub fn width(&self) -> usize {
        self.0.width
    }

    pub fn height(&self) -> usize {
        self.0.height
    }

    pub fn pixel_format(&self) -> u32 {
        self.0.pixel_format
    }

    /// Guarda junto a la imagen su copia reducida (la primera que se dé).
    pub fn attach_rendition(&self, smaller: PixelBuffer) {
        let _ = self.0.rendition.set(smaller);
    }

    /// La copia reducida de `width`×`height`, si la hay.
    pub fn rendition(&self, width: u32, height: u32) -> Option<&PixelBuffer> {
        self.0.rendition.get().filter(|r| (r.width(), r.height()) == (width as usize, height as usize))
    }

    pub fn is_planar(&self) -> bool {
        self.0.planes.len() > 1
    }

    pub fn is_bt601(&self) -> bool {
        self.0.matrix == ColorMatrix::Bt601
    }

    pub fn is_p3(&self) -> bool {
        false
    }

    pub fn lock_read(&self) -> Option<ReadLock<'_>> {
        Some(ReadLock { frame: &self.0 })
    }

    /// Bytes y stride de un plano. Un buffer compartido ya no cambia, así que
    /// se pueden prestar sin copiarlos (p. ej. a GStreamer) mientras viva.
    pub fn plane_bytes(&self, index: usize) -> Option<(&[u8], usize)> {
        self.0.planes.get(index).map(|p| (p.data.as_slice(), p.stride))
    }
}

/// Plano de un buffer: `data` cubre `stride * height` bytes.
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane<'_> {
    /// Los primeros `len` bytes de la fila `y` (menos si no caben).
    pub fn row(&self, y: usize, len: usize) -> &[u8] {
        let start = y.saturating_mul(self.stride).min(self.data.len());
        let end = start.saturating_add(len.min(self.stride)).min(self.data.len());
        &self.data[start..end]
    }
}

/// Plano para escribir: `data` cubre `stride * height` bytes.
pub struct PlaneMut<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

pub struct ReadLock<'a> {
    frame: &'a Frame,
}

impl ReadLock<'_> {
    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        let p = self.frame.planes.get(index)?;
        Some(Plane { data: &p.data, stride: p.stride, width: p.width, height: p.height })
    }
}

/// Buffer recién creado y todavía sin compartir: se puede escribir.
pub struct PixelBufferMut(Frame);

impl PixelBufferMut {
    pub fn width(&self) -> usize {
        self.0.width
    }

    pub fn height(&self) -> usize {
        self.0.height
    }

    pub fn lock(&mut self) -> Option<WriteLock<'_>> {
        Some(WriteLock { frame: &mut self.0 })
    }

    pub fn into_shared(self) -> PixelBuffer {
        PixelBuffer(Arc::new(self.0))
    }
}

pub struct WriteLock<'a> {
    frame: &'a mut Frame,
}

impl WriteLock<'_> {
    pub fn plane_mut(&mut self, index: usize) -> Option<PlaneMut<'_>> {
        let p = self.frame.planes.get_mut(index)?;
        Some(PlaneMut { data: &mut p.data, stride: p.stride, width: p.width, height: p.height })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorMatrix {
    Bt601,
    Bt709,
}

/// Crea buffers del mismo tamaño y formato (en macOS, un `CVPixelBufferPool`).
/// La memoria de un buffer soltado vuelve al pool y se reutiliza sin borrarla:
/// quien escribe el buffer escribe todas sus filas (captura, lectura de la GPU).
/// Evita reservar y poner a cero decenas de MB por frame (a 4K, un `mmap` y
/// miles de fallos de página cada vez).
pub struct BufferPool {
    pub width: u32,
    pub height: u32,
    pixel_format: u32,
    matrix: ColorMatrix,
    spare: Arc<Spare>,
}

impl BufferPool {
    pub fn new(width: u32, height: u32, pixel_format: u32, matrix: ColorMatrix) -> Option<Self> {
        if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
            return None;
        }
        Frame::new(1, 1, pixel_format, matrix)?;
        Some(Self { width, height, pixel_format, matrix, spare: Arc::default() })
    }

    pub fn release_unused(&self) {}

    pub fn next(&self) -> Option<PixelBuffer> {
        self.next_mut().map(PixelBufferMut::into_shared)
    }

    pub fn next_mut(&self) -> Option<PixelBufferMut> {
        let reused = self.spare.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let mut frame = match reused {
            Some(planes) => Frame {
                width: self.width as usize,
                height: self.height as usize,
                pixel_format: self.pixel_format,
                matrix: self.matrix,
                planes,
                recycle: None,
                rendition: std::sync::OnceLock::new(),
                native: None,
            },
            None => Frame::new(self.width as usize, self.height as usize, self.pixel_format, self.matrix)?,
        };
        frame.recycle = Some(Arc::downgrade(&self.spare));
        Some(PixelBufferMut(frame))
    }

    /// Frames de reserva guardados (para pruebas).
    pub fn spare_count(&self) -> usize {
        self.spare.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_identity_does_not_keep_pixels_or_match_recycled_frames() {
        let pool = BufferPool::new(16, 10, format::BGRA, ColorMatrix::Bt709).unwrap();
        let frame = pool.next().unwrap();
        let id = frame.identity();
        assert!(id.matches(&frame.clone()));
        drop(frame);
        assert_eq!(pool.spare_count(), 1);
        assert!(!id.matches(&pool.next().unwrap()));
    }

    #[cfg(windows)]
    #[test]
    fn window_preview_requires_bgra_and_explicit_native_size() {
        let frame = |format| BufferPool::new(16, 10, format, ColorMatrix::Bt709).unwrap().next().unwrap();
        let mut bgra = frame(format::BGRA);
        assert_eq!(bgra.window_preview_size(), None);
        bgra.set_native_size((1920, 1200));
        assert_eq!(bgra.clone().window_preview_size(), Some((1920, 1200)));
        let mut nv12 = frame(format::NV12_VIDEO);
        nv12.set_native_size((1920, 1200));
        assert_eq!(nv12.window_preview_size(), None);
    }

    #[test]
    fn nv12_has_half_size_chroma() {
        let pool = BufferPool::new(5, 3, format::NV12_VIDEO, ColorMatrix::Bt709).unwrap();
        let frame = pool.next().unwrap();
        let lock = frame.lock_read().unwrap();
        let (y, cbcr) = (lock.plane(0).unwrap(), lock.plane(1).unwrap());
        assert_eq!((y.width, y.height, y.stride), (5, 3, 5));
        assert_eq!((cbcr.width, cbcr.height, cbcr.stride), (3, 2, 6));
        assert!(frame.is_planar());
    }

    /// La copia reducida viaja con su imagen y sólo se encuentra por su tamaño.
    #[test]
    fn a_frame_carries_its_smaller_rendition() {
        let big = BufferPool::new(8, 4, format::NV12_VIDEO, ColorMatrix::Bt709).unwrap().next().unwrap();
        let small = BufferPool::new(4, 2, format::NV12_VIDEO, ColorMatrix::Bt709).unwrap().next().unwrap();
        assert!(big.rendition(4, 2).is_none());
        big.attach_rendition(small.clone());
        assert_eq!(big.clone().rendition(4, 2), Some(&small), "las copias de la imagen la comparten");
        assert!(big.rendition(8, 4).is_none());
        let pool = BufferPool::new(8, 4, format::NV12_VIDEO, ColorMatrix::Bt709).unwrap();
        drop(pool.next().unwrap());
        assert!(pool.next().unwrap().rendition(4, 2).is_none(), "una imagen reutilizada empieza sin copia");
    }

    #[test]
    fn written_pixels_are_shared() {
        let pool = BufferPool::new(2, 2, format::BGRA, ColorMatrix::Bt601).unwrap();
        let mut frame = pool.next_mut().unwrap();
        frame.lock().unwrap().plane_mut(0).unwrap().data[0] = 200;
        let shared = frame.into_shared();
        assert_eq!(shared.clone(), shared);
        assert_eq!(shared.lock_read().unwrap().plane(0).unwrap().row(0, 4), &[200, 0, 0, 0]);
        assert!(shared.is_bt601());
    }

    #[test]
    fn a_released_frame_is_reused_without_a_new_allocation() {
        let pool = BufferPool::new(64, 32, format::NV12_VIDEO, ColorMatrix::Bt709).unwrap();
        let first = pool.next().unwrap();
        let address = first.plane_bytes(0).unwrap().0.as_ptr();
        let held = first.clone();
        drop(first);
        let second = pool.next().unwrap();
        let second_address = second.plane_bytes(0).unwrap().0.as_ptr();
        assert_ne!(second_address, address, "en uso: no se recicla");
        drop((held, second));
        assert_eq!(pool.spare_count(), 2);
        let third = pool.next().unwrap();
        let reused = third.plane_bytes(0).unwrap().0.as_ptr();
        assert!(reused == address || reused == second_address, "la memoria liberada vuelve al pool");
        assert_eq!(pool.spare_count(), 1);
        assert_eq!((third.width(), third.height(), third.pixel_format()), (64, 32, format::NV12_VIDEO));
    }

    #[test]
    fn the_pool_keeps_only_a_few_spare_frames() {
        let pool = BufferPool::new(8, 8, format::BGRA, ColorMatrix::Bt709).unwrap();
        let frames: Vec<_> = (0..20).map(|_| pool.next().unwrap()).collect();
        drop(frames);
        assert!(pool.spare_count() <= MAX_SPARE);
        // Un buffer que sobrevive a su pool simplemente se libera.
        let orphan = pool.next().unwrap();
        drop(pool);
        drop(orphan);
    }

    #[test]
    fn rejects_unknown_formats_and_sizes() {
        assert!(BufferPool::new(0, 10, format::BGRA, ColorMatrix::Bt709).is_none());
        assert!(BufferPool::new(10, 10, 0, ColorMatrix::Bt709).is_none());
    }
}
