//! Buffers de imagen en memoria de la CPU: la misma API que los `CVPixelBuffer`
//! de macOS. Sirven para pruebas y para la vista previa mientras no haya un
//! camino por la GPU (en macOS los buffers son IOSurface compartidas con Metal).

use std::sync::Arc;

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
        Some(Self { width, height, pixel_format, matrix, planes })
    }
}

/// Imagen compartible entre hilos. Compartida sólo se lee: para escribirla hace
/// falta un `PixelBufferMut`, que es la única referencia.
#[derive(Clone, Debug)]
pub struct PixelBuffer(Arc<Frame>);

impl PartialEq for PixelBuffer {
    /// Como en macOS: el mismo buffer, no el mismo contenido.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PixelBuffer {}

impl PixelBuffer {
    /// Identidad del buffer (la misma mientras viva alguna copia): sirve de
    /// clave para no subir dos veces la misma imagen a la GPU.
    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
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
pub struct BufferPool {
    pub width: u32,
    pub height: u32,
    pixel_format: u32,
    matrix: ColorMatrix,
}

impl BufferPool {
    pub fn new(width: u32, height: u32, pixel_format: u32, matrix: ColorMatrix) -> Option<Self> {
        if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
            return None;
        }
        Frame::new(1, 1, pixel_format, matrix)?;
        Some(Self { width, height, pixel_format, matrix })
    }

    pub fn release_unused(&self) {}

    pub fn next(&self) -> Option<PixelBuffer> {
        self.next_mut().map(PixelBufferMut::into_shared)
    }

    pub fn next_mut(&self) -> Option<PixelBufferMut> {
        Frame::new(self.width as usize, self.height as usize, self.pixel_format, self.matrix).map(PixelBufferMut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn rejects_unknown_formats_and_sizes() {
        assert!(BufferPool::new(0, 10, format::BGRA, ColorMatrix::Bt709).is_none());
        assert!(BufferPool::new(10, 10, 0, ColorMatrix::Bt709).is_none());
    }
}
