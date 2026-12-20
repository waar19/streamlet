//! Preview en Linux: GPUI no pinta buffers de vídeo como en macOS
//! (`paint_surface` con IOSurface), así que cada frame BGRA del compositor se
//! pinta como imagen. Se guarda la última de cada lienzo y la anterior se saca
//! del atlas de GPUI al llegar la nueva.

use crate::engine::sys::PixelBuffer;
use gpui_kit::*;
use ::platform::cv::format;
use std::cell::RefCell;
use std::sync::Arc;

/// La referencia débil impide que el pool reutilice la identidad del
/// cuadro pintado sin retener sus píxeles si la interfaz está oculta.
type Painted = Option<(::platform::cv::FrameIdentity, Arc<RenderImage>)>;

thread_local! {
    /// Por lienzo: vista previa (0 y 1) y, en modo estudio, programa (2 y 3).
    static IMAGES: RefCell<[Painted; 4]> = const { RefCell::new([None, None, None, None]) };
}

/// Radio de las esquinas del lienzo en el preview.
pub const CORNER_RADIUS: Pixels = px(10.);

/// Pinta `frame` (BGRA) en `rect`, con las esquinas redondeadas.
pub fn paint(slot: usize, frame: &PixelBuffer, rect: Bounds<Pixels>, window: &mut Window) {
    let Some(image) = image_for(slot, frame, window) else { return };
    #[cfg(windows)]
    if let Some(native) = frame.window_preview_size() {
        let (content, radius) = window_bounds(rect, native);
        window.paint_quad(fill(rect, black()).corner_radii(CORNER_RADIUS));
        let _ = window.paint_image(rect, content, Corners::all(radius), image, 0, false);
        return;
    }
    let _ = window.paint_image(rect, rect, Corners::all(CORNER_RADIUS), image, 0, false);
}

#[cfg(windows)]
fn window_bounds(rect: Bounds<Pixels>, native: (u32, u32)) -> (Bounds<Pixels>, Pixels) {
    let content = super::main_view::video_rect(rect, native);
    let inset = (content.origin.x - rect.origin.x).max(content.origin.y - rect.origin.y);
    (content, (CORNER_RADIUS - inset).max(px(0.)))
}

#[cfg(all(windows, test))]
#[::core::prelude::v1::test]
fn direct_preview_fits_native_window_without_stretching_or_double_bars() {
    let canvas = Bounds::new(point(px(20.), px(15.)), size(px(960.), px(540.)));
    let (content, radius) = window_bounds(canvas, (1920, 1200));
    assert_eq!(content, Bounds::new(point(px(68.), px(15.)), size(px(864.), px(540.))));
    assert_eq!(radius, px(0.));
    assert_eq!(window_bounds(canvas, (1920, 1080)), (canvas, CORNER_RADIUS));
    let (wide, _) = window_bounds(canvas, (1920, 800));
    assert_eq!(wide.origin.x, px(20.));
    assert_eq!(wide.size.width, px(960.));
    assert!((f32::from(wide.origin.y) - 85.).abs() < 0.001);
    assert!((f32::from(wide.size.height) - 400.).abs() < 0.001);
}

fn image_for(slot: usize, frame: &PixelBuffer, window: &mut Window) -> Option<Arc<RenderImage>> {
    IMAGES.with_borrow_mut(|images| {
        let cached = images.get_mut(slot)?;
        if let Some((id, image)) = cached
            && id.matches(frame)
        {
            return Some(image.clone());
        }
        let image = Arc::new(to_render_image(frame)?);
        if let Some((_, old)) = cached.replace((frame.identity(), image.clone())) {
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
