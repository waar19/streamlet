//! Preview en Linux: GPUI no pinta buffers de vídeo como en macOS
//! (`paint_surface` con IOSurface), así que cada frame BGRA del compositor se
//! pinta como imagen. Se guarda la última de cada lienzo y la anterior se saca
//! del atlas de GPUI al llegar la nueva.

use crate::engine::sys::PixelBuffer;
use gpui_kit::*;
use ::platform::cv::format;
use std::cell::RefCell;
use std::sync::Arc;

/// Id del frame y su imagen ya preparada para GPUI.
type Painted = Option<(usize, Arc<RenderImage>)>;

thread_local! {
    /// Por lienzo: vista previa (0 y 1) y, en modo estudio, programa (2 y 3).
    static IMAGES: RefCell<[Painted; 4]> = const { RefCell::new([None, None, None, None]) };
}

/// Radio de las esquinas del lienzo en el preview.
pub const CORNER_RADIUS: Pixels = px(10.);

/// Pinta `frame` (BGRA) en `rect`, con las esquinas redondeadas.
pub fn paint(slot: usize, frame: &PixelBuffer, rect: Bounds<Pixels>, window: &mut Window) {
    let Some(image) = image_for(slot, frame, window) else { return };
    let _ = window.paint_image(rect, rect, Corners::all(CORNER_RADIUS), image, 0, false);
}

fn image_for(slot: usize, frame: &PixelBuffer, window: &mut Window) -> Option<Arc<RenderImage>> {
    IMAGES.with_borrow_mut(|images| {
        let cached = images.get_mut(slot)?;
        if let Some((id, image)) = cached
            && *id == frame.id()
        {
            return Some(image.clone());
        }
        let image = Arc::new(to_render_image(frame)?);
        if let Some((_, old)) = cached.replace((frame.id(), image.clone())) {
            let _ = window.drop_image(old);
        }
        Some(image)
    })
}

fn to_render_image(frame: &PixelBuffer) -> Option<RenderImage> {
    if frame.pixel_format() != format::BGRA {
        return None;
    }
    let (w, h) = (frame.width(), frame.height());
    let lock = frame.lock_read()?;
    let plane = lock.plane(0)?;
    let mut bytes = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        bytes.extend_from_slice(plane.row(y, w * 4));
    }
    // GPUI guarda sus imágenes en BGRA dentro de un `RgbaImage`.
    let buffer = image::RgbaImage::from_raw(w as u32, h as u32, bytes)?;
    Some(RenderImage::new(smallvec::smallvec![image::Frame::new(buffer)]))
}
