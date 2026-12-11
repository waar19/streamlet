//! Archivos de vídeo. En Linux todavía no se leen.

/// Tamaño y transformación de la pista de vídeo, como en macOS.
#[derive(Clone, Copy, Debug, Default)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Transform {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
}

pub struct Asset;

impl Asset {
    pub fn open(_path: &str) -> Self {
        Self
    }

    pub fn video_geometry(&self) -> Option<(Size, Transform)> {
        None
    }
}
