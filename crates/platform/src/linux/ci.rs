//! Exportar imágenes. En Linux todavía no está.

use crate::cv::PixelBuffer;

pub fn write_png(_frame: &PixelBuffer, _path: &str) -> Result<(), String> {
    Err("guardar PNG todavía no está disponible en Linux".into())
}
